//! Process-level memory reclamation and OS resource limits for the `diting`
//! binary.
//!
//! Dropping a session or swapping a page's realm on navigation frees tens to
//! hundreds of MB. On modern macOS (Apple Silicon `xzone_malloc`), the system
//! allocator retains freed pages in `Malloc Large/Small (empty)` and
//! `malloc_zone_pressure_relief(NULL, 0)` returns 0 without reclaiming them.
//! Routing Rust heap allocations through `mimalloc` (without overriding C
//! `malloc`, so V8 / BoringSSL / SQLite keep their own allocators) lets
//! `mi_collect(true)` return idle segments to the OS immediately across
//! macOS, Linux, and Windows.

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

extern "C" {
    fn mi_collect(force: bool);
}

#[cfg(target_os = "macos")]
extern "C" {
    fn malloc_zone_pressure_relief(zone: *mut std::ffi::c_void, goal: usize) -> usize;
}

/// Hand freed Rust and C heap pages back to the OS after a navigation commit
/// or session teardown.
pub fn release_to_os() {
    // SAFETY: `mi_collect(true)` only scans mimalloc's own free segments and
    // purges unused pages back to the OS; it holds no references to Rust data.
    unsafe {
        mi_collect(true);
    }
    // Keep C-allocator trimming for BoringSSL / SQLite allocations.
    // SAFETY: both calls only ask the system allocator to return free pages;
    // they take no pointers to live data (a null zone means "all zones").
    #[cfg(target_os = "macos")]
    unsafe {
        malloc_zone_pressure_relief(std::ptr::null_mut(), 0);
    }
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    unsafe {
        libc::malloc_trim(0);
    }
}

/// Idempotently lift the process soft open-file limit once per process.
/// Used by session creation so library/test harnesses that bypass `main()`
/// still survive concurrent sessions under macOS's default 256-FD soft cap.
pub fn ensure_nofile_limit() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let _ = raise_nofile_limit();
    });
}

/// Cap glibc C-malloc arenas once per process on Linux/gnu unless the operator
/// explicitly set `MALLOC_ARENA_MAX`. Rust allocations use mimalloc, while C
/// libraries (V8, BoringSSL, SQLite) share glibc malloc; limiting arenas avoids
/// short-lived session threads fanning out to `8 * cores` fragmented arenas.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn configure_glibc_arenas() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        if std::env::var_os("MALLOC_ARENA_MAX").is_none() {
            // SAFETY: `mallopt` only tunes glibc's global allocator parameters.
            unsafe {
                let _ = libc::mallopt(libc::M_ARENA_MAX, 2);
            }
        }
    });
}

/// Raise the process soft open-file limit (`RLIMIT_NOFILE`) on Unix.
///
/// macOS defaults `rlim_cur` to 256 while `rlim_max` is `RLIM_INFINITY`. Four
/// concurrent CDP tabs loading multi-origin sites easily open >256 sockets and
/// fail DNS resolution with `EMFILE` (`net::ERR_NAME_NOT_RESOLVED`). Returns
/// `Some((previous, raised))` when the limit increased.
pub fn raise_nofile_limit() -> Option<(u64, u64)> {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    configure_glibc_arenas();
    #[cfg(unix)]
    {
        // SAFETY: `getrlimit` / `setrlimit` operate on a stack `rlimit` struct
        // and only adjust this process's own soft file-descriptor ceiling.
        unsafe {
            let mut rl = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            if libc::getrlimit(libc::RLIMIT_NOFILE, &mut rl) != 0 {
                return None;
            }
            let prev = rl.rlim_cur;
            // macOS rejects RLIM_INFINITY in `setrlimit` above kern.maxfilesperproc,
            // so step down through well-supported ceilings until one succeeds.
            const CANDIDATES: [libc::rlim_t; 3] = [16_384, 10_240, 4_096];
            for &candidate in &CANDIDATES {
                let target = if rl.rlim_max == libc::RLIM_INFINITY {
                    candidate
                } else {
                    candidate.min(rl.rlim_max)
                };
                if target <= prev {
                    return None;
                }
                let next = libc::rlimit {
                    rlim_cur: target,
                    rlim_max: rl.rlim_max,
                };
                if libc::setrlimit(libc::RLIMIT_NOFILE, &next) == 0 {
                    #[allow(
                        clippy::unnecessary_cast,
                        reason = "rlim_t is u32 on some 32-bit Unix targets and u64 on 64-bit"
                    )]
                    return Some((prev as u64, target as u64));
                }
            }
            None
        }
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// Report the current process resident set size (RSS) in bytes directly from
/// the OS kernel (`task_info(MACH_TASK_BASIC_INFO)` on macOS,
/// `/proc/self/statm` on Linux) without spawning external utilities.
#[cfg(target_os = "macos")]
pub fn current_rss_bytes() -> Option<u64> {
    #[repr(C)]
    struct MachTaskBasicInfo {
        virtual_size: u64,
        resident_size: u64,
        resident_size_max: u64,
        user_time: [u32; 2],
        system_time: [u32; 2],
        policy: i32,
        suspend_count: i32,
    }
    extern "C" {
        static mach_task_self_: u32;
        fn task_info(
            target_task: u32,
            flavor: u32,
            task_info_out: *mut MachTaskBasicInfo,
            task_info_out_cnt: *mut u32,
        ) -> i32;
    }
    const MACH_TASK_BASIC_INFO: u32 = 20;
    let mut info = std::mem::MaybeUninit::<MachTaskBasicInfo>::zeroed();
    let mut count = (std::mem::size_of::<MachTaskBasicInfo>() / std::mem::size_of::<u32>()) as u32;
    // SAFETY: `task_info` populates `MachTaskBasicInfo` for the current Mach
    // task port (`mach_task_self_`) and returns `KERN_SUCCESS` (0) on success.
    let kr = unsafe {
        task_info(
            mach_task_self_,
            MACH_TASK_BASIC_INFO,
            info.as_mut_ptr(),
            &mut count,
        )
    };
    if kr == 0 {
        // SAFETY: `task_info` returned `KERN_SUCCESS`, initializing `info`.
        Some(unsafe { info.assume_init() }.resident_size)
    } else {
        None
    }
}

/// Report the current process resident set size (RSS) in bytes on Linux.
#[cfg(target_os = "linux")]
pub fn current_rss_bytes() -> Option<u64> {
    let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
    let rss_pages: u64 = statm.split_whitespace().nth(1)?.parse().ok()?;
    // SAFETY: `sysconf(_SC_PAGESIZE)` is thread-safe and takes no pointers.
    let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    if page_size > 0 {
        Some(rss_pages.saturating_mul(page_size as u64))
    } else {
        None
    }
}

/// Fallback on platforms without direct self-RSS introspection.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn current_rss_bytes() -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_to_os_does_not_panic() {
        let mut buf: Vec<u8> = vec![7u8; 4 * 1024 * 1024];
        buf[0] = 1;
        drop(buf);
        release_to_os();
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn current_rss_bytes_reports_nonzero_footprint() {
        let rss = current_rss_bytes().expect("kernel RSS must be readable");
        assert!(
            rss >= 1024 * 1024,
            "expected resident footprint >= 1 MiB, got {rss} bytes"
        );
    }

    #[cfg(unix)]
    #[test]
    fn raise_nofile_limit_lifts_low_soft_ceiling() {
        let _ = raise_nofile_limit();
        let mut rl = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        let rc = unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut rl) };
        assert_eq!(rc, 0);
        let expected_min = if rl.rlim_max == libc::RLIM_INFINITY {
            4_096
        } else {
            4_096u64.min(rl.rlim_max)
        };
        assert!(
            rl.rlim_cur >= expected_min,
            "expected soft RLIMIT_NOFILE >= {expected_min}, got {}",
            rl.rlim_cur
        );
    }
}
