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

/// Raise the process soft open-file limit (`RLIMIT_NOFILE`) on Unix.
///
/// macOS defaults `rlim_cur` to 256 while `rlim_max` is `RLIM_INFINITY`. Four
/// concurrent CDP tabs loading multi-origin sites easily open >256 sockets and
/// fail DNS resolution with `EMFILE` (`net::ERR_NAME_NOT_RESOLVED`). Returns
/// `Some((previous, raised))` when the limit increased.
pub fn raise_nofile_limit() -> Option<(u64, u64)> {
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
