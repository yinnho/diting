//! Vulkan external-memory DMA-BUF capability probing for zero-copy Linux /
//! Android DRM/KMS scanout (`VK_KHR_external_memory_fd`,
//! `VK_EXT_external_memory_dma_buf`, `VK_EXT_image_drm_format_modifier`).
//!
//! All `wgpu::hal` / `ash` unsafe FFI stays inside `diting_gpu` so product
//! faces (`diting doctor`, `ui_compositor`) remain 100% safe Rust (R3).

/// Snapshot of the active Vulkan device's DMA-BUF export capabilities,
/// logged at `diting_gpu` init and surfaced in `diting doctor`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VulkanDmaBufCaps {
    /// `VK_KHR_external_memory_fd` is enabled on the Vulkan device.
    pub ext_memory_fd: bool,
    /// `VK_EXT_external_memory_dma_buf` is enabled on the Vulkan device.
    pub ext_dmabuf: bool,
    /// `VK_EXT_image_drm_format_modifier` is enabled on the Vulkan device.
    pub ext_drm_modifier: bool,
    /// Preferred exportable DRM FourCC (`"XR24"` = `B8G8R8A8_UNORM`,
    /// `"AB24"` = `R8G8B8A8_UNORM`, or `"none"`).
    pub drm_format: &'static str,
    /// `VK_IMAGE_TILING_LINEAR` + `DMA_BUF_EXT` reports `EXPORTABLE`.
    pub linear_exportable: bool,
    /// Linear export supports direct `COLOR_ATTACHMENT` rendering (not just transfer).
    pub linear_renderable: bool,
    /// Linear export supports `TRANSFER_DST | TRANSFER_SRC` GPU copies.
    pub linear_transfer_dst: bool,
    /// `VK_EXT_image_drm_format_modifier` explicitly lists `DRM_FORMAT_MOD_LINEAR` (`0`).
    pub linear_modifier_listed: bool,
    /// Export DRM format modifier (`0` = `DRM_FORMAT_MOD_LINEAR`).
    pub modifier: u64,
    /// Hardware linear row pitch (bytes) reported for a 1080px-wide image (`0` if unavailable).
    pub probe_1080_stride: u32,
    /// Up to 8 DRM format modifiers reported for `drm_format` when `ext_drm_modifier` is enabled.
    pub drm_modifiers: Vec<u64>,
}

impl VulkanDmaBufCaps {
    /// Concise single-line summary for startup logs and `diting doctor`.
    pub fn summary(&self) -> String {
        let mut exts = Vec::with_capacity(3);
        if self.ext_memory_fd {
            exts.push("fd");
        }
        if self.ext_dmabuf {
            exts.push("dmabuf");
        }
        if self.ext_drm_modifier {
            exts.push("drm_mod");
        }
        let ext_str = if exts.is_empty() {
            "none".to_string()
        } else {
            exts.join(",")
        };
        let mods_str = if self.drm_modifiers.is_empty() {
            String::new()
        } else {
            let list: Vec<String> = self
                .drm_modifiers
                .iter()
                .map(|m| format!("{m:#x}"))
                .collect();
            format!(" mods=[{}]", list.join(","))
        };
        if self.linear_exportable {
            format!(
                "ready ({} mod={:#x} linear_render={} linear_mod={} stride1080={} ext=[{}]{})",
                self.drm_format,
                self.modifier,
                self.linear_renderable,
                self.linear_modifier_listed,
                self.probe_1080_stride,
                ext_str,
                mods_str
            )
        } else {
            format!(
                "unsupported (ext=[{}] linear_export=false linear_mod={}{})",
                ext_str, self.linear_modifier_listed, mods_str
            )
        }
    }
}

/// Probe Vulkan DMA-BUF export capabilities on `device`. Returns `Some` only
/// when `device` is backed by Vulkan on Linux or Android.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub(crate) fn probe_vulkan_dmabuf_caps(device: &wgpu::Device) -> Option<VulkanDmaBufCaps> {
    linux_vk::probe(device)
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub(crate) fn probe_vulkan_dmabuf_caps(_device: &wgpu::Device) -> Option<VulkanDmaBufCaps> {
    None
}

#[cfg(any(target_os = "linux", target_os = "android"))]
mod linux_vk {
    use std::ffi::CStr;

    use ash::vk;

    use super::VulkanDmaBufCaps;

    const EXT_MEMORY_FD: &CStr = c"VK_KHR_external_memory_fd";
    const EXT_MEMORY_DMABUF: &CStr = c"VK_EXT_external_memory_dma_buf";
    const EXT_IMAGE_DRM_MODIFIER: &CStr = c"VK_EXT_image_drm_format_modifier";
    const DRM_FORMAT_MOD_LINEAR: u64 = 0;

    pub(super) fn probe(device: &wgpu::Device) -> Option<VulkanDmaBufCaps> {
        // SAFETY: read-only HAL inspection; the returned guard keeps the Vulkan
        // device alive for the duration of this scope and we never mutate or
        // destroy any wgpu-owned handle.
        let hal_dev = unsafe { device.as_hal::<wgpu::hal::api::Vulkan>() }?;

        let enabled = hal_dev.enabled_device_extensions();
        let ext_memory_fd = enabled.contains(&EXT_MEMORY_FD);
        let ext_dmabuf = enabled.contains(&EXT_MEMORY_DMABUF);
        let ext_drm_modifier = enabled.contains(&EXT_IMAGE_DRM_MODIFIER);

        let mut caps = VulkanDmaBufCaps {
            ext_memory_fd,
            ext_dmabuf,
            ext_drm_modifier,
            drm_format: "none",
            linear_exportable: false,
            linear_renderable: false,
            linear_transfer_dst: false,
            linear_modifier_listed: false,
            modifier: DRM_FORMAT_MOD_LINEAR,
            probe_1080_stride: 0,
            drm_modifiers: Vec::new(),
        };

        let shared = hal_dev.shared_instance();
        if shared.instance_api_version() < vk::API_VERSION_1_1 {
            return Some(caps);
        }

        let raw_instance = shared.raw_instance();
        let phys_dev = hal_dev.raw_physical_device();
        let raw_dev = hal_dev.raw_device();

        // Prefer XR24 (`B8G8R8A8_UNORM`, matching Linux DRM `XRGB8888` scanout),
        // then AB24 (`R8G8B8A8_UNORM`, matching `TARGET_FORMAT`).
        const CANDIDATES: [(vk::Format, &str); 2] = [
            (vk::Format::B8G8R8A8_UNORM, "XR24"),
            (vk::Format::R8G8B8A8_UNORM, "AB24"),
        ];

        for (vk_fmt, fourcc) in CANDIDATES {
            let (export_render, export_xfer) = if ext_memory_fd && ext_dmabuf {
                let r = check_linear_dmabuf_exportable(
                    raw_instance,
                    phys_dev,
                    vk_fmt,
                    vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC,
                );
                let t = check_linear_dmabuf_exportable(
                    raw_instance,
                    phys_dev,
                    vk_fmt,
                    vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::TRANSFER_SRC,
                );
                (r, t)
            } else {
                (false, false)
            };

            let (mods, linear_listed) = if ext_drm_modifier {
                query_drm_modifiers(raw_instance, phys_dev, vk_fmt)
            } else {
                (Vec::new(), false)
            };

            if export_render || export_xfer {
                caps.drm_format = fourcc;
                caps.linear_exportable = true;
                caps.linear_renderable = export_render;
                caps.linear_transfer_dst = export_xfer;
                caps.linear_modifier_listed = linear_listed;
                caps.drm_modifiers = mods;
                let probe_usage = if export_render {
                    vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC
                } else {
                    vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::TRANSFER_SRC
                };
                caps.probe_1080_stride =
                    probe_linear_row_pitch(raw_dev, vk_fmt, probe_usage, 1080, 2);
                break;
            }

            if caps.drm_modifiers.is_empty() && !mods.is_empty() {
                caps.drm_modifiers = mods;
                caps.linear_modifier_listed = linear_listed;
            }
        }

        Some(caps)
    }

    fn check_linear_dmabuf_exportable(
        instance: &ash::Instance,
        phys_dev: vk::PhysicalDevice,
        format: vk::Format,
        usage: vk::ImageUsageFlags,
    ) -> bool {
        let mut ext_info = vk::PhysicalDeviceExternalImageFormatInfo::default()
            .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
        let fmt_info = vk::PhysicalDeviceImageFormatInfo2::default()
            .format(format)
            .ty(vk::ImageType::TYPE_2D)
            .tiling(vk::ImageTiling::LINEAR)
            .usage(usage)
            .push_next(&mut ext_info);
        let mut ext_props = vk::ExternalImageFormatProperties::default();
        let res = {
            let mut img_props = vk::ImageFormatProperties2::default().push_next(&mut ext_props);
            // SAFETY: Vulkan 1.1+ instance and valid physical device; structs stay
            // live and properly `s_type`-tagged across the synchronous query.
            unsafe {
                instance.get_physical_device_image_format_properties2(
                    phys_dev,
                    &fmt_info,
                    &mut img_props,
                )
            }
        };
        res.is_ok()
            && ext_props
                .external_memory_properties
                .external_memory_features
                .contains(vk::ExternalMemoryFeatureFlags::EXPORTABLE)
    }

    fn query_drm_modifiers(
        instance: &ash::Instance,
        phys_dev: vk::PhysicalDevice,
        format: vk::Format,
    ) -> (Vec<u64>, bool) {
        let mut mod_list = vk::DrmFormatModifierPropertiesListEXT::default();
        {
            let mut fmt_props = vk::FormatProperties2::default().push_next(&mut mod_list);
            // SAFETY: Vulkan 1.1+ instance + `VK_EXT_image_drm_format_modifier`
            // enabled on device; first call queries modifier count.
            unsafe {
                instance.get_physical_device_format_properties2(phys_dev, format, &mut fmt_props);
            }
        }
        let count = (mod_list.drm_format_modifier_count as usize).min(64);
        if count == 0 {
            return (Vec::new(), false);
        }
        let mut props = vec![vk::DrmFormatModifierPropertiesEXT::default(); count];
        {
            let mut mod_list2 = vk::DrmFormatModifierPropertiesListEXT::default()
                .drm_format_modifier_properties(&mut props);
            let mut fmt_props = vk::FormatProperties2::default().push_next(&mut mod_list2);
            // SAFETY: `props` has `count` elements and outlives `fmt_props`.
            unsafe {
                instance.get_physical_device_format_properties2(phys_dev, format, &mut fmt_props);
            }
        }
        let mut linear_listed = false;
        let mut mods = Vec::new();
        for p in &props {
            if p.drm_format_modifier == DRM_FORMAT_MOD_LINEAR {
                linear_listed = true;
            }
            if mods.len() < 8 && !mods.contains(&p.drm_format_modifier) {
                mods.push(p.drm_format_modifier);
            }
        }
        (mods, linear_listed)
    }

    fn probe_linear_row_pitch(
        device: &ash::Device,
        format: vk::Format,
        usage: vk::ImageUsageFlags,
        width: u32,
        height: u32,
    ) -> u32 {
        let mut ext_img = vk::ExternalMemoryImageCreateInfo::default()
            .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
        let create_info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(format)
            .extent(vk::Extent3D {
                width,
                height,
                depth: 1,
            })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::LINEAR)
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED)
            .push_next(&mut ext_img);
        // SAFETY: creates a temporary unbound linear VkImage strictly to query
        // its driver-aligned row pitch, then immediately destroys it.
        let Ok(image) = (unsafe { device.create_image(&create_info, None) }) else {
            return 0;
        };
        let sub = vk::ImageSubresource::default()
            .aspect_mask(vk::ImageAspectFlags::COLOR)
            .mip_level(0)
            .array_layer(0);
        // SAFETY: `image` is a valid linear VkImage created above.
        let layout = unsafe { device.get_image_subresource_layout(image, sub) };
        // SAFETY: `image` is owned exclusively by this probe and never bound/submitted.
        unsafe { device.destroy_image(image, None) };
        u32::try_from(layout.row_pitch).unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_formats_ready_and_unsupported_states() {
        let ready = VulkanDmaBufCaps {
            ext_memory_fd: true,
            ext_dmabuf: true,
            ext_drm_modifier: true,
            drm_format: "XR24",
            linear_exportable: true,
            linear_renderable: true,
            linear_transfer_dst: true,
            linear_modifier_listed: true,
            modifier: 0,
            probe_1080_stride: 4352,
            drm_modifiers: vec![0, 0x0500_0000_0000_0001],
        };
        let s = ready.summary();
        assert!(
            s.starts_with("ready (XR24 mod=0x0 linear_render=true"),
            "{s}"
        );
        assert!(s.contains("stride1080=4352"), "{s}");
        assert!(s.contains("ext=[fd,dmabuf,drm_mod]"), "{s}");
        assert!(s.contains("mods=[0x0,0x500000000000001]"), "{s}");

        let unsupported = VulkanDmaBufCaps {
            ext_memory_fd: true,
            ext_dmabuf: false,
            ext_drm_modifier: false,
            drm_format: "none",
            linear_exportable: false,
            linear_renderable: false,
            linear_transfer_dst: false,
            linear_modifier_listed: false,
            modifier: 0,
            probe_1080_stride: 0,
            drm_modifiers: Vec::new(),
        };
        let u = unsupported.summary();
        assert_eq!(
            u,
            "unsupported (ext=[fd] linear_export=false linear_mod=false)"
        );
    }
}
