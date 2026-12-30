//! Zero-copy Vulkan → DMA-BUF swapchain allocation and GPU-side present blits
//! (`VK_KHR_external_memory_fd` + `VK_EXT_external_memory_dma_buf`).
//!
//! Each swapchain owns 1 or 2 linear `VkImage` slots wrapped into first-class
//! `wgpu::Texture`s via `wgpu::Device::create_texture_from_hal` with dedicated
//! exportable `VkDeviceMemory`. Exporting their kernel `dmabuf` fds over UDS
//! `SCM_RIGHTS` lets DRM/KMS hosts (e.g. Pixel 5 Mesa Freedreno Turnip KGSL +
//! `baize` `aginx-term`) scan out straight from GPU memory with zero CPU
//! readback, zero RGBA→XRGB CPU loop, and zero SHM/dumb-buffer copies.

#[cfg(unix)]
use std::io;
#[cfg(unix)]
use std::os::fd::OwnedFd;
#[cfg(any(target_os = "linux", target_os = "android"))]
use std::sync::atomic::{AtomicU64, Ordering};

use crate::context::GpuRenderer;
#[cfg(unix)]
use crate::dmabuf::DmaBufInfo;
use crate::surface::GpuSurfaceId;

#[cfg(any(target_os = "linux", target_os = "android"))]
static NEXT_VK_DMABUF_ID: AtomicU64 = AtomicU64::new(1);

/// Opaque handle to a zero-copy Vulkan DMA-BUF swapchain owned by a compositor
/// session. Call [`crate::vk_dmabuf_destroy`] on drop.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct VkDmaBufId(u64);

impl VkDmaBufId {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn alloc() -> Self {
        Self(NEXT_VK_DMABUF_ID.fetch_add(1, Ordering::Relaxed))
    }

    pub fn raw(self) -> u64 {
        self.0
    }
}

/// Encode a fullscreen GPU blit from an `Rgba8Unorm` source texture into a
/// `Bgra8Unorm` destination view (`XRGB8888`, opaque `X = 0xFF`).
#[cfg(any(target_os = "linux", target_os = "android", test))]
pub(crate) fn encode_rgba_to_bgra_blit(
    renderer: &GpuRenderer,
    encoder: &mut wgpu::CommandEncoder,
    src_tex: &wgpu::Texture,
    dst_view: &wgpu::TextureView,
) {
    let src_view = src_tex.create_view(&wgpu::TextureViewDescriptor::default());
    let bg = renderer
        .device
        .create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("diting_gpu.present_blit_bg"),
            layout: &renderer.tex_sample_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&src_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&renderer.nearest_sampler),
                },
            ],
        });
    let mut rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("diting_gpu.present_blit_pass"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: dst_view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::DontCare(unsafe { wgpu::LoadOpDontCare::enabled() }),
                store: wgpu::StoreOp::Store,
            },
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    });
    rpass.set_pipeline(&renderer.bgra_blit_pipeline);
    rpass.set_bind_group(0, &bg, &[]);
    rpass.draw(0..3, 0..1);
}

#[cfg(any(target_os = "linux", target_os = "android"))]
mod linux_export {
    use std::ffi::CStr;
    use std::os::fd::FromRawFd;

    use ash::vk;
    use rustc_hash::FxHashMap;

    use super::*;

    const MAX_SWAPCHAINS: usize = 8;
    const EXT_QUEUE_FAMILY_FOREIGN: &CStr = c"VK_EXT_queue_family_foreign";

    struct ExportSlot {
        texture: wgpu::Texture,
        raw_image: vk::Image,
        view: Option<wgpu::TextureView>,
        /// True once this slot has been transitioned to `VK_IMAGE_LAYOUT_GENERAL`
        /// and ownership-released to `FOREIGN_EXT`/`EXTERNAL` for DRM/KMS scanout.
        released_to_foreign: bool,
    }

    struct VkDmaBufSwapchain {
        width: u32,
        height: u32,
        format: wgpu::TextureFormat,
        linear_renderable: bool,
        graphics_queue_family: u32,
        external_queue_family: u32,
        bound_surface: Option<GpuSurfaceId>,
        slots: Vec<ExportSlot>,
        /// Optimal-tiling `Bgra8Unorm` staging texture used when the driver
        /// supports linear `TRANSFER_DST` export but not direct linear
        /// `COLOR_ATTACHMENT` rendering.
        bgra_staging: Option<(wgpu::Texture, wgpu::TextureView)>,
    }

    pub(crate) struct VkDmaBufPool {
        entries: FxHashMap<VkDmaBufId, VkDmaBufSwapchain>,
    }

    impl VkDmaBufPool {
        pub(crate) fn new() -> Self {
            Self {
                entries: FxHashMap::default(),
            }
        }

        pub(crate) fn remove(&mut self, id: VkDmaBufId) -> Option<GpuSurfaceId> {
            self.entries.remove(&id).and_then(|s| s.bound_surface)
        }

        pub(crate) fn is_surface_bound(&self, surface_id: GpuSurfaceId) -> bool {
            self.entries
                .values()
                .any(|s| s.bound_surface == Some(surface_id))
        }

        fn get(&self, id: VkDmaBufId) -> Option<&VkDmaBufSwapchain> {
            self.entries.get(&id)
        }

        fn get_mut(&mut self, id: VkDmaBufId) -> Option<&mut VkDmaBufSwapchain> {
            self.entries.get_mut(&id)
        }
    }

    pub(crate) fn create_swapchain(
        renderer: &mut GpuRenderer,
        width: u32,
        height: u32,
        double_buffer: bool,
    ) -> io::Result<(VkDmaBufId, DmaBufInfo, Vec<OwnedFd>)> {
        let caps = renderer.info.dmabuf.as_ref().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::Unsupported,
                "active GPU backend is not Vulkan",
            )
        })?;
        if !caps.linear_exportable || !caps.ext_memory_fd || !caps.ext_dmabuf {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!(
                    "Vulkan linear DMA-BUF export unsupported ({})",
                    caps.summary()
                ),
            ));
        }
        let max_dim = renderer.device.limits().max_texture_dimension_2d;
        if width == 0 || height == 0 || width > max_dim || height > max_dim {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Vulkan DMA-BUF surface dimensions out of range",
            ));
        }
        if renderer.vk_dmabufs.entries.len() >= MAX_SWAPCHAINS {
            return Err(io::Error::new(
                io::ErrorKind::OutOfMemory,
                "too many active Vulkan DMA-BUF swapchains",
            ));
        }

        let (vk_fmt, wgpu_fmt, fourcc) = match caps.drm_format {
            "XR24" => (
                vk::Format::B8G8R8A8_UNORM,
                wgpu::TextureFormat::Bgra8Unorm,
                "XR24",
            ),
            "AB24" => (
                vk::Format::R8G8B8A8_UNORM,
                wgpu::TextureFormat::Rgba8Unorm,
                "AB24",
            ),
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "no exportable Vulkan DMA-BUF format",
                ));
            }
        };

        // Direct linear COLOR_ATTACHMENT rendering is used for XR24 when
        // supported; otherwise use TRANSFER_DST linear export (+ optimal BGRA
        // staging for XR24, or direct copy for AB24).
        let use_linear_render =
            wgpu_fmt == wgpu::TextureFormat::Bgra8Unorm && caps.linear_renderable;
        if !use_linear_render && !caps.linear_transfer_dst {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Vulkan linear DMA-BUF lacks TRANSFER_DST capability",
            ));
        }

        let (graphics_queue_family, external_queue_family) = {
            // SAFETY: read-only HAL inspection on the active Vulkan device.
            let hal_dev = unsafe { renderer.device.as_hal::<wgpu::hal::api::Vulkan>() }
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::Unsupported, "Vulkan HAL device unavailable")
                })?;
            let qf = hal_dev.queue_family_index();
            let ext_qf = if hal_dev
                .enabled_device_extensions()
                .contains(&EXT_QUEUE_FAMILY_FOREIGN)
            {
                vk::QUEUE_FAMILY_FOREIGN_EXT
            } else {
                vk::QUEUE_FAMILY_EXTERNAL
            };
            (qf, ext_qf)
        };

        let slot_count = if double_buffer { 2usize } else { 1usize };
        let mut slots = Vec::with_capacity(slot_count);
        let mut fds = Vec::with_capacity(slot_count);
        let mut stride = 0u32;

        for _ in 0..slot_count {
            let (tex, raw_image, fd, row_pitch) = allocate_export_slot(
                &renderer.device,
                width,
                height,
                vk_fmt,
                wgpu_fmt,
                use_linear_render,
            )?;
            if stride == 0 {
                stride = row_pitch;
            } else if stride != row_pitch {
                return Err(io::Error::other(
                    "inconsistent Vulkan DMA-BUF row pitch across slots",
                ));
            }
            let view =
                use_linear_render.then(|| tex.create_view(&wgpu::TextureViewDescriptor::default()));
            slots.push(ExportSlot {
                texture: tex,
                raw_image,
                view,
                released_to_foreign: false,
            });
            fds.push(fd);
        }

        let bgra_staging = if wgpu_fmt == wgpu::TextureFormat::Bgra8Unorm && !use_linear_render {
            let st_tex = renderer.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("diting_gpu.vk_dmabuf_bgra_staging"),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Bgra8Unorm,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
                texture_binding_view_dimension: None,
            });
            let st_view = st_tex.create_view(&wgpu::TextureViewDescriptor::default());
            Some((st_tex, st_view))
        } else {
            None
        };

        let id = VkDmaBufId::alloc();
        renderer.vk_dmabufs.entries.insert(
            id,
            VkDmaBufSwapchain {
                width,
                height,
                format: wgpu_fmt,
                linear_renderable: use_linear_render,
                graphics_queue_family,
                external_queue_family,
                bound_surface: None,
                slots,
                bgra_staging,
            },
        );
        let info = DmaBufInfo {
            width,
            height,
            stride,
            fourcc,
            modifier: 0, // DRM_FORMAT_MOD_LINEAR
            slots: slot_count as u8,
        };
        Ok((id, info, fds))
    }

    fn allocate_export_slot(
        device: &wgpu::Device,
        width: u32,
        height: u32,
        vk_fmt: vk::Format,
        wgpu_fmt: wgpu::TextureFormat,
        use_linear_render: bool,
    ) -> io::Result<(wgpu::Texture, vk::Image, OwnedFd, u32)> {
        let vk_usage = if use_linear_render {
            vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC
        } else {
            vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::TRANSFER_SRC
        };
        let (hal_uses, wgpu_usages) = if use_linear_render {
            (
                wgpu::TextureUses::COLOR_TARGET | wgpu::TextureUses::COPY_SRC,
                wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            )
        } else {
            (
                wgpu::TextureUses::COPY_DST | wgpu::TextureUses::COPY_SRC,
                wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
            )
        };
        let extent = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let hal_desc = wgpu::hal::TextureDescriptor {
            label: Some("diting_gpu.vk_dmabuf_slot"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu_fmt,
            usage: hal_uses,
            memory_flags: wgpu::hal::MemoryFlags::empty(),
            texture_binding_view_dimension: None,
            view_formats: Vec::new(),
        };

        // Scope `hal_dev` tightly so its device guard is dropped before calling
        // `device.create_texture_from_hal`.
        let (hal_tex, raw_image, dmabuf_fd, row_pitch) = {
            // SAFETY: inspects the active Vulkan HAL device; raw handles remain
            // valid for the duration of the guard and exported resources are
            // transferred to `TextureMemory::Dedicated` or cleaned up on error.
            let hal_dev =
                unsafe { device.as_hal::<wgpu::hal::api::Vulkan>() }.ok_or_else(|| {
                    io::Error::new(io::ErrorKind::Unsupported, "Vulkan HAL device unavailable")
                })?;
            let raw_instance = hal_dev.shared_instance().raw_instance();
            let phys_dev = hal_dev.raw_physical_device();
            let raw_dev = hal_dev.raw_device();

            let mut ext_img = vk::ExternalMemoryImageCreateInfo::default()
                .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
            let img_info = vk::ImageCreateInfo::default()
                .image_type(vk::ImageType::TYPE_2D)
                .format(vk_fmt)
                .extent(vk::Extent3D {
                    width,
                    height,
                    depth: 1,
                })
                .mip_levels(1)
                .array_layers(1)
                .samples(vk::SampleCountFlags::TYPE_1)
                .tiling(vk::ImageTiling::LINEAR)
                .usage(vk_usage)
                .sharing_mode(vk::SharingMode::EXCLUSIVE)
                .initial_layout(vk::ImageLayout::UNDEFINED)
                .push_next(&mut ext_img);

            // SAFETY: valid device and properly `s_type`-tagged create info.
            let image = unsafe { raw_dev.create_image(&img_info, None) }
                .map_err(|e| io::Error::other(format!("vkCreateImage(DMA_BUF) failed: {e}")))?;

            let sub = vk::ImageSubresource::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR)
                .mip_level(0)
                .array_layer(0);
            // SAFETY: `image` is a valid linear VkImage created above.
            let layout = unsafe { raw_dev.get_image_subresource_layout(image, sub) };
            let row_pitch = match u32::try_from(layout.row_pitch) {
                Ok(p) if p >= width.saturating_mul(4) && layout.offset == 0 => p,
                _ => {
                    // SAFETY: destroys newly created unbound image on validation failure.
                    unsafe { raw_dev.destroy_image(image, None) };
                    return Err(io::Error::other(format!(
                        "unsupported Vulkan linear layout (offset={}, row_pitch={})",
                        layout.offset, layout.row_pitch
                    )));
                }
            };

            // SAFETY: valid unbound image on `raw_dev`.
            let req = unsafe { raw_dev.get_image_memory_requirements(image) };
            // SAFETY: valid physical device on `raw_instance`.
            let mem_props = unsafe { raw_instance.get_physical_device_memory_properties(phys_dev) };
            let mem_type_idx =
                pick_memory_type(&mem_props, req.memory_type_bits).ok_or_else(|| {
                    // SAFETY: cleans up image when no memory type matches.
                    unsafe { raw_dev.destroy_image(image, None) };
                    io::Error::other("no compatible Vulkan memory type for DMA-BUF export")
                })?;

            let mut export_info = vk::ExportMemoryAllocateInfo::default()
                .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
            let mut dedicated_info = vk::MemoryDedicatedAllocateInfo::default().image(image);
            let alloc_info = vk::MemoryAllocateInfo::default()
                .allocation_size(req.size)
                .memory_type_index(mem_type_idx)
                .push_next(&mut export_info)
                .push_next(&mut dedicated_info);

            // SAFETY: valid allocation info matching image memory requirements.
            let memory = match unsafe { raw_dev.allocate_memory(&alloc_info, None) } {
                Ok(m) => m,
                Err(e) => {
                    // SAFETY: destroys unbound image on allocation failure.
                    unsafe { raw_dev.destroy_image(image, None) };
                    return Err(io::Error::other(format!(
                        "vkAllocateMemory(DMA_BUF) failed: {e}"
                    )));
                }
            };

            // SAFETY: `memory` was dedicated-allocated for `image` with sufficient size.
            if let Err(e) = unsafe { raw_dev.bind_image_memory(image, memory, 0) } {
                // SAFETY: frees newly allocated memory and destroys image on bind failure.
                unsafe {
                    raw_dev.free_memory(memory, None);
                    raw_dev.destroy_image(image, None);
                }
                return Err(io::Error::other(format!(
                    "vkBindImageMemory(DMA_BUF) failed: {e}"
                )));
            }

            let ext_fd_dev = ash::khr::external_memory_fd::Device::new(raw_instance, raw_dev);
            let get_fd_info = vk::MemoryGetFdInfoKHR::default()
                .memory(memory)
                .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
            // SAFETY: `memory` was allocated with `ExportMemoryAllocateInfo(DMA_BUF_EXT)`.
            let raw_fd = match unsafe { ext_fd_dev.get_memory_fd(&get_fd_info) } {
                Ok(fd) if fd >= 0 => fd,
                Ok(_) => {
                    // SAFETY: destroys image and memory on invalid fd.
                    unsafe {
                        raw_dev.destroy_image(image, None);
                        raw_dev.free_memory(memory, None);
                    }
                    return Err(io::Error::other("vkGetMemoryFdKHR returned negative fd"));
                }
                Err(e) => {
                    // SAFETY: destroys image and memory on export error.
                    unsafe {
                        raw_dev.destroy_image(image, None);
                        raw_dev.free_memory(memory, None);
                    }
                    return Err(io::Error::other(format!(
                        "vkGetMemoryFdKHR(DMA_BUF) failed: {e}"
                    )));
                }
            };
            // SAFETY: marks newly exported kernel fd `FD_CLOEXEC` and transfers ownership.
            let dmabuf_fd = unsafe {
                let _ = libc::fcntl(raw_fd, libc::F_SETFD, libc::FD_CLOEXEC);
                OwnedFd::from_raw_fd(raw_fd)
            };

            // SAFETY: transfers ownership of both `image` and dedicated `memory`
            // to `wgpu-hal` (`TextureMemory::Dedicated` destroys both on drop).
            let hal_tex = unsafe {
                hal_dev.texture_from_raw(
                    image,
                    &hal_desc,
                    None,
                    wgpu::hal::vulkan::TextureMemory::Dedicated(memory),
                )
            };
            (hal_tex, image, dmabuf_fd, row_pitch)
        };

        let wgpu_desc = wgpu::TextureDescriptor {
            label: Some("diting_gpu.vk_dmabuf_slot"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu_fmt,
            usage: wgpu_usages,
            view_formats: &[],
            texture_binding_view_dimension: None,
        };
        // SAFETY: `hal_tex` matches `wgpu_desc` and starts in `VK_IMAGE_LAYOUT_UNDEFINED`
        // (`TextureUses::UNINITIALIZED`), owned exclusively by the returned `wgpu::Texture`.
        let wgpu_tex = unsafe {
            device.create_texture_from_hal::<wgpu::hal::api::Vulkan>(
                hal_tex,
                &wgpu_desc,
                wgpu::TextureUses::UNINITIALIZED,
                false,
            )
        };
        Ok((wgpu_tex, raw_image, dmabuf_fd, row_pitch))
    }

    fn pick_memory_type(props: &vk::PhysicalDeviceMemoryProperties, type_bits: u32) -> Option<u32> {
        let types = props.memory_types_as_slice();
        // Prefer DEVICE_LOCAL (zero-copy VRAM / unified Adreno KGSL memory).
        for (idx, ty) in types.iter().enumerate() {
            if (type_bits & (1u32 << idx)) != 0
                && ty
                    .property_flags
                    .contains(vk::MemoryPropertyFlags::DEVICE_LOCAL)
            {
                return Some(idx as u32);
            }
        }
        // Fallback to any memory type accepted by the driver.
        for idx in 0..types.len() {
            if (type_bits & (1u32 << idx)) != 0 {
                return Some(idx as u32);
            }
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    fn record_vk_image_barrier(
        device: &wgpu::Device,
        label: &'static str,
        image: vk::Image,
        src_stage: vk::PipelineStageFlags,
        dst_stage: vk::PipelineStageFlags,
        src_access: vk::AccessFlags,
        dst_access: vk::AccessFlags,
        old_layout: vk::ImageLayout,
        new_layout: vk::ImageLayout,
        src_queue_family: u32,
        dst_queue_family: u32,
    ) -> Option<wgpu::CommandBuffer> {
        let mut enc =
            device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some(label) });
        let recorded = {
            // SAFETY: read-only HAL handle lookup; raw Vulkan device and command
            // buffer handles remain owned by `wgpu` and are never destroyed here.
            let hal_dev = unsafe { device.as_hal::<wgpu::hal::api::Vulkan>() }?;
            let raw_dev = hal_dev.raw_device();
            let barrier = vk::ImageMemoryBarrier::default()
                .src_access_mask(src_access)
                .dst_access_mask(dst_access)
                .old_layout(old_layout)
                .new_layout(new_layout)
                .src_queue_family_index(src_queue_family)
                .dst_queue_family_index(dst_queue_family)
                .image(image)
                .subresource_range(
                    vk::ImageSubresourceRange::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .base_mip_level(0)
                        .level_count(1)
                        .base_array_layer(0)
                        .layer_count(1),
                );
            // SAFETY: `enc` is freshly created (never used with wgpu encoding API)
            // and `raw_handle()` is in the recording state; `enc.finish()` closes it.
            unsafe {
                enc.as_hal_mut::<wgpu::hal::api::Vulkan, _, _>(|hal_enc| {
                    let Some(hal_enc) = hal_enc else {
                        return false;
                    };
                    // SAFETY: `hal_enc.raw_handle()` is an open Vulkan command
                    // buffer owned by `enc`, and `barrier` targets a live
                    // `VkImage` on `raw_dev`.
                    unsafe {
                        raw_dev.cmd_pipeline_barrier(
                            hal_enc.raw_handle(),
                            src_stage,
                            dst_stage,
                            vk::DependencyFlags::empty(),
                            &[],
                            &[],
                            &[barrier],
                        );
                    }
                    true
                })
            }
        };
        recorded.then(|| enc.finish())
    }

    pub(crate) fn present_surface(
        renderer: &mut GpuRenderer,
        vk_id: VkDmaBufId,
        surface_id: GpuSurfaceId,
        slot_idx: usize,
    ) -> bool {
        let Some(swap) = renderer.vk_dmabufs.get(vk_id) else {
            return false;
        };
        let Some(slot) = swap.slots.get(slot_idx) else {
            return false;
        };
        let Some(surf) = renderer.surfaces.get(surface_id) else {
            return false;
        };
        if !surf.initialized || surf.width != swap.width || surf.height != swap.height {
            return false;
        }
        let raw_image = slot.raw_image;
        let needs_acquire = slot.released_to_foreign;
        let graphics_qf = swap.graphics_queue_family;
        let external_qf = swap.external_queue_family;
        // Match the exact layout `wgpu-hal`'s Vulkan tracker assigns to
        // `slot.texture` during this pass (`COLOR_TARGET` -> `COLOR_ATTACHMENT_OPTIMAL`,
        // `COPY_DST` -> `TRANSFER_DST_OPTIMAL`) so acquire/release barriers stay
        // 100% consistent with `wgpu-core`'s internal resource tracker.
        let (wgpu_layout, pass_stage, pass_access) = match swap.format {
            wgpu::TextureFormat::Bgra8Unorm if swap.linear_renderable => (
                vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
            ),
            wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm => (
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                vk::PipelineStageFlags::TRANSFER,
                vk::AccessFlags::TRANSFER_WRITE,
            ),
            _ => return false,
        };

        let extent = wgpu::Extent3d {
            width: swap.width,
            height: swap.height,
            depth_or_array_layers: 1,
        };
        let mut encoder = renderer
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("diting_gpu.vk_dmabuf_present"),
            });
        match swap.format {
            wgpu::TextureFormat::Bgra8Unorm => {
                if swap.linear_renderable {
                    let Some(ref dst_view) = slot.view else {
                        return false;
                    };
                    encode_rgba_to_bgra_blit(renderer, &mut encoder, &surf.texture, dst_view);
                } else {
                    let Some((ref st_tex, ref st_view)) = swap.bgra_staging else {
                        return false;
                    };
                    encode_rgba_to_bgra_blit(renderer, &mut encoder, &surf.texture, st_view);
                    encoder.copy_texture_to_texture(
                        wgpu::TexelCopyTextureInfo {
                            texture: st_tex,
                            mip_level: 0,
                            origin: wgpu::Origin3d::ZERO,
                            aspect: wgpu::TextureAspect::All,
                        },
                        wgpu::TexelCopyTextureInfo {
                            texture: &slot.texture,
                            mip_level: 0,
                            origin: wgpu::Origin3d::ZERO,
                            aspect: wgpu::TextureAspect::All,
                        },
                        extent,
                    );
                }
            }
            wgpu::TextureFormat::Rgba8Unorm => {
                encoder.copy_texture_to_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: &surf.texture,
                        mip_level: 0,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    wgpu::TexelCopyTextureInfo {
                        texture: &slot.texture,
                        mip_level: 0,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    extent,
                );
            }
            _ => return false,
        }
        let blit_cmd = encoder.finish();

        // If this slot was previously released to `FOREIGN_EXT`/`EXTERNAL`,
        // acquire ownership back into the graphics queue family and transition
        // `GENERAL` -> `wgpu_layout` before `blit_cmd` executes so `wgpu-core`'s
        // tracked layout matches the true `VkImage` layout.
        let acquire_cmd = if needs_acquire {
            let Some(cmd) = record_vk_image_barrier(
                &renderer.device,
                "diting_gpu.vk_dmabuf_acquire",
                raw_image,
                vk::PipelineStageFlags::TOP_OF_PIPE,
                pass_stage,
                vk::AccessFlags::empty(),
                pass_access,
                vk::ImageLayout::GENERAL,
                wgpu_layout,
                external_qf,
                graphics_qf,
            ) else {
                return false;
            };
            Some(cmd)
        } else {
            None
        };

        // Transition `wgpu_layout` -> `VK_IMAGE_LAYOUT_GENERAL` and release
        // queue-family ownership to `FOREIGN_EXT`/`EXTERNAL` so DRM/KMS scanout
        // observes flushed linear writes with zero tile/cache hazards.
        let Some(release_cmd) = record_vk_image_barrier(
            &renderer.device,
            "diting_gpu.vk_dmabuf_release",
            raw_image,
            pass_stage,
            vk::PipelineStageFlags::BOTTOM_OF_PIPE,
            pass_access,
            vk::AccessFlags::empty(),
            wgpu_layout,
            vk::ImageLayout::GENERAL,
            graphics_qf,
            external_qf,
        ) else {
            return false;
        };

        let mut cmds = Vec::with_capacity(3);
        if let Some(acq) = acquire_cmd {
            cmds.push(acq);
        }
        cmds.push(blit_cmd);
        cmds.push(release_cmd);
        renderer.queue.submit(cmds);

        let prev_surface = if let Some(swap_mut) = renderer.vk_dmabufs.get_mut(vk_id) {
            if let Some(slot_mut) = swap_mut.slots.get_mut(slot_idx) {
                slot_mut.released_to_foreign = true;
            }
            swap_mut.bound_surface.replace(surface_id)
        } else {
            None
        };
        if prev_surface != Some(surface_id) {
            if let Some(old_sid) = prev_surface
                && !renderer.vk_dmabufs.is_surface_bound(old_sid)
            {
                renderer.surfaces.unpin(old_sid);
            }
            renderer.surfaces.pin(surface_id);
        }

        // Wait for GPU completion so linear DMA-BUF writes and the release
        // barrier are globally visible to the DRM/KMS scanout engine before
        // `frame_ready` crosses UDS.
        renderer
            .device
            .poll(wgpu::PollType::wait_indefinitely())
            .is_ok()
    }

    pub(crate) fn upload_subrects_and_present(
        renderer: &mut GpuRenderer,
        vk_id: VkDmaBufId,
        surface_id: GpuSurfaceId,
        slot_idx: usize,
        rects: &[(u32, u32, u32, u32, &[u8])],
    ) -> bool {
        let Some((width, height)) = renderer.vk_dmabufs.get(vk_id).map(|s| (s.width, s.height))
        else {
            return false;
        };
        // Validate every non-empty in-bounds rect before mutating VRAM, and
        // determine whether this upload overwrites the entire surface.
        let mut covers_full = false;
        for &(x, y, w, h, rgba) in rects {
            if w == 0 || h == 0 || x.saturating_add(w) > width || y.saturating_add(h) > height {
                continue;
            }
            let Some(need_bytes) = (w as usize)
                .checked_mul(h as usize)
                .and_then(|px| px.checked_mul(4))
            else {
                return false;
            };
            if rgba.len() < need_bytes {
                return false;
            }
            if x == 0 && y == 0 && w == width && h == height {
                covers_full = true;
            }
        }

        // Never synthesize or mark an uninitialized/evicted/resized surface as
        // initialized for a *partial* subrect upload (which would scan out
        // uninitialized black pixels). Return `false` so the compositor forces
        // a clean full-frame repaint. Full-frame uploads (`covers_full`) may
        // allocate and initialize every pixel of `surface_id`.
        if covers_full {
            if renderer
                .surfaces
                .ensure(&renderer.device, surface_id, width, height)
                .is_none()
            {
                return false;
            }
        } else {
            let Some(surf) = renderer.surfaces.get(surface_id) else {
                return false;
            };
            if !surf.initialized || surf.width != width || surf.height != height {
                return false;
            }
        }

        let Some(surf) = renderer.surfaces.get(surface_id) else {
            return false;
        };
        for &(x, y, w, h, rgba) in rects {
            if w == 0 || h == 0 || x.saturating_add(w) > width || y.saturating_add(h) > height {
                continue;
            }
            let Some(need_bytes) = (w as usize)
                .checked_mul(h as usize)
                .and_then(|px| px.checked_mul(4))
            else {
                return false;
            };
            let Some(bpr) = w.checked_mul(4) else {
                return false;
            };
            renderer.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &surf.texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d { x, y, z: 0 },
                    aspect: wgpu::TextureAspect::All,
                },
                &rgba[..need_bytes],
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(bpr),
                    rows_per_image: Some(h),
                },
                wgpu::Extent3d {
                    width: w,
                    height: h,
                    depth_or_array_layers: 1,
                },
            );
        }
        renderer.surfaces.mark_initialized(surface_id);
        present_surface(renderer, vk_id, surface_id, slot_idx)
    }

    pub(crate) fn scroll_shift_upload_and_present(
        renderer: &mut GpuRenderer,
        vk_id: VkDmaBufId,
        surface_id: GpuSurfaceId,
        slot_idx: usize,
        shift_x: i32,
        shift_y: i32,
        strips: &[(u32, u32, u32, u32, &[u8])],
    ) -> bool {
        let Some((width, height)) = renderer.vk_dmabufs.get(vk_id).map(|s| (s.width, s.height))
        else {
            return false;
        };
        let surf_ready = renderer
            .surfaces
            .get(surface_id)
            .is_some_and(|s| s.initialized && s.width == width && s.height == height);
        if !surf_ready {
            return false;
        }
        // Shift surviving pixels via `color_tex` scratch, matching `render_surface_scroll_shift`.
        let dx_abs = shift_x.unsigned_abs();
        let dy_abs = shift_y.unsigned_abs();
        if dx_abs < width && dy_abs < height {
            let copy_w = width - dx_abs;
            let copy_h = height - dy_abs;
            let (src_x, dst_x) = if shift_x >= 0 {
                (0u32, dx_abs)
            } else {
                (dx_abs, 0u32)
            };
            let (src_y, dst_y) = if shift_y >= 0 {
                (0u32, dy_abs)
            } else {
                (dy_abs, 0u32)
            };
            if renderer
                .targets
                .ensure_color(
                    &renderer.device,
                    &renderer.tex_sample_bgl,
                    &renderer.linear_sampler,
                    copy_w,
                    copy_h,
                )
                .is_none()
            {
                return false;
            }
            let Some((color_tex, _)) = renderer.targets.color_tex_and_view() else {
                return false;
            };
            let Some(surf) = renderer.surfaces.get(surface_id) else {
                return false;
            };
            let mut encoder =
                renderer
                    .device
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                        label: Some("diting_gpu.vk_dmabuf_scroll_shift"),
                    });
            let copy_ext = wgpu::Extent3d {
                width: copy_w,
                height: copy_h,
                depth_or_array_layers: 1,
            };
            encoder.copy_texture_to_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &surf.texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d {
                        x: src_x,
                        y: src_y,
                        z: 0,
                    },
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::TexelCopyTextureInfo {
                    texture: color_tex,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                copy_ext,
            );
            encoder.copy_texture_to_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: color_tex,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::TexelCopyTextureInfo {
                    texture: &surf.texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d {
                        x: dst_x,
                        y: dst_y,
                        z: 0,
                    },
                    aspect: wgpu::TextureAspect::All,
                },
                copy_ext,
            );
            renderer.queue.submit(Some(encoder.finish()));
        }
        upload_subrects_and_present(renderer, vk_id, surface_id, slot_idx, strips)
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
mod linux_export {
    use super::*;

    pub(crate) struct VkDmaBufPool;

    impl VkDmaBufPool {
        pub(crate) fn new() -> Self {
            Self
        }

        pub(crate) fn remove(&mut self, _id: VkDmaBufId) -> Option<GpuSurfaceId> {
            None
        }

        pub(crate) fn is_surface_bound(&self, _surface_id: GpuSurfaceId) -> bool {
            false
        }
    }

    #[cfg(unix)]
    pub(crate) fn create_swapchain(
        _renderer: &mut GpuRenderer,
        _width: u32,
        _height: u32,
        _double_buffer: bool,
    ) -> io::Result<(VkDmaBufId, DmaBufInfo, Vec<OwnedFd>)> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Vulkan DMA-BUF export is only supported on Linux / Android",
        ))
    }

    pub(crate) fn present_surface(
        _renderer: &mut GpuRenderer,
        _vk_id: VkDmaBufId,
        _surface_id: GpuSurfaceId,
        _slot_idx: usize,
    ) -> bool {
        false
    }

    pub(crate) fn upload_subrects_and_present(
        _renderer: &mut GpuRenderer,
        _vk_id: VkDmaBufId,
        _surface_id: GpuSurfaceId,
        _slot_idx: usize,
        _rects: &[(u32, u32, u32, u32, &[u8])],
    ) -> bool {
        false
    }

    pub(crate) fn scroll_shift_upload_and_present(
        _renderer: &mut GpuRenderer,
        _vk_id: VkDmaBufId,
        _surface_id: GpuSurfaceId,
        _slot_idx: usize,
        _shift_x: i32,
        _shift_y: i32,
        _strips: &[(u32, u32, u32, u32, &[u8])],
    ) -> bool {
        false
    }
}

#[cfg(unix)]
pub(crate) use linux_export::create_swapchain;
pub(crate) use linux_export::{
    VkDmaBufPool, present_surface, scroll_shift_upload_and_present, upload_subrects_and_present,
};
