//! Process-level memory reclamation and OS resource limits for the `diting`
//! binary.
//!
//! Dropping a session or swapping a page's realm on navigation frees tens to
//! hundreds of MB. On modern macOS (Apple Silicon `xzone_malloc`), the system
//! allocator retains freed pages in `Malloc Large/Small (empty)` and
//! `malloc_zone_pressure_relief(NULL, 0)` returns 0 without reclaiming them.
//! Routing Rust heap allocations through `mimalloc` — and on macOS overriding
//! C/C++ `malloc`/`free`/`new`/`delete` via `mimalloc` `v2` + `override` so V8
//! C++, BoringSSL, ICU, and SQLite bypass `xzone_malloc` too — lets
//! `mi_collect(true)` return idle segments to the OS immediately across
//! macOS, Linux, and Windows.
//!
//! On macOS (`mimalloc` v2), [`configure_allocator`] sets `purge_delay=0`,
//! `abandoned_page_purge=1`, `arena_purge_mult=1`, and
//! `abandoned_reclaim_on_free=1` via `mi_option_set_default` (respecting any
//! explicit `MIMALLOC_*` env overrides) so short-lived session workers and idle
//! V8 background threads purge freed slices immediately instead of pinning
//! abandoned pages. On non-macOS (`libmimalloc-sys 0.1.49` default v3), where
//! `mi_option_purge_delay` defaults to 1000 ms, [`configure_allocator`] lowers
//! the default to 50 ms.

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// Enum indices in `libmimalloc-sys 0.1.49` (`typedef enum mi_option_e`):
/// - `mi_option_purge_delay` is index 15 in both `v2` and `v3`.
/// - `mi_option_abandoned_page_purge` (12), `mi_option_arena_purge_mult` (24),
///   and `mi_option_abandoned_reclaim_on_free` (26) are `v2`-specific indices
///   (`c_src/mimalloc/v2/include/mimalloc.h`; note index 26 is
///   `mi_option_disallow_arena_alloc` in v3, so keep `v2` options macOS-gated).
const MI_OPTION_PURGE_DELAY: i32 = 15;
#[cfg(target_os = "macos")]
const MI_OPTION_ABANDONED_PAGE_PURGE: i32 = 12;
#[cfg(target_os = "macos")]
const MI_OPTION_ARENA_PURGE_MULT: i32 = 24;
#[cfg(target_os = "macos")]
const MI_OPTION_ABANDONED_RECLAIM_ON_FREE: i32 = 26;

/// Default purge delay (ms) when `MIMALLOC_PURGE_DELAY` is unset.
/// macOS uses `0` with `v2` so idle V8 `DefaultWorker` and Tokio threads do not
/// strand delayed purges; non-macOS uses `50` ms on `v3`.
#[cfg(target_os = "macos")]
const DEFAULT_MIMALLOC_PURGE_DELAY_MS: std::ffi::c_long = 0;
#[cfg(not(target_os = "macos"))]
const DEFAULT_MIMALLOC_PURGE_DELAY_MS: std::ffi::c_long = 50;

unsafe extern "C" {
    fn mi_collect(force: bool);
    fn mi_option_set_default(option: i32, value: std::ffi::c_long);
    #[cfg(test)]
    fn mi_option_get(option: i32) -> std::ffi::c_long;
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn malloc_zone_pressure_relief(zone: *mut std::ffi::c_void, goal: usize) -> usize;
    fn malloc_get_all_zones(
        task: u32,
        reader: *const std::ffi::c_void,
        addresses: *mut *const *mut MacosMallocZone,
        count: *mut u32,
    ) -> i32;
}

/// Prefix of Apple's ABI-frozen `struct malloc_introspection_t` through
/// `reinit_lock` (`<malloc/malloc.h>`, version >= 9).
///
/// `reinit_lock` is modeled as `AtomicPtr<c_void>` (layout-identical to a C
/// function pointer) so concurrent `configure_allocator()` and `pthread_atfork`
/// callers patch it via lock-free atomic CAS without data races.
#[cfg(target_os = "macos")]
#[repr(C)]
struct MacosMallocIntrospection {
    enumerator: *const std::ffi::c_void,
    good_size: *const std::ffi::c_void,
    check: *const std::ffi::c_void,
    print: *const std::ffi::c_void,
    log: *const std::ffi::c_void,
    force_lock: *const std::ffi::c_void,
    force_unlock: *const std::ffi::c_void,
    statistics: *const std::ffi::c_void,
    zone_locked: *const std::ffi::c_void,
    enable_discharge_checking: *const std::ffi::c_void,
    disable_discharge_checking: *const std::ffi::c_void,
    discharge: *const std::ffi::c_void,
    enumerate_discharged_pointers: *const std::ffi::c_void,
    reinit_lock: std::sync::atomic::AtomicPtr<std::ffi::c_void>,
}

#[cfg(target_os = "macos")]
const _: () = {
    assert!(
        std::mem::size_of::<std::sync::atomic::AtomicPtr<std::ffi::c_void>>()
            == std::mem::size_of::<*const std::ffi::c_void>()
    );
    assert!(
        std::mem::align_of::<std::sync::atomic::AtomicPtr<std::ffi::c_void>>()
            == std::mem::align_of::<*const std::ffi::c_void>()
    );
};

/// Prefix of Apple's ABI-frozen `struct _malloc_zone_t` through `version`
/// (`<malloc/malloc.h>`).
#[cfg(target_os = "macos")]
#[repr(C)]
struct MacosMallocZone {
    reserved1: *mut std::ffi::c_void,
    reserved2: *mut std::ffi::c_void,
    size: *const std::ffi::c_void,
    malloc: *const std::ffi::c_void,
    calloc: *const std::ffi::c_void,
    valloc: *const std::ffi::c_void,
    free: *const std::ffi::c_void,
    realloc: *const std::ffi::c_void,
    destroy: *const std::ffi::c_void,
    zone_name: *const std::ffi::c_char,
    batch_malloc: *const std::ffi::c_void,
    batch_free: *const std::ffi::c_void,
    introspect: *mut MacosMallocIntrospection,
    version: u32,
}

/// Work around an upstream `libmimalloc-sys 0.1.49` macOS zone bug
/// (`prim/osx/alloc-override-zone.c`): `mi_malloc_zone` advertises
/// `version = 10` but leaves `mi_introspect.reinit_lock == NULL`. On modern
/// macOS, `_malloc_fork_child()` unconditionally invokes `reinit_lock(zone)`
/// for every registered zone with `version >= 9`, crashing any `fork()` child
/// (such as `Command::spawn` with `.current_dir(...)`) with `SIGSEGV` at
/// `0x0` before `exec`.
///
/// Copying `mi_introspect.force_unlock` (which `alloc-override-zone.c` defines
/// as a no-op with the exact `void (*)(malloc_zone_t*)` signature) into
/// `reinit_lock` restores fork-before-exec safety without patching the vendored
/// crate.
///
/// Mach-O runs `diting`'s `__DATA,__mod_init_func` before `libmimalloc-sys`'s
/// own `constructor(101)` (link order puts the main object before static libs),
/// so the module initializer registers a lightweight `pthread_atfork` `prepare`
/// hook that patches the zone before the first `fork()` (before
/// `_malloc_fork_child` ever runs), while [`configure_allocator`] also patches
/// eagerly at daemon boot. Both paths synchronize lock-free via `AtomicPtr`
/// CAS (`AcqRel`/`Acquire` on `mi_introspect.reinit_lock` and `Release`/`Acquire`
/// on `MIMALLOC_REINIT_LOCK`), avoiding data races and `pthread_atfork` deadlocks.
#[cfg(target_os = "macos")]
static MIMALLOC_REINIT_LOCK: std::sync::atomic::AtomicPtr<std::ffi::c_void> =
    std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());

/// Atomically install `introspect->force_unlock` into `introspect->reinit_lock`
/// if it is still `NULL`, returning the non-null function pointer observed or
/// published (`NULL` only if both pointers are `NULL`).
///
/// # Safety
/// `introspect` must be a valid, aligned pointer to a live
/// `MacosMallocIntrospection` whose `reinit_lock` slot resides in writable
/// memory.
#[cfg(target_os = "macos")]
unsafe fn patch_introspect_reinit_lock(
    introspect: *mut MacosMallocIntrospection,
) -> *mut std::ffi::c_void {
    if introspect.is_null() || !introspect.is_aligned() {
        return std::ptr::null_mut();
    }
    // SAFETY: Caller guarantees `introspect` points to a valid, aligned
    // `MacosMallocIntrospection` in writable memory; taking `&(*introspect).reinit_lock`
    // projects directly to the `AtomicPtr` field without forming a whole-struct `&`.
    let reinit_lock = unsafe { &(*introspect).reinit_lock };
    let current = reinit_lock.load(std::sync::atomic::Ordering::Acquire);
    if !current.is_null() {
        return current;
    }
    // SAFETY: `force_unlock` is initialized statically by `libmimalloc-sys`
    // before zone registration and never mutated afterward.
    let force_unlock = unsafe { (*introspect).force_unlock as *mut std::ffi::c_void };
    if force_unlock.is_null() {
        return std::ptr::null_mut();
    }
    match reinit_lock.compare_exchange(
        std::ptr::null_mut(),
        force_unlock,
        std::sync::atomic::Ordering::AcqRel,
        std::sync::atomic::Ordering::Acquire,
    ) {
        Ok(_) => force_unlock,
        Err(existing) => existing,
    }
}

#[cfg(target_os = "macos")]
fn patch_mimalloc_zone_reinit_lock() {
    if !MIMALLOC_REINIT_LOCK
        .load(std::sync::atomic::Ordering::Acquire)
        .is_null()
    {
        return;
    }
    let mut zones: *const *mut MacosMallocZone = std::ptr::null();
    let mut count: u32 = 0;
    // SAFETY: `task = 0` and `reader = NULL` reads this process's own
    // registered malloc zone table without allocating or taking locks.
    let kr = unsafe { malloc_get_all_zones(0, std::ptr::null(), &mut zones, &mut count) };
    if kr != 0 || zones.is_null() || count == 0 {
        return;
    }
    let mut installed: *mut std::ffi::c_void = std::ptr::null_mut();
    // SAFETY: `zones` points to `count` valid zone pointers returned by
    // `malloc_get_all_zones`, and `mi_introspect` lives in mutable `__DATA`.
    unsafe {
        let slice = std::slice::from_raw_parts(zones, count as usize);
        for &zone in slice {
            if zone.is_null() || (*zone).zone_name.is_null() || (*zone).version < 9 {
                continue;
            }
            let name = std::ffi::CStr::from_ptr((*zone).zone_name);
            if name.to_bytes() != b"mimalloc" {
                continue;
            }
            let introspect = (*zone).introspect;
            let ptr = patch_introspect_reinit_lock(introspect);
            if !ptr.is_null() {
                installed = ptr;
            }
        }
    }
    if !installed.is_null() {
        let _ = MIMALLOC_REINIT_LOCK.compare_exchange(
            std::ptr::null_mut(),
            installed,
            std::sync::atomic::Ordering::Release,
            std::sync::atomic::Ordering::Relaxed,
        );
    }
}

#[cfg(target_os = "macos")]
extern "C" fn patch_mimalloc_zone_atfork_prepare() {
    patch_mimalloc_zone_reinit_lock();
}

#[cfg(target_os = "macos")]
extern "C" fn register_mimalloc_zone_atfork_ctor() {
    // SAFETY: `pthread_atfork` registers an async-signal-safe, lock-free
    // prepare handler that patches `mi_introspect.reinit_lock` before any
    // `fork()` reaches `_malloc_fork_child()`.
    unsafe {
        let _ = libc::pthread_atfork(Some(patch_mimalloc_zone_atfork_prepare), None, None);
    }
}

#[cfg(target_os = "macos")]
#[used]
#[unsafe(link_section = "__DATA,__mod_init_func")]
static PATCH_MIMALLOC_ZONE_REINIT_LOCK: extern "C" fn() = register_mimalloc_zone_atfork_ctor;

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
    // SAFETY: `malloc_trim(0)` asks glibc to return free heap pages to the OS
    // without touching any live Rust or C allocations.
    unsafe {
        libc::malloc_trim(0);
    }
}

/// Apply process-wide mimalloc defaults once per process.
///
/// Uses `mi_option_set_default`, so any explicit `MIMALLOC_*` environment
/// override always takes precedence.
fn configure_allocator() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // SAFETY: `mi_option_set_default` updates mimalloc's process-global
        // option table for valid `mi_option_t` indices and takes no pointers.
        unsafe {
            mi_option_set_default(MI_OPTION_PURGE_DELAY, DEFAULT_MIMALLOC_PURGE_DELAY_MS);
            #[cfg(target_os = "macos")]
            {
                patch_mimalloc_zone_reinit_lock();
                mi_option_set_default(MI_OPTION_ABANDONED_PAGE_PURGE, 1);
                mi_option_set_default(MI_OPTION_ARENA_PURGE_MULT, 1);
                mi_option_set_default(MI_OPTION_ABANDONED_RECLAIM_ON_FREE, 1);
            }
        }
        diting::diting_js::register_thread_release_hook(release_to_os);
    });
}

/// Idempotently configure the allocator and lift the process soft open-file
/// limit once per process. Used by session creation so library/test harnesses
/// that bypass `main()` still tune mimalloc v3 and survive concurrent sessions
/// under macOS's default 256-FD soft cap.
pub fn ensure_nofile_limit() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        configure_allocator();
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
    configure_allocator();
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
/// `/proc/self/statm` on Linux, `K32GetProcessMemoryInfo` on Windows) without
/// spawning external utilities.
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
    unsafe extern "C" {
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

/// Report the current process resident set size (RSS) in bytes on Linux/Android.
#[cfg(any(target_os = "linux", target_os = "android"))]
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

/// Report the current process resident set size (RSS) in bytes on Windows
/// via `K32GetProcessMemoryInfo` (`WorkingSetSize`, in `kernel32.dll` since
/// Windows 7 / Server 2008 R2, requiring no extra `psapi` link dependency).
#[cfg(target_os = "windows")]
pub fn current_rss_bytes() -> Option<u64> {
    #[allow(dead_code)] // Win32 PROCESS_MEMORY_COUNTERS ABI layout
    #[repr(C)]
    struct ProcessMemoryCounters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut std::ffi::c_void;
        fn K32GetProcessMemoryInfo(
            process: *mut std::ffi::c_void,
            ppsmem_counters: *mut ProcessMemoryCounters,
            cb: u32,
        ) -> i32;
    }
    let cb = std::mem::size_of::<ProcessMemoryCounters>() as u32;
    let mut info = ProcessMemoryCounters {
        cb,
        page_fault_count: 0,
        peak_working_set_size: 0,
        working_set_size: 0,
        quota_peak_paged_pool_usage: 0,
        quota_paged_pool_usage: 0,
        quota_peak_non_paged_pool_usage: 0,
        quota_non_paged_pool_usage: 0,
        pagefile_usage: 0,
        peak_pagefile_usage: 0,
    };
    // SAFETY: `GetCurrentProcess` returns the current process pseudo-handle
    // (always valid, needs no close) and `K32GetProcessMemoryInfo` writes at
    // most `cb` bytes into `info`, returning non-zero on success.
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut info, cb) };
    if ok != 0 {
        Some(info.working_set_size as u64)
    } else {
        None
    }
}

/// Fallback on platforms without direct self-RSS introspection.
#[cfg(not(any(
    target_os = "macos",
    target_os = "linux",
    target_os = "android",
    target_os = "windows"
)))]
pub fn current_rss_bytes() -> Option<u64> {
    None
}

/// Terminate a short-lived CLI process after flushing Rust and C stdio buffers.
///
/// Calling `std::process::exit` from inside an active Tokio runtime while
/// `runtime_pool` worker threads are tearing down `v8::OwnedIsolate` /
/// `mi_collect` and V8's global `DefaultPlatform` background threads remain
/// live triggers C/C++ `atexit`/`.fini_array` destructors (including
/// `mimalloc v3`'s `mi_process_done()` on Linux/musl) concurrently with running
/// threads, causing intermittent exit-stage `SIGSEGV` in tight loops such as
/// repeated `diting screenshot` calls. Flushing stdio and calling `_exit` on
/// Unix lets the kernel reap all threads atomically without racing static
/// destructors.
pub fn exit_cleanly(code: i32) -> ! {
    use std::io::Write as _;
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
    #[cfg(unix)]
    {
        // SAFETY: `fflush(NULL)` flushes any C stdio streams before `_exit`
        // terminates the process atomically without running `atexit` handlers
        // concurrently with live V8 / Tokio / mimalloc worker threads.
        unsafe {
            libc::fflush(std::ptr::null_mut());
            libc::_exit(code);
        }
    }
    #[cfg(not(unix))]
    {
        #[expect(
            clippy::disallowed_methods,
            reason = "non-Unix CLI exit fallback after flushing stdio"
        )]
        std::process::exit(code);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configure_allocator_sets_mimalloc_defaults() {
        configure_allocator();
        // SAFETY: `mi_option_get` reads mimalloc's option table for valid
        // `mi_option_t` indices and takes no pointers.
        let delay = unsafe { mi_option_get(MI_OPTION_PURGE_DELAY) };
        if std::env::var_os("MIMALLOC_PURGE_DELAY").is_none()
            && std::env::var_os("MIMALLOC_RESET_DELAY").is_none()
        {
            assert_eq!(
                delay, DEFAULT_MIMALLOC_PURGE_DELAY_MS,
                "expected mi_option_purge_delay (index {MI_OPTION_PURGE_DELAY}) to be {DEFAULT_MIMALLOC_PURGE_DELAY_MS} ms, got {delay}"
            );
        }
        #[cfg(target_os = "macos")]
        {
            if std::env::var_os("MIMALLOC_ABANDONED_PAGE_PURGE").is_none()
                && std::env::var_os("MIMALLOC_ABANDONED_PAGE_RESET").is_none()
            {
                assert_eq!(unsafe { mi_option_get(MI_OPTION_ABANDONED_PAGE_PURGE) }, 1);
            }
            if std::env::var_os("MIMALLOC_ARENA_PURGE_MULT").is_none() {
                assert_eq!(unsafe { mi_option_get(MI_OPTION_ARENA_PURGE_MULT) }, 1);
            }
            if std::env::var_os("MIMALLOC_ABANDONED_RECLAIM_ON_FREE").is_none() {
                assert_eq!(
                    unsafe { mi_option_get(MI_OPTION_ABANDONED_RECLAIM_ON_FREE) },
                    1
                );
            }
        }
    }

    #[test]
    fn configure_allocator_concurrent_calls_are_idempotent() {
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
        let mut handles = Vec::with_capacity(8);
        for _ in 0..8 {
            let b = std::sync::Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                b.wait();
                for _ in 0..16 {
                    configure_allocator();
                }
            }));
        }
        for h in handles {
            h.join()
                .expect("concurrent configure_allocator thread panicked");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn patch_mimalloc_zone_reinit_lock_concurrent_calls_are_race_free() {
        extern "C" fn dummy_force_unlock(_zone: *mut std::ffi::c_void) {}
        let expected_fn = dummy_force_unlock as *const () as *mut std::ffi::c_void;

        // 1. Concurrent atomic CAS against a fresh synthetic introspection table.
        let introspect = Box::new(MacosMallocIntrospection {
            enumerator: std::ptr::null(),
            good_size: std::ptr::null(),
            check: std::ptr::null(),
            print: std::ptr::null(),
            log: std::ptr::null(),
            force_lock: std::ptr::null(),
            force_unlock: expected_fn.cast_const(),
            statistics: std::ptr::null(),
            zone_locked: std::ptr::null(),
            enable_discharge_checking: std::ptr::null(),
            disable_discharge_checking: std::ptr::null(),
            discharge: std::ptr::null(),
            enumerate_discharged_pointers: std::ptr::null(),
            reinit_lock: std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()),
        });
        let raw_addr = std::ptr::from_ref(introspect.as_ref()) as usize;
        let expected_addr = expected_fn as usize;
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(16));
        let mut handles = Vec::with_capacity(16);
        for _ in 0..16 {
            let b = std::sync::Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                b.wait();
                // SAFETY: `introspect` lives until all threads join below.
                let ptr = unsafe {
                    patch_introspect_reinit_lock(raw_addr as *mut MacosMallocIntrospection)
                };
                assert_eq!(ptr as usize, expected_addr);
            }));
        }
        for h in handles {
            h.join().expect("synthetic patch thread panicked");
        }
        assert_eq!(
            introspect
                .reinit_lock
                .load(std::sync::atomic::Ordering::Acquire),
            expected_fn
        );

        // 2. Concurrent idempotent calls against the real process mimalloc zone.
        let barrier2 = std::sync::Arc::new(std::sync::Barrier::new(16));
        let mut handles2 = Vec::with_capacity(16);
        for _ in 0..16 {
            let b = std::sync::Arc::clone(&barrier2);
            handles2.push(std::thread::spawn(move || {
                b.wait();
                for _ in 0..32 {
                    patch_mimalloc_zone_reinit_lock();
                }
            }));
        }
        for h in handles2 {
            h.join().expect("real zone patch thread panicked");
        }
        assert!(
            !MIMALLOC_REINIT_LOCK
                .load(std::sync::atomic::Ordering::Acquire)
                .is_null(),
            "mimalloc zone reinit_lock pointer must be published after patching"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn mimalloc_zone_reinit_lock_allows_fork_exec_with_current_dir() {
        let out = std::process::Command::new("/usr/bin/true")
            .current_dir(std::env::temp_dir())
            .env_clear()
            .output()
            .expect("spawn /usr/bin/true with current_dir must succeed");
        assert!(
            out.status.success(),
            "child process crashed or failed under mimalloc override: {:?}",
            out.status
        );
    }

    #[test]
    fn release_to_os_does_not_panic() {
        let mut buf: Vec<u8> = vec![7u8; 4 * 1024 * 1024];
        buf[0] = 1;
        drop(buf);
        release_to_os();
    }

    #[cfg(any(
        target_os = "macos",
        target_os = "linux",
        target_os = "android",
        target_os = "windows"
    ))]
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
