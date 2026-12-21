//! Optional `DITING_WATCHDOG_STACK_DUMP=1` live JS stack-trace sampler and
//! fire-time interrupt handler, split out of `watchdog.rs` (ARCHITECTURE.md §6 P2).

use v8::{self, IsolateHandle};

/// Most recent sample request timestamp (epoch ms) for the optional
/// `DITING_WATCHDOG_STACK_DUMP=1` debug sampler. Stored in an atomic instead of
/// `Box::into_raw` so un-fired interrupts never leak memory on isolate teardown.
pub(super) static LAST_STACK_SAMPLE_REQ_MS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
pub(super) const STACK_DUMP_SAMPLE_TAG: usize = 1;

pub(super) fn stack_dump_enabled() -> bool {
    diting_env::env_knobs::parse_env_bool(
        std::env::var("DITING_WATCHDOG_STACK_DUMP").ok().as_deref(),
        false,
    )
}

pub(super) fn stack_dump_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

// SAFETY: Registered via `IsolateHandle::request_interrupt`; V8 invokes this on
// the isolate thread with either null (fire-time) or `STACK_DUMP_SAMPLE_TAG`
// (never dereferenced).
pub(super) unsafe extern "C" fn dump_spin_stack(
    isolate: v8::UnsafeRawIsolatePtr,
    data: *mut std::ffi::c_void,
) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        dump_spin_stack_inner(isolate, data);
    }));
}

fn dump_spin_stack_inner(isolate: v8::UnsafeRawIsolatePtr, data: *mut std::ffi::c_void) {
    let requested_ms = if data.is_null() {
        None
    } else {
        Some(LAST_STACK_SAMPLE_REQ_MS.load(std::sync::atomic::Ordering::Relaxed))
    };
    let landed_ms = stack_dump_now_ms();
    // SAFETY: V8 passes the active isolate pointer into its own interrupt
    // callback on the isolate's thread for the duration of this call.
    let mut isolate = unsafe { v8::Isolate::from_raw_isolate_ptr(isolate) };
    let terminating = isolate.is_execution_terminating();
    let tag = match requested_ms {
        Some(req) => {
            let lag = landed_ms.saturating_sub(req);
            format!("sample lag={lag}ms")
        }
        None => "fire".to_string(),
    };
    let _ = std::io::Write::write_fmt(
        &mut std::io::stderr(),
        format_args!(
            "[watchdog-stack] {landed_ms} {tag} interrupt landed; terminating={terminating}\n"
        ),
    );
    v8::scope!(let hs, &mut isolate);
    // SAFETY: `HandleScope<'i, C>`'s C parameter exists only as PhantomData,
    // so HandleScope<'i, ()> and HandleScope<'i, Context> share a layout, and
    // re-borrowing the live HandleScope as the Context-flavored PinScope the
    // StackTrace API wants is sound. An earlier version entered a synthetic
    // Context here (Context::new + ContextScope) and capture saw 0 frames;
    // entering no context at all rules that interplay out.
    let scope: &v8::PinScope<'_, '_> = unsafe { std::mem::transmute(&*hs) };
    let Some(trace) = v8::StackTrace::current_stack_trace(scope, 24) else {
        let _ = std::io::Write::write_fmt(
            &mut std::io::stderr(),
            format_args!("[watchdog-stack] {landed_ms} no stack available\n"),
        );
        return;
    };
    let count = trace.get_frame_count().min(24);
    let _ = std::io::Write::write_fmt(
        &mut std::io::stderr(),
        format_args!("[watchdog-stack] {landed_ms} {count} frames (top first):\n"),
    );
    for i in 0..count {
        let Some(frame) = trace.get_frame(scope, i) else {
            continue;
        };
        let fn_name = frame
            .get_function_name(scope)
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let script = frame
            .get_script_name(scope)
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let fn_name = if fn_name.is_empty() {
            "<anon>"
        } else {
            &fn_name
        };
        // Minified bundles are one line, so name+line:col can't tell 54 inline
        // scripts apart — the V8 script id (compile order) plus a source
        // prefix can. Prefix only on the top frame to keep samples cheap.
        let source_tag = if i == 0 {
            let prefix: String = frame
                .get_script_source(scope)
                .map(|s| {
                    s.to_rust_string_lossy(scope)
                        .chars()
                        .take(80)
                        .map(|c| if c == '\n' { ' ' } else { c })
                        .collect()
                })
                .unwrap_or_default();
            format!(" id={} src≈[{}]", frame.get_script_id(), prefix)
        } else {
            format!(" id={}", frame.get_script_id())
        };
        let _ = std::io::Write::write_fmt(
            &mut std::io::stderr(),
            format_args!(
                "[watchdog-stack]   #{i} {fn_name} @ {script}:{}:{}{source_tag}\n",
                frame.get_line_number(),
                frame.get_column()
            ),
        );
    }
}

/// Shared tail of every watchdog fire path. Honors `DITING_WATCHDOG_STACK_DUMP`
/// (request a stack dump, give the interrupt a moment to land mid-spin) before
/// terminating.
pub(crate) fn watchdog_terminate(handle: &IsolateHandle) {
    if stack_dump_enabled() {
        // Fire-time dumps are the fallback view; the armed sampler (see
        // spawn_watchdog) is the trustworthy one. 150ms per attempt is plenty
        // for a V8-visible spin (interrupts land at the next stack check);
        // an op-bound spin can't be reached at all.
        handle.request_interrupt(dump_spin_stack, std::ptr::null_mut());
        std::thread::sleep(std::time::Duration::from_millis(150));
        handle.request_interrupt(dump_spin_stack, std::ptr::null_mut());
        std::thread::sleep(std::time::Duration::from_millis(150));
    }
    handle.terminate_execution();
}
