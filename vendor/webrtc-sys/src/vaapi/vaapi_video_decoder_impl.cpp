#include "vaapi_video_decoder_impl.h"

#include <dlfcn.h>
#include <unistd.h>
#include <va/va.h>
#include <va/va_drmcommon.h>

#include <atomic>
#include <cerrno>
#include <chrono>
#include <cstdint>
#include <cstdlib>
#include <cstring>
#include <limits>
#include <mutex>
#include <optional>
#include <utility>

#include "api/video/i420_buffer.h"
#include "api/video/nv12_buffer.h"
#include "api/video/video_frame.h"
#include "livekit/linux_dmabuf_video_frame_buffer.h"
#include "modules/video_coding/include/video_error_codes.h"
#include "rtc_base/logging.h"
#include "third_party/libyuv/include/libyuv/convert.h"
#include "third_party/libyuv/include/libyuv/planar_functions.h"
#include "vaapi_dmabuf_vpp.h"

namespace webrtc {

namespace {

static_assert(sizeof(void*) == 8,
              "VA-API FFmpeg ABI loader expects a 64-bit LP64 Linux target");

constexpr int kAvNumDataPointers = 8;
constexpr int kAvPixFmtNone = -1;
constexpr int kAvCodecHwConfigMethodHwDeviceCtx = 0x01;
constexpr int kAvHwFrameMapRead = 1 << 0;
constexpr int64_t kAvNoptsValue = std::numeric_limits<int64_t>::min();
constexpr int kAvErrorEagain = -EAGAIN;
// FFERRTAG('E', 'O', 'F', ' ') = -MKTAG('E', 'O', 'F', ' ')
constexpr int kAvErrorEof =
    -static_cast<int>(static_cast<uint32_t>('E') |
                      (static_cast<uint32_t>('O') << 8) |
                      (static_cast<uint32_t>('F') << 16) |
                      (static_cast<uint32_t>(' ') << 24));

// Number of consecutive decode errors before handing off to software fallback.
// Single-frame packet corruption returns WEBRTC_VIDEO_CODEC_ERROR so WebRTC
// requests a keyframe without permanently abandoning hardware acceleration.
constexpr int kMaxConsecutiveErrors = 10;

// ABI-stable leading headers of FFmpeg structs across libavcodec 59..63 and
// libavutil 57..61 (FFmpeg 5 through 9 on 64-bit Linux). Verified at runtime
// during loader initialization before any decoder is advertised.
struct AvOptionHeader {
  const char* name;
  const char* help;
  int offset;
};

struct AvCodecHwConfig {
  int pix_fmt;
  int methods;
  int device_type;
};

struct AvFrameHeader {
  uint8_t* data[kAvNumDataPointers];
  int linesize[kAvNumDataPointers];
  uint8_t** extended_data;
  int width;
  int height;
  int nb_samples;
  int format;
};

// On 64-bit Linux, AVFrame::pts is at byte offset 136 in libavutil 57, 58, 59
// (with deprecated int key_frame) and 60 (where 4-byte padding aligns pts to 8
// bytes after AVRational sample_aspect_ratio). Verified at runtime via probe.
constexpr size_t kAvFramePtsOffset = 136;

struct AvPacketHeader {
  void* buf;
  int64_t pts;
  int64_t dts;
  uint8_t* data;
  int size;
  int stream_index;
  int flags;
};

// Public leading layouts of AVBufferRef, AVHWDeviceContext, and
// AVVAAPIDeviceContext across FFmpeg 5..9 (64-bit LP64). FFmpeg 7 (libavutil
// 59) removed the `internal` pointer field from AVHWDeviceContext so `type`
// follows `av_class` directly. Both layouts are selected by `avutil_major` and
// probed at runtime in VerifyAbiAndOffsets() before use.
struct AvBufferRefHeader {
  void* buffer;
  uint8_t* data;
  size_t size;
};

struct AvHwDeviceContextHeaderV58 {
  const void* av_class;
  void* internal;
  int type;
  void* hwctx;
};

struct AvHwDeviceContextHeaderV59 {
  const void* av_class;
  int type;
  void* hwctx;
};

struct AvVaapiDeviceContextHeader {
  VADisplay display;
};

std::atomic<bool> g_dmabuf_decode_enabled{false};
std::atomic<bool> g_dmabuf_export_failed{false};

bool IsDmaBufDecodeDisabledByEnv() {
  static const bool disabled = [] {
    if (const char* val = std::getenv("CALLING_DMABUF_VIDEO")) {
      if (std::strcmp(val, "0") == 0) {
        return true;
      }
    }
    if (const char* val = std::getenv("CALLING_GPU_VIDEO")) {
      if (std::strcmp(val, "0") == 0) {
        return true;
      }
    }
    return livekit_ffi::IsVaapiDmaBufDisabledByEnv();
  }();
  return disabled;
}

// Per libva spec, vaExportSurfaceHandle does not synchronize pending decode
// work, and Vulkan drivers (Intel xe, AMD RADV, NVIDIA, multi-GPU) do not
// guarantee implicit dma_resv sync on raw external-memory imports. Sync by
// default before export; CALLING_DMABUF_SYNC=0 opts out for benchmarking.
bool ShouldSyncBeforeDmaBufExport() {
  static const bool sync = [] {
    const char* val = std::getenv("CALLING_DMABUF_SYNC");
    return !(val && std::strcmp(val, "0") == 0);
  }();
  return sync;
}

struct SonamePair {
  const char* avcodec;
  const char* avutil;
  unsigned int avcodec_major;
  unsigned int avutil_major;
};

constexpr SonamePair kSonamePairs[] = {
    {"libavcodec.so.63", "libavutil.so.61", 63, 61},  // FFmpeg 9
    {"libavcodec.so.62", "libavutil.so.60", 62, 60},  // FFmpeg 8
    {"libavcodec.so.61", "libavutil.so.59", 61, 59},  // FFmpeg 7
    {"libavcodec.so.60", "libavutil.so.58", 60, 58},  // FFmpeg 6
    {"libavcodec.so.59", "libavutil.so.57", 59, 57},  // FFmpeg 5
};

template <typename Fn>
bool LoadSymbol(void* lib, const char* name, Fn* out) {
  void* sym = dlsym(lib, name);
  if (!sym) {
    RTC_LOG(LS_WARNING) << "VA-API FFmpeg loader: missing symbol " << name;
    return false;
  }
  *out = reinterpret_cast<Fn>(sym);
  return true;
}

int64_t NowMicros() {
  return std::chrono::duration_cast<std::chrono::microseconds>(
             std::chrono::steady_clock::now().time_since_epoch())
      .count();
}

// Process-wide ref-counted VA-API AVBufferRef* device context so multiple
// concurrent gallery-tile decoders share one DRM fd and VA driver instance.
struct SharedHwDeviceState {
  std::mutex mutex;
  std::string device_path;
  void* hw_device_ctx = nullptr;
  size_t active_count = 0;
};

SharedHwDeviceState& GetSharedHwDeviceState() {
  static auto* state = new SharedHwDeviceState();
  return *state;
}

}  // namespace

struct VaapiFfmpegApi {
  void* avcodec_lib = nullptr;
  void* avutil_lib = nullptr;
  unsigned int avcodec_major = 0;
  unsigned int avutil_major = 0;

  // libavcodec functions
  unsigned (*avcodec_version)() = nullptr;
  const void* (*avcodec_find_decoder_by_name)(const char* name) = nullptr;
  void* (*avcodec_alloc_context3)(const void* codec) = nullptr;
  void (*avcodec_free_context)(void** avctx) = nullptr;
  int (*avcodec_open2)(void* avctx, const void* codec, void** options) =
      nullptr;
  int (*avcodec_send_packet)(void* avctx, const void* avpkt) = nullptr;
  int (*avcodec_receive_frame)(void* avctx, void* frame) = nullptr;
  const AvCodecHwConfig* (*avcodec_get_hw_config)(const void* codec,
                                                  int index) = nullptr;
  void* (*av_packet_alloc)() = nullptr;
  void (*av_packet_free)(void** pkt) = nullptr;
  void (*av_packet_unref)(void* pkt) = nullptr;
  int (*av_new_packet)(void* pkt, int size) = nullptr;

  // libavutil functions
  unsigned (*avutil_version)() = nullptr;
  int (*av_hwdevice_find_type_by_name)(const char* name) = nullptr;
  void* (*av_hwdevice_ctx_alloc)(int type) = nullptr;
  int (*av_hwdevice_ctx_create)(void** device_ctx,
                                int type,
                                const char* device,
                                void* opts,
                                int flags) = nullptr;
  int (*av_hwframe_transfer_data)(void* dst, const void* src, int flags) =
      nullptr;
  int (*av_hwframe_map)(void* dst, const void* src, int flags) = nullptr;
  void* (*av_buffer_ref)(void* buf) = nullptr;
  void (*av_buffer_unref)(void** buf) = nullptr;
  void* (*av_frame_alloc)() = nullptr;
  void* (*av_frame_clone)(const void* src) = nullptr;
  void (*av_frame_free)(void** frame) = nullptr;
  void (*av_frame_unref)(void* frame) = nullptr;
  int (*av_get_pix_fmt)(const char* name) = nullptr;
  int (*av_opt_set)(void* obj,
                    const char* name,
                    const char* val,
                    int search_flags) = nullptr;
  int (*av_opt_set_int)(void* obj,
                        const char* name,
                        int64_t val,
                        int search_flags) = nullptr;
  const AvOptionHeader* (*av_opt_find)(void* obj,
                                       const char* name,
                                       const char* unit,
                                       int opt_flags,
                                       int search_flags) = nullptr;

  // Resolved runtime constants and verified struct offsets.
  int hw_type_vaapi = 0;
  int pix_fmt_vaapi = kAvPixFmtNone;
  int pix_fmt_nv12 = kAvPixFmtNone;
  int pix_fmt_yuv420p = kAvPixFmtNone;
  size_t hw_device_ctx_offset = 0;
  bool dmabuf_abi_verified = false;
};

namespace {

bool ReadAvHwDeviceContext(const VaapiFfmpegApi* api,
                           const void* hw_device_buf_ref,
                           const void** out_av_class,
                           int* out_type,
                           void** out_hwctx) {
  if (!api || !hw_device_buf_ref) {
    return false;
  }
  const auto* buf_ref = static_cast<const AvBufferRefHeader*>(hw_device_buf_ref);
  if (!buf_ref->buffer || !buf_ref->data) {
    return false;
  }
  if (api->avutil_major >= 59) {
    if (buf_ref->size < sizeof(AvHwDeviceContextHeaderV59)) {
      return false;
    }
    const auto* dev_ctx =
        reinterpret_cast<const AvHwDeviceContextHeaderV59*>(buf_ref->data);
    *out_av_class = dev_ctx->av_class;
    *out_type = dev_ctx->type;
    *out_hwctx = dev_ctx->hwctx;
    return true;
  }
  if (buf_ref->size < sizeof(AvHwDeviceContextHeaderV58)) {
    return false;
  }
  const auto* dev_ctx =
      reinterpret_cast<const AvHwDeviceContextHeaderV58*>(buf_ref->data);
  *out_av_class = dev_ctx->av_class;
  *out_type = dev_ctx->type;
  *out_hwctx = dev_ctx->hwctx;
  return true;
}

bool VerifyAbiAndOffsets(VaapiFfmpegApi* api) {
  // 1. Resolve VA-API device type and pixel format IDs by name (no enum guesses).
  api->hw_type_vaapi = api->av_hwdevice_find_type_by_name("vaapi");
  api->pix_fmt_vaapi = api->av_get_pix_fmt("vaapi");
  api->pix_fmt_nv12 = api->av_get_pix_fmt("nv12");
  api->pix_fmt_yuv420p = api->av_get_pix_fmt("yuv420p");
  if (api->hw_type_vaapi <= 0 || api->pix_fmt_vaapi == kAvPixFmtNone ||
      api->pix_fmt_nv12 == kAvPixFmtNone ||
      api->pix_fmt_yuv420p == kAvPixFmtNone) {
    RTC_LOG(LS_WARNING) << "VA-API FFmpeg loader: VA-API device type or pixel "
                           "formats unavailable in libavutil";
    return false;
  }

  // 2. Resolve and cross-check AVCodecContext::hw_device_ctx offset.
  // Across FFmpeg 5 through 9, AVBufferRef* hw_device_ctx immediately
  // precedes int hwaccel_flags, which is a public AVOption.
  void* probe_ctx = api->avcodec_alloc_context3(nullptr);
  if (!probe_ctx) {
    return false;
  }

  bool ctx_ok = false;
  const AvOptionHeader* hwaccel_flags_opt =
      api->av_opt_find(probe_ctx, "hwaccel_flags", nullptr, 0, 0);
  const AvOptionHeader* extra_hw_frames_opt =
      api->av_opt_find(probe_ctx, "extra_hw_frames", nullptr, 0, 0);
  if (hwaccel_flags_opt && hwaccel_flags_opt->name &&
      std::strcmp(hwaccel_flags_opt->name, "hwaccel_flags") == 0 &&
      hwaccel_flags_opt->offset >= static_cast<int>(sizeof(void*)) &&
      hwaccel_flags_opt->offset < 4096 &&
      (hwaccel_flags_opt->offset % static_cast<int>(sizeof(void*))) == 0 &&
      extra_hw_frames_opt && extra_hw_frames_opt->name &&
      std::strcmp(extra_hw_frames_opt->name, "extra_hw_frames") == 0) {
    const int candidate =
        hwaccel_flags_opt->offset - static_cast<int>(sizeof(void*));
    const int extra_delta =
        extra_hw_frames_opt->offset - hwaccel_flags_opt->offset;
    bool version_layout_ok = false;
    if (api->avcodec_major <= 60) {
      // FFmpeg 5/6: int64_t max_pixels; AVBufferRef* hw_device_ctx;
      // int hwaccel_flags; int apply_cropping; int extra_hw_frames;
      const AvOptionHeader* max_pixels_opt =
          api->av_opt_find(probe_ctx, "max_pixels", nullptr, 0, 0);
      version_layout_ok =
          max_pixels_opt && max_pixels_opt->name &&
          std::strcmp(max_pixels_opt->name, "max_pixels") == 0 &&
          max_pixels_opt->offset + static_cast<int>(sizeof(int64_t)) ==
              candidate &&
          extra_delta == static_cast<int>(2 * sizeof(int));
    } else {
      // FFmpeg 7/8/9: AVBufferRef* hw_device_ctx; int hwaccel_flags;
      // int extra_hw_frames;
      version_layout_ok = (extra_delta == static_cast<int>(sizeof(int)));
    }

    void* initial_ptr = nullptr;
    std::memcpy(&initial_ptr,
                static_cast<const uint8_t*>(probe_ctx) + candidate,
                sizeof(void*));
    if (version_layout_ok && initial_ptr == nullptr) {
      api->hw_device_ctx_offset = static_cast<size_t>(candidate);
      ctx_ok = true;
    }
  }
  api->avcodec_free_context(&probe_ctx);
  if (!ctx_ok) {
    RTC_LOG(LS_WARNING) << "VA-API FFmpeg loader: AVCodecContext layout check "
                           "failed for libavcodec major "
                        << api->avcodec_major;
    return false;
  }

  // 3. Verify AVFrame header & pts offset on a freshly allocated frame.
  void* probe_frame = api->av_frame_alloc();
  if (!probe_frame) {
    return false;
  }
  const auto* fh = static_cast<const AvFrameHeader*>(probe_frame);
  int64_t probe_pts = 0;
  std::memcpy(&probe_pts,
              static_cast<const uint8_t*>(probe_frame) + kAvFramePtsOffset,
              sizeof(int64_t));
  const bool frame_ok = (fh->width == 0 && fh->height == 0 &&
                         fh->format == kAvPixFmtNone &&
                         probe_pts == kAvNoptsValue);
  api->av_frame_free(&probe_frame);
  if (!frame_ok) {
    RTC_LOG(LS_WARNING) << "VA-API FFmpeg loader: AVFrame layout check failed "
                           "for libavutil major "
                        << api->avutil_major;
    return false;
  }

  // 4. Verify AVPacket header on a freshly allocated packet.
  void* probe_pkt = api->av_packet_alloc();
  if (!probe_pkt) {
    return false;
  }
  const auto* ph = static_cast<const AvPacketHeader*>(probe_pkt);
  const bool pkt_ok = (ph->buf == nullptr && ph->pts == kAvNoptsValue &&
                       ph->dts == kAvNoptsValue && ph->data == nullptr &&
                       ph->size == 0);
  api->av_packet_free(&probe_pkt);
  if (!pkt_ok) {
    RTC_LOG(LS_WARNING) << "VA-API FFmpeg loader: AVPacket layout check failed";
    return false;
  }

  // 5. Probe AVBufferRef + AVHWDeviceContext + AVVAAPIDeviceContext layout for
  // zero-copy DMA-BUF export (both FFmpeg 5/6 libavutil <=58 with `internal`
  // and FFmpeg 7+ libavutil >=59 without `internal`). If a future FFmpeg major
  // shifts this layout, keep VA-API copy-back working and disable DMA-BUF
  // export instead of risking a bad pointer dereference in vaDisplayIsValid().
  api->dmabuf_abi_verified = false;
  if (api->av_frame_clone != nullptr && api->av_hwdevice_ctx_alloc != nullptr) {
    void* probe_dev = api->av_hwdevice_ctx_alloc(api->hw_type_vaapi);
    if (probe_dev) {
      const void* av_class = nullptr;
      int type = 0;
      void* hwctx = nullptr;
      if (ReadAvHwDeviceContext(api, probe_dev, &av_class, &type, &hwctx) &&
          av_class != nullptr && type == api->hw_type_vaapi &&
          hwctx != nullptr) {
        const auto* va_ctx =
            static_cast<const AvVaapiDeviceContextHeader*>(hwctx);
        if (va_ctx->display == nullptr) {
          api->dmabuf_abi_verified = true;
        }
      }
      api->av_buffer_unref(&probe_dev);
    }
    if (!api->dmabuf_abi_verified) {
      RTC_LOG(LS_WARNING)
          << "VA-API FFmpeg loader: AVHWDeviceContext layout check failed for "
             "libavutil major "
          << api->avutil_major << "; disabling zero-copy DMA-BUF export";
    }
  }

  return true;
}

VaapiFfmpegApi* TryLoadPair(const SonamePair& pair) {
  void* avutil = dlopen(pair.avutil, RTLD_LAZY | RTLD_LOCAL);
  if (!avutil) {
    return nullptr;
  }
  void* avcodec = dlopen(pair.avcodec, RTLD_LAZY | RTLD_LOCAL);
  if (!avcodec) {
    dlclose(avutil);
    return nullptr;
  }

  auto* api = new VaapiFfmpegApi();
  api->avutil_lib = avutil;
  api->avcodec_lib = avcodec;

  const bool loaded =
      LoadSymbol(avcodec, "avcodec_version", &api->avcodec_version) &&
      LoadSymbol(avcodec, "avcodec_find_decoder_by_name",
                 &api->avcodec_find_decoder_by_name) &&
      LoadSymbol(avcodec, "avcodec_alloc_context3",
                 &api->avcodec_alloc_context3) &&
      LoadSymbol(avcodec, "avcodec_free_context", &api->avcodec_free_context) &&
      LoadSymbol(avcodec, "avcodec_open2", &api->avcodec_open2) &&
      LoadSymbol(avcodec, "avcodec_send_packet", &api->avcodec_send_packet) &&
      LoadSymbol(avcodec, "avcodec_receive_frame",
                 &api->avcodec_receive_frame) &&
      LoadSymbol(avcodec, "avcodec_get_hw_config",
                 &api->avcodec_get_hw_config) &&
      LoadSymbol(avcodec, "av_packet_alloc", &api->av_packet_alloc) &&
      LoadSymbol(avcodec, "av_packet_free", &api->av_packet_free) &&
      LoadSymbol(avcodec, "av_packet_unref", &api->av_packet_unref) &&
      LoadSymbol(avcodec, "av_new_packet", &api->av_new_packet) &&
      LoadSymbol(avutil, "avutil_version", &api->avutil_version) &&
      LoadSymbol(avutil, "av_hwdevice_find_type_by_name",
                 &api->av_hwdevice_find_type_by_name) &&
      LoadSymbol(avutil, "av_hwdevice_ctx_create",
                 &api->av_hwdevice_ctx_create) &&
      LoadSymbol(avutil, "av_hwframe_transfer_data",
                 &api->av_hwframe_transfer_data) &&
      LoadSymbol(avutil, "av_hwframe_map", &api->av_hwframe_map) &&
      LoadSymbol(avutil, "av_buffer_ref", &api->av_buffer_ref) &&
      LoadSymbol(avutil, "av_buffer_unref", &api->av_buffer_unref) &&
      LoadSymbol(avutil, "av_frame_alloc", &api->av_frame_alloc) &&
      LoadSymbol(avutil, "av_frame_free", &api->av_frame_free) &&
      LoadSymbol(avutil, "av_frame_unref", &api->av_frame_unref) &&
      LoadSymbol(avutil, "av_get_pix_fmt", &api->av_get_pix_fmt) &&
      LoadSymbol(avutil, "av_opt_set", &api->av_opt_set) &&
      LoadSymbol(avutil, "av_opt_set_int", &api->av_opt_set_int) &&
      LoadSymbol(avutil, "av_opt_find", &api->av_opt_find);

  if (!loaded) {
    dlclose(avcodec);
    dlclose(avutil);
    delete api;
    return nullptr;
  }

  // Optional symbols used only for zero-copy DMA-BUF decode export.
  api->av_frame_clone = reinterpret_cast<void* (*)(const void*)>(
      dlsym(avutil, "av_frame_clone"));
  api->av_hwdevice_ctx_alloc = reinterpret_cast<void* (*)(int)>(
      dlsym(avutil, "av_hwdevice_ctx_alloc"));

  api->avcodec_major = api->avcodec_version() >> 16;
  api->avutil_major = api->avutil_version() >> 16;
  if (api->avcodec_major != pair.avcodec_major ||
      api->avutil_major != pair.avutil_major) {
    RTC_LOG(LS_WARNING) << "VA-API FFmpeg loader: unexpected SONAME versions "
                        << api->avcodec_major << "/" << api->avutil_major
                        << " (expected " << pair.avcodec_major << "/"
                        << pair.avutil_major << ")";
    dlclose(avcodec);
    dlclose(avutil);
    delete api;
    return nullptr;
  }

  if (!VerifyAbiAndOffsets(api)) {
    dlclose(avcodec);
    dlclose(avutil);
    delete api;
    return nullptr;
  }

  RTC_LOG(LS_INFO) << "VA-API FFmpeg loader: loaded " << pair.avcodec << " + "
                   << pair.avutil << " (hw_device_ctx@"
                   << api->hw_device_ctx_offset << ")";
  return api;
}

}  // namespace

const VaapiFfmpegApi* GetVaapiFfmpegApi() {
  static std::once_flag init_once;
  static const VaapiFfmpegApi* instance = nullptr;
  std::call_once(init_once, [] {
    for (const auto& pair : kSonamePairs) {
      if (VaapiFfmpegApi* loaded = TryLoadPair(pair)) {
        instance = loaded;
        return;
      }
    }
    RTC_LOG(LS_INFO) << "VA-API FFmpeg loader: no compatible system "
                        "libavcodec/libavutil found; using software decoding";
  });
  return instance;
}

bool VaapiFfmpegSupportsCodec(const VaapiFfmpegApi* api,
                              const char* codec_name) {
  if (!api || !codec_name) {
    return false;
  }
  const void* codec = api->avcodec_find_decoder_by_name(codec_name);
  if (!codec) {
    return false;
  }
  for (int i = 0;; ++i) {
    const AvCodecHwConfig* cfg = api->avcodec_get_hw_config(codec, i);
    if (!cfg) {
      break;
    }
    if (cfg->device_type == api->hw_type_vaapi &&
        cfg->pix_fmt == api->pix_fmt_vaapi &&
        (cfg->methods & kAvCodecHwConfigMethodHwDeviceCtx) != 0) {
      return true;
    }
  }
  return false;
}

bool VaapiFfmpegProbeDevice(const VaapiFfmpegApi* api,
                            const char* drm_device_path) {
  if (!api || !drm_device_path) {
    return false;
  }
  void* hw_ctx = nullptr;
  const int ret = api->av_hwdevice_ctx_create(
      &hw_ctx, api->hw_type_vaapi, drm_device_path, nullptr, 0);
  if (ret < 0 || !hw_ctx) {
    RTC_LOG(LS_WARNING) << "VA-API FFmpeg probe failed on " << drm_device_path
                        << " (ret=" << ret << ")";
    return false;
  }
  api->av_buffer_unref(&hw_ctx);
  return true;
}

bool VaapiFfmpegSupportsDmaBufExport(const VaapiFfmpegApi* api) {
  return api != nullptr && api->dmabuf_abi_verified &&
         !g_dmabuf_export_failed.load(std::memory_order_relaxed);
}

void SetVaapiDmaBufDecodeEnabled(bool enabled) {
  g_dmabuf_decode_enabled.store(enabled, std::memory_order_relaxed);
}

bool IsVaapiDmaBufDecodeEnabled() {
  return g_dmabuf_decode_enabled.load(std::memory_order_relaxed) &&
         !IsDmaBufDecodeDisabledByEnv();
}

VaapiVideoDecoderImpl::VaapiVideoDecoderImpl(VideoCodecType codec_type,
                                             std::string drm_device_path,
                                             bool allow_sw_fallback)
    : codec_type_(codec_type),
      drm_device_path_(std::move(drm_device_path)),
      allow_sw_fallback_(allow_sw_fallback),
      api_(GetVaapiFfmpegApi()),
      buffer_pool_(false) {}

VaapiVideoDecoderImpl::~VaapiVideoDecoderImpl() {
  Release();
}

const char* VaapiVideoDecoderImpl::FfmpegCodecName() const {
  switch (codec_type_) {
    case kVideoCodecH264:
      return "h264";
    case kVideoCodecAV1:
      return "av1";
    case kVideoCodecVP9:
      return "vp9";
    default:
      return nullptr;
  }
}

VideoDecoder::DecoderInfo VaapiVideoDecoderImpl::GetDecoderInfo() const {
  VideoDecoder::DecoderInfo info;
  switch (codec_type_) {
    case kVideoCodecH264:
      info.implementation_name = "VAAPI H264 Decoder";
      break;
    case kVideoCodecAV1:
      info.implementation_name = "VAAPI AV1 Decoder";
      break;
    case kVideoCodecVP9:
      info.implementation_name = "VAAPI VP9 Decoder";
      break;
    default:
      info.implementation_name = "VAAPI Video Decoder";
      break;
  }
  info.is_hardware_accelerated = !sw_fallback_active_;
  return info;
}

namespace {

void* AcquireSharedHwDeviceCtx(const VaapiFfmpegApi* api,
                               const std::string& drm_device_path,
                               bool* owns_shared_ref) {
  *owns_shared_ref = false;
  auto& state = GetSharedHwDeviceState();
  std::lock_guard<std::mutex> lock(state.mutex);
  if (state.hw_device_ctx && state.device_path == drm_device_path) {
    void* ref = api->av_buffer_ref(state.hw_device_ctx);
    if (ref) {
      ++state.active_count;
      *owns_shared_ref = true;
      return ref;
    }
  }

  void* fresh = nullptr;
  const int ret = api->av_hwdevice_ctx_create(
      &fresh, api->hw_type_vaapi, drm_device_path.c_str(), nullptr, 0);
  if (ret < 0 || !fresh) {
    RTC_LOG(LS_ERROR) << "VA-API decoder: av_hwdevice_ctx_create failed on "
                      << drm_device_path << " (ret=" << ret << ")";
    return nullptr;
  }

  if (!state.hw_device_ctx) {
    void* ref = api->av_buffer_ref(fresh);
    if (!ref) {
      api->av_buffer_unref(&fresh);
      return nullptr;
    }
    state.hw_device_ctx = fresh;
    state.device_path = drm_device_path;
    state.active_count = 1;
    *owns_shared_ref = true;
    return ref;
  }

  // Another render node is currently active; return a standalone reference.
  return fresh;
}

void ReleaseSharedHwDeviceCtx(const VaapiFfmpegApi* api,
                              void** hw_device_ctx,
                              bool* owns_shared_ref) {
  if (!hw_device_ctx || !*hw_device_ctx) {
    if (owns_shared_ref) {
      *owns_shared_ref = false;
    }
    return;
  }
  void* caller_ref = *hw_device_ctx;
  *hw_device_ctx = nullptr;
  void* master_ref = nullptr;
  if (owns_shared_ref && *owns_shared_ref) {
    *owns_shared_ref = false;
    auto& state = GetSharedHwDeviceState();
    std::lock_guard<std::mutex> lock(state.mutex);
    if (state.active_count > 0) {
      --state.active_count;
      if (state.active_count == 0 && state.hw_device_ctx) {
        master_ref = state.hw_device_ctx;
        state.hw_device_ctx = nullptr;
        state.device_path.clear();
      }
    }
  }
  api->av_buffer_unref(&caller_ref);
  if (master_ref) {
    api->av_buffer_unref(&master_ref);
  }
}

}  // namespace

bool VaapiVideoDecoderImpl::OpenCodec(bool use_hardware) {
  va_display_ = nullptr;
  can_export_dmabuf_ = false;
  const char* codec_name = FfmpegCodecName();
  if (!codec_name) {
    return false;
  }
  const void* codec = api_->avcodec_find_decoder_by_name(codec_name);
  if (!codec) {
    RTC_LOG(LS_ERROR) << "VA-API decoder: FFmpeg decoder '" << codec_name
                      << "' not found";
    return false;
  }

  if (use_hardware) {
    hw_device_ctx_ = AcquireSharedHwDeviceCtx(api_, drm_device_path_,
                                              &owns_shared_device_ref_);
    if (!hw_device_ctx_) {
      return false;
    }
  }

  codec_ctx_ = api_->avcodec_alloc_context3(codec);
  if (!codec_ctx_) {
    return false;
  }

  // Single-threaded submission + low_delay avoids multi-frame pipeline latency
  // in real-time WebRTC calls while VA-API decodes on the GPU.
  api_->av_opt_set_int(codec_ctx_, "threads", use_hardware ? 1 : 2, 0);
  api_->av_opt_set(codec_ctx_, "flags", "+low_delay", 0);

  if (use_hardware) {
    // Keep extra VA surfaces in the pool so 1-2 in-flight DMA-BUF frames
    // held by the GPU renderer cannot starve the decoder DPB.
    api_->av_opt_set_int(codec_ctx_, "extra_hw_frames", 8, 0);
    void* ctx_hw_ref = api_->av_buffer_ref(hw_device_ctx_);
    if (!ctx_hw_ref) {
      return false;
    }
    std::memcpy(static_cast<uint8_t*>(codec_ctx_) + api_->hw_device_ctx_offset,
                &ctx_hw_ref, sizeof(void*));

    if (VaapiFfmpegSupportsDmaBufExport(api_) &&
        api_->av_frame_clone != nullptr) {
      const void* av_class = nullptr;
      int type = 0;
      void* hwctx = nullptr;
      if (ReadAvHwDeviceContext(api_, hw_device_ctx_, &av_class, &type,
                                &hwctx) &&
          type == api_->hw_type_vaapi && hwctx != nullptr) {
        VADisplay dpy =
            static_cast<const AvVaapiDeviceContextHeader*>(hwctx)->display;
        if (dpy && vaDisplayIsValid(dpy)) {
          va_display_ = dpy;
          can_export_dmabuf_ = true;
        }
      }
    }
  }

  const int open_ret = api_->avcodec_open2(codec_ctx_, codec, nullptr);
  if (open_ret < 0) {
    RTC_LOG(LS_ERROR) << "VA-API decoder: avcodec_open2('" << codec_name
                      << "', hw=" << use_hardware << ") failed (ret="
                      << open_ret << ")";
    return false;
  }
  return true;
}

bool VaapiVideoDecoderImpl::FallbackToInternalSoftware() {
  if (!api_ || sw_fallback_active_) {
    return false;
  }
  RTC_LOG(LS_WARNING)
      << "VA-API decoder: switching to internal FFmpeg software decode for "
      << FfmpegCodecName();
  if (codec_ctx_) {
    api_->avcodec_free_context(&codec_ctx_);
  }
  ReleaseSharedHwDeviceCtx(api_, &hw_device_ctx_, &owns_shared_device_ref_);
  if (!OpenCodec(/*use_hardware=*/false)) {
    Release();
    return false;
  }
  sw_fallback_active_ = true;
  consecutive_errors_ = 0;
  return true;
}

bool VaapiVideoDecoderImpl::Configure(const Settings& settings) {
  if (!api_) {
    return false;
  }
  if (settings.codec_type() != codec_type_) {
    RTC_LOG(LS_ERROR) << "VA-API decoder Configure() codec mismatch";
    return false;
  }
  const char* codec_name = FfmpegCodecName();
  if (!codec_name) {
    return false;
  }

  Release();
  consecutive_errors_ = 0;
  can_map_hwframe_ = true;
  sw_fallback_active_ = false;

  if (std::optional<int> pool_size = settings.buffer_pool_size()) {
    if (*pool_size < 0 ||
        !buffer_pool_.Resize(static_cast<size_t>(*pool_size))) {
      return false;
    }
  }

  if (!OpenCodec(/*use_hardware=*/true)) {
    Release();
    return false;
  }

  hw_frame_ = api_->av_frame_alloc();
  sw_frame_ = api_->av_frame_alloc();
  packet_ = api_->av_packet_alloc();
  if (!hw_frame_ || !sw_frame_ || !packet_) {
    Release();
    return false;
  }

  RTC_LOG(LS_INFO) << "VA-API decoder configured for " << codec_name << " on "
                   << drm_device_path_;
  return true;
}

int32_t VaapiVideoDecoderImpl::RegisterDecodeCompleteCallback(
    DecodedImageCallback* callback) {
  decoded_complete_callback_ = callback;
  return WEBRTC_VIDEO_CODEC_OK;
}

int32_t VaapiVideoDecoderImpl::Release() {
  va_display_ = nullptr;
  can_export_dmabuf_ = false;
  if (api_) {
    if (packet_) {
      api_->av_packet_free(&packet_);
    }
    if (sw_frame_) {
      api_->av_frame_free(&sw_frame_);
    }
    if (hw_frame_) {
      api_->av_frame_free(&hw_frame_);
    }
    if (codec_ctx_) {
      api_->avcodec_free_context(&codec_ctx_);
    }
    ReleaseSharedHwDeviceCtx(api_, &hw_device_ctx_, &owns_shared_device_ref_);
  }
  buffer_pool_.Release();
  va_display_ = nullptr;
  can_export_dmabuf_ = false;
  consecutive_errors_ = 0;
  sw_fallback_active_ = false;
  return WEBRTC_VIDEO_CODEC_OK;
}

scoped_refptr<VideoFrameBuffer> VaapiVideoDecoderImpl::TryExportDmaBuf(
    int width,
    int height) {
  if (!api_ || !api_->av_frame_clone || !va_display_ || !hw_frame_ ||
      width < 2 || height < 2) {
    return nullptr;
  }
  const auto* hw_hdr = static_cast<const AvFrameHeader*>(hw_frame_);
  const VASurfaceID surface_id = static_cast<VASurfaceID>(
      reinterpret_cast<uintptr_t>(hw_hdr->data[3]));
  if (surface_id == VA_INVALID_SURFACE) {
    return nullptr;
  }

  if (ShouldSyncBeforeDmaBufExport()) {
    const VAStatus sync_st = vaSyncSurface(va_display_, surface_id);
    if (sync_st != VA_STATUS_SUCCESS) {
      RTC_LOG(LS_WARNING) << "VA-API decoder: vaSyncSurface before DMA-BUF "
                             "export failed (status="
                          << sync_st << ")";
      return nullptr;
    }
  }

  VADRMPRIMESurfaceDescriptor prime = {};
  for (auto& obj : prime.objects) {
    obj.fd = -1;
  }
  const VAStatus exp_st = vaExportSurfaceHandle(
      va_display_, surface_id, VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2,
      VA_EXPORT_SURFACE_READ_ONLY | VA_EXPORT_SURFACE_COMPOSED_LAYERS, &prime);
  if (exp_st != VA_STATUS_SUCCESS) {
    if (exp_st == VA_STATUS_ERROR_UNIMPLEMENTED ||
        exp_st == VA_STATUS_ERROR_UNSUPPORTED_MEMORY_TYPE ||
        exp_st == VA_STATUS_ERROR_INVALID_PARAMETER) {
      can_export_dmabuf_ = false;
      g_dmabuf_export_failed.store(true, std::memory_order_relaxed);
    }
    RTC_LOG(LS_WARNING) << "VA-API decoder: vaExportSurfaceHandle failed "
                           "(status="
                        << exp_st << "); falling back to CPU readback";
    return nullptr;
  }

  auto close_prime_fds = [&prime]() {
    const uint32_t count = prime.num_objects <= 4 ? prime.num_objects : 4;
    for (uint32_t i = 0; i < count; ++i) {
      if (prime.objects[i].fd >= 0) {
        close(prime.objects[i].fd);
        prime.objects[i].fd = -1;
      }
    }
  };

  const uint32_t min_uv_stride = static_cast<uint32_t>((width + 1) & ~1);
  if (prime.num_objects < 1 || prime.num_objects > 2 ||
      prime.num_layers != 1 || prime.layers[0].num_planes != 2 ||
      prime.layers[0].drm_format != livekit::kDrmFormatNv12 ||
      prime.width < static_cast<uint32_t>(width) ||
      prime.height < static_cast<uint32_t>(height) ||
      (prime.width % 2) != 0 || (prime.height % 2) != 0 ||
      prime.layers[0].pitch[0] < static_cast<uint32_t>(width) ||
      prime.layers[0].pitch[1] < min_uv_stride) {
    RTC_LOG(LS_WARNING)
        << "VA-API decoder: exported DRM PRIME layout unsupported (objects="
        << prime.num_objects << ", layers=" << prime.num_layers
        << ", planes=" << prime.layers[0].num_planes
        << ", fourcc=" << prime.layers[0].drm_format
        << ", surface=" << prime.width << "x" << prime.height
        << "); disabling DMA-BUF export for this decoder";
    can_export_dmabuf_ = false;
    g_dmabuf_export_failed.store(true, std::memory_order_relaxed);
    close_prime_fds();
    return nullptr;
  }

  const uint64_t modifier = prime.objects[0].drm_format_modifier;
  if (modifier == livekit::kDrmFormatModInvalid) {
    close_prime_fds();
    return nullptr;
  }
  if (prime.num_objects == 2 &&
      prime.objects[1].drm_format_modifier != modifier) {
    close_prime_fds();
    return nullptr;
  }

  livekit::LinuxDmaBufPlaneSpec specs[2];
  for (uint32_t p = 0; p < 2; ++p) {
    const uint32_t obj_idx = prime.layers[0].object_index[p];
    if (obj_idx >= prime.num_objects || prime.objects[obj_idx].fd < 0 ||
        prime.layers[0].pitch[p] == 0) {
      close_prime_fds();
      return nullptr;
    }
    specs[p].fd = prime.objects[obj_idx].fd;
    specs[p].offset = prime.layers[0].offset[p];
    specs[p].stride = prime.layers[0].pitch[p];
    specs[p].size = prime.objects[obj_idx].size;
  }

  // Keep a ref to the decoded AVFrame (which holds the VA surface and its
  // hw_frames_ctx/hw_device_ctx) until the DMA-BUF buffer is released after
  // Vulkan finishes sampling it.
  void* held_frame = api_->av_frame_clone(hw_frame_);
  if (!held_frame) {
    close_prime_fds();
    return nullptr;
  }
  const VaapiFfmpegApi* api = api_;
  auto on_release = [api, held_frame]() mutable {
    if (held_frame) {
      api->av_frame_free(&held_frame);
    }
  };

  auto dmabuf = livekit::LinuxDmaBufVideoFrameBuffer::Create(
      static_cast<int>(prime.width), static_cast<int>(prime.height), 0, 0,
      width, height, width, height, livekit::kDrmFormatNv12, modifier, specs, 2,
      std::move(on_release), nullptr);
  close_prime_fds();
  if (!dmabuf) {
    api_->av_frame_free(&held_frame);
    return nullptr;
  }
  return dmabuf;
}

int32_t VaapiVideoDecoderImpl::RecordDecodeError(int32_t error_code) {
  if (error_code == WEBRTC_VIDEO_CODEC_MEMORY) {
    // Downstream buffer pool exhaustion is not a hardware decoder failure.
    return WEBRTC_VIDEO_CODEC_MEMORY;
  }
  const bool hit_hw_fallback =
      (error_code == WEBRTC_VIDEO_CODEC_FALLBACK_SOFTWARE) ||
      (++consecutive_errors_ >= kMaxConsecutiveErrors);
  if (hit_hw_fallback) {
    if (allow_sw_fallback_) {
      return WEBRTC_VIDEO_CODEC_FALLBACK_SOFTWARE;
    }
    // No WebRTC internal SW decoder is available (e.g. H.264 without built-in
    // FFmpeg H.264): reopen system libavcodec in software mode and return
    // ERROR once so WebRTC requests a fresh keyframe instead of staying black.
    if (!sw_fallback_active_) {
      FallbackToInternalSoftware();
    }
    return WEBRTC_VIDEO_CODEC_ERROR;
  }
  return error_code;
}

int32_t VaapiVideoDecoderImpl::DrainFrames(const EncodedImage& input_image,
                                           int64_t decode_start_us,
                                           std::optional<uint8_t> qp,
                                           bool* received_any) {
  while (true) {
    api_->av_frame_unref(hw_frame_);
    const int recv_ret = api_->avcodec_receive_frame(codec_ctx_, hw_frame_);
    if (recv_ret == kAvErrorEagain || recv_ret == kAvErrorEof) {
      return WEBRTC_VIDEO_CODEC_OK;
    }
    if (recv_ret < 0) {
      RTC_LOG(LS_WARNING) << "VA-API decoder: avcodec_receive_frame failed "
                             "(ret=" << recv_ret << ")";
      return WEBRTC_VIDEO_CODEC_ERROR;
    }

    const auto* hw_hdr = static_cast<const AvFrameHeader*>(hw_frame_);
    if (hw_hdr->format == api_->pix_fmt_vaapi && can_export_dmabuf_ &&
        IsVaapiDmaBufDecodeEnabled() && hw_hdr->width > 0 &&
        hw_hdr->height > 0) {
      if (scoped_refptr<VideoFrameBuffer> dmabuf =
              TryExportDmaBuf(hw_hdr->width, hw_hdr->height)) {
        int64_t frame_pts = kAvNoptsValue;
        std::memcpy(&frame_pts,
                    static_cast<const uint8_t*>(hw_frame_) + kAvFramePtsOffset,
                    sizeof(int64_t));
        api_->av_frame_unref(hw_frame_);

        const uint32_t rtp_ts = (frame_pts != kAvNoptsValue)
                                    ? static_cast<uint32_t>(frame_pts)
                                    : input_image.RtpTimestamp();

        VideoFrame::Builder builder =
            VideoFrame::Builder()
                .set_video_frame_buffer(std::move(dmabuf))
                .set_timestamp_rtp(rtp_ts);
        if (input_image.ColorSpace()) {
          builder.set_color_space(*input_image.ColorSpace());
        }
        VideoFrame decoded_frame = builder.build();

        const int32_t decode_time_ms =
            static_cast<int32_t>((NowMicros() - decode_start_us) / 1000);
        decoded_complete_callback_->Decoded(decoded_frame, decode_time_ms, qp);
        *received_any = true;
        continue;
      }
    }

    const AvFrameHeader* src_hdr = nullptr;
    if (hw_hdr->format == api_->pix_fmt_vaapi) {
      api_->av_frame_unref(sw_frame_);
      int xfer_ret = -1;
      if (can_map_hwframe_) {
        xfer_ret = api_->av_hwframe_map(sw_frame_, hw_frame_, kAvHwFrameMapRead);
        if (xfer_ret < 0) {
          // Some drivers (e.g. Mesa RadeonSI with tiled surfaces) do not
          // support direct vaDeriveImage mapping; use transfer_data instead.
          can_map_hwframe_ = false;
          api_->av_frame_unref(sw_frame_);
        }
      }
      if (xfer_ret < 0) {
        xfer_ret = api_->av_hwframe_transfer_data(sw_frame_, hw_frame_, 0);
      }
      if (xfer_ret < 0) {
        RTC_LOG(LS_WARNING)
            << "VA-API decoder: av_hwframe_transfer_data failed (ret="
            << xfer_ret << "); falling back to SW";
        api_->av_frame_unref(sw_frame_);
        api_->av_frame_unref(hw_frame_);
        return WEBRTC_VIDEO_CODEC_FALLBACK_SOFTWARE;
      }
      src_hdr = static_cast<const AvFrameHeader*>(sw_frame_);
    } else if (allow_sw_fallback_) {
      // FFmpeg silently dropped out of VA-API hardware mode (e.g. unsupported
      // 4:4:4 or 10-bit stream). Hand off cleanly to WebRTC's software fallback
      // decoder so decoder stats stay truthful.
      RTC_LOG(LS_WARNING) << "VA-API decoder received non-VAAPI frame format "
                          << hw_hdr->format << "; falling back to software";
      api_->av_frame_unref(hw_frame_);
      return WEBRTC_VIDEO_CODEC_FALLBACK_SOFTWARE;
    } else {
      // No bundled software fallback exists for this codec; deliver the
      // CPU-decoded frame directly if it is in a supported planar format.
      src_hdr = hw_hdr;
    }

    const int width = src_hdr->width;
    const int height = src_hdr->height;
    if (width <= 0 || height <= 0) {
      api_->av_frame_unref(sw_frame_);
      api_->av_frame_unref(hw_frame_);
      return WEBRTC_VIDEO_CODEC_ERROR;
    }

    const int uv_width_nv12 = (width + 1) & ~1;
    const int uv_width_i420 = (width + 1) / 2;
    bool layout_valid = false;
    if (src_hdr->format == api_->pix_fmt_nv12) {
      layout_valid = src_hdr->data[0] != nullptr &&
                     src_hdr->data[1] != nullptr &&
                     src_hdr->linesize[0] >= width &&
                     src_hdr->linesize[1] >= uv_width_nv12;
    } else if (src_hdr->format == api_->pix_fmt_yuv420p) {
      layout_valid = src_hdr->data[0] != nullptr &&
                     src_hdr->data[1] != nullptr &&
                     src_hdr->data[2] != nullptr &&
                     src_hdr->linesize[0] >= width &&
                     src_hdr->linesize[1] >= uv_width_i420 &&
                     src_hdr->linesize[2] >= uv_width_i420;
    } else {
      RTC_LOG(LS_WARNING) << "VA-API decoder: unsupported transferred pixel "
                             "format " << src_hdr->format
                          << "; falling back to software";
      api_->av_frame_unref(sw_frame_);
      api_->av_frame_unref(hw_frame_);
      return WEBRTC_VIDEO_CODEC_FALLBACK_SOFTWARE;
    }

    if (!layout_valid) {
      RTC_LOG(LS_WARNING) << "VA-API decoder: invalid plane pointer or stride "
                             "for format " << src_hdr->format;
      api_->av_frame_unref(sw_frame_);
      api_->av_frame_unref(hw_frame_);
      return WEBRTC_VIDEO_CODEC_ERROR;
    }

    scoped_refptr<VideoFrameBuffer> out_buffer;
    int conv_ret = -1;
    if (src_hdr->format == api_->pix_fmt_nv12) {
      scoped_refptr<NV12Buffer> nv12 =
          buffer_pool_.CreateNV12Buffer(width, height);
      if (!nv12) {
        api_->av_frame_unref(sw_frame_);
        api_->av_frame_unref(hw_frame_);
        return WEBRTC_VIDEO_CODEC_MEMORY;
      }
      conv_ret = libyuv::NV12Copy(
          src_hdr->data[0], src_hdr->linesize[0], src_hdr->data[1],
          src_hdr->linesize[1], nv12->MutableDataY(), nv12->StrideY(),
          nv12->MutableDataUV(), nv12->StrideUV(), width, height);
      out_buffer = std::move(nv12);
    } else {
      scoped_refptr<I420Buffer> i420 =
          buffer_pool_.CreateI420Buffer(width, height);
      if (!i420) {
        api_->av_frame_unref(sw_frame_);
        api_->av_frame_unref(hw_frame_);
        return WEBRTC_VIDEO_CODEC_MEMORY;
      }
      conv_ret = libyuv::I420Copy(
          src_hdr->data[0], src_hdr->linesize[0], src_hdr->data[1],
          src_hdr->linesize[1], src_hdr->data[2], src_hdr->linesize[2],
          i420->MutableDataY(), i420->StrideY(), i420->MutableDataU(),
          i420->StrideU(), i420->MutableDataV(), i420->StrideV(), width,
          height);
      out_buffer = std::move(i420);
    }

    int64_t frame_pts = kAvNoptsValue;
    std::memcpy(&frame_pts,
                static_cast<const uint8_t*>(hw_frame_) + kAvFramePtsOffset,
                sizeof(int64_t));
    api_->av_frame_unref(sw_frame_);
    api_->av_frame_unref(hw_frame_);

    if (conv_ret != 0) {
      RTC_LOG(LS_WARNING) << "VA-API decoder: libyuv copy failed ("
                          << conv_ret << ")";
      return WEBRTC_VIDEO_CODEC_ERROR;
    }

    const uint32_t rtp_ts = (frame_pts != kAvNoptsValue)
                                ? static_cast<uint32_t>(frame_pts)
                                : input_image.RtpTimestamp();

    VideoFrame::Builder builder = VideoFrame::Builder()
                                      .set_video_frame_buffer(std::move(out_buffer))
                                      .set_timestamp_rtp(rtp_ts);
    if (input_image.ColorSpace()) {
      builder.set_color_space(*input_image.ColorSpace());
    }
    VideoFrame decoded_frame = builder.build();

    const int32_t decode_time_ms =
        static_cast<int32_t>((NowMicros() - decode_start_us) / 1000);
    decoded_complete_callback_->Decoded(decoded_frame, decode_time_ms, qp);
    *received_any = true;
  }
}

int32_t VaapiVideoDecoderImpl::Decode(const EncodedImage& input_image,
                                      bool /*missing_frames*/,
                                      int64_t /*render_time_ms*/) {
  if (!api_ || !codec_ctx_ || !packet_ || !hw_frame_ || !sw_frame_) {
    return WEBRTC_VIDEO_CODEC_UNINITIALIZED;
  }
  if (!decoded_complete_callback_) {
    return WEBRTC_VIDEO_CODEC_UNINITIALIZED;
  }
  if (!input_image.data() || input_image.size() == 0) {
    return WEBRTC_VIDEO_CODEC_ERR_PARAMETER;
  }
  if (input_image.size() >
      static_cast<size_t>(std::numeric_limits<int>::max())) {
    return WEBRTC_VIDEO_CODEC_ERR_PARAMETER;
  }

  const int64_t decode_start_us = NowMicros();

  std::optional<uint8_t> qp;
  if (codec_type_ == kVideoCodecH264) {
    h264_bitstream_parser_.ParseBitstream(input_image);
    if (std::optional<int> parsed_qp = h264_bitstream_parser_.GetLastSliceQp();
        parsed_qp && *parsed_qp >= 0 && *parsed_qp <= 255) {
      qp = static_cast<uint8_t>(*parsed_qp);
    }
  }

  api_->av_packet_unref(packet_);
  const int alloc_ret =
      api_->av_new_packet(packet_, static_cast<int>(input_image.size()));
  if (alloc_ret < 0) {
    return WEBRTC_VIDEO_CODEC_MEMORY;
  }
  auto* pkt_hdr = static_cast<AvPacketHeader*>(packet_);
  std::memcpy(pkt_hdr->data, input_image.data(), input_image.size());
  pkt_hdr->pts = static_cast<int64_t>(input_image.RtpTimestamp());
  pkt_hdr->dts = kAvNoptsValue;

  bool received_any = false;
  int send_ret = api_->avcodec_send_packet(codec_ctx_, packet_);
  if (send_ret == kAvErrorEagain) {
    const int32_t drain_ret =
        DrainFrames(input_image, decode_start_us, qp, &received_any);
    if (drain_ret != WEBRTC_VIDEO_CODEC_OK) {
      api_->av_packet_unref(packet_);
      return RecordDecodeError(drain_ret);
    }
    send_ret = api_->avcodec_send_packet(codec_ctx_, packet_);
  }
  api_->av_packet_unref(packet_);

  if (send_ret < 0) {
    RTC_LOG(LS_WARNING) << "VA-API decoder: avcodec_send_packet failed (ret="
                        << send_ret << ", consecutive="
                        << (consecutive_errors_ + 1) << ")";
    return RecordDecodeError(WEBRTC_VIDEO_CODEC_ERROR);
  }

  const int32_t drain_ret =
      DrainFrames(input_image, decode_start_us, qp, &received_any);
  if (drain_ret != WEBRTC_VIDEO_CODEC_OK) {
    return RecordDecodeError(drain_ret);
  }

  if (received_any) {
    consecutive_errors_ = 0;
  }
  return WEBRTC_VIDEO_CODEC_OK;
}

}  // namespace webrtc
