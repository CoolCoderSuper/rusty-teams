use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use calling::DmaBufPicture;
use calling::{VideoHub, VideoKey, VideoPicture, VideoPixelFormat, VideoSurface, YuvPicture};
use gpui_kit::*;
use image::{Frame, RgbaImage};

const STALE_AFTER: Duration = Duration::from_millis(2500);

struct Shown {
    image: Arc<RenderImage>,
    updated: Instant,
}

#[derive(Default)]
pub struct CallPictures {
    shown: HashMap<VideoKey, Shown>,
}

pub(crate) fn render_image(picture: VideoPicture) -> Option<Arc<RenderImage>> {
    let bytes = RgbaImage::from_raw(picture.width, picture.height, picture.bgra)?;
    Some(Arc::new(RenderImage::new(vec![Frame::new(bytes)])))
}

fn render_yuv_image(yuv: YuvPicture) -> Option<Arc<RenderImage>> {
    let image = YuvImage::new(YuvPlanes {
        format: match yuv.format {
            VideoPixelFormat::I420 => YuvFormat::I420,
            VideoPixelFormat::Nv12 => YuvFormat::Nv12,
        },
        color_space: YuvColorSpace::Bt601Limited,
        src_width: yuv.src_width,
        src_height: yuv.src_height,
        target_width: yuv.width,
        target_height: yuv.height,
        y_stride: yuv.y_stride,
        uv_stride: yuv.uv_stride,
        v_stride: yuv.v_stride,
        y_plane: yuv.y,
        u_or_uv_plane: yuv.u_or_uv,
        v_plane: yuv.v,
        flip_horizontal: yuv.flip_horizontal,
    });
    RenderImage::from_yuv(image).map(Arc::new)
}

#[cfg(target_os = "linux")]
fn render_dmabuf_image(dmabuf: DmaBufPicture) -> Option<Arc<RenderImage>> {
    let objects = dmabuf
        .objects
        .into_iter()
        .map(|obj| DmaBufObject {
            fd: obj.fd,
            size: obj.size,
        })
        .collect();
    let buffer = dmabuf.buffer;
    let fallback_buffer = Arc::clone(&buffer);
    let (src_w, src_h, dst_w, dst_h, flip) = (
        dmabuf.src_width,
        dmabuf.src_height,
        dmabuf.width,
        dmabuf.height,
        dmabuf.flip_horizontal,
    );
    let cpu_fallback = Box::new(move || {
        let picture = calling::video_frame::bgra_from_dmabuf_buffer(
            fallback_buffer.as_ref(),
            src_w,
            src_h,
            dst_w,
            dst_h,
            flip,
        );
        (!picture.bgra.is_empty()).then_some(picture.bgra)
    });
    let backing = DmaBufBacking {
        objects,
        lifetime: buffer,
        cpu_fallback: Some(cpu_fallback),
    };
    let planes = DmaBufPlanes::new(
        YuvColorSpace::Bt601Limited,
        dmabuf.surface_width,
        dmabuf.surface_height,
        dmabuf.src_width,
        dmabuf.src_height,
        dmabuf.width,
        dmabuf.height,
        dmabuf.drm_fourcc,
        dmabuf.drm_modifier,
        [
            DmaBufPlane {
                object_index: dmabuf.planes[0].object_index,
                offset: dmabuf.planes[0].offset,
                stride: dmabuf.planes[0].stride,
            },
            DmaBufPlane {
                object_index: dmabuf.planes[1].object_index,
                offset: dmabuf.planes[1].offset,
                stride: dmabuf.planes[1].stride,
            },
        ],
        dmabuf.flip_horizontal,
        backing,
    );
    RenderImage::from_dmabuf(DmaBufImage::new(planes)).map(Arc::new)
}

fn render_surface(surface: VideoSurface) -> Option<Arc<RenderImage>> {
    match surface {
        VideoSurface::Bgra(picture) => render_image(picture),
        VideoSurface::Yuv(yuv) => render_yuv_image(yuv),
        #[cfg(target_os = "linux")]
        VideoSurface::DmaBuf(dmabuf) => {
            let fallback_buffer = Arc::clone(&dmabuf.buffer);
            let (src_w, src_h, dst_w, dst_h, flip) = (
                dmabuf.src_width,
                dmabuf.src_height,
                dmabuf.width,
                dmabuf.height,
                dmabuf.flip_horizontal,
            );
            render_dmabuf_image(dmabuf).or_else(|| {
                let bgra = calling::video_frame::bgra_from_dmabuf_buffer(
                    fallback_buffer.as_ref(),
                    src_w,
                    src_h,
                    dst_w,
                    dst_h,
                    flip,
                );
                render_image(bgra)
            })
        }
    }
}

impl CallPictures {
    /// Takes the waiting pictures; false when there was none.
    pub fn apply(&mut self, hub: &VideoHub, cx: &mut App) -> bool {
        // The window may have opened, or lost its graphics card, since the last pictures.
        calling::video_frame::set_window_takes_yuv(yuv_on_gpu());
        calling::video_frame::set_window_takes_dmabuf(dmabuf_on_gpu());
        let now = Instant::now();
        let mut changed = false;
        for (key, surface) in hub.drain_surfaces() {
            let image = match Arc::try_unwrap(surface) {
                Ok(surface) => render_surface(surface),
                Err(shared) => render_image(shared.to_bgra()),
            };
            let Some(image) = image else {
                continue;
            };
            if let Some(previous) = self.shown.insert(
                key,
                Shown {
                    image,
                    updated: now,
                },
            ) {
                cx.drop_image(previous.image, None);
            }
            changed = true;
        }
        changed
    }

    pub fn live(&self, key: &VideoKey, now: Instant) -> Option<Arc<RenderImage>> {
        self.shown
            .get(key)
            .filter(|shown| {
                *key == VideoKey::Screen
                    || now.saturating_duration_since(shown.updated) < STALE_AFTER
            })
            .map(|shown| shown.image.clone())
    }

    /// True if any non-screen video transitioned past [`STALE_AFTER`] between `previous` and
    /// `now`, so callers can trigger a redraw to clear the stale frame without polling every tick.
    pub fn has_newly_stale(&self, previous: Instant, now: Instant) -> bool {
        self.shown.iter().any(|(key, shown)| {
            *key != VideoKey::Screen
                && previous.saturating_duration_since(shown.updated) < STALE_AFTER
                && now.saturating_duration_since(shown.updated) >= STALE_AFTER
        })
    }

    /// Pixels of the last picture, also when it is too old to show: a pause does not change the
    /// shape of a camera.
    pub fn size(&self, key: &VideoKey) -> Option<(u32, u32)> {
        let size = self.shown.get(key)?.image.size(0);
        Some((size.width.0 as u32, size.height.0 as u32))
    }

    pub fn forget(&mut self, key: &VideoKey, cx: &mut App) {
        if let Some(previous) = self.shown.remove(key) {
            cx.drop_image(previous.image, None);
        }
    }

    pub fn clear(&mut self, cx: &mut App) {
        for (_, previous) in self.shown.drain() {
            cx.drop_image(previous.image, None);
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::sync::Arc;

    use super::{render_image, render_surface, render_yuv_image};
    use calling::video_frame::{
        VideoPicture, VideoPixelFormat, VideoSurface, YuvPicture, gpu_video_enabled,
        picture_from_i420, set_window_takes_yuv, surface_from_i420,
    };
    use calling::video_pattern::{PatternKind, pattern_frame};
    use gpui_kit::{AtlasKey, PlatformAtlas, RenderImageParams};
    use gpui_wgpu::{WgpuAtlas, wgpu};

    /// As a window with a graphics card says it. False with `CALLING_GPU_VIDEO=0`.
    fn raw_video() -> bool {
        set_window_takes_yuv(true);
        gpu_video_enabled()
    }

    fn gpu_device_and_queue() -> Option<(Arc<wgpu::Device>, Arc<wgpu::Queue>, String)> {
        let rt = tokio::runtime::Builder::new_current_thread().build().ok()?;
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = rt
            .block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::LowPower,
                force_fallback_adapter: false,
                compatible_surface: None,
            }))
            .ok()?;
        let name = adapter.get_info().name;
        let (device, queue) = rt
            .block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
            .ok()?;
        Some((Arc::new(device), Arc::new(queue), name))
    }

    fn compare_bgra(label: &str, gpu: &[u8], cpu: &[u8], max_over_two_pct: usize) {
        assert_eq!(gpu.len(), cpu.len(), "{label}: buffer length mismatch");
        let mut max_diff = 0u8;
        let mut over_two = 0usize;
        let mut sum_diff = 0u64;
        for (&g, &c) in gpu.iter().zip(cpu) {
            let d = g.abs_diff(c);
            max_diff = max_diff.max(d);
            sum_diff += u64::from(d);
            if d > 2 {
                over_two += 1;
            }
        }
        let total = gpu.len();
        let mean_diff = sum_diff as f64 / total as f64;
        eprintln!("{label}: mean_diff={mean_diff:.3}, max_diff={max_diff}, >2={over_two}/{total}");
        assert!(
            over_two * 100 <= total * max_over_two_pct,
            "{label}: too many bytes differ by >2 ({over_two}/{total}, max_diff={max_diff})"
        );
    }

    fn synthetic_nv12_picture(
        src_width: u32,
        src_height: u32,
        target_width: u32,
        target_height: u32,
        extra_stride: u32,
        flip_horizontal: bool,
    ) -> YuvPicture {
        let y_stride = src_width + extra_stride;
        let uv_stride = src_width + extra_stride;
        let mut y = vec![0u8; y_stride as usize * src_height as usize];
        for row in 0..src_height as usize {
            for col in 0..src_width as usize {
                // Smooth horizontal gradient across BT.601 limited Y [16..235]
                y[row * y_stride as usize + col] = 16 + ((col * 219) / src_width as usize) as u8;
            }
        }
        let chroma_h = src_height.div_ceil(2) as usize;
        let chroma_w = src_width.div_ceil(2) as usize;
        let mut uv = vec![128u8; uv_stride as usize * chroma_h];
        for row in 0..chroma_h {
            for col in 0..chroma_w {
                let u = 16 + ((col * 224) / chroma_w) as u8;
                let v = 16 + ((row * 224) / chroma_h) as u8;
                let off = row * uv_stride as usize + col * 2;
                uv[off] = u;
                uv[off + 1] = v;
            }
        }
        YuvPicture {
            format: VideoPixelFormat::Nv12,
            src_width,
            src_height,
            width: target_width,
            height: target_height,
            y_stride,
            uv_stride,
            v_stride: 0,
            y,
            u_or_uv: uv,
            v: Vec::new(),
            flip_horizontal,
        }
    }

    #[test]
    fn gpu_yuv_atlas_matches_libyuv_bt601_on_demo_pattern_frames() {
        raw_video();
        let Some((device, queue, adapter_name)) = gpu_device_and_queue() else {
            return;
        };
        eprintln!("testing WgpuAtlas YUV->BGRA on {adapter_name}");
        let atlas = WgpuAtlas::new(device, queue, wgpu::TextureFormat::Bgra8Unorm);
        for (idx, kind) in [PatternKind::Camera, PatternKind::Screen]
            .into_iter()
            .enumerate()
        {
            let i420_cpu = pattern_frame(kind, 0);
            let cpu_pic = picture_from_i420(i420_cpu, 2560).expect("cpu picture");
            let i420_gpu = pattern_frame(kind, 0);
            let surface = surface_from_i420(i420_gpu, 2560, false).expect("gpu surface");
            let VideoSurface::Yuv(yuv) = surface else {
                return;
            };
            let image = render_yuv_image(yuv).expect("valid yuv render image");
            let yuv_handle = image.yuv_image(0).expect("yuv image");
            let key = AtlasKey::Image(RenderImageParams {
                image_id: image.id,
                frame_index: 0,
            });
            let tile = atlas
                .get_or_insert_yuv(key.clone(), yuv_handle)
                .expect("yuv insert")
                .expect("gpu yuv tile");
            atlas.before_frame();
            let gpu_bgra = atlas.read_tile_bytes(tile);
            atlas.remove(&key);

            compare_bgra(
                &format!("demo_pattern #{idx} ({}x{})", cpu_pic.width, cpu_pic.height),
                &gpu_bgra,
                &cpu_pic.bgra,
                2,
            );
        }
    }

    #[test]
    fn gpu_yuv_atlas_nv12_scaled_and_flipped_matches_libyuv() {
        if !raw_video() {
            return;
        }
        let Some((device, queue, _)) = gpu_device_and_queue() else {
            return;
        };
        let atlas = WgpuAtlas::new(device, queue, wgpu::TextureFormat::Bgra8Unorm);
        let yuv = synthetic_nv12_picture(1280, 720, 640, 360, 64, true);
        let cpu_pic = yuv.to_bgra();
        assert_eq!((cpu_pic.width, cpu_pic.height), (640, 360));

        let image = render_yuv_image(yuv).expect("valid nv12 render image");
        let yuv_handle = image.yuv_image(0).expect("yuv image");
        let key = AtlasKey::Image(RenderImageParams {
            image_id: image.id,
            frame_index: 0,
        });
        let tile = atlas
            .get_or_insert_yuv(key.clone(), yuv_handle)
            .expect("nv12 insert")
            .expect("gpu nv12 tile");
        atlas.before_frame();
        let gpu_bgra = atlas.read_tile_bytes(tile);
        atlas.remove(&key);

        compare_bgra(
            "nv12_1280x720_to_640x360_flipped",
            &gpu_bgra,
            &cpu_pic.bgra,
            2,
        );
    }

    #[test]
    fn gpu_yuv_atlas_batches_gallery_tiles_and_resizes_without_bleed() {
        if !raw_video() {
            return;
        }
        let Some((device, queue, _)) = gpu_device_and_queue() else {
            return;
        };
        let atlas = WgpuAtlas::new(device, queue, wgpu::TextureFormat::Bgra8Unorm);
        // Batch 9 tiles in a single before_frame() flush (3x3 gallery)
        let mut tiles = Vec::new();
        for i in 0..9u32 {
            let y_val = 40 + (i as u8) * 20;
            let yuv = YuvPicture {
                format: VideoPixelFormat::I420,
                src_width: 64,
                src_height: 36,
                width: 32,
                height: 18,
                y_stride: 64,
                uv_stride: 32,
                v_stride: 32,
                y: vec![y_val; 64 * 36],
                u_or_uv: vec![128; 32 * 18],
                v: vec![128; 32 * 18],
                flip_horizontal: false,
            };
            let expected = yuv.to_bgra();
            let image = render_yuv_image(yuv).expect("valid gallery tile");
            let yuv_handle = image.yuv_image(0).expect("yuv image");
            let key = AtlasKey::Image(RenderImageParams {
                image_id: image.id,
                frame_index: 0,
            });
            let tile = atlas
                .get_or_insert_yuv(key.clone(), yuv_handle)
                .expect("gallery insert")
                .expect("gpu gallery tile");
            tiles.push((key, tile, expected, i));
        }
        atlas.before_frame();
        for (key, tile, expected, i) in tiles {
            let actual = atlas.read_tile_bytes(tile);
            compare_bgra(&format!("gallery_tile_{i}"), &actual, &expected.bgra, 0);
            atlas.remove(&key);
        }

        // Now upload a small bright green frame into the same scratch slot after a larger frame
        // to ensure UV half-texel clamping prevents bleed from the unused scratch padding.
        let large_yuv = YuvPicture {
            format: VideoPixelFormat::I420,
            src_width: 128,
            src_height: 72,
            width: 64,
            height: 36,
            y_stride: 128,
            uv_stride: 64,
            v_stride: 64,
            y: vec![82; 128 * 72], // bright red in BT.601
            u_or_uv: vec![90; 64 * 36],
            v: vec![240; 64 * 36],
            flip_horizontal: false,
        };
        let large_img = render_yuv_image(large_yuv).expect("large");
        let large_key = AtlasKey::Image(RenderImageParams {
            image_id: large_img.id,
            frame_index: 0,
        });
        let _ = atlas
            .get_or_insert_yuv(large_key.clone(), large_img.yuv_image(0).unwrap())
            .unwrap()
            .unwrap();
        atlas.before_frame();
        atlas.remove(&large_key);

        let small_yuv = YuvPicture {
            format: VideoPixelFormat::I420,
            src_width: 32,
            src_height: 18,
            width: 32,
            height: 18,
            y_stride: 32,
            uv_stride: 16,
            v_stride: 16,
            y: vec![145; 32 * 18], // bright green in BT.601
            u_or_uv: vec![54; 16 * 9],
            v: vec![34; 16 * 9],
            flip_horizontal: false,
        };
        let expected_small = small_yuv.to_bgra();
        let small_img = render_yuv_image(small_yuv).expect("small");
        let small_key = AtlasKey::Image(RenderImageParams {
            image_id: small_img.id,
            frame_index: 0,
        });
        let small_tile = atlas
            .get_or_insert_yuv(small_key.clone(), small_img.yuv_image(0).unwrap())
            .unwrap()
            .unwrap();
        atlas.before_frame();
        let actual_small = atlas.read_tile_bytes(small_tile);
        atlas.remove(&small_key);
        // Every border pixel must be pure green with zero red bleed from the previous larger frame.
        compare_bgra(
            "shrink_no_edge_bleed",
            &actual_small,
            &expected_small.bgra,
            0,
        );
    }

    #[test]
    fn render_yuv_image_cpu_fallback_matches_libyuv() {
        raw_video();
        let i420_cpu = pattern_frame(PatternKind::Camera, 0);
        let cpu_pic = picture_from_i420(i420_cpu, 2560).expect("cpu picture");
        let i420_yuv = pattern_frame(PatternKind::Camera, 0);
        let surface = surface_from_i420(i420_yuv, 2560, false).expect("yuv surface");
        let VideoSurface::Yuv(yuv) = surface else {
            return;
        };
        let image = render_yuv_image(yuv).expect("valid yuv render image");
        let fallback_bgra = image.as_bytes(0).expect("cpu fallback bytes");
        compare_bgra("cpu_fallback_as_bytes", fallback_bgra, &cpu_pic.bgra, 0);

        // Invalid YuvPicture (truncated plane) is rejected cleanly by render_surface.
        let invalid = YuvPicture {
            format: VideoPixelFormat::I420,
            src_width: 16,
            src_height: 16,
            width: 16,
            height: 16,
            y_stride: 16,
            uv_stride: 8,
            v_stride: 8,
            y: vec![0; 4],
            u_or_uv: vec![128; 4],
            v: vec![128; 4],
            flip_horizontal: false,
        };
        assert!(render_surface(VideoSurface::Yuv(invalid)).is_none());

        // Alternating dark/bright columns shrunk 2:1 must average via bilinear filtering
        // instead of nearest-neighbor aliasing to all-dark or all-bright.
        let mut striped_y = vec![0u8; 16 * 8];
        for row in 0..8 {
            for col in 0..16 {
                striped_y[row * 16 + col] = if col % 2 == 0 { 16 } else { 235 };
            }
        }
        let striped = YuvPicture {
            format: VideoPixelFormat::I420,
            src_width: 16,
            src_height: 8,
            width: 8,
            height: 4,
            y_stride: 16,
            uv_stride: 8,
            v_stride: 8,
            y: striped_y,
            u_or_uv: vec![128; 8 * 4],
            v: vec![128; 8 * 4],
            flip_horizontal: false,
        };
        let striped_img = render_yuv_image(striped).expect("valid striped image");
        let bytes = striped_img.as_bytes(0).expect("filtered fallback bytes");
        assert_eq!(bytes.len(), 8 * 4 * 4);
        // Averaged Y=(16+235)/2=125.5 -> ~128 neutral gray on every pixel (not 0 or 255).
        for px in bytes.chunks_exact(4) {
            assert!(
                (115..=140).contains(&px[0])
                    && (115..=140).contains(&px[1])
                    && (115..=140).contains(&px[2]),
                "expected mid-gray bilinear average, got {px:?}"
            );
        }
    }

    #[test]
    fn render_image_new_and_from_yuv_share_unique_image_ids() {
        let bgra_a = render_image(VideoPicture::solid(4, 4, 10, 20, 30)).expect("bgra a");
        let yuv = YuvPicture {
            format: VideoPixelFormat::I420,
            src_width: 4,
            src_height: 4,
            width: 4,
            height: 4,
            y_stride: 4,
            uv_stride: 2,
            v_stride: 2,
            y: vec![128; 16],
            u_or_uv: vec![128; 4],
            v: vec![128; 4],
            flip_horizontal: false,
        };
        let yuv_a = render_yuv_image(yuv.clone()).expect("yuv a");
        let bgra_b = render_image(VideoPicture::solid(4, 4, 40, 50, 60)).expect("bgra b");
        let yuv_b = render_yuv_image(yuv).expect("yuv b");

        let ids = [bgra_a.id, yuv_a.id, bgra_b.id, yuv_b.id];
        for i in 0..ids.len() {
            for j in (i + 1)..ids.len() {
                assert_ne!(ids[i], ids[j], "image IDs must never collide: {ids:?}");
            }
        }
    }

    static DMABUF_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct DmaBufTestGuard {
        _lock: std::sync::MutexGuard<'static, ()>,
        ctx: Option<gpui_wgpu::WgpuContext>,
        prev_dmabuf_on_gpu: bool,
    }

    impl DmaBufTestGuard {
        fn acquire() -> Self {
            let lock = DMABUF_TEST_LOCK
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            let prev_dmabuf_on_gpu = gpui_kit::dmabuf_on_gpu();
            Self {
                _lock: lock,
                ctx: None,
                prev_dmabuf_on_gpu,
            }
        }

        fn track_context(&mut self, ctx: &gpui_wgpu::WgpuContext) {
            ctx.errors().reset_dmabuf_disabled_for_test();
            self.ctx = Some(ctx.clone());
        }
    }

    impl Drop for DmaBufTestGuard {
        fn drop(&mut self) {
            if let Some(ctx) = self.ctx.as_ref() {
                ctx.errors().reset_dmabuf_disabled_for_test();
            }
            gpui_kit::set_dmabuf_on_gpu(self.prev_dmabuf_on_gpu);
            calling::video_frame::set_window_takes_dmabuf(self.prev_dmabuf_on_gpu);
        }
    }

    fn count_open_fds() -> usize {
        std::fs::read_dir("/proc/self/fd")
            .map(|entries| entries.count())
            .unwrap_or(0)
    }

    #[test]
    fn gpu_dmabuf_atlas_imports_vaapi_h264_1080p_and_matches_cpu() {
        let mut _guard = DmaBufTestGuard::acquire();
        let Ok((ctx, _)) = gpui_wgpu::WgpuContext::new_headless() else {
            return;
        };
        _guard.track_context(&ctx);
        let atlas = WgpuAtlas::from_context(&ctx);
        if !atlas.dmabuf_enabled() {
            eprintln!("skipping DMA-BUF Vulkan test: adapter does not support DMA-BUF import");
            return;
        }
        assert!(gpui_kit::dmabuf_on_gpu());
        calling::video_frame::set_window_takes_yuv(true);
        calling::video_frame::set_window_takes_dmabuf(true);

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
            .expect("tokio runtime");

        let fds_before = count_open_fds();
        let mut dmabuf_count = 0usize;
        let mut compared = false;
        let Some((decoder_impl, decode_time_s, frames_decoded, _)) = rt.block_on(
            calling::video_frame::loopback_stream_surfaces(
                "video/h264",
                1920,
                1080,
                2560,
                20,
                |surface| {
                    let VideoSurface::DmaBuf(dmabuf) = surface else {
                        return;
                    };
                    dmabuf_count += 1;
                    let cpu_ref = if !compared {
                        eprintln!(
                            "First VA-API DMA-BUF: surface={}x{} visible={}x{} target={}x{} modifier=0x{:x} planes={:?}",
                            dmabuf.surface_width,
                            dmabuf.surface_height,
                            dmabuf.src_width,
                            dmabuf.src_height,
                            dmabuf.width,
                            dmabuf.height,
                            dmabuf.drm_modifier,
                            dmabuf.planes
                        );
                        Some(dmabuf.to_bgra())
                    } else {
                        None
                    };

                    let image =
                        render_surface(VideoSurface::DmaBuf(dmabuf)).expect("dmabuf RenderImage");
                    let handle = image.dmabuf_image(0).expect("dmabuf image handle");
                    let key = AtlasKey::Image(RenderImageParams {
                        image_id: image.id,
                        frame_index: 0,
                    });
                    let tile = atlas
                        .get_or_insert_dmabuf(key.clone(), handle)
                        .expect("dmabuf insert")
                        .expect("dmabuf Vulkan tile");
                    atlas.before_frame();
                    if let Some(cpu_pic) = cpu_ref {
                        let gpu_bgra = atlas.read_tile_bytes(tile);
                        compare_bgra(
                            &format!("vaapi_dmabuf_h264_{}x{}", cpu_pic.width, cpu_pic.height),
                            &gpu_bgra,
                            &cpu_pic.bgra,
                            2,
                        );
                        // Also verify the bottom 16 rows specifically to prove zero 1080/1088 padding bleed.
                        let row_bytes = cpu_pic.width as usize * 4;
                        let tail_start = (cpu_pic.height as usize - 16) * row_bytes;
                        compare_bgra(
                            "vaapi_dmabuf_h264_bottom16_rows",
                            &gpu_bgra[tail_start..],
                            &cpu_pic.bgra[tail_start..],
                            2,
                        );
                        compared = true;
                    }
                    atlas.remove(&key);
                    let _ = ctx.device.poll(wgpu::PollType::Poll);
                },
            ),
        ) else {
            eprintln!("skipping DMA-BUF Vulkan test: H.264 loopback unavailable");
            return;
        };

        eprintln!(
            "VA-API DMA-BUF loopback: decoder='{decoder_impl}' frames={frames_decoded} total_decode_time={decode_time_s:.4}s imported={dmabuf_count}"
        );
        if !decoder_impl.contains("VAAPI") {
            eprintln!("skipping DMA-BUF assertions: decoder is not VAAPI ({decoder_impl})");
            return;
        }

        // Poll device so all DropCallbacks run and release VA-API frames & fds.
        let _ = ctx.device.poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: None,
        });
        let fds_after = count_open_fds();
        eprintln!(
            "DMA-BUF frames imported={dmabuf_count}, open FDs before={fds_before}, after={fds_after}"
        );
        assert!(
            dmabuf_count >= 10,
            "expected at least 10 zero-copy DMA-BUF frames from VA-API decoder, got {dmabuf_count}"
        );
        assert!(
            compared,
            "expected pixel comparison on a VA-API DMA-BUF frame"
        );
        assert!(
            fds_after <= fds_before + 16,
            "suspected FD leak: before={fds_before}, after={fds_after}"
        );
    }

    #[test]
    fn gpu_dmabuf_unsupported_modifier_falls_back_to_cpu_without_losing_frame() {
        let mut _guard = DmaBufTestGuard::acquire();
        let Ok((ctx, _)) = gpui_wgpu::WgpuContext::new_headless() else {
            return;
        };
        _guard.track_context(&ctx);
        let atlas = WgpuAtlas::from_context(&ctx);
        if !atlas.dmabuf_enabled() {
            return;
        }
        calling::video_frame::set_window_takes_yuv(true);
        calling::video_frame::set_window_takes_dmabuf(true);

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
            .expect("tokio runtime");
        let Some((surfaces, decoder_impl, _, _)) = rt.block_on(
            calling::video_frame::loopback_decoded_surfaces("video/h264", 640, 360, 640, 5),
        ) else {
            return;
        };
        if !decoder_impl.contains("VAAPI") {
            return;
        }
        let Some(VideoSurface::DmaBuf(mut dmabuf)) = surfaces
            .into_iter()
            .find(|s| matches!(s, VideoSurface::DmaBuf(_)))
        else {
            panic!("expected at least one VA-API DMA-BUF surface");
        };

        let expected = dmabuf.to_bgra();
        // Force an unknown DRM modifier so Vulkan rejects it and restores the backing.
        dmabuf.drm_modifier = 0x00fe_edfa_ce00_0001;
        let image = render_surface(VideoSurface::DmaBuf(dmabuf)).expect("dmabuf RenderImage");
        let handle = image.dmabuf_image(0).expect("dmabuf handle");
        let key = AtlasKey::Image(RenderImageParams {
            image_id: image.id,
            frame_index: 0,
        });
        let tile = atlas
            .get_or_insert_dmabuf(key, handle)
            .expect("dmabuf insert ok");
        assert!(
            tile.is_none(),
            "unsupported modifier must decline GPU import"
        );

        // Backing must still be intact so RenderImage::as_bytes() produces the exact fallback frame.
        let fallback_bytes = image.as_bytes(0).expect("fallback BGRA bytes");
        assert_eq!(fallback_bytes.len(), expected.bgra.len());
        compare_bgra(
            "dmabuf_unsupported_modifier_fallback",
            fallback_bytes,
            &expected.bgra,
            0,
        );
    }

    #[test]
    fn gpu_dmabuf_three_consecutive_failures_disable_dmabuf_and_fall_back() {
        let mut _guard = DmaBufTestGuard::acquire();
        let Ok((ctx, _)) = gpui_wgpu::WgpuContext::new_headless() else {
            return;
        };
        _guard.track_context(&ctx);
        let atlas = WgpuAtlas::from_context(&ctx);
        if !atlas.dmabuf_enabled() {
            return;
        }
        calling::video_frame::set_window_takes_yuv(true);
        calling::video_frame::set_window_takes_dmabuf(true);

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
            .expect("tokio runtime");
        let Some((surfaces, decoder_impl, _, _)) = rt.block_on(
            calling::video_frame::loopback_decoded_surfaces("video/vp9", 640, 360, 640, 6),
        ) else {
            return;
        };
        if !decoder_impl.contains("VAAPI") {
            return;
        }
        let dmabufs: Vec<_> = surfaces
            .into_iter()
            .filter_map(|s| match s {
                VideoSurface::DmaBuf(d) => Some(d),
                _ => None,
            })
            .take(3)
            .collect();
        if dmabufs.len() < 3 {
            return;
        }

        for (idx, mut dmabuf) in dmabufs.into_iter().enumerate() {
            let expected = dmabuf.to_bgra();
            dmabuf.drm_modifier = 0x00fe_edfa_ce00_0001;
            let image = render_surface(VideoSurface::DmaBuf(dmabuf)).expect("dmabuf RenderImage");
            let handle = image.dmabuf_image(0).expect("dmabuf handle");
            let key = AtlasKey::Image(RenderImageParams {
                image_id: image.id,
                frame_index: 0,
            });
            let tile = atlas
                .get_or_insert_dmabuf(key, handle)
                .expect("dmabuf insert ok");
            assert!(tile.is_none(), "failure #{idx} must decline GPU import");
            let fallback_bytes = image.as_bytes(0).expect("fallback BGRA bytes");
            compare_bgra(
                &format!("dmabuf_auto_disable_fallback_{idx}"),
                fallback_bytes,
                &expected.bgra,
                0,
            );
            if idx < 2 {
                assert!(
                    atlas.dmabuf_enabled(),
                    "should stay enabled until 3 consecutive failures (idx={idx})"
                );
            }
        }
        assert!(
            !atlas.dmabuf_enabled(),
            "atlas must auto-disable DMA-BUF after 3 consecutive import failures"
        );
        assert!(
            !gpui_kit::dmabuf_on_gpu(),
            "global dmabuf_on_gpu flag must flip to false after auto-disable"
        );
        // Opening a second window on the same device must NOT re-enable DMA-BUF.
        let second_window_atlas = WgpuAtlas::from_context(&ctx);
        assert!(
            !second_window_atlas.dmabuf_enabled(),
            "second window on the same device must stay disabled after 3 failures"
        );
        assert!(
            !gpui_kit::dmabuf_on_gpu(),
            "second window must not flip global dmabuf_on_gpu back to true"
        );
    }

    #[test]
    fn gpu_dmabuf_vp9_imports_and_matches_cpu() {
        let mut _guard = DmaBufTestGuard::acquire();
        let Ok((ctx, _)) = gpui_wgpu::WgpuContext::new_headless() else {
            return;
        };
        _guard.track_context(&ctx);
        let atlas = WgpuAtlas::from_context(&ctx);
        if !atlas.dmabuf_enabled() {
            return;
        }
        calling::video_frame::set_window_takes_yuv(true);
        calling::video_frame::set_window_takes_dmabuf(true);

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
            .expect("tokio runtime");
        let mut imported = 0usize;
        let mut compared = false;
        let Some((decoder_impl, decode_time_s, frames_decoded, _)) =
            rt.block_on(calling::video_frame::loopback_stream_surfaces(
                "video/vp9",
                1280,
                720,
                2560,
                15,
                |surface| {
                    let VideoSurface::DmaBuf(dmabuf) = surface else {
                        return;
                    };
                    imported += 1;
                    let cpu_ref = (!compared).then(|| dmabuf.to_bgra());
                    let image =
                        render_surface(VideoSurface::DmaBuf(dmabuf)).expect("dmabuf RenderImage");
                    let handle = image.dmabuf_image(0).expect("dmabuf handle");
                    let key = AtlasKey::Image(RenderImageParams {
                        image_id: image.id,
                        frame_index: 0,
                    });
                    let tile = atlas
                        .get_or_insert_dmabuf(key.clone(), handle)
                        .expect("dmabuf insert")
                        .expect("dmabuf tile");
                    atlas.before_frame();
                    if let Some(cpu_pic) = cpu_ref {
                        let gpu_bgra = atlas.read_tile_bytes(tile);
                        compare_bgra(
                            &format!("vaapi_dmabuf_vp9_{}x{}", cpu_pic.width, cpu_pic.height),
                            &gpu_bgra,
                            &cpu_pic.bgra,
                            2,
                        );
                        compared = true;
                    }
                    atlas.remove(&key);
                    let _ = ctx.device.poll(wgpu::PollType::Poll);
                },
            ))
        else {
            return;
        };
        eprintln!(
            "VA-API VP9 DMA-BUF loopback: decoder='{decoder_impl}' frames={frames_decoded} total_decode_time={decode_time_s:.4}s imported={imported}"
        );
        if !decoder_impl.contains("VAAPI") {
            return;
        }
        let _ = ctx.device.poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: None,
        });
        assert!(
            imported >= 5,
            "expected VA-API VP9 DMA-BUF frames, got {imported}"
        );
        assert!(compared);
    }

    #[test]
    fn gpu_dmabuf_imports_same_render_image_into_two_atlases() {
        let mut _guard = DmaBufTestGuard::acquire();
        let Ok((ctx, _)) = gpui_wgpu::WgpuContext::new_headless() else {
            return;
        };
        _guard.track_context(&ctx);
        let atlas_main = WgpuAtlas::from_context(&ctx);
        let atlas_popout = WgpuAtlas::from_context(&ctx);
        if !atlas_main.dmabuf_enabled() {
            return;
        }
        calling::video_frame::set_window_takes_yuv(true);
        calling::video_frame::set_window_takes_dmabuf(true);

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
            .expect("tokio runtime");
        let Some((surfaces, decoder_impl, _, _)) = rt.block_on(
            calling::video_frame::loopback_decoded_surfaces("video/vp9", 640, 360, 640, 5),
        ) else {
            return;
        };
        if !decoder_impl.contains("VAAPI") {
            return;
        }
        let Some(VideoSurface::DmaBuf(dmabuf)) = surfaces
            .into_iter()
            .find(|s| matches!(s, VideoSurface::DmaBuf(_)))
        else {
            panic!("expected VA-API DMA-BUF surface");
        };

        let image = render_surface(VideoSurface::DmaBuf(dmabuf)).expect("dmabuf RenderImage");
        let handle = image.dmabuf_image(0).expect("dmabuf handle");
        let key = AtlasKey::Image(RenderImageParams {
            image_id: image.id,
            frame_index: 0,
        });
        let tile_main = atlas_main
            .get_or_insert_dmabuf(key.clone(), handle)
            .expect("main atlas insert")
            .expect("main atlas tile");
        let tile_popout = atlas_popout
            .get_or_insert_dmabuf(key.clone(), handle)
            .expect("popout atlas insert")
            .expect("popout atlas tile");
        atlas_main.before_frame();
        atlas_popout.before_frame();

        let bytes_main = atlas_main.read_tile_bytes(tile_main);
        let bytes_popout = atlas_popout.read_tile_bytes(tile_popout);
        compare_bgra(
            "dmabuf_two_windows_identical",
            &bytes_main,
            &bytes_popout,
            0,
        );

        atlas_main.remove(&key);
        atlas_popout.remove(&key);
        let _ = ctx.device.poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: None,
        });
    }

    fn thread_cpu_time_ns() -> u64 {
        std::fs::read_to_string("/proc/thread-self/schedstat")
            .ok()
            .and_then(|text| text.split_whitespace().next()?.parse::<u64>().ok())
            .unwrap_or(0)
    }

    fn save_bgra_png(path: &std::path::Path, width: u32, height: u32, bgra: &[u8]) {
        let mut rgba = bgra.to_vec();
        for px in rgba.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
        let img = image::RgbaImage::from_raw(width, height, rgba).expect("rgba image");
        img.save(path).expect("save comparison png");
    }

    /// Manual benchmark comparing CPU BGRA vs Step 1 (copy-back YUV upload) vs Step 2 (DMA-BUF
    /// zero-copy) on real hardware at 1920x1080.
    /// Run with:
    /// `LK_ENABLE_VAAPI_H264_DEC=1 cargo test -p app -p app-call-model --release --lib bench_vaapi_dmabuf -- --ignored --nocapture --test-threads=1`
    #[test]
    #[ignore]
    fn bench_vaapi_dmabuf_vs_copyback() {
        let (ctx, _) = gpui_wgpu::WgpuContext::new_headless().expect("headless wgpu");
        let atlas = WgpuAtlas::from_context(&ctx);
        assert!(
            atlas.dmabuf_enabled(),
            "DMA-BUF must be enabled for benchmark"
        );
        let adapter_name = ctx.adapter.get_info().name;
        eprintln!("=== 1080p30 Benchmark on {adapter_name} ===");

        let save_dir = std::env::var_os("CALLING_BENCH_SAVE_DIR").map(std::path::PathBuf::from);
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
            .expect("tokio runtime");

        for codec in ["video/h264", "video/vp9", "video/av1"] {
            for (mode_label, yuv_mode, dmabuf_mode) in [
                ("CPU_BGRA", false, false),
                ("STEP1_COPYBACK_YUV", true, false),
                ("STEP2_DMABUF", true, true),
            ] {
                calling::video_frame::set_window_takes_yuv(yuv_mode);
                calling::video_frame::set_window_takes_dmabuf(dmabuf_mode);

                let mut dmabuf_frames = 0usize;
                let mut yuv_frames = 0usize;
                let mut bgra_frames = 0usize;
                let mut last_size = (0u32, 0u32);
                let mut saved_pair = false;
                let mut atlas_wall_ns = 0u128;
                let mut atlas_thread_cpu_ns = 0u64;

                let Some((decoder_impl, decode_time_s, frames_decoded, surface_cpu_s)) = rt
                    .block_on(calling::video_frame::loopback_stream_surfaces(
                        codec,
                        1920,
                        1080,
                        2560,
                        90,
                        |surface| {
                            let should_save = dmabuf_mode
                                && !saved_pair
                                && save_dir.is_some()
                                && codec == "video/h264";
                            let save_cpu_ref = if should_save {
                                if let VideoSurface::DmaBuf(ref d) = surface {
                                    Some(d.to_bgra())
                                } else {
                                    None
                                }
                            } else {
                                None
                            };

                            match &surface {
                                VideoSurface::DmaBuf(d) => {
                                    dmabuf_frames += 1;
                                    last_size = (d.width, d.height);
                                }
                                VideoSurface::Yuv(y) => {
                                    yuv_frames += 1;
                                    last_size = (y.width, y.height);
                                }
                                VideoSurface::Bgra(b) => {
                                    bgra_frames += 1;
                                    last_size = (b.width, b.height);
                                }
                            }
                            let t_wall = std::time::Instant::now();
                            let t_cpu = thread_cpu_time_ns();
                            let Some(image) = render_surface(surface) else {
                                return;
                            };
                            let key = AtlasKey::Image(RenderImageParams {
                                image_id: image.id,
                                frame_index: 0,
                            });
                            let tile = if let Some(dmabuf) = image.dmabuf_image(0) {
                                atlas
                                    .get_or_insert_dmabuf(key.clone(), dmabuf)
                                    .ok()
                                    .flatten()
                            } else if let Some(yuv) = image.yuv_image(0) {
                                atlas.get_or_insert_yuv(key.clone(), yuv).ok().flatten()
                            } else {
                                atlas
                                    .get_or_insert_with(key.clone(), &mut || {
                                        let size = image.size(0);
                                        Ok(Some((
                                            size,
                                            std::borrow::Cow::Borrowed(
                                                image.as_bytes(0).unwrap_or(&[]),
                                            ),
                                        )))
                                    })
                                    .ok()
                                    .flatten()
                            };
                            atlas.before_frame();
                            if !should_save {
                                atlas.remove(&key);
                                let _ = ctx.device.poll(wgpu::PollType::Poll);
                                atlas_wall_ns += t_wall.elapsed().as_nanos();
                                atlas_thread_cpu_ns = atlas_thread_cpu_ns
                                    .saturating_add(thread_cpu_time_ns().saturating_sub(t_cpu));
                            } else {
                                if let (Some(cpu_pic), Some(tile), Some(dir)) =
                                    (save_cpu_ref, tile, save_dir.as_deref())
                                {
                                    let gpu_bgra = atlas.read_tile_bytes(tile);
                                    compare_bgra(
                                        "bench_h264_1080p_visual",
                                        &gpu_bgra,
                                        &cpu_pic.bgra,
                                        2,
                                    );
                                    let _ = std::fs::create_dir_all(dir);
                                    save_bgra_png(
                                        &dir.join("h264_1080p_dmabuf_gpu.png"),
                                        cpu_pic.width,
                                        cpu_pic.height,
                                        &gpu_bgra,
                                    );
                                    save_bgra_png(
                                        &dir.join("h264_1080p_cpu_libyuv.png"),
                                        cpu_pic.width,
                                        cpu_pic.height,
                                        &cpu_pic.bgra,
                                    );
                                    saved_pair = true;
                                }
                                atlas.remove(&key);
                                let _ = ctx.device.poll(wgpu::PollType::Poll);
                            }
                        },
                    ))
                else {
                    eprintln!("[{codec}] skipped (codec unavailable)");
                    continue;
                };
                let _ = ctx.device.poll(wgpu::PollType::Wait {
                    submission_index: None,
                    timeout: None,
                });
                let total_frames = (dmabuf_frames + yuv_frames + bgra_frames).max(1) as f64;
                let timed_frames = if saved_pair {
                    (total_frames - 1.0).max(1.0)
                } else {
                    total_frames
                };
                let decode_ms = if frames_decoded > 0 {
                    (decode_time_s * 1000.0) / frames_decoded as f64
                } else {
                    0.0
                };
                let surface_cpu_ms = (surface_cpu_s * 1000.0) / total_frames;
                let atlas_wall_ms = (atlas_wall_ns as f64 / 1e6) / timed_frames;
                let atlas_cpu_ms = (atlas_thread_cpu_ns as f64 / 1e6) / timed_frames;
                let rx_total_ms = decode_ms + surface_cpu_ms + atlas_cpu_ms;
                let rx_cpu_pct_30fps = rx_total_ms * 30.0 / 10.0;
                eprintln!(
                    "[{codec}] mode={mode_label:18} decoder='{decoder_impl}' size={}x{} frames={}(dma={},yuv={},bgra={}) decode={decode_ms:.3}ms/f surface_cpu={surface_cpu_ms:.3}ms/f atlas_wall={atlas_wall_ms:.3}ms/f atlas_cpu={atlas_cpu_ms:.3}ms/f | rx_total={rx_total_ms:.3}ms/f (~{rx_cpu_pct_30fps:.1}% of 1 core @30fps)",
                    last_size.0,
                    last_size.1,
                    dmabuf_frames + yuv_frames + bgra_frames,
                    dmabuf_frames,
                    yuv_frames,
                    bgra_frames,
                );
            }
        }
    }
}
