//! Zero-copy Linux DMA-BUF NV12 import into Vulkan (`wgpu_hal::api::Vulkan`).
//!
//! Imports VA-API exported DRM PRIME surfaces (`VK_FORMAT_G8_B8R8_2PLANE_420_UNORM` with
//! `VK_IMAGE_TILING_DRM_FORMAT_MODIFIER_EXT`) directly as `wgpu::Texture`s so [`YuvConverter`]
//! can sample Y (`Plane0`, `R8Unorm`) and UV (`Plane1`, `Rg8Unorm`) straight from GPU VRAM into
//! the GPUI atlas tile without any CPU readback or re-upload (#704).

use std::collections::HashMap;
use std::ffi::CStr;
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd};
use std::sync::Arc;

use anyhow::{Context as _, Result, bail};
use ash::vk;
use gpui::{DmaBufImage, YuvColorSpace};

/// Environment killswitch: `CALLING_DMABUF_VIDEO=0` disables zero-copy DMA-BUF Vulkan import
/// and falls back to the CPU-copy YUV GPU upload path.
pub const DMABUF_VIDEO_ENV: &str = "CALLING_DMABUF_VIDEO";

pub fn dmabuf_video_enabled_by_env() -> bool {
    std::env::var(DMABUF_VIDEO_ENV).as_deref() != Ok("0")
        && std::env::var(crate::yuv_upload::GPU_VIDEO_ENV).as_deref() != Ok("0")
}

const REQUIRED_DMABUF_EXTENSIONS: [&CStr; 3] = [
    ash::khr::external_memory_fd::NAME,
    ash::ext::external_memory_dma_buf::NAME,
    ash::ext::image_drm_format_modifier::NAME,
];

/// Attempts to open a Vulkan `wgpu::Device` with DMA-BUF external memory and DRM format modifier
/// extensions enabled in addition to wgpu's own extensions.
///
/// Returns `Ok(Some((device, queue)))` when the Vulkan physical device supports all required
/// extensions and `TEXTURE_FORMAT_NV12`, or `Ok(None)` when the caller should fall back to
/// standard `adapter.request_device(...)`.
pub(crate) fn try_open_dmabuf_vulkan_device(
    adapter: &wgpu::Adapter,
    base_features: wgpu::Features,
    required_limits: &wgpu::Limits,
) -> Option<(wgpu::Device, wgpu::Queue)> {
    if !dmabuf_video_enabled_by_env() {
        return None;
    }
    let info = adapter.get_info();
    if info.backend != wgpu::Backend::Vulkan || info.device_type == wgpu::DeviceType::Cpu {
        return None;
    }
    if !adapter
        .features()
        .contains(wgpu::Features::TEXTURE_FORMAT_NV12)
    {
        return None;
    }

    let required_features = base_features | wgpu::Features::TEXTURE_FORMAT_NV12;
    let memory_hints = wgpu::MemoryHints::MemoryUsage;

    let open_device = unsafe {
        adapter.as_hal::<wgpu::hal::api::Vulkan>().and_then(|hal_adapter| {
            let shared_instance = hal_adapter.shared_instance();
            let instance_api = shared_instance.instance_api_version();
            if instance_api < vk::API_VERSION_1_1 {
                log::info!(
                    "Vulkan instance API version < 1.1 on {:?}; using YUV upload path",
                    info.name
                );
                return None;
            }
            let instance = shared_instance.raw_instance();
            let phd = hal_adapter.raw_physical_device();
            let phd_api = instance.get_physical_device_properties(phd).api_version;
            let effective_api = instance_api.min(phd_api);
            if effective_api < vk::API_VERSION_1_1 {
                log::info!(
                    "Vulkan physical device {:?} API version < 1.1; using YUV upload path",
                    info.name
                );
                return None;
            }
            let avail = instance
                .enumerate_device_extension_properties(phd)
                .ok()?;
            let needs_image_format_list = effective_api < vk::API_VERSION_1_2;
            let has_ext = |needed: &CStr| {
                avail
                    .iter()
                    .any(|prop| CStr::from_ptr(prop.extension_name.as_ptr()) == needed)
            };
            let has_all = REQUIRED_DMABUF_EXTENSIONS.iter().all(|needed| has_ext(needed))
                && (!needs_image_format_list || has_ext(ash::khr::image_format_list::NAME));
            if !has_all {
                log::info!(
                    "Vulkan adapter {:?} lacks DMA-BUF import extensions; using YUV upload path",
                    info.name
                );
                return None;
            }

            let callback: Box<wgpu::hal::vulkan::CreateDeviceCallback<'_>> =
                Box::new(move |args| {
                    for ext in REQUIRED_DMABUF_EXTENSIONS {
                        if !args.extensions.contains(&ext) {
                            args.extensions.push(ext);
                        }
                    }
                    if needs_image_format_list
                        && !args.extensions.contains(&ash::khr::image_format_list::NAME)
                    {
                        args.extensions.push(ash::khr::image_format_list::NAME);
                    }
                });

            match hal_adapter.open_with_callback(
                required_features,
                required_limits,
                &memory_hints,
                Some(callback),
            ) {
                Ok(open) => Some(open),
                Err(error) => {
                    log::warn!(
                        "Failed to open Vulkan device with DMA-BUF extensions on {:?}: {error}; falling back",
                        info.name
                    );
                    None
                }
            }
        })
    }?;

    let desc = wgpu::DeviceDescriptor {
        label: Some("gpui_device"),
        required_features,
        required_limits: required_limits.clone(),
        memory_hints,
        trace: wgpu::Trace::Off,
        experimental_features: wgpu::ExperimentalFeatures::disabled(),
    };

    match unsafe { adapter.create_device_from_hal(open_device, &desc) } {
        Ok((device, queue)) => {
            log::info!(
                "Enabled Vulkan DMA-BUF import on {:?} (NV12 + DRM format modifiers)",
                info.name
            );
            Some((device, queue))
        }
        Err(error) => {
            log::warn!(
                "create_device_from_hal failed for DMA-BUF Vulkan device on {:?}: {error}; falling back",
                info.name
            );
            None
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct ModifierCaps {
    disjoint: bool,
    max_width: u32,
    max_height: u32,
    disjoint_max_width: u32,
    disjoint_max_height: u32,
}

/// Returns true only for uncompressed DRM format modifiers that are safe to transition from
/// `VK_IMAGE_LAYOUT_UNDEFINED` to `SHADER_READ_ONLY_OPTIMAL` (wgpu-core's `create_texture_from_hal`
/// starts imported textures in `UNINITIALIZED`). Excludes auxiliary-plane AND plane-less
/// compressed modifiers (e.g. Intel Xe2 FlatCCS `LNL_CCS`/`BMG_CCS`, AMD GFX9-12 DCC, NVIDIA
/// compressed block-linear) whose metadata could be discarded by an `UNDEFINED` transition.
fn is_uncompressed_dmabuf_modifier(modifier: u64) -> bool {
    const DRM_FORMAT_MOD_LINEAR: u64 = 0;
    const VENDOR_INTEL: u8 = 0x01;
    const VENDOR_AMD: u8 = 0x02;
    const VENDOR_NVIDIA: u8 = 0x03;

    if modifier == DRM_FORMAT_MOD_LINEAR {
        return true;
    }
    let vendor = (modifier >> 56) as u8;
    let value = modifier & 0x00ff_ffff_ffff_ffff;
    match vendor {
        // Intel: allow only uncompressed tiling modes (X, Y, Yf, Tile4); reject all CCS/FlatCCS.
        VENDOR_INTEL => matches!(value, 1 | 2 | 3 | 9),
        // AMD: reject any modifier with AMD_FMT_MOD_DCC (bit 13) set (GFX9-GFX12).
        VENDOR_AMD => ((modifier >> 13) & 1) == 0,
        // NVIDIA: allow block-linear only when compression field `c` (bits 25:23) is 0.
        VENDOR_NVIDIA => (value & 0x10) != 0 && ((modifier >> 23) & 0x7) == 0,
        // Unknown vendors: require linear (already matched above) so hidden compression is never
        // imported via UNDEFINED.
        _ => false,
    }
}

/// Cached per-device Vulkan DMA-BUF importer for 2-plane NV12 surfaces.
pub(crate) struct DmaBufImporter {
    nv12_modifiers: HashMap<u64, ModifierCaps>,
}

/// Imported Vulkan NV12 DMA-BUF ready to bind into [`crate::yuv_upload::YuvConverter`].
///
/// Dropping `_texture` schedules destruction of the underlying `VkImage`, `VkDeviceMemory`, and
/// upstream VA-API `AVFrame` lifetime token via wgpu's submission completion tracking.
pub(crate) struct ImportedDmaBuf {
    pub _texture: wgpu::Texture,
    pub y_view: wgpu::TextureView,
    pub uv_view: wgpu::TextureView,
    pub surface_width: u32,
    pub surface_height: u32,
    pub src_width: u32,
    pub src_height: u32,
    pub color_space: YuvColorSpace,
    pub flip_horizontal: bool,
}

impl DmaBufImporter {
    /// Probes the Vulkan physical device for 2-plane NV12 DRM format modifiers that support
    /// `SAMPLED_IMAGE`. Returns `None` if DMA-BUF extensions are not enabled on `device`.
    pub(crate) fn new(device: &wgpu::Device) -> Option<Self> {
        if !dmabuf_video_enabled_by_env()
            || !device
                .features()
                .contains(wgpu::Features::TEXTURE_FORMAT_NV12)
        {
            return None;
        }

        let modifiers = unsafe {
            device.as_hal::<wgpu::hal::api::Vulkan>().and_then(|hal_dev| {
                let shared_instance = hal_dev.shared_instance();
                let instance_api = shared_instance.instance_api_version();
                if instance_api < vk::API_VERSION_1_1 {
                    return None;
                }
                let instance = shared_instance.raw_instance();
                let phd = hal_dev.raw_physical_device();
                let phd_api = instance.get_physical_device_properties(phd).api_version;
                let effective_api = instance_api.min(phd_api);
                if effective_api < vk::API_VERSION_1_1 {
                    return None;
                }
                let enabled = hal_dev.enabled_device_extensions();
                if !REQUIRED_DMABUF_EXTENSIONS
                    .iter()
                    .all(|ext| enabled.contains(ext))
                {
                    return None;
                }
                if effective_api < vk::API_VERSION_1_2
                    && !enabled.contains(&ash::khr::image_format_list::NAME)
                {
                    return None;
                }
                Some(query_nv12_sampled_modifiers(instance, phd))
            })
        }?;

        if modifiers.is_empty() {
            log::info!("Vulkan driver reports no 2-plane sampled NV12 DRM format modifiers");
            return None;
        }

        log::info!(
            "Vulkan DMA-BUF NV12 importer ready ({} supported 2-plane modifiers)",
            modifiers.len()
        );
        Some(Self {
            nv12_modifiers: modifiers,
        })
    }

    pub(crate) fn supports(
        &self,
        modifier: u64,
        num_objects: usize,
        surface_width: u32,
        surface_height: u32,
    ) -> bool {
        match self.nv12_modifiers.get(&modifier) {
            Some(caps) if num_objects == 1 => {
                surface_width <= caps.max_width && surface_height <= caps.max_height
            }
            Some(caps) if num_objects == 2 && caps.disjoint => {
                surface_width <= caps.disjoint_max_width
                    && surface_height <= caps.disjoint_max_height
            }
            _ => false,
        }
    }

    /// Imports `dmabuf` into a `wgpu::Texture` backed by the DMA-BUF's GPU memory.
    ///
    /// Borrows `dmabuf.0.backing` (duplicating each fd for Vulkan and cloning the lifetime guard),
    /// so the same `RenderImage` can be imported into multiple windows' atlases and retains its
    /// CPU fallback if import fails.
    pub(crate) fn import(
        &self,
        device: &wgpu::Device,
        dmabuf: &DmaBufImage,
    ) -> Result<ImportedDmaBuf> {
        let p = &dmabuf.0;
        let num_objects = p.backing.objects.len();
        if !self.supports(p.drm_modifier, num_objects, p.surface_width, p.surface_height) {
            bail!(
                "unsupported NV12 DRM modifier 0x{:x} ({}x{}, objects={})",
                p.drm_modifier,
                p.surface_width,
                p.surface_height,
                num_objects
            );
        }

        unsafe {
            let hal_dev = device
                .as_hal::<wgpu::hal::api::Vulkan>()
                .context("wgpu device is not Vulkan")?;
            import_nv12_vulkan(device, &hal_dev, p)
        }
    }
}

unsafe fn query_dmabuf_image_format_support(
    instance: &ash::Instance,
    phd: vk::PhysicalDevice,
    modifier: u64,
    disjoint: bool,
) -> Option<(u32, u32)> {
    let mut flags = vk::ImageCreateFlags::MUTABLE_FORMAT | vk::ImageCreateFlags::EXTENDED_USAGE;
    if disjoint {
        flags |= vk::ImageCreateFlags::DISJOINT;
    }
    let mut ext_info = vk::PhysicalDeviceExternalImageFormatInfo::default()
        .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
    let mut mod_info = vk::PhysicalDeviceImageDrmFormatModifierInfoEXT::default()
        .drm_format_modifier(modifier)
        .sharing_mode(vk::SharingMode::EXCLUSIVE);
    let format_info = vk::PhysicalDeviceImageFormatInfo2::default()
        .format(vk::Format::G8_B8R8_2PLANE_420_UNORM)
        .ty(vk::ImageType::TYPE_2D)
        .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
        .usage(vk::ImageUsageFlags::SAMPLED)
        .flags(flags)
        .push_next(&mut ext_info)
        .push_next(&mut mod_info);

    let mut ext_props = vk::ExternalImageFormatProperties::default();
    let mut image_props = vk::ImageFormatProperties2::default().push_next(&mut ext_props);
    unsafe {
        instance
            .get_physical_device_image_format_properties2(phd, &format_info, &mut image_props)
            .ok()?;
    }
    let max_extent = image_props.image_format_properties.max_extent;
    let ext = ext_props.external_memory_properties;
    if !ext
        .external_memory_features
        .contains(vk::ExternalMemoryFeatureFlags::IMPORTABLE)
        || !ext
            .compatible_handle_types
            .contains(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT)
    {
        return None;
    }
    // VUID-VkMemoryDedicatedAllocateInfo-image-01797 forbids dedicated allocation on DISJOINT
    // images, so reject disjoint import if the driver requires DEDICATED_ONLY.
    if disjoint
        && ext
            .external_memory_features
            .contains(vk::ExternalMemoryFeatureFlags::DEDICATED_ONLY)
    {
        return None;
    }
    Some((max_extent.width, max_extent.height))
}

unsafe fn query_nv12_sampled_modifiers(
    instance: &ash::Instance,
    phd: vk::PhysicalDevice,
) -> HashMap<u64, ModifierCaps> {
    let mut list = vk::DrmFormatModifierPropertiesListEXT::default();
    let mut props = vk::FormatProperties2::default().push_next(&mut list);
    unsafe {
        instance.get_physical_device_format_properties2(
            phd,
            vk::Format::G8_B8R8_2PLANE_420_UNORM,
            &mut props,
        );
    }
    let count = list.drm_format_modifier_count as usize;
    if count == 0 {
        return HashMap::new();
    }
    let mut entries = vec![vk::DrmFormatModifierPropertiesEXT::default(); count];
    let mut list =
        vk::DrmFormatModifierPropertiesListEXT::default().drm_format_modifier_properties(&mut entries);
    let mut props = vk::FormatProperties2::default().push_next(&mut list);
    unsafe {
        instance.get_physical_device_format_properties2(
            phd,
            vk::Format::G8_B8R8_2PLANE_420_UNORM,
            &mut props,
        );
    }

    let required_features = vk::FormatFeatureFlags::SAMPLED_IMAGE
        | vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR;
    let mut supported = HashMap::new();
    for entry in entries {
        // Require exactly 2 planes, uncompressed modifier (safe across UNDEFINED ->
        // SHADER_READ_ONLY_OPTIMAL), linear filtering, and explicit DMA_BUF_EXT import support via
        // vkGetPhysicalDeviceImageFormatProperties2 (VUID-VkImageCreateInfo-pNext-00990).
        if entry.drm_format_modifier_plane_count != 2
            || !is_uncompressed_dmabuf_modifier(entry.drm_format_modifier)
            || !entry
                .drm_format_modifier_tiling_features
                .contains(required_features)
        {
            continue;
        }
        let Some((max_width, max_height)) = (unsafe {
            query_dmabuf_image_format_support(instance, phd, entry.drm_format_modifier, false)
        }) else {
            continue;
        };
        let disjoint_extent = if entry
            .drm_format_modifier_tiling_features
            .contains(vk::FormatFeatureFlags::DISJOINT)
        {
            unsafe {
                query_dmabuf_image_format_support(instance, phd, entry.drm_format_modifier, true)
            }
        } else {
            None
        };
        supported.insert(
            entry.drm_format_modifier,
            ModifierCaps {
                disjoint: disjoint_extent.is_some(),
                max_width,
                max_height,
                disjoint_max_width: disjoint_extent.map_or(0, |(w, _)| w),
                disjoint_max_height: disjoint_extent.map_or(0, |(_, h)| h),
            },
        );
    }
    supported
}

unsafe fn import_nv12_vulkan(
    device: &wgpu::Device,
    hal_dev: &wgpu::hal::vulkan::Device,
    p: &gpui::DmaBufPlanes,
) -> Result<ImportedDmaBuf> {
    let backing = &p.backing;
    let raw_instance = hal_dev.shared_instance().raw_instance();
    let raw_device = hal_dev.raw_device();
    let phd = hal_dev.raw_physical_device();
    let ext_mem_fd = ash::khr::external_memory_fd::Device::new(raw_instance, raw_device);

    let disjoint = backing.objects.len() == 2;
    let plane_layouts = [
        vk::SubresourceLayout {
            offset: u64::from(p.planes[0].offset),
            size: 0,
            row_pitch: u64::from(p.planes[0].stride),
            array_pitch: 0,
            depth_pitch: 0,
        },
        vk::SubresourceLayout {
            offset: u64::from(p.planes[1].offset),
            size: 0,
            row_pitch: u64::from(p.planes[1].stride),
            array_pitch: 0,
            depth_pitch: 0,
        },
    ];

    let mut modifier_info = vk::ImageDrmFormatModifierExplicitCreateInfoEXT::default()
        .drm_format_modifier(p.drm_modifier)
        .plane_layouts(&plane_layouts);
    let mut external_info = vk::ExternalMemoryImageCreateInfo::default()
        .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);

    let mut flags = vk::ImageCreateFlags::MUTABLE_FORMAT | vk::ImageCreateFlags::EXTENDED_USAGE;
    if disjoint {
        flags |= vk::ImageCreateFlags::DISJOINT;
    }

    let image_info = vk::ImageCreateInfo::default()
        .flags(flags)
        .image_type(vk::ImageType::TYPE_2D)
        .format(vk::Format::G8_B8R8_2PLANE_420_UNORM)
        .extent(vk::Extent3D {
            width: p.surface_width,
            height: p.surface_height,
            depth: 1,
        })
        .mip_levels(1)
        .array_layers(1)
        .samples(vk::SampleCountFlags::TYPE_1)
        .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
        .usage(vk::ImageUsageFlags::SAMPLED)
        .sharing_mode(vk::SharingMode::EXCLUSIVE)
        .initial_layout(vk::ImageLayout::UNDEFINED)
        .push_next(&mut external_info)
        .push_next(&mut modifier_info);

    let vk_image = unsafe { raw_device.create_image(&image_info, None) }
        .context("vkCreateImage(DRM_FORMAT_MODIFIER_EXT) failed")?;

    let mut memories: Vec<vk::DeviceMemory> = Vec::with_capacity(backing.objects.len());

    let bind_result: Result<()> = (|| {
        if !disjoint {
            let obj = backing
                .objects
                .first()
                .context("missing DMA-BUF object 0")?;
            let req_info = vk::ImageMemoryRequirementsInfo2::default().image(vk_image);
            let mut mem_reqs = vk::MemoryRequirements2::default();
            unsafe {
                raw_device.get_image_memory_requirements2(&req_info, &mut mem_reqs);
            }
            let reqs = mem_reqs.memory_requirements;
            if reqs.size > u64::from(obj.size) {
                bail!(
                    "Vulkan image memory requirement ({}) exceeds DMA-BUF size ({})",
                    reqs.size,
                    obj.size
                );
            }
            let mem = unsafe {
                import_dmabuf_fd_memory(
                    raw_instance,
                    raw_device,
                    &ext_mem_fd,
                    phd,
                    &obj.fd,
                    reqs,
                    Some(vk_image),
                )?
            };
            memories.push(mem);
            unsafe {
                raw_device
                    .bind_image_memory(vk_image, mem, 0)
                    .context("vkBindImageMemory failed")?;
            }
        } else {
            let aspects = [
                vk::ImageAspectFlags::MEMORY_PLANE_0_EXT,
                vk::ImageAspectFlags::MEMORY_PLANE_1_EXT,
            ];
            for (plane_idx, aspect) in aspects.into_iter().enumerate() {
                let obj_idx = p.planes[plane_idx].object_index as usize;
                let obj = backing
                    .objects
                    .get(obj_idx)
                    .with_context(|| format!("invalid DMA-BUF object index {obj_idx}"))?;
                let mut plane_req_info =
                    vk::ImagePlaneMemoryRequirementsInfo::default().plane_aspect(aspect);
                let req_info = vk::ImageMemoryRequirementsInfo2::default()
                    .image(vk_image)
                    .push_next(&mut plane_req_info);
                let mut mem_reqs = vk::MemoryRequirements2::default();
                unsafe {
                    raw_device.get_image_memory_requirements2(&req_info, &mut mem_reqs);
                }
                let reqs = mem_reqs.memory_requirements;
                if reqs.size > u64::from(obj.size) {
                    bail!(
                        "Vulkan plane {plane_idx} memory requirement ({}) exceeds DMA-BUF size ({})",
                        reqs.size,
                        obj.size
                    );
                }
                // VUID-VkMemoryDedicatedAllocateInfo-image-01797 forbids dedicated allocation
                // when VK_IMAGE_CREATE_DISJOINT_BIT is set.
                let mem = unsafe {
                    import_dmabuf_fd_memory(
                        raw_instance,
                        raw_device,
                        &ext_mem_fd,
                        phd,
                        &obj.fd,
                        reqs,
                        None,
                    )?
                };
                memories.push(mem);
            }
            let mut plane0_info = vk::BindImagePlaneMemoryInfo::default()
                .plane_aspect(vk::ImageAspectFlags::MEMORY_PLANE_0_EXT);
            let mut plane1_info = vk::BindImagePlaneMemoryInfo::default()
                .plane_aspect(vk::ImageAspectFlags::MEMORY_PLANE_1_EXT);
            let bind_infos = [
                vk::BindImageMemoryInfo::default()
                    .image(vk_image)
                    .memory(memories[0])
                    .memory_offset(0)
                    .push_next(&mut plane0_info),
                vk::BindImageMemoryInfo::default()
                    .image(vk_image)
                    .memory(memories[1])
                    .memory_offset(0)
                    .push_next(&mut plane1_info),
            ];
            unsafe {
                raw_device
                    .bind_image_memory2(&bind_infos)
                    .context("vkBindImageMemory2 failed")?;
            }
        }
        Ok(())
    })();

    if let Err(err) = bind_result {
        unsafe {
            raw_device.destroy_image(vk_image, None);
            for mem in memories {
                raw_device.free_memory(mem, None);
            }
        }
        return Err(err);
    }

    let extent = wgpu::Extent3d {
        width: p.surface_width,
        height: p.surface_height,
        depth_or_array_layers: 1,
    };
    let hal_desc = wgpu::hal::TextureDescriptor {
        label: Some("dmabuf_nv12"),
        size: extent,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::NV12,
        usage: wgpu::wgt::TextureUses::RESOURCE,
        memory_flags: wgpu::hal::MemoryFlags::empty(),
        view_formats: Vec::new(),
    };

    let held_lifetime = Arc::clone(&backing.lifetime);
    let drop_device = raw_device.clone();
    let drop_callback: wgpu::hal::DropCallback = Box::new(move || {
        unsafe {
            drop_device.destroy_image(vk_image, None);
            for mem in memories {
                drop_device.free_memory(mem, None);
            }
        }
        // Keep the upstream VA-API surface (AVFrame) alive until after VkImage and
        // VkDeviceMemory are destroyed (after the GPU submission finishes).
        drop(held_lifetime);
    });

    let hal_texture = unsafe {
        hal_dev.texture_from_raw(
            vk_image,
            &hal_desc,
            Some(drop_callback),
            wgpu::hal::vulkan::TextureMemory::External,
        )
    };

    let wgpu_desc = wgpu::TextureDescriptor {
        label: Some("dmabuf_nv12"),
        size: extent,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::NV12,
        usage: wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    };
    let texture = unsafe {
        device.create_texture_from_hal::<wgpu::hal::api::Vulkan>(hal_texture, &wgpu_desc)
    };
    let y_view = texture.create_view(&wgpu::TextureViewDescriptor {
        label: Some("dmabuf_nv12_y"),
        format: Some(wgpu::TextureFormat::R8Unorm),
        dimension: Some(wgpu::TextureViewDimension::D2),
        aspect: wgpu::TextureAspect::Plane0,
        ..Default::default()
    });
    let uv_view = texture.create_view(&wgpu::TextureViewDescriptor {
        label: Some("dmabuf_nv12_uv"),
        format: Some(wgpu::TextureFormat::Rg8Unorm),
        dimension: Some(wgpu::TextureViewDimension::D2),
        aspect: wgpu::TextureAspect::Plane1,
        ..Default::default()
    });

    Ok(ImportedDmaBuf {
        _texture: texture,
        y_view,
        uv_view,
        surface_width: p.surface_width,
        surface_height: p.surface_height,
        src_width: p.src_width,
        src_height: p.src_height,
        color_space: p.color_space,
        flip_horizontal: p.flip_horizontal,
    })
}

unsafe fn import_dmabuf_fd_memory(
    raw_instance: &ash::Instance,
    raw_device: &ash::Device,
    ext_mem_fd: &ash::khr::external_memory_fd::Device,
    phd: vk::PhysicalDevice,
    fd: &OwnedFd,
    reqs: vk::MemoryRequirements,
    dedicated_image: Option<vk::Image>,
) -> Result<vk::DeviceMemory> {
    let mut fd_props = vk::MemoryFdPropertiesKHR::default();
    unsafe {
        ext_mem_fd
            .get_memory_fd_properties(
                vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT,
                fd.as_raw_fd(),
                &mut fd_props,
            )
            .context("vkGetMemoryFdPropertiesKHR failed")?;
    }
    let valid_bits = reqs.memory_type_bits & fd_props.memory_type_bits;
    let mem_props = unsafe { raw_instance.get_physical_device_memory_properties(phd) };
    let memory_type_index = (0..mem_props.memory_type_count)
        .find(|i| (valid_bits & (1u32 << i)) != 0)
        .context("no compatible Vulkan memory type for DMA-BUF fd")?;

    // Vulkan takes ownership of the fd only if vkAllocateMemory succeeds.
    let dup_fd = fd.try_clone().context("failed to dup DMA-BUF fd")?;
    let raw_fd = dup_fd.into_raw_fd();

    let mut import_info = vk::ImportMemoryFdInfoKHR::default()
        .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT)
        .fd(raw_fd);
    let mut dedicated_info = dedicated_image
        .map(|img| vk::MemoryDedicatedAllocateInfo::default().image(img));
    let mut alloc_info = vk::MemoryAllocateInfo::default()
        .allocation_size(reqs.size)
        .memory_type_index(memory_type_index)
        .push_next(&mut import_info);
    if let Some(ref mut dedicated) = dedicated_info {
        alloc_info = alloc_info.push_next(dedicated);
    }

    match unsafe { raw_device.allocate_memory(&alloc_info, None) } {
        Ok(mem) => Ok(mem),
        Err(err) => {
            // Reclaim and close the dup'd fd because Vulkan did not take ownership on failure.
            drop(unsafe { OwnedFd::from_raw_fd(raw_fd) });
            Err(anyhow::anyhow!("vkAllocateMemory(DMA-BUF) failed: {err}"))
        }
    }
}
