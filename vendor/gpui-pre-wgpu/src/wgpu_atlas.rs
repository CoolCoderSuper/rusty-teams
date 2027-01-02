use anyhow::{Context as _, Result};
use etagere::{BucketedAtlasAllocator, size2};
#[cfg(target_os = "linux")]
use gpui::DmaBufImage;
use gpui::{
    AtlasBackend, AtlasKey, AtlasState, AtlasTextureId, AtlasTextureKind, AtlasTextureList,
    AtlasTile, Bounds, DevicePixels, PlatformAtlas, Point, Size, YuvImage,
};
use parking_lot::Mutex;
use std::{borrow::Cow, ops, sync::Arc};

use crate::WgpuContext;
#[cfg(target_os = "linux")]
use crate::dmabuf_upload::{DmaBufImporter, ImportedDmaBuf};
use crate::yuv_upload::{YuvConverter, gpu_video_enabled_by_env};

fn device_size_to_etagere(size: Size<DevicePixels>) -> etagere::Size {
    size2(size.width.0, size.height.0)
}

fn etagere_point_to_device(point: etagere::Point) -> Point<DevicePixels> {
    Point {
        x: DevicePixels(point.x),
        y: DevicePixels(point.y),
    }
}

pub struct WgpuAtlas(Mutex<AtlasState<WgpuAtlasTextures>>);

struct PendingUpload {
    id: AtlasTextureId,
    bounds: Bounds<DevicePixels>,
    data: Vec<u8>,
}

struct PendingYuvUpload {
    id: AtlasTextureId,
    bounds: Bounds<DevicePixels>,
    yuv: YuvImage,
}

#[cfg(target_os = "linux")]
struct PendingDmaBufUpload {
    id: AtlasTextureId,
    bounds: Bounds<DevicePixels>,
    imported: ImportedDmaBuf,
}

struct WgpuAtlasTextures {
    device: Arc<wgpu::Device>,
    queue: Arc<wgpu::Queue>,
    max_texture_size: u32,
    color_texture_format: wgpu::TextureFormat,
    storage: WgpuAtlasStorage,
    pending_uploads: Vec<PendingUpload>,
    pending_yuv_uploads: Vec<PendingYuvUpload>,
    #[cfg(target_os = "linux")]
    pending_dmabuf_uploads: Vec<PendingDmaBufUpload>,
    #[cfg(target_os = "linux")]
    dmabuf_importer: Option<DmaBufImporter>,
    #[cfg(target_os = "linux")]
    dmabuf_consecutive_failures: u8,
    #[cfg(target_os = "linux")]
    device_errors: Option<Arc<crate::DeviceErrorState>>,
    yuv_converter: Option<YuvConverter>,
    yuv_enabled: bool,
    next_texture_generation: u64,
}

pub struct WgpuTextureInfo {
    pub view: wgpu::TextureView,
    /// Distinguishes new textures that reuse an [`AtlasTextureId`].
    pub generation: u64,
}

impl WgpuAtlas {
    pub fn new(
        device: Arc<wgpu::Device>,
        queue: Arc<wgpu::Queue>,
        color_texture_format: wgpu::TextureFormat,
    ) -> Self {
        Self::new_with_yuv(
            device,
            queue,
            color_texture_format,
            true,
            #[cfg(target_os = "linux")]
            None,
        )
    }

    fn new_with_yuv(
        device: Arc<wgpu::Device>,
        queue: Arc<wgpu::Queue>,
        color_texture_format: wgpu::TextureFormat,
        adapter_supports_yuv: bool,
        #[cfg(target_os = "linux")] device_errors: Option<Arc<crate::DeviceErrorState>>,
    ) -> Self {
        let max_texture_size = device.limits().max_texture_dimension_2d;
        let yuv_enabled = adapter_supports_yuv
            && gpu_video_enabled_by_env()
            && matches!(
                color_texture_format,
                wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm
            );
        #[cfg(target_os = "linux")]
        let dmabuf_disabled = device_errors
            .as_ref()
            .is_some_and(|e| e.is_dmabuf_disabled());
        #[cfg(target_os = "linux")]
        let dmabuf_importer = if yuv_enabled && !dmabuf_disabled {
            DmaBufImporter::new(&device)
        } else {
            None
        };
        WgpuAtlas(Mutex::new(AtlasState::new(WgpuAtlasTextures {
            device,
            queue,
            max_texture_size,
            color_texture_format,
            storage: WgpuAtlasStorage::default(),
            pending_uploads: Vec::new(),
            pending_yuv_uploads: Vec::new(),
            #[cfg(target_os = "linux")]
            pending_dmabuf_uploads: Vec::new(),
            #[cfg(target_os = "linux")]
            dmabuf_importer,
            #[cfg(target_os = "linux")]
            dmabuf_consecutive_failures: 0,
            #[cfg(target_os = "linux")]
            device_errors,
            yuv_converter: None,
            yuv_enabled,
            next_texture_generation: 0,
        })))
    }

    pub fn from_context(context: &WgpuContext) -> Self {
        let atlas = Self::new_with_yuv(
            context.device.clone(),
            context.queue.clone(),
            context.color_texture_format(),
            context.supports_yuv_render_target(),
            #[cfg(target_os = "linux")]
            Some(context.errors().clone()),
        );
        atlas.announce_yuv(context);
        atlas
    }

    /// Returns whether Vulkan DMA-BUF zero-copy import is active on this atlas.
    #[cfg(target_os = "linux")]
    pub fn dmabuf_enabled(&self) -> bool {
        let lock = self.0.lock();
        let device_disabled = lock
            .backend
            .device_errors
            .as_ref()
            .is_some_and(|e| e.is_dmabuf_disabled());
        lock.backend.yuv_enabled && !device_disabled && lock.backend.dmabuf_importer.is_some()
    }

    /// A software renderer can convert too, but slower than the caller does it.
    fn announce_yuv(&self, context: &WgpuContext) {
        let lock = self.0.lock();
        let enabled = lock.backend.yuv_enabled && !context.is_software();
        #[cfg(target_os = "linux")]
        let dmabuf_enabled =
            enabled && !context.errors().is_dmabuf_disabled() && lock.backend.dmabuf_importer.is_some();
        #[cfg(not(target_os = "linux"))]
        let dmabuf_enabled = false;
        drop(lock);
        gpui::set_yuv_on_gpu(enabled);
        gpui::set_dmabuf_on_gpu(dmabuf_enabled);
    }

    pub fn before_frame(&self) {
        let mut lock = self.0.lock();
        lock.backend.flush_uploads();
    }

    /// Returns the view backing `id`, or `None` once every tile in it has been
    /// removed. A scene can still reference such a texture when a cached view
    /// replays a paint from before the image was dropped, so callers must skip
    /// those sprites rather than assume the texture exists.
    pub fn get_texture_info(&self, id: AtlasTextureId) -> Option<WgpuTextureInfo> {
        let lock = self.0.lock();
        let texture = lock.backend.storage.get(id)?;
        Some(WgpuTextureInfo {
            view: texture.view.clone(),
            generation: texture.generation,
        })
    }

    /// Clears all cached textures and tiles, forcing them to be recreated.
    /// Use this for incremental recovery when the device is still valid.
    pub fn clear(&self) {
        self.0.lock().clear(|textures| {
            textures.storage = WgpuAtlasStorage::default();
            textures.pending_uploads.clear();
            textures.pending_yuv_uploads.clear();
            #[cfg(target_os = "linux")]
            textures.pending_dmabuf_uploads.clear();
        });
    }

    /// Handles device lost by clearing all textures and cached tiles.
    /// The atlas will lazily recreate textures as needed on subsequent frames.
    pub fn handle_device_lost(&self, context: &WgpuContext) {
        self.0.lock().clear(|textures| {
            textures.device = context.device.clone();
            textures.queue = context.queue.clone();
            textures.max_texture_size = context.device.limits().max_texture_dimension_2d;
            textures.color_texture_format = context.color_texture_format();
            textures.storage = WgpuAtlasStorage::default();
            textures.pending_uploads.clear();
            textures.pending_yuv_uploads.clear();
            #[cfg(target_os = "linux")]
            textures.pending_dmabuf_uploads.clear();
            textures.yuv_converter = None;
            textures.yuv_enabled = context.supports_yuv_render_target()
                && gpu_video_enabled_by_env()
                && matches!(
                    textures.color_texture_format,
                    wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm
                );
            #[cfg(target_os = "linux")]
            {
                textures.device_errors = Some(context.errors().clone());
                textures.dmabuf_importer =
                    if textures.yuv_enabled && !context.errors().is_dmabuf_disabled() {
                        DmaBufImporter::new(&textures.device)
                    } else {
                        None
                    };
                textures.dmabuf_consecutive_failures = 0;
            }
        });
        self.announce_yuv(context);
    }

    /// Reads back tightly packed 4-byte-per-pixel bytes of `tile` for GPU verification tests.
    #[cfg(all(any(test, feature = "test-support"), not(target_family = "wasm")))]
    pub fn read_tile_bytes(&self, tile: AtlasTile) -> Vec<u8> {
        let width = tile.bounds.size.width.0 as u32;
        let height = tile.bounds.size.height.0 as u32;
        let padded_row = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let (device, queue, readback, submission) = {
            let lock = self.0.lock();
            let device = lock.backend.device.clone();
            let queue = lock.backend.queue.clone();
            let readback = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("atlas_tile_readback"),
                size: u64::from(padded_row) * u64::from(height),
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            let tex = lock
                .backend
                .storage
                .get(tile.texture_id)
                .expect("atlas texture must exist");
            let mut encoder = device.create_command_encoder(&Default::default());
            encoder.copy_texture_to_buffer(
                wgpu::TexelCopyTextureInfo {
                    texture: &tex.texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d {
                        x: tile.bounds.origin.x.0 as u32,
                        y: tile.bounds.origin.y.0 as u32,
                        z: 0,
                    },
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::TexelCopyBufferInfo {
                    buffer: &readback,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(padded_row),
                        rows_per_image: None,
                    },
                },
                wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
            );
            let submission = queue.submit(std::iter::once(encoder.finish()));
            (device, queue, readback, submission)
        };
        let _ = queue;
        let (tx, rx) = std::sync::mpsc::channel();
        readback.slice(..).map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        let _ = device.poll(wgpu::PollType::Wait {
            submission_index: Some(submission),
            timeout: None,
        });
        rx.recv()
            .expect("readback channel closed")
            .expect("readback map failed");
        let mapped = readback.slice(..).get_mapped_range();
        let mut out = Vec::with_capacity((width * height * 4) as usize);
        for row in 0..height as usize {
            let start = row * padded_row as usize;
            out.extend_from_slice(&mapped[start..start + width as usize * 4]);
        }
        drop(mapped);
        readback.unmap();
        out
    }
}

impl PlatformAtlas for WgpuAtlas {
    fn get_or_insert_with<'a>(
        &self,
        key: AtlasKey,
        build: &mut dyn FnMut() -> Result<Option<(Size<DevicePixels>, Cow<'a, [u8]>)>>,
    ) -> Result<Option<AtlasTile>> {
        self.0.lock().get_or_insert_with(key, build)
    }

    fn get_or_insert_yuv(&self, key: AtlasKey, yuv: &YuvImage) -> Result<Option<AtlasTile>> {
        self.0.lock().get_or_insert_yuv(key, yuv)
    }

    #[cfg(target_os = "linux")]
    fn get_or_insert_dmabuf(
        &self,
        key: AtlasKey,
        dmabuf: &DmaBufImage,
    ) -> Result<Option<AtlasTile>> {
        self.0.lock().get_or_insert_dmabuf(key, dmabuf)
    }

    fn remove(&self, key: &AtlasKey) {
        self.0.lock().remove(key);
    }
}

impl AtlasBackend for WgpuAtlasTextures {
    fn insert(
        &mut self,
        kind: AtlasTextureKind,
        size: Size<DevicePixels>,
        bytes: &[u8],
    ) -> Result<AtlasTile> {
        let tile = self.allocate(size, kind).context("failed to allocate")?;
        self.upload_texture(tile.texture_id, tile.bounds, bytes);
        Ok(tile)
    }

    fn insert_yuv(
        &mut self,
        kind: AtlasTextureKind,
        yuv: &YuvImage,
    ) -> Result<Option<AtlasTile>> {
        if !self.yuv_enabled || kind != AtlasTextureKind::Polychrome || !yuv.is_valid() {
            return Ok(None);
        }
        let p = &yuv.0;
        if p.src_width > self.max_texture_size
            || p.src_height > self.max_texture_size
            || p.target_width > self.max_texture_size
            || p.target_height > self.max_texture_size
        {
            return Ok(None);
        }
        let size = Size {
            width: DevicePixels(p.target_width as i32),
            height: DevicePixels(p.target_height as i32),
        };
        let Some(tile) = self.allocate(size, kind) else {
            return Ok(None);
        };
        self.pending_yuv_uploads.push(PendingYuvUpload {
            id: tile.texture_id,
            bounds: tile.bounds,
            yuv: yuv.clone(),
        });
        Ok(Some(tile))
    }

    #[cfg(target_os = "linux")]
    fn insert_dmabuf(
        &mut self,
        kind: AtlasTextureKind,
        dmabuf: &DmaBufImage,
    ) -> Result<Option<AtlasTile>> {
        if !self.yuv_enabled
            || kind != AtlasTextureKind::Polychrome
            || !dmabuf.is_valid()
            || self.dmabuf_importer.is_none()
            || self
                .device_errors
                .as_ref()
                .is_some_and(|e| e.is_dmabuf_disabled())
        {
            return Ok(None);
        }
        let p = &dmabuf.0;
        if p.surface_width > self.max_texture_size
            || p.surface_height > self.max_texture_size
            || p.target_width > self.max_texture_size
            || p.target_height > self.max_texture_size
        {
            return Ok(None);
        }
        let size = Size {
            width: DevicePixels(p.target_width as i32),
            height: DevicePixels(p.target_height as i32),
        };
        let Some(tile) = self.allocate(size, kind) else {
            return Ok(None);
        };
        const MAX_CONSECUTIVE_DMABUF_FAILURES: u8 = 3;
        let import_result = self
            .dmabuf_importer
            .as_ref()
            .expect("checked above")
            .import(&self.device, dmabuf);
        let imported = match import_result {
            Ok(imported) => {
                self.dmabuf_consecutive_failures = 0;
                imported
            }
            Err(error) => {
                self.remove(tile);
                self.dmabuf_consecutive_failures =
                    self.dmabuf_consecutive_failures.saturating_add(1);
                if self.dmabuf_consecutive_failures >= MAX_CONSECUTIVE_DMABUF_FAILURES {
                    log::warn!(
                        "DMA-BUF GPU import failed {} consecutive times; disabling DMA-BUF import and falling back to YUV upload: {error:#}",
                        self.dmabuf_consecutive_failures
                    );
                    self.dmabuf_importer = None;
                    if let Some(errors) = self.device_errors.as_ref() {
                        errors.disable_dmabuf();
                    }
                    gpui::set_dmabuf_on_gpu(false);
                } else {
                    log::warn!(
                        "DMA-BUF GPU import failed; falling back to CPU for frame: {error:#}"
                    );
                }
                return Ok(None);
            }
        };
        self.pending_dmabuf_uploads.push(PendingDmaBufUpload {
            id: tile.texture_id,
            bounds: tile.bounds,
            imported,
        });
        Ok(Some(tile))
    }

    fn remove(&mut self, tile: AtlasTile) {
        let id = tile.texture_id;
        let Some(texture_slot) = self.storage[id.kind].textures.get_mut(id.index as usize) else {
            return;
        };

        if let Some(mut texture) = texture_slot.take() {
            texture.allocator.deallocate(tile.tile_id.into());
            texture.decrement_ref_count();
            self.pending_yuv_uploads
                .retain(|upload| upload.id != id || upload.bounds != tile.bounds);
            #[cfg(target_os = "linux")]
            self.pending_dmabuf_uploads
                .retain(|upload| upload.id != id || upload.bounds != tile.bounds);
            if texture.is_unreferenced() {
                self.pending_uploads
                    .retain(|upload| upload.id != texture.id);
                self.pending_yuv_uploads
                    .retain(|upload| upload.id != texture.id);
                #[cfg(target_os = "linux")]
                self.pending_dmabuf_uploads
                    .retain(|upload| upload.id != texture.id);
                self.storage[id.kind]
                    .free_list
                    .push(texture.id.index as usize);
            } else {
                *texture_slot = Some(texture);
            }
        }
    }
}

impl WgpuAtlasTextures {
    fn allocate(
        &mut self,
        size: Size<DevicePixels>,
        texture_kind: AtlasTextureKind,
    ) -> Option<AtlasTile> {
        // The texture of a large picture goes with it. A small one in the rest would keep it.
        let oversized = is_oversized(size);
        {
            let textures = &mut self.storage[texture_kind];

            if let Some(tile) = textures
                .iter_mut()
                .rev()
                .filter(|texture| is_oversized(texture.size()) == oversized)
                .find_map(|texture| texture.allocate(size))
            {
                return Some(tile);
            }
        }

        let texture = self.push_texture(size, texture_kind);
        texture.allocate(size)
    }

    fn push_texture(
        &mut self,
        min_size: Size<DevicePixels>,
        kind: AtlasTextureKind,
    ) -> &mut WgpuAtlasTexture {
        let max_texture_size = self.max_texture_size as i32;
        let max_atlas_size = Size {
            width: DevicePixels(max_texture_size),
            height: DevicePixels(max_texture_size),
        };

        let size = min_size.min(&max_atlas_size).max(&DEFAULT_ATLAS_SIZE);
        let format = match kind {
            AtlasTextureKind::Monochrome => wgpu::TextureFormat::R8Unorm,
            AtlasTextureKind::Subpixel | AtlasTextureKind::Polychrome => self.color_texture_format,
        };

        let mut usage = wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST;
        if kind == AtlasTextureKind::Polychrome && self.yuv_enabled {
            usage |= wgpu::TextureUsages::RENDER_ATTACHMENT;
        }
        #[cfg(any(test, feature = "test-support"))]
        {
            usage |= wgpu::TextureUsages::COPY_SRC;
        }
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("atlas"),
            size: wgpu::Extent3d {
                width: size.width.0 as u32,
                height: size.height.0 as u32,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage,
            view_formats: &[],
        });

        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());

        let texture_list = &mut self.storage[kind];
        let index = texture_list.free_list.pop();
        let generation = self.next_texture_generation;
        self.next_texture_generation = self.next_texture_generation.wrapping_add(1);

        let atlas_texture = WgpuAtlasTexture {
            id: AtlasTextureId {
                index: index.unwrap_or(texture_list.textures.len()) as u32,
                kind,
            },
            generation,
            allocator: BucketedAtlasAllocator::new(device_size_to_etagere(size)),
            format,
            texture,
            view,
            live_atlas_keys: 0,
        };

        if let Some(ix) = index {
            texture_list.textures[ix] = Some(atlas_texture);
            texture_list
                .textures
                .get_mut(ix)
                .and_then(|t| t.as_mut())
                .expect("texture must exist")
        } else {
            texture_list.textures.push(Some(atlas_texture));
            texture_list
                .textures
                .last_mut()
                .and_then(|t| t.as_mut())
                .expect("texture must exist")
        }
    }

    fn upload_texture(&mut self, id: AtlasTextureId, bounds: Bounds<DevicePixels>, bytes: &[u8]) {
        let data = self
            .storage
            .get(id)
            .map(|texture| swizzle_upload_data(bytes, texture.format))
            .unwrap_or_else(|| bytes.to_vec());

        self.pending_uploads
            .push(PendingUpload { id, bounds, data });
    }

    fn flush_uploads(&mut self) {
        for upload in self.pending_uploads.drain(..) {
            let Some(texture) = self.storage.get(upload.id) else {
                continue;
            };
            let bytes_per_pixel = texture.bytes_per_pixel();

            self.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &texture.texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d {
                        x: upload.bounds.origin.x.0 as u32,
                        y: upload.bounds.origin.y.0 as u32,
                        z: 0,
                    },
                    aspect: wgpu::TextureAspect::All,
                },
                &upload.data,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(upload.bounds.size.width.0 as u32 * bytes_per_pixel as u32),
                    rows_per_image: None,
                },
                wgpu::Extent3d {
                    width: upload.bounds.size.width.0 as u32,
                    height: upload.bounds.size.height.0 as u32,
                    depth_or_array_layers: 1,
                },
            );
        }

        #[cfg(target_os = "linux")]
        let has_dmabuf_uploads = !self.pending_dmabuf_uploads.is_empty();
        #[cfg(not(target_os = "linux"))]
        let has_dmabuf_uploads = false;

        if !self.pending_yuv_uploads.is_empty() || has_dmabuf_uploads {
            let converter = self
                .yuv_converter
                .get_or_insert_with(|| YuvConverter::new(&self.device, self.color_texture_format));
            let mut encoder = self
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("yuv_atlas_upload_encoder"),
                });
            let mut encoded_any = false;
            let mut slot_index = 0usize;
            for upload in self.pending_yuv_uploads.drain(..) {
                let Some(texture) = self.storage.get(upload.id) else {
                    continue;
                };
                converter.encode_upload(
                    &self.device,
                    &self.queue,
                    &mut encoder,
                    slot_index,
                    &texture.view,
                    upload.bounds,
                    &upload.yuv,
                );
                slot_index += 1;
                encoded_any = true;
            }
            #[cfg(target_os = "linux")]
            let dmabuf_batch: Vec<PendingDmaBufUpload> =
                self.pending_dmabuf_uploads.drain(..).collect();
            #[cfg(target_os = "linux")]
            {
                let mut dmabuf_slot = 0usize;
                for upload in &dmabuf_batch {
                    let Some(texture) = self.storage.get(upload.id) else {
                        continue;
                    };
                    converter.encode_dmabuf_upload(
                        &self.device,
                        &self.queue,
                        &mut encoder,
                        dmabuf_slot,
                        &texture.view,
                        upload.bounds,
                        &upload.imported,
                    );
                    dmabuf_slot += 1;
                    encoded_any = true;
                }
            }
            if encoded_any {
                self.queue.submit(std::iter::once(encoder.finish()));
            }
            // Dropping `dmabuf_batch` here lets wgpu release each imported VkImage,
            // VkDeviceMemory, and upstream VA-API AVFrame immediately once the submitted
            // GPU conversion pass completes.
            converter.trim_excess_slots();
        }
    }
}

#[derive(Default)]
struct WgpuAtlasStorage {
    monochrome_textures: AtlasTextureList<WgpuAtlasTexture>,
    subpixel_textures: AtlasTextureList<WgpuAtlasTexture>,
    polychrome_textures: AtlasTextureList<WgpuAtlasTexture>,
}

impl ops::Index<AtlasTextureKind> for WgpuAtlasStorage {
    type Output = AtlasTextureList<WgpuAtlasTexture>;
    fn index(&self, kind: AtlasTextureKind) -> &Self::Output {
        match kind {
            AtlasTextureKind::Monochrome => &self.monochrome_textures,
            AtlasTextureKind::Subpixel => &self.subpixel_textures,
            AtlasTextureKind::Polychrome => &self.polychrome_textures,
        }
    }
}

impl ops::IndexMut<AtlasTextureKind> for WgpuAtlasStorage {
    fn index_mut(&mut self, kind: AtlasTextureKind) -> &mut Self::Output {
        match kind {
            AtlasTextureKind::Monochrome => &mut self.monochrome_textures,
            AtlasTextureKind::Subpixel => &mut self.subpixel_textures,
            AtlasTextureKind::Polychrome => &mut self.polychrome_textures,
        }
    }
}

impl WgpuAtlasStorage {
    fn get(&self, id: AtlasTextureId) -> Option<&WgpuAtlasTexture> {
        self[id.kind]
            .textures
            .get(id.index as usize)
            .and_then(|t| t.as_ref())
    }
}

const DEFAULT_ATLAS_SIZE: Size<DevicePixels> = Size {
    width: DevicePixels(1024),
    height: DevicePixels(1024),
};

fn is_oversized(size: Size<DevicePixels>) -> bool {
    size.width > DEFAULT_ATLAS_SIZE.width || size.height > DEFAULT_ATLAS_SIZE.height
}

struct WgpuAtlasTexture {
    id: AtlasTextureId,
    generation: u64,
    allocator: BucketedAtlasAllocator,
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    format: wgpu::TextureFormat,
    live_atlas_keys: u32,
}

impl WgpuAtlasTexture {
    fn size(&self) -> Size<DevicePixels> {
        Size {
            width: DevicePixels(self.texture.width() as i32),
            height: DevicePixels(self.texture.height() as i32),
        }
    }

    fn allocate(&mut self, size: Size<DevicePixels>) -> Option<AtlasTile> {
        let allocation = self.allocator.allocate(device_size_to_etagere(size))?;
        let tile = AtlasTile {
            texture_id: self.id,
            tile_id: allocation.id.into(),
            padding: 0,
            bounds: Bounds {
                origin: etagere_point_to_device(allocation.rectangle.min),
                size,
            },
        };
        self.live_atlas_keys += 1;
        Some(tile)
    }

    fn bytes_per_pixel(&self) -> u8 {
        match self.format {
            wgpu::TextureFormat::R8Unorm => 1,
            wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm => 4,
            _ => 4,
        }
    }

    fn decrement_ref_count(&mut self) {
        self.live_atlas_keys -= 1;
    }

    fn is_unreferenced(&self) -> bool {
        self.live_atlas_keys == 0
    }
}

fn swizzle_upload_data(bytes: &[u8], format: wgpu::TextureFormat) -> Vec<u8> {
    match format {
        wgpu::TextureFormat::Rgba8Unorm => {
            let mut data = bytes.to_vec();
            for pixel in data.chunks_exact_mut(4) {
                pixel.swap(0, 2);
            }
            data
        }
        _ => bytes.to_vec(),
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;
    use gpui::block_on;
    use gpui::{ImageId, RenderImageParams};
    use std::sync::Arc;

    fn test_device_and_queue() -> anyhow::Result<(Arc<wgpu::Device>, Arc<wgpu::Queue>)> {
        block_on(async {
            let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
                backends: wgpu::Backends::all(),
                flags: wgpu::InstanceFlags::default(),
                backend_options: wgpu::BackendOptions::default(),
                memory_budget_thresholds: wgpu::MemoryBudgetThresholds::default(),
                display: None,
            });
            let adapter = instance
                .request_adapter(&wgpu::RequestAdapterOptions {
                    power_preference: wgpu::PowerPreference::LowPower,
                    compatible_surface: None,
                    force_fallback_adapter: false,
                })
                .await
                .map_err(|error| anyhow::anyhow!("failed to request adapter: {error}"))?;
            let (device, queue) = adapter
                .request_device(&wgpu::DeviceDescriptor {
                    label: Some("wgpu_atlas_test_device"),
                    required_features: wgpu::Features::empty(),
                    required_limits: wgpu::Limits::downlevel_defaults()
                        .using_resolution(adapter.limits())
                        .using_alignment(adapter.limits()),
                    memory_hints: wgpu::MemoryHints::MemoryUsage,
                    trace: wgpu::Trace::Off,
                    experimental_features: wgpu::ExperimentalFeatures::disabled(),
                })
                .await
                .map_err(|error| anyhow::anyhow!("failed to request device: {error}"))?;
            Ok((Arc::new(device), Arc::new(queue)))
        })
    }

    #[test]
    fn before_frame_skips_uploads_for_removed_texture() -> anyhow::Result<()> {
        let (device, queue) = test_device_and_queue()?;

        let atlas = WgpuAtlas::new(device, queue, wgpu::TextureFormat::Bgra8Unorm);
        let key = AtlasKey::Image(RenderImageParams {
            image_id: ImageId(1),
            frame_index: 0,
        });
        let size = Size {
            width: DevicePixels(1),
            height: DevicePixels(1),
        };
        let mut build = || Ok(Some((size, Cow::Owned(vec![0, 0, 0, 255]))));

        // Regression test: before the fix, this panicked in flush_uploads
        atlas
            .get_or_insert_with(key.clone(), &mut build)?
            .expect("tile should be created");
        atlas.remove(&key);
        atlas.before_frame();
        Ok(())
    }

    #[test]
    fn remove_deallocates_tile_space_for_reuse() -> anyhow::Result<()> {
        let (device, queue) = test_device_and_queue()?;
        let atlas = WgpuAtlas::new(device, queue, wgpu::TextureFormat::Bgra8Unorm);

        let small = Size {
            width: DevicePixels(64),
            height: DevicePixels(64),
        };
        let big = Size {
            width: DevicePixels(700),
            height: DevicePixels(700),
        };

        let make_key = |image_id: usize| {
            AtlasKey::Image(RenderImageParams {
                image_id: ImageId(image_id),
                frame_index: 0,
            })
        };
        let insert = |key: AtlasKey, size: Size<DevicePixels>| {
            let byte_count = (size.width.0 as usize) * (size.height.0 as usize) * 4;
            atlas
                .get_or_insert_with(key, &mut || {
                    Ok(Some((size, Cow::Owned(vec![0u8; byte_count]))))
                })
                .expect("allocation should succeed")
                .expect("callback returns Some")
        };

        let keeper_key = make_key(1);
        let big_key_a = make_key(2);
        let big_key_b = make_key(3);

        let keeper_tile = insert(keeper_key, small);
        let tile_a = insert(big_key_a.clone(), big);
        assert_eq!(keeper_tile.texture_id, tile_a.texture_id);

        atlas.remove(&big_key_a);
        let tile_b = insert(big_key_b, big);
        assert_eq!(tile_b.texture_id, keeper_tile.texture_id);
        Ok(())
    }

    #[test]
    fn a_small_picture_does_not_keep_the_texture_of_a_large_one() -> anyhow::Result<()> {
        let (device, queue) = test_device_and_queue()?;
        let atlas = WgpuAtlas::new(device, queue, wgpu::TextureFormat::Bgra8Unorm);
        let insert = |image_id: usize, width: i32, height: i32| {
            let key = AtlasKey::Image(RenderImageParams {
                image_id: ImageId(image_id),
                frame_index: 0,
            });
            let size = Size {
                width: DevicePixels(width),
                height: DevicePixels(height),
            };
            let bytes = vec![0u8; width as usize * height as usize * 4];
            let tile = atlas
                .get_or_insert_with(key.clone(), &mut || {
                    Ok(Some((size, Cow::Owned(bytes.clone()))))
                })
                .expect("allocation should succeed")
                .expect("callback returns Some");
            (key, tile)
        };

        // Only 30 rows, so most of the texture stays free.
        let (large_key, large) = insert(1, 1920, 30);
        let (_, avatar) = insert(2, 64, 64);
        assert_ne!(avatar.texture_id, large.texture_id);
        let (_, emoji) = insert(3, 20, 20);
        assert_eq!(emoji.texture_id, avatar.texture_id);

        atlas.remove(&large_key);
        assert!(atlas.get_texture_info(large.texture_id).is_none());
        Ok(())
    }

    #[test]
    fn reused_texture_id_has_new_generation() -> anyhow::Result<()> {
        let (device, queue) = test_device_and_queue()?;
        let atlas = WgpuAtlas::new(device, queue, wgpu::TextureFormat::Bgra8Unorm);
        let size = Size {
            width: DevicePixels(700),
            height: DevicePixels(700),
        };
        let make_key = |image_id| {
            AtlasKey::Image(RenderImageParams {
                image_id: ImageId(image_id),
                frame_index: 0,
            })
        };
        let insert = |key: AtlasKey| {
            atlas
                .get_or_insert_with(key, &mut || {
                    Ok(Some((
                        size,
                        Cow::Owned(vec![0; size.width.0 as usize * size.height.0 as usize * 4]),
                    )))
                })
                .expect("allocation should succeed")
                .expect("callback returns Some")
        };

        let first_key = make_key(1);
        let first_tile = insert(first_key.clone());
        let first_generation = atlas
            .get_texture_info(first_tile.texture_id)
            .context("first texture should exist")?
            .generation;
        atlas.remove(&first_key);
        assert!(atlas.get_texture_info(first_tile.texture_id).is_none());

        let second_tile = insert(make_key(2));
        let second_generation = atlas
            .get_texture_info(second_tile.texture_id)
            .context("second texture should exist")?
            .generation;

        assert_eq!(second_tile.texture_id, first_tile.texture_id);
        assert_ne!(second_generation, first_generation);
        Ok(())
    }

    #[test]
    fn swizzle_upload_data_preserves_bgra_uploads() {
        let input = vec![0x10, 0x20, 0x30, 0x40];
        assert_eq!(
            swizzle_upload_data(&input, wgpu::TextureFormat::Bgra8Unorm),
            input
        );
    }

    #[test]
    fn swizzle_upload_data_converts_bgra_to_rgba() {
        let input = vec![0x10, 0x20, 0x30, 0x40, 0xAA, 0xBB, 0xCC, 0xDD];
        assert_eq!(
            swizzle_upload_data(&input, wgpu::TextureFormat::Rgba8Unorm),
            vec![0x30, 0x20, 0x10, 0x40, 0xCC, 0xBB, 0xAA, 0xDD]
        );
    }
}
