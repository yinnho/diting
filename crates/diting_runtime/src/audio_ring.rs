//! Low-latency Web Audio host output channel (`memfd_spsc` + `audio_block` fallback)
//! matching Baize `WEB-AUDIO-CONTRACT.md` §1–§2.1 and `aginx-term/src/web_audio.rs`.
//!
//! All Unix OS syscalls (`memfd_create`, `ftruncate`, `mmap`, `munmap`, `fcntl`,
//! `sendmsg`/`recvmsg` `SCM_RIGHTS`) are encapsulated strictly inside this engine
//! crate so product faces (`diting-browser/src/ui_compositor`) stay 100% safe (R3).
//!
//! Standard wire format:
//! - Sample rate: `48_000 Hz`
//! - Sample layout: interleaved stereo `f32le` (`2` channels, `[-1.0, 1.0]`)
//! - Block size: `20 ms` = `960` stereo frames = `1_920` `f32` samples = `7_680` bytes
//! - Ring capacity: `4_096` `f32` samples (`2_048` stereo frames ≈ `42.67 ms`)

use std::cell::RefCell;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

/// Standard host audio sample rate (48 kHz — Pixel 5 Q6DSP & macOS CoreAudio native).
pub const WEB_AUDIO_SAMPLE_RATE: u32 = 48_000;
/// Standard host audio channel count (interleaved stereo L, R).
pub const WEB_AUDIO_CHANNELS: u16 = 2;
/// Fixed block duration in stereo frames (20 ms @ 48 kHz).
pub const WEB_AUDIO_BLOCK_FRAMES: u32 = 960;
/// Fixed block size in `f32` samples (`960 * 2 = 1920`).
pub const WEB_AUDIO_BLOCK_SAMPLES: usize =
    (WEB_AUDIO_BLOCK_FRAMES as usize) * (WEB_AUDIO_CHANNELS as usize);
/// Fixed block size in bytes (`1920 * 4 = 7680`).
pub const WEB_AUDIO_BLOCK_BYTES: usize = WEB_AUDIO_BLOCK_SAMPLES * std::mem::size_of::<f32>();
/// Power-of-two SPSC ring buffer capacity in `f32` samples (`4096` = 42.67 ms).
pub const RING_CAP_SAMPLES: usize = 4096;
/// Byte size of [`MemfdRingHeader`] at offset 0 of a `memfd_spsc` ring.
pub const MEMFD_RING_HEADER_BYTES: usize = 64;
/// Total byte length of a standard `4096`-sample `memfd_spsc` ring (`64 + 16384 = 16448`).
pub const MEMFD_RING_TOTAL_BYTES: usize =
    MEMFD_RING_HEADER_BYTES + RING_CAP_SAMPLES * std::mem::size_of::<f32>();

/// Exact 64-byte shared control header at byte offset 0 of a `memfd_spsc` audio ring.
///
/// Binary layout matches `baize/system/crates/term/src/web_audio.rs::MemfdRingHeader`.
#[repr(C)]
pub struct MemfdRingHeader {
    /// Updated by consumer (Baize host mixer) with `Release`; read by producer with `Acquire`.
    pub head: AtomicU32,
    /// Updated by producer (Diting engine) with `Release`; read by consumer with `Acquire`.
    pub tail: AtomicU32,
    /// Power-of-two `f32` sample capacity (`4096`).
    pub cap_samples: u32,
    /// Reserved bitflags (`0`).
    pub flags: AtomicU32,
    /// Padding to exact 64-byte cache-line header.
    pub _pad: [u32; 12],
}

const _: () = assert!(std::mem::size_of::<MemfdRingHeader>() == MEMFD_RING_HEADER_BYTES);
const _: () = assert!(std::mem::offset_of!(MemfdRingHeader, head) == 0);
const _: () = assert!(std::mem::offset_of!(MemfdRingHeader, tail) == 4);
const _: () = assert!(std::mem::offset_of!(MemfdRingHeader, cap_samples) == 8);
const _: () = assert!(std::mem::offset_of!(MemfdRingHeader, flags) == 12);

// ---------------------------------------------------------------------------
// Minimal zero-dependency Unix FFI (`mmap`, `munmap`, `ftruncate`, `fcntl`,
// `SYS_memfd_create`, and `SCM_RIGHTS` `sendmsg`/`recvmsg`).
// ---------------------------------------------------------------------------

#[cfg(unix)]
mod unix_ffi {
    use std::ffi::{c_int, c_void};
    use std::io;
    use std::os::fd::{FromRawFd, OwnedFd, RawFd};

    pub const PROT_READ: c_int = 1;
    pub const PROT_WRITE: c_int = 2;
    pub const MAP_SHARED: c_int = 1;
    pub const MAP_FAILED: *mut c_void = !0usize as *mut c_void;

    #[cfg(target_os = "macos")]
    pub const F_DUPFD_CLOEXEC: c_int = 67;
    #[cfg(any(target_os = "linux", target_os = "android"))]
    pub const F_DUPFD_CLOEXEC: c_int = 1030;
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "android")))]
    pub const F_DUPFD_CLOEXEC: c_int = 1030;

    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    pub const F_SETFD: c_int = 2;
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    pub const FD_CLOEXEC: c_int = 1;

    #[cfg(target_os = "macos")]
    pub const SOL_SOCKET: c_int = 0xffff;
    #[cfg(not(target_os = "macos"))]
    pub const SOL_SOCKET: c_int = 1;

    pub const SCM_RIGHTS: c_int = 1;

    #[cfg(target_os = "macos")]
    pub const MSG_CTRUNC: c_int = 0x20;
    #[cfg(not(target_os = "macos"))]
    pub const MSG_CTRUNC: c_int = 0x8;

    #[cfg(any(target_os = "linux", target_os = "android"))]
    pub const MSG_CMSG_CLOEXEC: c_int = 0x4000_0000;
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    pub const MSG_CMSG_CLOEXEC: c_int = 0;

    #[cfg(target_os = "macos")]
    pub const CMSG_ALIGN_SIZE: usize = std::mem::size_of::<u32>();
    #[cfg(not(target_os = "macos"))]
    pub const CMSG_ALIGN_SIZE: usize = std::mem::size_of::<usize>();

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct IoVec {
        pub iov_base: *mut c_void,
        pub iov_len: usize,
    }

    #[cfg(target_os = "macos")]
    #[repr(C)]
    pub struct MsgHdr {
        pub msg_name: *mut c_void,
        pub msg_namelen: u32,
        pub msg_iov: *mut IoVec,
        pub msg_iovlen: c_int,
        pub msg_control: *mut c_void,
        pub msg_controllen: u32,
        pub msg_flags: c_int,
    }

    #[cfg(all(
        not(target_os = "macos"),
        target_env = "musl",
        target_pointer_width = "64"
    ))]
    #[repr(C)]
    pub struct MsgHdr {
        pub msg_name: *mut c_void,
        pub msg_namelen: u32,
        pub msg_iov: *mut IoVec,
        pub msg_iovlen: c_int,
        pub _pad1: c_int,
        pub msg_control: *mut c_void,
        pub msg_controllen: u32,
        pub _pad2: c_int,
        pub msg_flags: c_int,
    }

    #[cfg(all(
        not(target_os = "macos"),
        not(all(target_env = "musl", target_pointer_width = "64"))
    ))]
    #[repr(C)]
    pub struct MsgHdr {
        pub msg_name: *mut c_void,
        pub msg_namelen: u32,
        pub msg_iov: *mut IoVec,
        pub msg_iovlen: usize,
        pub msg_control: *mut c_void,
        pub msg_controllen: usize,
        pub msg_flags: c_int,
    }

    #[cfg(target_os = "macos")]
    #[repr(C)]
    pub struct CmsgHdr {
        pub cmsg_len: u32,
        pub cmsg_level: c_int,
        pub cmsg_type: c_int,
    }

    #[cfg(all(
        not(target_os = "macos"),
        target_env = "musl",
        target_pointer_width = "64"
    ))]
    #[repr(C)]
    pub struct CmsgHdr {
        pub cmsg_len: u32,
        pub _pad1: c_int,
        pub cmsg_level: c_int,
        pub cmsg_type: c_int,
    }

    #[cfg(all(
        not(target_os = "macos"),
        not(all(target_env = "musl", target_pointer_width = "64"))
    ))]
    #[repr(C)]
    pub struct CmsgHdr {
        pub cmsg_len: usize,
        pub cmsg_level: c_int,
        pub cmsg_type: c_int,
    }

    #[inline]
    pub const fn cmsg_align(len: usize) -> usize {
        (len + CMSG_ALIGN_SIZE - 1) & !(CMSG_ALIGN_SIZE - 1)
    }

    #[inline]
    pub const fn cmsg_space(data_len: usize) -> usize {
        cmsg_align(std::mem::size_of::<CmsgHdr>()) + cmsg_align(data_len)
    }

    #[inline]
    pub const fn cmsg_len(data_len: usize) -> usize {
        cmsg_align(std::mem::size_of::<CmsgHdr>()) + data_len
    }

    unsafe extern "C" {
        pub fn mmap(
            addr: *mut c_void,
            len: usize,
            prot: c_int,
            flags: c_int,
            fd: c_int,
            offset: i64,
        ) -> *mut c_void;
        pub fn munmap(addr: *mut c_void, len: usize) -> c_int;
        pub fn ftruncate(fd: c_int, length: i64) -> c_int;
        pub fn fcntl(fd: c_int, cmd: c_int, ...) -> c_int;
        pub fn sendmsg(fd: c_int, msg: *const MsgHdr, flags: c_int) -> isize;
        pub fn recvmsg(fd: c_int, msg: *mut MsgHdr, flags: c_int) -> isize;
        #[cfg(any(target_os = "linux", target_os = "android"))]
        pub fn syscall(num: isize, ...) -> isize;
    }

    /// Create an anonymous Linux/Android `memfd` descriptor with `MFD_CLOEXEC`.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    pub fn memfd_create_cloexec() -> io::Result<OwnedFd> {
        const MFD_CLOEXEC: u32 = 0x0001;
        #[cfg(target_arch = "x86_64")]
        const SYS_MEMFD_CREATE: isize = 319;
        #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
        const SYS_MEMFD_CREATE: isize = 279;
        #[cfg(target_arch = "x86")]
        const SYS_MEMFD_CREATE: isize = 356;
        #[cfg(target_arch = "arm")]
        const SYS_MEMFD_CREATE: isize = 385;

        let name = c"diting-audio";
        // SAFETY: `SYS_memfd_create` takes a valid NUL-terminated C string and u32 flags.
        let fd = unsafe { syscall(SYS_MEMFD_CREATE, name.as_ptr(), MFD_CLOEXEC) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: kernel returned a newly owned `CLOEXEC` file descriptor.
        Ok(unsafe { OwnedFd::from_raw_fd(fd as RawFd) })
    }

    /// Duplicate an open file descriptor with `FD_CLOEXEC` set atomically.
    pub fn dup_fd_cloexec(raw_fd: RawFd) -> io::Result<OwnedFd> {
        // SAFETY: `raw_fd` is a valid open descriptor; `F_DUPFD_CLOEXEC` takes a minimum fd int.
        let dup = unsafe { fcntl(raw_fd, F_DUPFD_CLOEXEC, 0 as c_int) };
        if dup < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: kernel returned a newly owned `CLOEXEC` file descriptor.
        Ok(unsafe { OwnedFd::from_raw_fd(dup) })
    }

    /// Send `payload` accompanied by a single `memfd` descriptor over a Unix stream socket
    /// via `SCM_RIGHTS`.
    pub fn send_bytes_with_fd(sock_fd: RawFd, payload: &[u8], fd: RawFd) -> io::Result<usize> {
        if payload.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "SCM_RIGHTS requires at least 1 payload byte",
            ));
        }
        let mut iov = IoVec {
            iov_base: payload.as_ptr() as *mut c_void,
            iov_len: payload.len(),
        };
        let fd_bytes = std::mem::size_of::<RawFd>();
        let space = cmsg_space(fd_bytes);
        let words = space.div_ceil(std::mem::size_of::<usize>()).max(1);
        let mut ctrl = vec![0usize; words];

        // SAFETY: all-zero `MsgHdr` is valid on Unix; pointers refer to live stack/vec storage.
        let mut msg: MsgHdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = ctrl.as_mut_ptr().cast::<c_void>();
        msg.msg_controllen = space as _;

        // SAFETY: `ctrl` is `usize`-aligned and sized `>= cmsg_space(size_of::<RawFd>())`.
        unsafe {
            let hdr = ctrl.as_mut_ptr().cast::<CmsgHdr>();
            (*hdr).cmsg_level = SOL_SOCKET;
            (*hdr).cmsg_type = SCM_RIGHTS;
            (*hdr).cmsg_len = cmsg_len(fd_bytes) as _;
            let data = (hdr as *mut u8).add(cmsg_align(std::mem::size_of::<CmsgHdr>()));
            std::ptr::copy_nonoverlapping(
                (&fd as *const RawFd).cast::<u8>(),
                data,
                std::mem::size_of::<RawFd>(),
            );
        }

        loop {
            // SAFETY: `sock_fd` is an open Unix stream socket and `msg` points to live buffers.
            let n = unsafe { sendmsg(sock_fd, &msg, 0) };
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

    /// Receive bytes plus up to 1 ancillary file descriptor via `SCM_RIGHTS`.
    pub fn recv_bytes_with_fd(
        sock_fd: RawFd,
        buf: &mut [u8],
    ) -> io::Result<(usize, Option<OwnedFd>)> {
        if buf.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "empty receive buffer",
            ));
        }
        let fd_bytes = std::mem::size_of::<RawFd>();
        let space = cmsg_space(fd_bytes);
        let words = space.div_ceil(std::mem::size_of::<usize>()).max(1);
        let mut ctrl = vec![0usize; words];

        let mut iov = IoVec {
            iov_base: buf.as_mut_ptr().cast::<c_void>(),
            iov_len: buf.len(),
        };
        // SAFETY: all-zero `MsgHdr` is valid on Unix.
        let mut msg: MsgHdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = ctrl.as_mut_ptr().cast::<c_void>();
        msg.msg_controllen = space as _;

        let n = loop {
            // SAFETY: `sock_fd` is an open Unix stream socket and buffers live across `recvmsg`.
            let r = unsafe { recvmsg(sock_fd, &mut msg, MSG_CMSG_CLOEXEC) };
            if r >= 0 {
                break r as usize;
            }
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        };

        let mut received: Option<OwnedFd> = None;
        let ctrl_len = msg.msg_controllen as usize;
        let hdr_aligned = cmsg_align(std::mem::size_of::<CmsgHdr>());
        if ctrl_len >= hdr_aligned {
            // SAFETY: `ctrl` holds kernel-written ancillary bytes up to `ctrl_len`.
            unsafe {
                let base = ctrl.as_ptr().cast::<u8>();
                let hdr = &*(base.cast::<CmsgHdr>());
                let total_len = (hdr.cmsg_len as usize).min(ctrl_len);
                if hdr.cmsg_level == SOL_SOCKET
                    && hdr.cmsg_type == SCM_RIGHTS
                    && total_len >= hdr_aligned + fd_bytes
                {
                    let mut raw: RawFd = -1;
                    std::ptr::copy_nonoverlapping(
                        base.add(hdr_aligned),
                        (&mut raw as *mut RawFd).cast::<u8>(),
                        fd_bytes,
                    );
                    if raw >= 0 {
                        #[cfg(not(any(target_os = "linux", target_os = "android")))]
                        {
                            let _ = fcntl(raw, F_SETFD, FD_CLOEXEC);
                        }
                        received = Some(OwnedFd::from_raw_fd(raw));
                    }
                }
            }
        }
        if (msg.msg_flags & MSG_CTRUNC) != 0 {
            drop(received);
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "ancillary data truncated (MSG_CTRUNC)",
            ));
        }
        Ok((n, received))
    }
}

// ---------------------------------------------------------------------------
// Zero-copy `mmap`-backed SPSC Audio Ring (Producer + Consumer test readback)
// ---------------------------------------------------------------------------

/// Shared `mmap`-backed lock-free SPSC audio ring buffer matching
/// `WEB-AUDIO-CONTRACT.md` §2.1 (`64 B MemfdRingHeader` + `[f32; 4096]`).
#[cfg(unix)]
pub struct MemfdAudioRing {
    ptr: *mut u8,
    map_len: usize,
    cap_samples: usize,
    fd: OwnedFd,
}

// SAFETY: `MemfdAudioRing` owns its `mmap` range and `OwnedFd`; SPSC ring data
// synchronizes across producer/consumer via atomic `head` & `tail` Acquire/Release.
#[cfg(unix)]
unsafe impl Send for MemfdAudioRing {}
#[cfg(unix)]
unsafe impl Sync for MemfdAudioRing {}

#[cfg(unix)]
impl MemfdAudioRing {
    /// Allocate a brand-new anonymous `memfd_spsc` ring on Linux/Android.
    ///
    /// Returns `io::ErrorKind::Unsupported` on non-Linux/non-Android hosts (e.g. macOS),
    /// where callers should fall back to `"transport": "audio_block"`.
    pub fn create() -> io::Result<Self> {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            let fd = unix_ffi::memfd_create_cloexec()?;
            Self::create_from_fd(fd)
        }
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "memfd_create requires Linux or Android",
            ))
        }
    }

    /// Initialize an existing file/shm descriptor as a producer `memfd_spsc` ring
    /// (`ftruncate` to `64 + 4096 * 4` bytes, `mmap`, zero header, set `cap_samples = 4096`).
    pub fn create_from_fd(fd: OwnedFd) -> io::Result<Self> {
        let map_len = MEMFD_RING_TOTAL_BYTES;
        // SAFETY: `fd` is a valid owned writable file descriptor.
        if unsafe { unix_ffi::ftruncate(fd.as_raw_fd(), map_len as i64) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `fd` has length `map_len`; requesting `MAP_SHARED` read+write mapping.
        let ptr = unsafe {
            unix_ffi::mmap(
                std::ptr::null_mut(),
                map_len,
                unix_ffi::PROT_READ | unix_ffi::PROT_WRITE,
                unix_ffi::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if ptr == unix_ffi::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let base = ptr.cast::<u8>();
        // SAFETY: newly truncated `map_len` region is exclusively ours until FD is published.
        unsafe {
            std::ptr::write_bytes(base, 0, map_len);
            let hdr = &mut *(base.cast::<MemfdRingHeader>());
            hdr.head.store(0, Ordering::Relaxed);
            hdr.tail.store(0, Ordering::Relaxed);
            hdr.cap_samples = RING_CAP_SAMPLES as u32;
            hdr.flags.store(0, Ordering::Relaxed);
            std::sync::atomic::fence(Ordering::Release);
        }
        Ok(Self {
            ptr: base,
            map_len,
            cap_samples: RING_CAP_SAMPLES,
            fd,
        })
    }

    /// Map an already-initialized `memfd_spsc` descriptor received over `SCM_RIGHTS`
    /// (consumer / verification path).
    pub fn open_existing_fd(fd: OwnedFd) -> io::Result<Self> {
        // Query byte length via `std::fs::File::metadata` without platform-specific `struct stat`.
        let file =
            std::mem::ManuallyDrop::new(unsafe { std::fs::File::from_raw_fd(fd.as_raw_fd()) });
        let map_len = file.metadata()?.len() as usize;
        if map_len < MEMFD_RING_HEADER_BYTES + 64 * std::mem::size_of::<f32>() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("audio memfd too small: {map_len} bytes"),
            ));
        }
        // SAFETY: `fd` is open with byte length `map_len`.
        let ptr = unsafe {
            unix_ffi::mmap(
                std::ptr::null_mut(),
                map_len,
                unix_ffi::PROT_READ | unix_ffi::PROT_WRITE,
                unix_ffi::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if ptr == unix_ffi::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let base = ptr.cast::<u8>();
        // SAFETY: header resides at offset 0 of the valid mapping.
        let cap = unsafe { (*(base.cast::<MemfdRingHeader>())).cap_samples as usize };
        let required =
            MEMFD_RING_HEADER_BYTES.saturating_add(cap.saturating_mul(std::mem::size_of::<f32>()));
        if cap < 64 || !cap.is_power_of_two() || required > map_len {
            // SAFETY: unmapping the exact region we just mapped.
            unsafe {
                let _ = unix_ffi::munmap(ptr, map_len);
            }
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid audio memfd cap_samples={cap} for len={map_len}"),
            ));
        }
        Ok(Self {
            ptr: base,
            map_len,
            cap_samples: cap,
            fd,
        })
    }

    /// Duplicate the underlying descriptor with `FD_CLOEXEC` for `SCM_RIGHTS` transfer.
    pub fn dup_fd(&self) -> io::Result<OwnedFd> {
        unix_ffi::dup_fd_cloexec(self.fd.as_raw_fd())
    }

    /// Borrow the raw underlying descriptor (valid for the lifetime of `self`).
    pub fn raw_fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }

    /// Ring capacity in `f32` samples (default `4096`).
    pub fn cap_samples(&self) -> usize {
        self.cap_samples
    }

    #[inline]
    fn header(&self) -> &MemfdRingHeader {
        // SAFETY: `self.ptr` is page-aligned and valid for `self.map_len >= 64` bytes.
        unsafe { &*(self.ptr.cast::<MemfdRingHeader>()) }
    }

    #[inline]
    fn data_ptr(&self) -> *mut f32 {
        // SAFETY: offset 64 is 4-byte aligned and followed by `cap_samples` `f32` slots.
        unsafe { self.ptr.add(MEMFD_RING_HEADER_BYTES).cast::<f32>() }
    }

    /// Number of `f32` samples currently buffered and waiting for the consumer.
    pub fn available_read(&self) -> usize {
        let hdr = self.header();
        let t = hdr.tail.load(Ordering::Acquire);
        let h = hdr.head.load(Ordering::Acquire);
        (t.wrapping_sub(h) as usize).min(self.cap_samples)
    }

    /// Number of `f32` sample slots currently free for the producer.
    pub fn available_write(&self) -> usize {
        self.cap_samples.saturating_sub(self.available_read())
    }

    /// Push interleaved stereo `f32` samples into the lock-free ring without blocking.
    ///
    /// Keeps stereo frame alignment (even sample count) and publishes `tail` with
    /// `Ordering::Release`. Returns the number of `f32` samples written.
    pub fn push(&self, samples: &[f32]) -> usize {
        let hdr = self.header();
        let h = hdr.head.load(Ordering::Acquire);
        let t = hdr.tail.load(Ordering::Relaxed);
        let used = t.wrapping_sub(h) as usize;
        let free = self.cap_samples.saturating_sub(used);
        let n = samples.len().min(free) & !1;
        if n == 0 {
            return 0;
        }
        let mask = self.cap_samples - 1;
        let start = (t as usize) & mask;
        let first = n.min(self.cap_samples - start);
        let base = self.data_ptr();
        // SAFETY: producer has exclusive write access to `[tail, head + cap)` modulo `cap`;
        // raw pointer copies avoid creating an aliased `&mut [f32]` across shared memory.
        unsafe {
            std::ptr::copy_nonoverlapping(samples.as_ptr(), base.add(start), first);
            if n > first {
                std::ptr::copy_nonoverlapping(samples.as_ptr().add(first), base, n - first);
            }
        }
        hdr.tail.store(t.wrapping_add(n as u32), Ordering::Release);
        n
    }

    /// Pop interleaved stereo `f32` samples from the ring (consumer side, used by tests).
    pub fn pop(&self, out: &mut [f32]) -> usize {
        let hdr = self.header();
        let t = hdr.tail.load(Ordering::Acquire);
        let h = hdr.head.load(Ordering::Relaxed);
        let avail = (t.wrapping_sub(h) as usize).min(self.cap_samples);
        let n = out.len().min(avail) & !1;
        if n == 0 {
            return 0;
        }
        let mask = self.cap_samples - 1;
        let start = (h as usize) & mask;
        let first = n.min(self.cap_samples - start);
        let base = self.data_ptr() as *const f32;
        // SAFETY: consumer has read access to `[head, tail)` synchronized via `tail` Acquire.
        unsafe {
            std::ptr::copy_nonoverlapping(base.add(start), out.as_mut_ptr(), first);
            if n > first {
                std::ptr::copy_nonoverlapping(base, out.as_mut_ptr().add(first), n - first);
            }
        }
        hdr.head.store(h.wrapping_add(n as u32), Ordering::Release);
        n
    }
}

#[cfg(unix)]
impl Drop for MemfdAudioRing {
    fn drop(&mut self) {
        if !self.ptr.is_null() && self.map_len > 0 {
            // SAFETY: unmaps the exact `(ptr, map_len)` returned by `mmap`.
            unsafe {
                let _ = unix_ffi::munmap(self.ptr.cast::<std::ffi::c_void>(), self.map_len);
            }
        }
    }
}

/// Send `audio_open` NDJSON bytes paired with a `memfd` FD over a Unix domain socket
/// using `SCM_RIGHTS`.
#[cfg(unix)]
pub fn send_audio_open_with_fd(sock_fd: RawFd, payload: &[u8], memfd: RawFd) -> io::Result<usize> {
    unix_ffi::send_bytes_with_fd(sock_fd, payload, memfd)
}

/// Receive `audio_open` bytes plus an optional `SCM_RIGHTS` FD from a Unix domain socket.
#[cfg(unix)]
pub fn recv_audio_open_with_fd(
    sock_fd: RawFd,
    buf: &mut [u8],
) -> io::Result<(usize, Option<OwnedFd>)> {
    unix_ffi::recv_bytes_with_fd(sock_fd, buf)
}

// ---------------------------------------------------------------------------
// Base64 `audio_block` fallback encoding & NDJSON wire helpers
// ---------------------------------------------------------------------------

const B64_TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Encode interleaved `f32le` PCM samples into standard Base64 (matching Baize
/// `decode_pcm_f32_b64`). Non-finite samples are sanitized to `0.0`.
pub fn encode_audio_block_b64(interleaved_f32: &[f32]) -> String {
    let byte_len = interleaved_f32.len() * 4;
    let mut bytes = Vec::with_capacity(byte_len);
    for &s in interleaved_f32 {
        let clean = if s.is_finite() {
            s.clamp(-1.0, 1.0)
        } else {
            0.0
        };
        bytes.extend_from_slice(&clean.to_le_bytes());
    }
    encode_base64(&bytes)
}

fn encode_base64(input: &[u8]) -> String {
    let out_len = input.len().div_ceil(3) * 4;
    let mut out = String::with_capacity(out_len);
    let (chunks, rem) = input.as_chunks::<3>();
    for c in chunks {
        let n = ((c[0] as u32) << 16) | ((c[1] as u32) << 8) | (c[2] as u32);
        out.push(B64_TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(B64_TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(B64_TABLE[((n >> 6) & 0x3f) as usize] as char);
        out.push(B64_TABLE[(n & 0x3f) as usize] as char);
    }
    match rem.len() {
        1 => {
            let n = (rem[0] as u32) << 16;
            out.push(B64_TABLE[((n >> 18) & 0x3f) as usize] as char);
            out.push(B64_TABLE[((n >> 12) & 0x3f) as usize] as char);
            out.push('=');
            out.push('=');
        }
        2 => {
            let n = ((rem[0] as u32) << 16) | ((rem[1] as u32) << 8);
            out.push(B64_TABLE[((n >> 18) & 0x3f) as usize] as char);
            out.push(B64_TABLE[((n >> 12) & 0x3f) as usize] as char);
            out.push(B64_TABLE[((n >> 6) & 0x3f) as usize] as char);
            out.push('=');
        }
        _ => {}
    }
    out
}

/// Format an `audio_open` control JSON object (without trailing newline) per
/// `WEB-AUDIO-CONTRACT.md` §2.1.
pub fn format_audio_open_json(
    session: &str,
    sample_rate: u32,
    channels: u16,
    block_frames: u32,
    transport: &str,
    background_policy: &str,
) -> String {
    serde_json::json!({
        "event": "audio_open",
        "session": session,
        "sample_rate": sample_rate,
        "channels": channels,
        "format": "f32le",
        "block_frames": block_frames,
        "transport": transport,
        "background_policy": background_policy,
    })
    .to_string()
}

/// Format an `audio_block` fallback JSON object (without trailing newline).
pub fn format_audio_block_json(session: &str, interleaved_f32: &[f32]) -> String {
    let pcm_b64 = encode_audio_block_b64(interleaved_f32);
    serde_json::json!({
        "event": "audio_block",
        "session": session,
        "pcm_b64": pcm_b64,
    })
    .to_string()
}

/// Format an `audio_close` control JSON object (without trailing newline).
pub fn format_audio_close_json(session: &str) -> String {
    serde_json::json!({
        "event": "audio_close",
        "session": session,
    })
    .to_string()
}

// ---------------------------------------------------------------------------
// Engine <-> Host Web Audio output trait & per-thread/global registration
// ---------------------------------------------------------------------------

/// Per-`AudioContext` output stream sink opened by a [`WebAudioOutputHost`].
pub trait WebAudioStreamSink: Send {
    /// Push one interleaved stereo `f32` PCM block (standard: 960 frames = 1920 samples).
    /// Returns `false` if the host closed the stream and the DSP worker should stop.
    fn push_block(&mut self, interleaved_f32: &[f32]) -> bool;

    /// Close the stream immediately (sending `audio_close` to the host). Must be idempotent.
    fn close(&mut self);
}

/// Host audio output factory registered by `ui_compositor` (or tests) so
/// `diting_webidl`'s real-time Web Audio DSP mixer can stream PCM without
/// depending on product crates (R1/R2).
pub trait WebAudioOutputHost: Send + Sync {
    /// Open a host audio stream for an `AudioContext`.
    fn open(
        &self,
        sample_rate: u32,
        channels: u16,
        block_frames: u32,
    ) -> Option<Box<dyn WebAudioStreamSink>>;
}

static HAS_GLOBAL_AUDIO_HOST: AtomicBool = AtomicBool::new(false);
static GLOBAL_AUDIO_HOST: RwLock<Option<Arc<dyn WebAudioOutputHost>>> = RwLock::new(None);

thread_local! {
    static THREAD_AUDIO_HOST: RefCell<Option<Arc<dyn WebAudioOutputHost>>> =
        const { RefCell::new(None) };
}

/// Register (or clear) a thread-local [`WebAudioOutputHost`] for the current
/// `ui_compositor` session worker thread.
pub fn set_thread_audio_output_host(host: Option<Arc<dyn WebAudioOutputHost>>) {
    THREAD_AUDIO_HOST.with(|cell| {
        *cell.borrow_mut() = host;
    });
}

/// RAII guard installing a thread-local [`WebAudioOutputHost`] and restoring the
/// previous host on drop.
pub struct ThreadAudioHostGuard {
    prev: Option<Arc<dyn WebAudioOutputHost>>,
}

impl ThreadAudioHostGuard {
    pub fn enter(host: Arc<dyn WebAudioOutputHost>) -> Self {
        let prev = THREAD_AUDIO_HOST.with(|cell| cell.borrow_mut().replace(host));
        Self { prev }
    }
}

impl Drop for ThreadAudioHostGuard {
    fn drop(&mut self) {
        let prev = self.prev.take();
        THREAD_AUDIO_HOST.with(|cell| {
            *cell.borrow_mut() = prev;
        });
    }
}

/// Register (or clear) a process-wide fallback [`WebAudioOutputHost`].
pub fn set_global_audio_output_host(host: Option<Arc<dyn WebAudioOutputHost>>) {
    if let Ok(mut guard) = GLOBAL_AUDIO_HOST.write() {
        HAS_GLOBAL_AUDIO_HOST.store(host.is_some(), Ordering::Release);
        *guard = host;
    }
}

/// Fast O(1) check whether a thread-local or process-wide audio output host is attached.
///
/// Headless CLI, Speedometer 3.1, and WPT see `false` here and spawn zero DSP threads.
#[inline]
pub fn has_audio_output_host() -> bool {
    let has_thread = THREAD_AUDIO_HOST.with(|cell| cell.borrow().is_some());
    has_thread || HAS_GLOBAL_AUDIO_HOST.load(Ordering::Acquire)
}

/// Open a stream from the active thread-local (preferred) or global [`WebAudioOutputHost`].
pub fn open_audio_output_stream(
    sample_rate: u32,
    channels: u16,
    block_frames: u32,
) -> Option<Box<dyn WebAudioStreamSink>> {
    let thread_host = THREAD_AUDIO_HOST.with(|cell| cell.borrow().clone());
    if let Some(host) = thread_host {
        return host.open(sample_rate, channels, block_frames);
    }
    if !HAS_GLOBAL_AUDIO_HOST.load(Ordering::Acquire) {
        return None;
    }
    let global_host = GLOBAL_AUDIO_HOST.read().ok().and_then(|g| g.clone());
    global_host.and_then(|h| h.open(sample_rate, channels, block_frames))
}

// ---------------------------------------------------------------------------
// Ready-to-wire Baize wire-event `WebAudioOutputHost` implementation
// ---------------------------------------------------------------------------

/// Outbound Baize host audio wire event emitted by [`BaizeAudioOutputHost`].
#[derive(Debug)]
pub enum AudioWireEvent {
    Open {
        session: String,
        sample_rate: u32,
        channels: u16,
        format: &'static str,
        block_frames: u32,
        transport: &'static str,
        background_policy: &'static str,
        #[cfg(unix)]
        memfd: Option<Arc<OwnedFd>>,
    },
    Block {
        session: String,
        pcm_b64: String,
    },
    Close {
        session: String,
    },
}

/// [`WebAudioOutputHost`] adapter that bridges Web Audio DSP blocks onto Baize
/// `diting-ui.sock` events (`memfd_spsc` on Linux/Android, `audio_block` fallback
/// on macOS/Windows/restricted sandboxes).
pub struct BaizeAudioOutputHost {
    session: String,
    background_policy: &'static str,
    emit: Arc<dyn Fn(AudioWireEvent) -> bool + Send + Sync>,
}

impl BaizeAudioOutputHost {
    pub fn new(
        session: impl Into<String>,
        background_policy: &'static str,
        emit: Arc<dyn Fn(AudioWireEvent) -> bool + Send + Sync>,
    ) -> Self {
        Self {
            session: session.into(),
            background_policy,
            emit,
        }
    }
}

impl WebAudioOutputHost for BaizeAudioOutputHost {
    fn open(
        &self,
        sample_rate: u32,
        channels: u16,
        block_frames: u32,
    ) -> Option<Box<dyn WebAudioStreamSink>> {
        #[cfg(unix)]
        if let Ok(ring) = MemfdAudioRing::create()
            && let Ok(dup) = ring.dup_fd()
        {
            let ok = (self.emit)(AudioWireEvent::Open {
                session: self.session.clone(),
                sample_rate,
                channels,
                format: "f32le",
                block_frames,
                transport: "memfd_spsc",
                background_policy: self.background_policy,
                memfd: Some(Arc::new(dup)),
            });
            if !ok {
                return None;
            }
            return Some(Box::new(MemfdStreamSink {
                session: self.session.clone(),
                ring,
                emit: Arc::clone(&self.emit),
                closed: false,
            }));
        }

        let ok = (self.emit)(AudioWireEvent::Open {
            session: self.session.clone(),
            sample_rate,
            channels,
            format: "f32le",
            block_frames,
            transport: "audio_block",
            background_policy: self.background_policy,
            #[cfg(unix)]
            memfd: None,
        });
        if !ok {
            return None;
        }
        Some(Box::new(AudioBlockStreamSink {
            session: self.session.clone(),
            emit: Arc::clone(&self.emit),
            closed: false,
        }))
    }
}

#[cfg(unix)]
struct MemfdStreamSink {
    session: String,
    ring: MemfdAudioRing,
    emit: Arc<dyn Fn(AudioWireEvent) -> bool + Send + Sync>,
    closed: bool,
}

#[cfg(unix)]
impl WebAudioStreamSink for MemfdStreamSink {
    fn push_block(&mut self, interleaved_f32: &[f32]) -> bool {
        if self.closed {
            return false;
        }
        let mut offset = 0usize;
        let deadline = Instant::now() + Duration::from_millis(24);
        while offset < interleaved_f32.len() {
            let written = self.ring.push(&interleaved_f32[offset..]);
            offset += written;
            if offset >= interleaved_f32.len() {
                break;
            }
            if Instant::now() >= deadline {
                // Keep end-to-end latency bounded (<40 ms) rather than stalling.
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        true
    }

    fn close(&mut self) {
        if !self.closed {
            self.closed = true;
            let _ = (self.emit)(AudioWireEvent::Close {
                session: self.session.clone(),
            });
        }
    }
}

#[cfg(unix)]
impl Drop for MemfdStreamSink {
    fn drop(&mut self) {
        self.close();
    }
}

struct AudioBlockStreamSink {
    session: String,
    emit: Arc<dyn Fn(AudioWireEvent) -> bool + Send + Sync>,
    closed: bool,
}

impl WebAudioStreamSink for AudioBlockStreamSink {
    fn push_block(&mut self, interleaved_f32: &[f32]) -> bool {
        if self.closed {
            return false;
        }
        let pcm_b64 = encode_audio_block_b64(interleaved_f32);
        let ok = (self.emit)(AudioWireEvent::Block {
            session: self.session.clone(),
            pcm_b64,
        });
        if !ok {
            self.closed = true;
        }
        ok
    }

    fn close(&mut self) {
        if !self.closed {
            self.closed = true;
            let _ = (self.emit)(AudioWireEvent::Close {
                session: self.session.clone(),
            });
        }
    }
}

impl Drop for AudioBlockStreamSink {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode_audio_block_b64(b64: &str) -> Result<Vec<f32>, String> {
        let mut bytes = Vec::with_capacity((b64.len() * 3) / 4);
        let mut acc: u32 = 0;
        let mut bits: u32 = 0;
        for b in b64.bytes() {
            let v = match b {
                b'A'..=b'Z' => b - b'A',
                b'a'..=b'z' => b - b'a' + 26,
                b'0'..=b'9' => b - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                b'=' | b'\r' | b'\n' | b' ' | b'\t' => continue,
                _ => return Err(format!("invalid base64 byte: 0x{b:02x}")),
            };
            acc = (acc << 6) | (v as u32);
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                bytes.push(((acc >> bits) & 0xff) as u8);
            }
        }
        if bytes.len() % 4 != 0 {
            return Err(format!("misaligned f32le len {}", bytes.len()));
        }
        let (chunks, _) = bytes.as_chunks::<4>();
        Ok(chunks.iter().map(|&c| f32::from_le_bytes(c)).collect())
    }

    #[cfg(unix)]
    fn make_temp_ring_fd() -> OwnedFd {
        use std::fs::OpenOptions;
        use std::sync::atomic::AtomicU64;
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let path = std::env::temp_dir().join(format!(
            "diting-audio-ring-test-{}-{}.shm",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(&path)
            .expect("create temp shm file");
        let _ = std::fs::remove_file(&path);
        OwnedFd::from(file)
    }

    #[test]
    fn memfd_ring_header_abi_matches_baize_contract() {
        assert_eq!(std::mem::size_of::<MemfdRingHeader>(), 64);
        assert_eq!(std::mem::offset_of!(MemfdRingHeader, head), 0);
        assert_eq!(std::mem::offset_of!(MemfdRingHeader, tail), 4);
        assert_eq!(std::mem::offset_of!(MemfdRingHeader, cap_samples), 8);
        assert_eq!(std::mem::offset_of!(MemfdRingHeader, flags), 12);
        assert_eq!(MEMFD_RING_TOTAL_BYTES, 64 + 4096 * 4);
        assert_eq!(WEB_AUDIO_BLOCK_SAMPLES, 1920);
        assert_eq!(WEB_AUDIO_BLOCK_BYTES, 7680);
    }

    #[cfg(unix)]
    #[test]
    fn memfd_spsc_100_blocks_wraparound_and_scm_rights_fd_pass() {
        use std::os::unix::net::UnixStream;

        // Create backing ring (uses real `memfd_create` on Linux/Android, unlinked tmpfile on macOS)
        let producer = MemfdAudioRing::create()
            .unwrap_or_else(|_| MemfdAudioRing::create_from_fd(make_temp_ring_fd()).unwrap());
        assert_eq!(producer.cap_samples(), RING_CAP_SAMPLES);
        assert_eq!(producer.available_read(), 0);
        assert_eq!(producer.available_write(), RING_CAP_SAMPLES);

        // Real Unix socketpair `SCM_RIGHTS` FD pass + `audio_open` JSON wire check
        let (tx_sock, rx_sock) = UnixStream::pair().expect("unix socketpair");
        let open_json = format_audio_open_json(
            "app-moba-3d",
            WEB_AUDIO_SAMPLE_RATE,
            WEB_AUDIO_CHANNELS,
            WEB_AUDIO_BLOCK_FRAMES,
            "memfd_spsc",
            "duck",
        );
        let mut wire = open_json.into_bytes();
        wire.push(b'\n');

        let dup = producer.dup_fd().expect("dup memfd");
        let sent =
            send_audio_open_with_fd(tx_sock.as_raw_fd(), &wire, dup.as_raw_fd()).expect("sendmsg");
        assert_eq!(sent, wire.len());
        drop(dup);

        let mut recv_buf = vec![0u8; 512];
        let (n, rx_fd) =
            recv_audio_open_with_fd(rx_sock.as_raw_fd(), &mut recv_buf).expect("recvmsg");
        assert_eq!(&recv_buf[..n], wire.as_slice());
        let parsed: serde_json::Value =
            serde_json::from_slice(&recv_buf[..n]).expect("valid audio_open JSON");
        assert_eq!(parsed["event"], "audio_open");
        assert_eq!(parsed["session"], "app-moba-3d");
        assert_eq!(parsed["sample_rate"], 48_000);
        assert_eq!(parsed["channels"], 2);
        assert_eq!(parsed["format"], "f32le");
        assert_eq!(parsed["block_frames"], 960);
        assert_eq!(parsed["transport"], "memfd_spsc");
        assert_eq!(parsed["background_policy"], "duck");

        let consumer_fd = rx_fd.expect("received SCM_RIGHTS fd");
        let consumer = MemfdAudioRing::open_existing_fd(consumer_fd).expect("mmap consumer ring");

        // Push & pop 100 × 1920 f32 blocks (= 192,000 samples ≈ 47 full wraparounds of 4096 ring)
        let mut tx_block = vec![0.0f32; WEB_AUDIO_BLOCK_SAMPLES];
        let mut rx_block = vec![0.0f32; WEB_AUDIO_BLOCK_SAMPLES];
        for blk in 0..100u32 {
            for (i, slot) in tx_block.iter_mut().enumerate() {
                let phase = ((blk as usize * WEB_AUDIO_BLOCK_SAMPLES + i) as f32) * 0.0137;
                *slot = phase.sin() * 0.75;
            }
            let pushed = producer.push(&tx_block);
            assert_eq!(pushed, WEB_AUDIO_BLOCK_SAMPLES, "block {blk} push");
            assert_eq!(consumer.available_read(), WEB_AUDIO_BLOCK_SAMPLES);
            let popped = consumer.pop(&mut rx_block);
            assert_eq!(popped, WEB_AUDIO_BLOCK_SAMPLES, "block {blk} pop");
            assert_eq!(consumer.available_read(), 0);
            for i in 0..WEB_AUDIO_BLOCK_SAMPLES {
                assert_eq!(
                    rx_block[i].to_bits(),
                    tx_block[i].to_bits(),
                    "bit-exact mismatch at block {blk} sample {i}"
                );
            }
        }
    }

    #[test]
    fn audio_block_b64_fallback_and_wire_json_roundtrip() {
        let mut pcm = vec![0.0f32; WEB_AUDIO_BLOCK_SAMPLES];
        for (i, s) in pcm.iter_mut().enumerate() {
            *s = ((i as f32) * 0.05).sin() * 0.5;
        }
        let b64 = encode_audio_block_b64(&pcm);
        // 7680 bytes / 3 * 4 = 10240 base64 chars with zero padding
        assert_eq!(b64.len(), 10_240);
        let decoded = decode_audio_block_b64(&b64).expect("decode b64");
        assert_eq!(decoded.len(), WEB_AUDIO_BLOCK_SAMPLES);
        for (a, b) in pcm.iter().zip(decoded.iter()) {
            assert_eq!(a.to_bits(), b.to_bits());
        }

        let block_json = format_audio_block_json("app-flappy", &pcm);
        let v: serde_json::Value = serde_json::from_str(&block_json).expect("block json");
        assert_eq!(v["event"], "audio_block");
        assert_eq!(v["session"], "app-flappy");
        assert_eq!(v["pcm_b64"], b64);

        let close_json = format_audio_close_json("app-flappy");
        let cv: serde_json::Value = serde_json::from_str(&close_json).expect("close json");
        assert_eq!(cv["event"], "audio_close");
        assert_eq!(cv["session"], "app-flappy");
    }

    #[test]
    fn baize_audio_output_host_lifecycle_and_thread_guard() {
        use std::sync::Mutex;

        assert!(!has_audio_output_host());
        let events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let ev_clone = Arc::clone(&events);
        let host = Arc::new(BaizeAudioOutputHost::new(
            "sess-1",
            "duck",
            Arc::new(move |ev| {
                let tag = match ev {
                    AudioWireEvent::Open { transport, .. } => format!("open:{transport}"),
                    AudioWireEvent::Block { pcm_b64, .. } => format!("block:{}", pcm_b64.len()),
                    AudioWireEvent::Close { session } => format!("close:{session}"),
                };
                ev_clone.lock().unwrap().push(tag);
                true
            }),
        ));

        {
            let _guard = ThreadAudioHostGuard::enter(host);
            assert!(has_audio_output_host());
            let mut sink = open_audio_output_stream(
                WEB_AUDIO_SAMPLE_RATE,
                WEB_AUDIO_CHANNELS,
                WEB_AUDIO_BLOCK_FRAMES,
            )
            .expect("open sink");
            let block = vec![0.25f32; WEB_AUDIO_BLOCK_SAMPLES];
            assert!(sink.push_block(&block));
            sink.close();
            // Idempotent close must not duplicate `audio_close`.
            sink.close();
        }
        assert!(!has_audio_output_host());

        let log = events.lock().unwrap();
        assert!(log.first().unwrap().starts_with("open:"));
        assert_eq!(log.last().unwrap(), "close:sess-1");
        assert_eq!(
            log.iter().filter(|s| s.starts_with("close:")).count(),
            1,
            "close must fire exactly once"
        );
    }
}
