//! Linux DRM PRIME DMA-BUF surface allocation and Unix `SCM_RIGHTS` file
//! descriptor passing for zero-copy compositor scanout (Pixel 5 Adreno 620 /
//! RK3566 Mali-G52 / mainline DRM/KMS hosts).
//!
//! All `libc` syscalls stay encapsulated inside this engine module so product
//! faces (`crates/diting-browser/src/ui_compositor`) remain 100% safe Rust (R3).

#[cfg(unix)]
use std::io;
#[cfg(unix)]
use std::os::fd::{FromRawFd, OwnedFd, RawFd};

/// Wire-visible DMA-BUF buffer geometry shared with the host compositor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DmaBufInfo {
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    /// DRM FourCC string (`"XR24"` = `DRM_FORMAT_XRGB8888`).
    pub fourcc: &'static str,
    /// DRM format modifier (`0` = `DRM_FORMAT_MOD_LINEAR`).
    pub modifier: u64,
    /// Number of exported buffer slots (1 = single-buffered, 2 = double-buffered).
    pub slots: u8,
}

#[cfg(unix)]
fn zeroed_cmsg_buf(cmsg_space: usize) -> Vec<libc::cmsghdr> {
    let hdr_size = std::mem::size_of::<libc::cmsghdr>().max(1);
    let n_hdrs = cmsg_space.div_ceil(hdr_size).max(1);
    // SAFETY: `libc::cmsghdr` is a plain C POD struct where all-zero bytes are
    // valid, and `Vec<libc::cmsghdr>` guarantees `align_of::<libc::cmsghdr>()`.
    vec![unsafe { std::mem::zeroed::<libc::cmsghdr>() }; n_hdrs]
}

/// Send `payload` together with ancillary file descriptors `fds` over a Unix
/// domain stream socket using `SCM_RIGHTS`.
#[cfg(unix)]
pub fn send_raw_fd_with_fds(sock_fd: RawFd, payload: &[u8], fds: &[RawFd]) -> io::Result<usize> {
    if payload.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "SCM_RIGHTS requires at least 1 payload byte",
        ));
    }
    if fds.len() > 8 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "too many fds for single SCM_RIGHTS message",
        ));
    }
    let mut iov = libc::iovec {
        iov_base: payload.as_ptr() as *mut libc::c_void,
        iov_len: payload.len(),
    };
    let fds_bytes = std::mem::size_of_val(fds);
    let cmsg_space = if fds.is_empty() {
        0usize
    } else {
        // SAFETY: `CMSG_SPACE` is a pure size calculation on integer byte len.
        unsafe { libc::CMSG_SPACE(fds_bytes as libc::c_uint) as usize }
    };
    let mut ctrl = zeroed_cmsg_buf(cmsg_space);
    // SAFETY: zeroed `msghdr` has valid nullable pointers on Unix platforms.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    if !fds.is_empty() {
        msg.msg_control = ctrl.as_mut_ptr().cast::<libc::c_void>();
        msg.msg_controllen = cmsg_space as _;
        // SAFETY: `ctrl` is aligned to `cmsghdr` and holds >= `cmsg_space` bytes.
        unsafe {
            let cmsg = libc::CMSG_FIRSTHDR(&msg);
            if cmsg.is_null() {
                return Err(io::Error::other("CMSG_FIRSTHDR returned null"));
            }
            (*cmsg).cmsg_level = libc::SOL_SOCKET;
            (*cmsg).cmsg_type = libc::SCM_RIGHTS;
            (*cmsg).cmsg_len = libc::CMSG_LEN(fds_bytes as libc::c_uint) as _;
            let data = libc::CMSG_DATA(cmsg);
            std::ptr::copy_nonoverlapping(fds.as_ptr() as *const u8, data, fds_bytes);
        }
    }
    loop {
        // SAFETY: `sock_fd` is an open Unix stream socket and `msg` points to valid stack/vec storage.
        let n = unsafe { libc::sendmsg(sock_fd, &msg, 0) };
        if n >= 0 {
            return Ok(n as usize);
        }
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        return Err(err);
    }
}

/// Receive bytes into `buf` plus up to `max_fds` ancillary file descriptors via
/// `SCM_RIGHTS`. Received fds are marked `FD_CLOEXEC`.
#[cfg(unix)]
pub fn recv_raw_fd_with_fds(
    sock_fd: RawFd,
    buf: &mut [u8],
    max_fds: usize,
) -> io::Result<(usize, Vec<OwnedFd>)> {
    if buf.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "empty receive buffer",
        ));
    }
    if max_fds == 0 || max_fds > 8 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "max_fds must be in 1..=8",
        ));
    }
    let fds_bytes = max_fds * std::mem::size_of::<RawFd>();
    // SAFETY: `CMSG_SPACE` is a pure size calculation.
    let cmsg_space = unsafe { libc::CMSG_SPACE(fds_bytes as libc::c_uint) as usize };
    let mut ctrl = zeroed_cmsg_buf(cmsg_space);
    let mut iov = libc::iovec {
        iov_base: buf.as_mut_ptr() as *mut libc::c_void,
        iov_len: buf.len(),
    };
    // SAFETY: zeroed `msghdr` has valid nullable fields on Unix platforms.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = ctrl.as_mut_ptr().cast::<libc::c_void>();
    msg.msg_controllen = cmsg_space as _;

    #[cfg(any(target_os = "linux", target_os = "android"))]
    let flags = libc::MSG_CMSG_CLOEXEC;
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let flags = 0;

    let n = loop {
        // SAFETY: `sock_fd` is an open Unix stream socket and buffers remain live across `recvmsg`.
        let r = unsafe { libc::recvmsg(sock_fd, &mut msg, flags) };
        if r >= 0 {
            break r as usize;
        }
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        return Err(err);
    };

    let mut received = Vec::new();
    let ctrl_end = (msg.msg_control as usize).saturating_add(msg.msg_controllen as usize);
    // SAFETY: walks kernel-populated ancillary control headers strictly bounded
    // by `msg_controllen` inside `ctrl` (properly aligned for `libc::cmsghdr`).
    unsafe {
        let mut cmsg = libc::CMSG_FIRSTHDR(&msg);
        while !cmsg.is_null() {
            let cmsg_start = cmsg as usize;
            let total_len = (*cmsg).cmsg_len as usize;
            if (*cmsg).cmsg_level == libc::SOL_SOCKET && (*cmsg).cmsg_type == libc::SCM_RIGHTS {
                let data = libc::CMSG_DATA(cmsg);
                let data_start = data as usize;
                // Clamp `cmsg_len` to `ctrl_end`: on BSD/macOS XNU, `MSG_CTRUNC`
                // preserves the untruncated `cmsg_len` even though the kernel
                // only wrote up to `msg_control + msg_controllen`.
                let cmsg_end = cmsg_start.saturating_add(total_len).min(ctrl_end);
                if cmsg_end > data_start {
                    let payload_bytes = cmsg_end - data_start;
                    let fd_count = payload_bytes / std::mem::size_of::<RawFd>();
                    for i in 0..fd_count {
                        let mut raw: RawFd = -1;
                        std::ptr::copy_nonoverlapping(
                            data.add(i * std::mem::size_of::<RawFd>()),
                            (&mut raw as *mut RawFd).cast::<u8>(),
                            std::mem::size_of::<RawFd>(),
                        );
                        if raw >= 0 {
                            #[cfg(not(any(target_os = "linux", target_os = "android")))]
                            {
                                let _ = libc::fcntl(raw, libc::F_SETFD, libc::FD_CLOEXEC);
                            }
                            received.push(OwnedFd::from_raw_fd(raw));
                        }
                    }
                }
            }
            if cmsg_start.saturating_add(total_len) > ctrl_end {
                break;
            }
            cmsg = libc::CMSG_NXTHDR(&msg, cmsg);
        }
    }
    // Check `MSG_CTRUNC` *after* wrapping received raw fds into `OwnedFd` so
    // any partially delivered fds are closed cleanly on drop instead of leaking.
    if (msg.msg_flags & libc::MSG_CTRUNC) != 0 {
        drop(received);
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "ancillary data truncated (MSG_CTRUNC)",
        ));
    }
    Ok((n, received))
}

#[cfg(unix)]
#[cfg_attr(
    not(any(target_os = "linux", target_os = "android", test)),
    allow(dead_code)
)]
pub(crate) fn build_drm_node_candidates(env_override: Option<&str>) -> Vec<String> {
    let mut candidates = Vec::with_capacity(4);
    if let Some(env_node) = env_override {
        let t = env_node.trim();
        if !t.is_empty() {
            candidates.push(t.to_string());
        }
    }
    // `DRM_IOCTL_MODE_CREATE_DUMB` requires a primary KMS node (`card*`);
    // render nodes (`renderD*`) return `EACCES` on mainline Linux drivers and
    // are only tried last as a fallback.
    for path in ["/dev/dri/card0", "/dev/dri/card1", "/dev/dri/renderD128"] {
        if !candidates.iter().any(|c| c == path) {
            candidates.push(path.to_string());
        }
    }
    candidates
}

#[cfg(any(target_os = "linux", target_os = "android"))]
mod linux_prime {
    use super::*;
    use std::fs::{File, OpenOptions};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;

    const DRM_IOCTL_BASE: u32 = b'd' as u32;
    const _IOC_READ: u32 = 2;
    const _IOC_WRITE: u32 = 1;

    const fn iowr_raw<T>(nr: u32) -> u32 {
        ((_IOC_READ | _IOC_WRITE) << 30)
            | ((std::mem::size_of::<T>() as u32) << 16)
            | (DRM_IOCTL_BASE << 8)
            | nr
    }

    const fn iowr<T>(nr: u32) -> libc::Ioctl {
        iowr_raw::<T>(nr) as libc::Ioctl
    }

    const DRM_IOCTL_PRIME_HANDLE_TO_FD: libc::Ioctl = iowr::<DrmPrimeHandle>(0x2d);
    const DRM_IOCTL_MODE_CREATE_DUMB: libc::Ioctl = iowr::<DrmModeCreateDumb>(0xb2);
    const DRM_IOCTL_MODE_MAP_DUMB: libc::Ioctl = iowr::<DrmModeMapDumb>(0xb3);
    const DRM_IOCTL_MODE_DESTROY_DUMB: libc::Ioctl = iowr::<DrmModeDestroyDumb>(0xb4);

    const DRM_CLOEXEC: u32 = libc::O_CLOEXEC as u32;
    const DRM_RDWR: u32 = libc::O_RDWR as u32;

    #[repr(C)]
    #[derive(Default)]
    struct DrmModeCreateDumb {
        height: u32,
        width: u32,
        bpp: u32,
        flags: u32,
        handle: u32,
        pitch: u32,
        size: u64,
    }

    #[repr(C)]
    #[derive(Default)]
    struct DrmModeMapDumb {
        handle: u32,
        pad: u32,
        offset: u64,
    }

    #[repr(C)]
    #[derive(Default)]
    struct DrmModeDestroyDumb {
        handle: u32,
    }

    const _: () = assert!(std::mem::size_of::<DrmModeDestroyDumb>() == 4);
    const _: () = assert!(iowr_raw::<DrmModeDestroyDumb>(0xb4) == 0xC004_64B4);

    #[repr(C)]
    #[derive(Default)]
    struct DrmPrimeHandle {
        handle: u32,
        flags: u32,
        fd: i32,
    }

    struct PrimeSlot {
        handle: u32,
        dmabuf_fd: OwnedFd,
        ptr: *mut u8,
        size: usize,
    }

    // SAFETY: `PrimeSlot` owns its exclusive mmap range and fd; access is serialized via `&mut self`.
    unsafe impl Send for PrimeSlot {}

    /// Linux DRM PRIME linear `XRGB8888` DMA-BUF surface (1 or 2 slots).
    ///
    /// Host compositors (e.g. `baize` DRM/KMS on Pixel 5 / RK3566) receive the
    /// exported `dmabuf` fd(s) over UDS `SCM_RIGHTS` and import them via
    /// `DRM_IOCTL_PRIME_FD_TO_HANDLE` + `drmModeAddFB2` for zero-copy scanout.
    pub struct DmaBufSurface {
        drm_file: File,
        info: DmaBufInfo,
        slots: Vec<PrimeSlot>,
    }

    impl DmaBufSurface {
        pub fn create(width: u32, height: u32, double_buffer: bool) -> io::Result<Self> {
            if width == 0 || height == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "DMA-BUF surface dimensions must be non-zero",
                ));
            }
            let env_node = std::env::var("DITING_DRM_RENDER_NODE").ok();
            let candidates = build_drm_node_candidates(env_node.as_deref());
            let mut last_err = io::Error::new(io::ErrorKind::NotFound, "no DRM node available");
            for path in candidates {
                let drm_file = match OpenOptions::new()
                    .read(true)
                    .write(true)
                    .custom_flags(libc::O_CLOEXEC)
                    .open(&path)
                {
                    Ok(f) => f,
                    Err(e) => {
                        last_err = e;
                        continue;
                    }
                };
                match Self::create_on_node(drm_file, width, height, double_buffer) {
                    Ok(surface) => return Ok(surface),
                    Err(e) => last_err = e,
                }
            }
            Err(last_err)
        }

        fn create_on_node(
            drm_file: File,
            width: u32,
            height: u32,
            double_buffer: bool,
        ) -> io::Result<Self> {
            let drm_fd = drm_file.as_raw_fd();
            let slot_count = if double_buffer { 2usize } else { 1usize };
            let mut slots = Vec::with_capacity(slot_count);
            let mut stride = 0u32;
            let min_row_bytes = width.checked_mul(4).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "DMA-BUF width overflow")
            })?;

            for _ in 0..slot_count {
                let mut create = DrmModeCreateDumb {
                    height,
                    width,
                    bpp: 32,
                    ..Default::default()
                };
                // SAFETY: `drm_fd` is an open DRM device and `create` matches kernel ABI.
                if unsafe { libc::ioctl(drm_fd, DRM_IOCTL_MODE_CREATE_DUMB, &mut create) } != 0 {
                    let err = io::Error::last_os_error();
                    destroy_slots(drm_fd, slots);
                    return Err(err);
                }
                let handle = create.handle;
                let pitch = create.pitch;
                let Ok(size) = usize::try_from(create.size) else {
                    destroy_handle(drm_fd, handle);
                    destroy_slots(drm_fd, slots);
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "DRM dumb buffer size overflows usize",
                    ));
                };
                if size == 0 || pitch < min_row_bytes {
                    destroy_handle(drm_fd, handle);
                    destroy_slots(drm_fd, slots);
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "invalid DRM dumb buffer geometry",
                    ));
                }
                if stride == 0 {
                    stride = pitch;
                } else if stride != pitch {
                    destroy_handle(drm_fd, handle);
                    destroy_slots(drm_fd, slots);
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "inconsistent DRM dumb buffer pitch across slots",
                    ));
                }

                let mut prime = DrmPrimeHandle {
                    handle,
                    flags: DRM_CLOEXEC | DRM_RDWR,
                    fd: -1,
                };
                // SAFETY: exports valid dumb buffer `handle` as a `dmabuf` fd.
                let prime_rc =
                    unsafe { libc::ioctl(drm_fd, DRM_IOCTL_PRIME_HANDLE_TO_FD, &mut prime) };
                if prime_rc != 0 || prime.fd < 0 {
                    let err = if prime_rc != 0 {
                        io::Error::last_os_error()
                    } else {
                        io::Error::new(
                            io::ErrorKind::InvalidData,
                            "DRM_IOCTL_PRIME_HANDLE_TO_FD returned negative fd",
                        )
                    };
                    destroy_handle(drm_fd, handle);
                    destroy_slots(drm_fd, slots);
                    return Err(err);
                }
                // SAFETY: kernel returned a newly owned `CLOEXEC` file descriptor.
                let dmabuf_fd = unsafe { OwnedFd::from_raw_fd(prime.fd) };

                let mut map_req = DrmModeMapDumb {
                    handle,
                    pad: 0,
                    offset: 0,
                };
                // SAFETY: requests mmap offset for valid dumb buffer `handle`.
                if unsafe { libc::ioctl(drm_fd, DRM_IOCTL_MODE_MAP_DUMB, &mut map_req) } != 0 {
                    let err = io::Error::last_os_error();
                    drop(dmabuf_fd);
                    destroy_handle(drm_fd, handle);
                    destroy_slots(drm_fd, slots);
                    return Err(err);
                }
                // SAFETY: `mmap` maps the kernel-allocated dumb buffer of `size` bytes at `map_req.offset`.
                let ptr = unsafe {
                    libc::mmap(
                        std::ptr::null_mut(),
                        size,
                        libc::PROT_READ | libc::PROT_WRITE,
                        libc::MAP_SHARED,
                        drm_fd,
                        map_req.offset as libc::off_t,
                    )
                };
                if ptr == libc::MAP_FAILED {
                    let err = io::Error::last_os_error();
                    drop(dmabuf_fd);
                    destroy_handle(drm_fd, handle);
                    destroy_slots(drm_fd, slots);
                    return Err(err);
                }
                slots.push(PrimeSlot {
                    handle,
                    dmabuf_fd,
                    ptr: ptr.cast::<u8>(),
                    size,
                });
            }

            Ok(Self {
                drm_file,
                info: DmaBufInfo {
                    width,
                    height,
                    stride,
                    fourcc: "XR24",
                    modifier: 0,
                    slots: slots.len() as u8,
                },
                slots,
            })
        }

        pub fn info(&self) -> &DmaBufInfo {
            &self.info
        }

        /// Duplicate each slot's PRIME `dmabuf` fd (`F_DUPFD_CLOEXEC`) so it can
        /// be transferred to the host compositor over UDS `SCM_RIGHTS`.
        pub fn export_fds(&self) -> io::Result<Vec<OwnedFd>> {
            let mut out = Vec::with_capacity(self.slots.len());
            for s in &self.slots {
                // SAFETY: `s.dmabuf_fd` is a valid open fd.
                let dup = unsafe { libc::fcntl(s.dmabuf_fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
                if dup < 0 {
                    return Err(io::Error::last_os_error());
                }
                // SAFETY: `dup` is a freshly duplicated `CLOEXEC` descriptor.
                out.push(unsafe { OwnedFd::from_raw_fd(dup) });
            }
            Ok(out)
        }

        /// Write a packed `XRGB8888` row slice into `slot` at `(x_px, y)`.
        pub fn write_xrgb_row(&mut self, slot: usize, y: u32, x_px: u32, xrgb: &[u8]) {
            let Some(s) = self.slots.get_mut(slot) else {
                return;
            };
            let off = (y as usize)
                .saturating_mul(self.info.stride as usize)
                .saturating_add((x_px as usize).saturating_mul(4));
            if off.saturating_add(xrgb.len()) > s.size {
                return;
            }
            // SAFETY: `[off..off + xrgb.len()]` is strictly within `s.size` of our exclusive mmap.
            unsafe {
                std::ptr::copy_nonoverlapping(xrgb.as_ptr(), s.ptr.add(off), xrgb.len());
            }
        }
    }

    impl Drop for DmaBufSurface {
        fn drop(&mut self) {
            let drm_fd = self.drm_file.as_raw_fd();
            let slots = std::mem::take(&mut self.slots);
            destroy_slots(drm_fd, slots);
        }
    }

    fn destroy_handle(drm_fd: RawFd, handle: u32) {
        let mut req = DrmModeDestroyDumb { handle };
        // SAFETY: destroys an owned dumb buffer handle on `drm_fd`.
        let _ = unsafe { libc::ioctl(drm_fd, DRM_IOCTL_MODE_DESTROY_DUMB, &mut req) };
    }

    fn destroy_slots(drm_fd: RawFd, slots: Vec<PrimeSlot>) {
        for s in slots {
            // SAFETY: unmaps the exact `(ptr, size)` created by `libc::mmap`.
            let _ = unsafe { libc::munmap(s.ptr.cast::<libc::c_void>(), s.size) };
            drop(s.dmabuf_fd);
            destroy_handle(drm_fd, s.handle);
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
pub use linux_prime::DmaBufSurface;

#[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
pub struct DmaBufSurface;

#[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
impl DmaBufSurface {
    pub fn create(_width: u32, _height: u32, _double_buffer: bool) -> io::Result<Self> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "DMA-BUF export requires Linux DRM PRIME (/dev/dri)",
        ))
    }

    pub fn export_fds(&self) -> io::Result<Vec<OwnedFd>> {
        Ok(Vec::new())
    }
}
