#include "vaapi_decoder_factory.h"

#include <dlfcn.h>
#include <fcntl.h>
#include <unistd.h>
#include <va/va.h>
#include <va/va_drm.h>
#include <va/va_drmcommon.h>

#include <algorithm>
#include <cstdlib>
#include <memory>
#include <mutex>
#include <string>
#include <string_view>
#include <vector>

#include "absl/strings/match.h"
#include "api/video_codecs/av1_profile.h"
#include "api/video_codecs/h264_profile_level_id.h"
#include "livekit/linux_dmabuf_video_frame_buffer.h"
#include "livekit/vaapi_probe.h"
#include "media/base/media_constants.h"
#include "modules/video_coding/codecs/av1/av1_svc_config.h"
#include "modules/video_coding/codecs/h264/include/h264.h"
#include "modules/video_coding/codecs/vp9/include/vp9.h"
#include "rtc_base/logging.h"
#include "vaapi_video_decoder_impl.h"

namespace webrtc {

namespace {

constexpr char kDisableVaapiDecEnvVar[] = "LK_DISABLE_VAAPI_DEC";
constexpr char kEnableVaapiH264DecEnvVar[] = "LK_ENABLE_VAAPI_H264_DEC";

constexpr const char* kDrmRenderNodes[] = {
    "/dev/dri/renderD128",
    "/dev/dri/renderD129",
    "/dev/dri/renderD130",
    "/dev/dri/renderD131",
};

struct VaapiDecodeProbeResult {
  bool supported = false;
  std::string drm_device_path;
  bool dmabuf_export_supported = false;
  bool h264_constrained_baseline = false;
  bool h264_main = false;
  bool av1_profile0 = false;
  bool vp9_profile0 = false;
};

bool IsVaapiDecodeDisabledByEnv() {
  const char* value = std::getenv(kDisableVaapiDecEnvVar);
  if (!value || value[0] == '\0' || std::string_view(value) == "0") {
    return false;
  }
  static std::once_flag log_once;
  std::call_once(log_once, [] {
    RTC_LOG(LS_INFO) << "VA-API video decoding disabled because "
                     << kDisableVaapiDecEnvVar << " is set.";
  });
  return true;
}

bool IsVaapiH264DisabledByEnv() {
  const char* value = std::getenv(kEnableVaapiH264DecEnvVar);
  return value && std::string_view(value) == "0";
}

// H.264 VA-API copy-back costs more CPU than software FFmpeg decoding, so
// without zero-copy DMA-BUF H.264 stays opt-in via LK_ENABLE_VAAPI_H264_DEC=1.
// When both the renderer can import DMA-BUFs and the decoder/driver can export
// 2-plane NV12 DRM PRIME surfaces, H.264 VA-API is enabled automatically
// unless explicitly disabled with LK_ENABLE_VAAPI_H264_DEC=0.
bool IsVaapiH264Allowed(bool probe_can_export_dmabuf) {
  const char* value = std::getenv(kEnableVaapiH264DecEnvVar);
  if (value && value[0] != '\0') {
    return std::string_view(value) != "0";
  }
  return probe_can_export_dmabuf && IsVaapiDmaBufDecodeEnabled() &&
         VaapiFfmpegSupportsDmaBufExport(GetVaapiFfmpegApi());
}

// Verifies with a single 64x64 NV12 surface that this VA-API driver exports a
// 2-plane NV12 DRM PRIME 2 surface usable by the zero-copy Vulkan path.
bool ProbeVaapiDmaBufExport(VADisplay va_dpy) {
  constexpr unsigned int kProbeSize = 64;
  VASurfaceAttrib attrib = {};
  attrib.type = VASurfaceAttribPixelFormat;
  attrib.flags = VA_SURFACE_ATTRIB_SETTABLE;
  attrib.value.type = VAGenericValueTypeInteger;
  attrib.value.value.i = VA_FOURCC_NV12;

  VASurfaceID surface = VA_INVALID_SURFACE;
  if (vaCreateSurfaces(va_dpy, VA_RT_FORMAT_YUV420, kProbeSize, kProbeSize,
                       &surface, 1, &attrib, 1) != VA_STATUS_SUCCESS ||
      surface == VA_INVALID_SURFACE) {
    return false;
  }

  VADRMPRIMESurfaceDescriptor prime = {};
  for (auto& obj : prime.objects) {
    obj.fd = -1;
  }
  const VAStatus st = vaExportSurfaceHandle(
      va_dpy, surface, VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2,
      VA_EXPORT_SURFACE_READ_ONLY | VA_EXPORT_SURFACE_COMPOSED_LAYERS, &prime);

  bool ok = false;
  if (st == VA_STATUS_SUCCESS) {
    const uint32_t obj_count = prime.num_objects <= 4 ? prime.num_objects : 4;
    if (prime.num_objects >= 1 && prime.num_objects <= 2 &&
        prime.num_layers == 1 && prime.layers[0].num_planes == 2 &&
        prime.layers[0].drm_format == livekit::kDrmFormatNv12 &&
        prime.width >= kProbeSize && prime.height >= kProbeSize &&
        (prime.width % 2) == 0 && (prime.height % 2) == 0 &&
        prime.layers[0].pitch[0] >= kProbeSize &&
        prime.layers[0].pitch[1] >= kProbeSize &&
        prime.objects[0].drm_format_modifier != livekit::kDrmFormatModInvalid &&
        (prime.num_objects == 1 ||
         prime.objects[1].drm_format_modifier ==
             prime.objects[0].drm_format_modifier)) {
      ok = true;
      for (uint32_t p = 0; p < 2; ++p) {
        const uint32_t obj_idx = prime.layers[0].object_index[p];
        if (obj_idx >= prime.num_objects || prime.objects[obj_idx].fd < 0) {
          ok = false;
          break;
        }
      }
    }
    for (uint32_t i = 0; i < obj_count; ++i) {
      if (prime.objects[i].fd >= 0) {
        close(prime.objects[i].fd);
        prime.objects[i].fd = -1;
      }
    }
  }

  vaDestroySurfaces(va_dpy, &surface, 1);
  return ok;
}

bool HasLibvaRuntime() {
  void* libva = dlopen("libva.so.2", RTLD_LAZY | RTLD_LOCAL);
  if (!libva) {
    return false;
  }
  dlclose(libva);

  void* libva_drm = dlopen("libva-drm.so.2", RTLD_LAZY | RTLD_LOCAL);
  if (!libva_drm) {
    return false;
  }
  dlclose(libva_drm);
  return true;
}

bool ProfileSupportsVld(VADisplay va_dpy,
                        VAProfile profile,
                        std::vector<VAEntrypoint>& entrypoints) {
  int num_entrypoints = static_cast<int>(entrypoints.size());
  if (vaQueryConfigEntrypoints(va_dpy, profile, entrypoints.data(),
                               &num_entrypoints) != VA_STATUS_SUCCESS) {
    return false;
  }
  num_entrypoints =
      std::min(num_entrypoints, static_cast<int>(entrypoints.size()));
  for (int i = 0; i < num_entrypoints; ++i) {
    if (entrypoints[i] == VAEntrypointVLD) {
      return true;
    }
  }
  return false;
}

VaapiDecodeProbeResult ProbeVaapiDecode() {
  VaapiDecodeProbeResult result;
  if (IsVaapiDecodeDisabledByEnv()) {
    return result;
  }
  if (!HasLibvaRuntime()) {
    RTC_LOG(LS_INFO) << "VA-API decode unavailable: libva/libva-drm not found";
    return result;
  }

  const VaapiFfmpegApi* ffmpeg = GetVaapiFfmpegApi();
  if (!ffmpeg) {
    return result;
  }

  // Probe all three codecs once; H.264 exposure is gated dynamically at query
  // / creation time by IsVaapiH264Allowed() (enabled automatically when
  // zero-copy DMA-BUF rendering is active, or explicitly via
  // LK_ENABLE_VAAPI_H264_DEC=1).
  const bool h264_disabled_by_env = IsVaapiH264DisabledByEnv();
  const bool ffmpeg_h264 =
      !h264_disabled_by_env && VaapiFfmpegSupportsCodec(ffmpeg, "h264");
  const bool ffmpeg_av1 = VaapiFfmpegSupportsCodec(ffmpeg, "av1");
  const bool ffmpeg_vp9 = VaapiFfmpegSupportsCodec(ffmpeg, "vp9");
  if (!ffmpeg_h264 && !ffmpeg_av1 && !ffmpeg_vp9) {
    RTC_LOG(LS_INFO) << "VA-API decode unavailable: loaded libavcodec exposes "
                        "no supported VA-API decoder (av1/vp9"
                     << (h264_disabled_by_env ? ")" : "/h264)");
    return result;
  }

  VaapiDecodeProbeResult h264_only_fallback;
  int h264_fallback_major = 0;
  int h264_fallback_minor = 0;

  for (const char* path : kDrmRenderNodes) {
    if (!livekit_ffi::IsVaapiDrmNodeSafe(path)) {
      continue;
    }
    const int fd = open(path, O_RDWR | O_CLOEXEC);
    if (fd < 0) {
      continue;
    }

    VADisplay va_dpy = vaGetDisplayDRM(fd);
    if (!va_dpy) {
      close(fd);
      continue;
    }
    vaSetErrorCallback(va_dpy, nullptr, nullptr);
    vaSetInfoCallback(va_dpy, nullptr, nullptr);

    int major_ver = 0;
    int minor_ver = 0;
    if (vaInitialize(va_dpy, &major_ver, &minor_ver) != VA_STATUS_SUCCESS) {
      vaTerminate(va_dpy);
      close(fd);
      continue;
    }

    const int max_entrypoints = vaMaxNumEntrypoints(va_dpy);
    VaapiDecodeProbeResult candidate;
    if (max_entrypoints > 0) {
      std::vector<VAEntrypoint> entrypoints(max_entrypoints);
      if (ffmpeg_h264) {
        candidate.h264_constrained_baseline = ProfileSupportsVld(
            va_dpy, VAProfileH264ConstrainedBaseline, entrypoints);
        candidate.h264_main =
            ProfileSupportsVld(va_dpy, VAProfileH264Main, entrypoints);
      }
#if VA_CHECK_VERSION(1, 8, 0)
      if (ffmpeg_av1) {
        candidate.av1_profile0 =
            ProfileSupportsVld(va_dpy, VAProfileAV1Profile0, entrypoints);
      }
#endif
      if (ffmpeg_vp9) {
        candidate.vp9_profile0 =
            ProfileSupportsVld(va_dpy, VAProfileVP9Profile0, entrypoints);
      }
    }

    const bool has_h264 =
        candidate.h264_constrained_baseline || candidate.h264_main;
    const bool has_modern_codec =
        candidate.av1_profile0 || candidate.vp9_profile0;
    if ((has_h264 || has_modern_codec) &&
        VaapiFfmpegSupportsDmaBufExport(ffmpeg)) {
      candidate.dmabuf_export_supported = ProbeVaapiDmaBufExport(va_dpy);
    }

    vaTerminate(va_dpy);
    close(fd);

    if (!has_h264 && !has_modern_codec) {
      continue;
    }

    if (!VaapiFfmpegProbeDevice(ffmpeg, path)) {
      continue;
    }

    candidate.supported = true;
    candidate.drm_device_path = path;
    if (!has_modern_codec) {
      // Keep an H.264-only render node as a fallback while continuing to probe
      // subsequent render nodes for AV1/VP9 support.
      if (!h264_only_fallback.supported) {
        h264_only_fallback = std::move(candidate);
        h264_fallback_major = major_ver;
        h264_fallback_minor = minor_ver;
      }
      continue;
    }

    RTC_LOG(LS_INFO) << "VA-API hardware decoding supported on " << path
                     << " (VA-API " << major_ver << "." << minor_ver
                     << ", h264=" << has_h264
                     << ", av1=" << candidate.av1_profile0
                     << ", vp9=" << candidate.vp9_profile0
                     << ", dmabuf_export=" << candidate.dmabuf_export_supported
                     << ")";
    return candidate;
  }

  if (h264_only_fallback.supported) {
    RTC_LOG(LS_INFO) << "VA-API hardware decoding supported on "
                     << h264_only_fallback.drm_device_path << " (VA-API "
                     << h264_fallback_major << "." << h264_fallback_minor
                     << ", h264=1, av1=0, vp9=0, dmabuf_export="
                     << h264_only_fallback.dmabuf_export_supported << ")";
    return h264_only_fallback;
  }

  return result;
}

const VaapiDecodeProbeResult& CachedProbe() {
  static std::once_flag probe_once;
  static const VaapiDecodeProbeResult* cached = nullptr;
  std::call_once(probe_once,
                 [] { cached = new VaapiDecodeProbeResult(ProbeVaapiDecode()); });
  return *cached;
}

}  // namespace

VAAPIVideoDecoderFactory::VAAPIVideoDecoderFactory(bool allow_h264_sw_fallback)
    : allow_h264_sw_fallback_(allow_h264_sw_fallback) {}

VAAPIVideoDecoderFactory::~VAAPIVideoDecoderFactory() = default;

void VAAPIVideoDecoderFactory::EnsureInitialized() const {
  std::call_once(init_once_, [this] {
    if (IsVaapiDecodeDisabledByEnv()) {
      return;
    }
    const VaapiDecodeProbeResult& probe = CachedProbe();
    if (!probe.supported) {
      return;
    }

    drm_device_path_ = probe.drm_device_path;
    dmabuf_export_supported_ = probe.dmabuf_export_supported;

    if (probe.h264_constrained_baseline) {
      h264_formats_.push_back(CreateH264Format(
          H264Profile::kProfileBaseline, H264Level::kLevel3_1, "1"));
      h264_formats_.push_back(CreateH264Format(
          H264Profile::kProfileBaseline, H264Level::kLevel3_1, "0"));
      h264_formats_.push_back(CreateH264Format(
          H264Profile::kProfileConstrainedBaseline, H264Level::kLevel3_1, "1"));
      h264_formats_.push_back(CreateH264Format(
          H264Profile::kProfileConstrainedBaseline, H264Level::kLevel3_1, "0"));
    }
    if (probe.h264_main) {
      h264_formats_.push_back(CreateH264Format(
          H264Profile::kProfileMain, H264Level::kLevel3_1, "1"));
      h264_formats_.push_back(CreateH264Format(
          H264Profile::kProfileMain, H264Level::kLevel3_1, "0"));
    }
    if (probe.av1_profile0) {
      supported_formats_.push_back(
          SdpVideoFormat(SdpVideoFormat::AV1Profile0(),
                         LibaomAv1EncoderSupportedScalabilityModes()));
    }
    if (probe.vp9_profile0) {
      for (const SdpVideoFormat& vp9_fmt : SupportedVP9DecoderCodecs()) {
        auto it = vp9_fmt.parameters.find("profile-id");
        if (it == vp9_fmt.parameters.end() || it->second == "0") {
          supported_formats_.push_back(vp9_fmt);
        }
      }
    }
  });
}

bool VAAPIVideoDecoderFactory::IsSupported() {
  if (IsVaapiDecodeDisabledByEnv()) {
    return false;
  }
  const VaapiDecodeProbeResult& probe = CachedProbe();
  if (!probe.supported) {
    return false;
  }
  if (probe.av1_profile0 || probe.vp9_profile0) {
    return true;
  }
  return IsVaapiH264Allowed(probe.dmabuf_export_supported) &&
         (probe.h264_constrained_baseline || probe.h264_main);
}

bool VAAPIVideoDecoderFactory::AllowH264() const {
  if (IsVaapiH264Allowed(dmabuf_export_supported_)) {
    return true;
  }
  // When no built-in software H.264 decoder exists (e.g. prebuilt libwebrtc
  // without FFmpeg H.264), once H.264 has been advertised in SDP keep creating
  // VaapiVideoDecoderImpl even if DMA-BUF turns off mid-call so new streams
  // decode via copy-back or internal system-FFmpeg fallback instead of failing.
  return !allow_h264_sw_fallback_ &&
         h264_ever_advertised_.load(std::memory_order_relaxed);
}

std::vector<SdpVideoFormat> VAAPIVideoDecoderFactory::GetSupportedFormats()
    const {
  EnsureInitialized();
  std::vector<SdpVideoFormat> formats = supported_formats_;
  if (AllowH264() && !h264_formats_.empty()) {
    h264_ever_advertised_.store(true, std::memory_order_relaxed);
    formats.insert(formats.end(), h264_formats_.begin(), h264_formats_.end());
  }
  return formats;
}

bool VAAPIVideoDecoderFactory::MatchesSupportedFormat(
    const SdpVideoFormat& format) const {
  for (const auto& supported : supported_formats_) {
    if (supported.IsSameCodec(format)) {
      return true;
    }
  }
  if (AllowH264()) {
    for (const auto& supported : h264_formats_) {
      if (supported.IsSameCodec(format)) {
        return true;
      }
    }
  }
  return false;
}

VideoDecoderFactory::CodecSupport VAAPIVideoDecoderFactory::QueryCodecSupport(
    const SdpVideoFormat& format,
    bool reference_scaling) const {
  EnsureInitialized();
  if (drm_device_path_.empty() || !MatchesSupportedFormat(format)) {
    return {/*is_supported=*/false, /*is_power_efficient=*/false};
  }
  if (reference_scaling) {
    const VideoCodecType codec = PayloadStringToCodecType(format.name);
    if (codec != kVideoCodecVP9 && codec != kVideoCodecAV1) {
      return {/*is_supported=*/false, /*is_power_efficient=*/false};
    }
    return {/*is_supported=*/true, /*is_power_efficient=*/false};
  }
  return {/*is_supported=*/true, /*is_power_efficient=*/true};
}

std::unique_ptr<VideoDecoder> VAAPIVideoDecoderFactory::Create(
    const Environment& /*env*/,
    const SdpVideoFormat& format) {
  EnsureInitialized();
  if (drm_device_path_.empty() || !MatchesSupportedFormat(format)) {
    return nullptr;
  }

  if (absl::EqualsIgnoreCase(format.name, kH264CodecName)) {
    return std::make_unique<VaapiVideoDecoderImpl>(
        kVideoCodecH264, drm_device_path_, allow_h264_sw_fallback_);
  }
  if (absl::EqualsIgnoreCase(format.name, kAv1CodecName)) {
    return std::make_unique<VaapiVideoDecoderImpl>(kVideoCodecAV1,
                                                   drm_device_path_, true);
  }
  if (absl::EqualsIgnoreCase(format.name, kVp9CodecName)) {
    return std::make_unique<VaapiVideoDecoderImpl>(kVideoCodecVP9,
                                                   drm_device_path_, true);
  }
  return nullptr;
}

}  // namespace webrtc
