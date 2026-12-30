use super::*;

/// Holds PRIVATE_NET_ENV_LOCK for the test's duration and clears
/// DITING_ALLOW_PRIVATE_NETWORK on exit so the ambient env never leaks
/// into the next test (several diting_net tests assert on the unset
/// state). The field is the point: holding the guard is what locks.
#[allow(dead_code)]
pub(super) struct NetGuard(std::sync::MutexGuard<'static, ()>);
impl Drop for NetGuard {
    fn drop(&mut self) {
        // SAFETY: serialized test-only process env mutation.
        unsafe { std::env::remove_var("DITING_ALLOW_PRIVATE_NETWORK") };
    }
}
pub(super) fn net_test_guard() -> NetGuard {
    let guard = crate::PRIVATE_NET_ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    // SAFETY: serialized test-only process env mutation.
    unsafe { std::env::set_var("DITING_ALLOW_PRIVATE_NETWORK", "1") };
    NetGuard(guard)
}

/// Same discipline for the nav-chain knob: the default-cap exhaustion
/// test and the raised-cap test must not interleave their env writes —
/// an unguarded "12" leaking into a concurrent navigate() would let the
/// exhaustion test sail past the cap it exists to pin.
#[allow(dead_code)] // the guard field is never read; holding it is the effect
struct NavChainGuard(std::sync::MutexGuard<'static, ()>);
impl Drop for NavChainGuard {
    fn drop(&mut self) {
        // SAFETY: serialized test-only process env mutation.
        unsafe { std::env::remove_var("DITING_NAV_CHAIN_LIMIT") };
    }
}
static NAV_CHAIN_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
fn nav_chain_guard() -> NavChainGuard {
    let guard = NAV_CHAIN_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    NavChainGuard(guard)
}

/// #66 busy-limit knob: the freeze test shrinks the window to 2s and
/// must restore the unset ambient state so no other test's pump
/// accounts against a 2s window.
#[allow(dead_code)] // holding the guard is the effect
struct BusyLimitGuard(std::sync::MutexGuard<'static, ()>);
impl Drop for BusyLimitGuard {
    fn drop(&mut self) {
        // SAFETY: serialized test-only process env mutation.
        unsafe { std::env::remove_var("DITING_JS_BUSY_LIMIT_SECS") };
    }
}
static BUSY_LIMIT_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
fn busy_limit_guard(secs: &str) -> BusyLimitGuard {
    let guard = BUSY_LIMIT_ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    // SAFETY: serialized test-only process env mutation.
    unsafe { std::env::set_var("DITING_JS_BUSY_LIMIT_SECS", secs) };
    BusyLimitGuard(guard)
}

/// #203 stylesheet budget knob: the commit-hostage test shrinks the
/// budget to 300ms and must restore the unset ambient state so other
/// navigations don't commit without sheets that merely load slowly.
#[allow(dead_code)] // holding the guard is the effect
struct SheetBudgetGuard(std::sync::MutexGuard<'static, ()>);
impl Drop for SheetBudgetGuard {
    fn drop(&mut self) {
        // SAFETY: serialized test-only process env mutation.
        unsafe { std::env::remove_var("DITING_STYLESHEET_TIMEOUT_MS") };
    }
}
static SHEET_BUDGET_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
fn sheet_budget_guard(ms: &str) -> SheetBudgetGuard {
    let guard = SHEET_BUDGET_ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    // SAFETY: serialized test-only process env mutation.
    unsafe { std::env::set_var("DITING_STYLESHEET_TIMEOUT_MS", ms) };
    SheetBudgetGuard(guard)
}

/// Multi-path local HTTP server on 127.0.0.1. Bodies are owned Strings so
/// a route can embed the port of another server (cross-origin tests).
/// Answers up to 64 requests: one navigation may pull the document plus
/// stylesheets and scripts. Unmatched paths get a 404.
fn local_http_server(routes: Vec<(&'static str, u16, String)>) -> u16 {
    local_http_server_typed(
        routes
            .into_iter()
            .map(|(p, s, b)| (p, s, "text/html", b))
            .collect(),
    )
}

/// `local_http_server` with a per-route Content-Type (batch 2: response
/// bodies store text lossy-UTF-8 vs binary base64, so tests need to
/// control it).
fn local_http_server_typed(routes: Vec<(&'static str, u16, &'static str, String)>) -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        for _ in 0..64 {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut buf = [0u8; 8192];
            let n = stream.read(&mut buf).unwrap_or(0);
            let path = String::from_utf8_lossy(&buf[..n])
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("/")
                .to_string();
            let (status, ctype, body) = if path.starts_with("/__echo") {
                // Request-echo route: the raw request head back as the
                // body, so a test can pin exactly what the transport put
                // on the wire (header name/value stringification, group
                // survival) without a recording side channel.
                let head = String::from_utf8_lossy(&buf[..n]);
                let head = head.split("\r\n\r\n").next().unwrap_or("").to_string();
                (200u16, "text/plain", head)
            } else {
                routes
                    .iter()
                    .find(|(p, _, _, _)| *p == path)
                    .map(|(_, s, c, b)| (*s, *c, b.clone()))
                    .unwrap_or((404, "text/html", String::new()))
            };
            let response = format!(
                "HTTP/1.1 {status}\r\ncontent-type: {ctype}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.write_all(body.as_bytes());
            let _ = stream.flush();
        }
    });
    port
}

/// `local_http_server_typed` for bodies that are not valid UTF-8 (the
/// GBK tests). Byte-exact on the wire.
fn local_http_server_bytes(routes: Vec<(&'static str, u16, &'static str, Vec<u8>)>) -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        for _ in 0..64 {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut buf = [0u8; 8192];
            let n = stream.read(&mut buf).unwrap_or(0);
            let path = String::from_utf8_lossy(&buf[..n])
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("/")
                .to_string();
            let (status, ctype, body) = routes
                .iter()
                .find(|(p, _, _, _)| *p == path)
                .map(|(_, s, c, b)| (*s, *c, b.clone()))
                .unwrap_or((404, "text/html", Vec::new()));
            let response = format!(
                "HTTP/1.1 {status}\r\ncontent-type: {ctype}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.write_all(&body);
            let _ = stream.flush();
        }
    });
    port
}

pub(super) fn test_page() -> Page {
    let context = Arc::new(BrowserContext::with_storage_and_network(
        "test".into(),
        None,
        false,
        None,
        None,
        true, // allow_private_network: tests talk to 127.0.0.1
        None,
    ));
    let mut page = Page::new("page-test".into(), context);
    // The engine suite asserts real boxes. Production pages stay Mock
    // until a face opts in.
    page.set_layout_policy(LayoutPolicy::OnDemand);
    page
}

// ---- pure functions -------------------------------------------------

/// #236: the result-shaped eval twin must carry watchdog terminations to
/// the caller — click_xy relies on it to report "dispatch incomplete"
/// instead of success. (A JS-level `throw` is deliberately NOT an error
/// here: wrap_expression folds script exceptions into a null completion
/// value, engine-wide CDP semantics — the terminate path is the one the
/// interaction chain needs.) The Null-returning wrapper keeps its old
/// face (fold to Null).
/// #240: a watchdog-stormed realm parked whole pump slices
/// (`storm_hot_until`) with zero event-loop work. The wait loop rides
/// this pump, so while a flow polled its predicate the page's OWN
/// fire-and-forget timers never delivered (doudian's 45s abort timer,
/// xhs CAS's post-success navigation) — while the eval-await path pumps
/// through resolve_promises_until and never sees the branch, the
/// issue's "eval-await alive, fire-then-wait dead" split. A stormed
/// slice now runs one bounded 50ms burst like the busy-freeze branch.
#[tokio::test(flavor = "current_thread")]
async fn storm_backoff_slice_still_delivers_short_timers() {
    let mut p = test_page();
    p.navigate("about:blank").await.unwrap();
    p.evaluate("window.__T = 0; setTimeout(() => { window.__T = 1; }, 10);");
    // Simulate the watchdog-storm backoff settle_until_idle arms after a
    // terminated pump; 900ms of wait-loop slices run inside its window.
    p.storm_hot_until = Some(tokio::time::Instant::now() + std::time::Duration::from_secs(2));
    for _ in 0..6 {
        p.pump_event_loop_slice(150).await;
    }
    assert_eq!(
        p.evaluate("window.__T"),
        serde_json::json!(1.0),
        "a stormed realm's pump slices must still deliver the page's own short timers"
    );
}

/// #240: busy_frozen is the sibling of storm_hot_until on the wait-loop
/// pump. Throttle (not park) already landed in #203 — this pins that a
/// hand-armed freeze still delivers the page's own short timers across
/// wait-loop slices, same contract as `storm_backoff_slice_still_delivers_short_timers`.
#[tokio::test(flavor = "current_thread")]
async fn busy_frozen_slice_still_delivers_short_timers() {
    let mut p = test_page();
    p.navigate("about:blank").await.unwrap();
    p.evaluate("window.__T = 0; setTimeout(() => { window.__T = 1; }, 10);");
    p.busy_frozen = true;
    for _ in 0..6 {
        p.pump_event_loop_slice(150).await;
    }
    assert_eq!(
        p.evaluate("window.__T"),
        serde_json::json!(1.0),
        "a busy-frozen realm's pump slices must still deliver the page's own short timers"
    );
}

/// #240: once #66 tripped, the freeze was sticky until Navigate/SetContent
/// rebuilt the realm — a heavy boot left the session at 25% for life even
/// after the page cooled (the "realm-rebuild-level storm" face). A cool
/// burst (quiet page, V8 active ≪ 50ms budget) must clear the flag without
/// a document swap.
#[tokio::test(flavor = "current_thread")]
async fn busy_frozen_cools_without_realm_rebuild() {
    let mut p = test_page();
    p.navigate("about:blank").await.unwrap();
    // No burner — only a short timer so the burst has something to do,
    // then the loop goes quiescent. Hand-arm the freeze like a prior
    // heavy boot would have left it.
    p.evaluate("window.__T = 0; setTimeout(() => { window.__T = 1; }, 10);");
    p.busy_frozen = true;
    for _ in 0..6 {
        p.pump_event_loop_slice(150).await;
    }
    assert!(
        !p.js_busy_frozen(),
        "a cooled realm must unfreeze without Navigate/SetContent"
    );
    assert_eq!(
        p.evaluate("window.__T"),
        serde_json::json!(1.0),
        "cool-down slices must still deliver the page's short timers"
    );
}

/// 11f wall-clock burst rate limit: churned slices (a polling client's
/// commands preempt every park) must not turn the frozen throttle into a
/// burst-only loop. Eight 100ms slices are 800ms of wall — rate-limited
/// bursts fire at most at 0/200/400/600ms (~4×50ms of V8), while the
/// unlimited shape fed a burst per slice (8×50ms).
#[tokio::test(flavor = "current_thread")]
async fn busy_frozen_burst_rate_is_wall_clocked_under_slice_churn() {
    let mut p = test_page();
    p.navigate("about:blank").await.unwrap();
    p.evaluate("setInterval(() => { const s = Date.now(); while (Date.now() - s < 30) {} }, 10);");
    p.busy_frozen = true;
    let active = p.js.as_ref().unwrap().v8_active_ns();
    for _ in 0..8 {
        p.pump_event_loop_slice(100).await;
    }
    let gained = p.js.as_ref().unwrap().v8_active_ns() - active;
    assert!(
        gained < 300_000_000,
        "burst duty must stay wall-clocked under churn, gained {}ms of v8 in 800ms of wall",
        gained / 1_000_000
    );
    assert!(
        gained > 80_000_000,
        "the freeze still feeds the page — bursts must fire, gained {}ms",
        gained / 1_000_000
    );
}

/// 11f probe token bucket: the command probe used to lift the freeze until
/// the trailing window re-tripped — 30s+ of full speed per command, so a
/// polling client held a burner at 98% indefinitely. Now the lift spends
/// wall time 1:1 from a budget that re-accrues at a quarter of wall: an
/// empty budget denies the grant outright, a granted slice spends down
/// into denial.
#[tokio::test(flavor = "current_thread")]
async fn busy_probe_spends_budget_and_denies_when_drained() {
    let mut p = test_page();
    p.navigate("about:blank").await.unwrap();
    // A burner keeps the freeze armed across the slices — a quiet page's
    // first throttled burst trips the #240 cool-burst clear, which is the
    // correct behavior for cooled realms but orthogonal to the bucket.
    p.evaluate("setInterval(() => { const s = Date.now(); while (Date.now() - s < 30) {} }, 10);");
    p.busy_frozen = true;

    // Empty budget: the probe stays armed but no slice grants it.
    p.probe_budget_ns = 0;
    p.probe_tick = None;
    p.note_command_arrived();
    p.pump_event_loop_slice(150).await;
    assert!(
        p.busy_probe_pending,
        "an empty budget must deny the probe — polling must not lift the freeze for free"
    );

    // Seed exactly the minimum grant: one full-speed slice spends ~its
    // wall time, dropping the budget under the minimum — the very next
    // command is denied again.
    p.probe_budget_ns = 250_000_000;
    p.probe_tick = Some(tokio::time::Instant::now());
    p.pump_event_loop_slice(150).await;
    assert!(
        !p.busy_probe_pending,
        "a funded probe must be granted and consumed"
    );
    assert!(
        p.probe_budget_ns < 250_000_000,
        "the granted slice must spend wall time out of the budget, got {}ns left",
        p.probe_budget_ns
    );
    p.note_command_arrived();
    p.pump_event_loop_slice(150).await;
    assert!(
        p.busy_probe_pending,
        "a drained budget must deny the next probe — the aggregate lift caps at a quarter of wall"
    );
}

/// #230: a boot that queues tens of thousands of delay-0 timers must
/// drain at pass speed, not at one timer-wheel tick per trampoline
/// batch plus an O(n) shift per item. Before the fix tokio's 1ms wheel
/// taxed every op_sleep(0) round-trip (measured 1154µs while the JS
/// under it cost 55ns/item) and _mtQueue.shift() memmoved the whole
/// backing store per item (~110µs/item at idle-pump cadence) — a
/// 340k-timer fxg boot drained at ~5.7k/s, so a 100ms probe armed
/// mid-storm waited 46-59s. The zero sleep now completes at the first
/// drive and the queue consumes under a head cursor: 340k in ~150ms on
/// the dev box. This pins the order of magnitude, not an exact number
/// — 30k items must fully drain inside 3s of slices (the pre-fix
/// shape needed ~5s here; a healthy build does it in well under
/// 100ms even on a loaded runner).
#[tokio::test(flavor = "current_thread")]
async fn boot_timer_backlog_drains_at_pass_speed() {
    let mut p = test_page();
    p.navigate("about:blank").await.unwrap();
    p.evaluate(concat!(
        "window.__n = 0;",
        "for (let i = 0; i < 30000; i++)",
        "  setTimeout(() => { window.__n++; }, 0);"
    ));
    // A debug build on a 2-core CI runner drains ~1.8k timers per 100ms
    // slice (a dev box ~3.4k), so a flat 1s budget sat on the edge and
    // flaked. 3s of slices is still under half the pre-fix drain time
    // (~5s for 30k items), which is what this test pins.
    for _ in 0..30 {
        p.pump_event_loop_slice(100).await;
        if p.evaluate("window.__n").as_f64() == Some(30_000.0) {
            break;
        }
    }
    // V8 hands every JSON number back as f64 — assert on that face
    // (as_u64() is always None here, serde stores it as f64).
    assert_eq!(
        p.evaluate("window.__n").as_f64(),
        Some(30_000.0),
        "30k delay-0 timers must fully drain inside 3s of pump slices"
    );
}

/// A hydration burst can leave the DOM byte-identical for a whole quiet
/// window while its macrotask backlog still holds the final mutation. Vuetify
/// boots show exactly that shape: extraction used to win the race against the
/// queued work and miss the drawer/banner anchors. `domstable` must treat a
/// deep backlog as unsettled even when `dom_epoch` is quiet.
#[tokio::test(flavor = "current_thread")]
async fn domstable_waits_out_deep_macrotask_backlog() {
    let mut p = test_page();
    p.navigate("about:blank").await.unwrap();
    p.evaluate(concat!(
        "window.__ticks = 0;",
        "window.__ids = [];",
        "for (let chain = 0; chain < 25; chain++)",
        "  window.__ids.push(setInterval(() => {",
        "    const end = Date.now() + 1;",
        "    while (Date.now() < end) {}",
        "    window.__ticks++;",
        "    if (window.__ticks === 2000) {",
        "      window.__ids.forEach(clearInterval);",
        "      document.body.setAttribute('data-hydrated', 'yes');",
        "    }",
        "  }, 1));"
    ));
    p.wait_dom_stable(0, 8_000).await;
    assert_eq!(
        p.evaluate("document.body.getAttribute('data-hydrated')")
            .as_str(),
        Some("yes"),
        "domstable returned before the deep backlog delivered its hydration mutation"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn domstable_bridges_lazy_observer_waterfall_without_waiting_on_distant_noop_timers() {
    let mut p = test_page();
    p.navigate("about:blank").await.unwrap();
    p.evaluate(concat!(
        "document.body.innerHTML = '<div id=\"stage\">1</div>';",
        "setTimeout(() => {",
        "  document.getElementById('stage').textContent = '2';",
        "  setTimeout(() => {",
        "    document.getElementById('stage').textContent = '3';",
        "  }, 800);",
        "}, 250);",
        // Distant 7s no-op observer-style timer: must not force wait_dom_stable
        // to sit out the full 7s once the 1.2s runtime stability window closes.
        "setTimeout(() => {}, 7000);"
    ));
    let t0 = std::time::Instant::now();
    p.wait_dom_stable(0, 8_000).await;
    let elapsed = t0.elapsed();
    assert_eq!(
        p.evaluate("document.getElementById('stage').textContent")
            .as_str(),
        Some("3"),
        "domstable exited before the 800ms second-stage mutation landed"
    );
    assert!(
        elapsed < std::time::Duration::from_millis(4_500),
        "domstable should finish after ~1.2s quiet window, not wait on 7s no-op timer (took {elapsed:?})"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn evaluate_with_timeout_result_carries_termination() {
    let mut p = test_page();
    p.navigate("about:blank").await.unwrap();
    let err = p
        .evaluate_with_timeout_result("while (true) {}", std::time::Duration::from_millis(200))
        .expect_err("a watchdog termination must surface as Err");
    assert!(
        err.contains("timed out"),
        "the termination must ride along: {err}"
    );
    // The legacy wrapper folds the same termination into Null — unchanged.
    let folded = p.evaluate_with_timeout("1 + 1", std::time::Duration::from_secs(5));
    assert_eq!(
        folded,
        serde_json::json!(2.0),
        "page must survive the termination"
    );
}

#[test]
fn subresource_allowed_policy_matrix() {
    let http_page = Url::parse("http://example.com/page").ok();
    let file_page = Url::parse("file:///tmp/x.html").ok();
    assert!(super::load::subresource_allowed(
        http_page.as_ref(),
        "https://cdn.example.com/a.js"
    ));
    assert!(super::load::subresource_allowed(
        http_page.as_ref(),
        "data:text/javascript,1"
    ));
    assert!(!super::load::subresource_allowed(
        http_page.as_ref(),
        "file:///etc/passwd"
    ));
    assert!(super::load::subresource_allowed(
        file_page.as_ref(),
        "file:///tmp/sibling.js"
    ));
    assert!(!super::load::subresource_allowed(
        http_page.as_ref(),
        "javascript:alert(1)"
    ));
    assert!(!super::load::subresource_allowed(
        http_page.as_ref(),
        "not a url"
    ));
    // No page URL yet (pre-navigation): http(s) is still fine — there is
    // nothing origin-sensitive to protect yet — but file: stays blocked.
    assert!(super::load::subresource_allowed(
        None,
        "https://example.com/a.js"
    ));
    assert!(!super::load::subresource_allowed(
        None,
        "file:///etc/passwd"
    ));
}

#[test]
fn cross_scheme_to_file_matrix() {
    assert!(super::navigate::cross_scheme_to_file(
        "http://a.com/",
        "file:///etc/passwd"
    ));
    assert!(super::navigate::cross_scheme_to_file(
        "https://a.com/",
        "FILE:///etc/passwd"
    ));
    assert!(!super::navigate::cross_scheme_to_file(
        "file:///tmp/a",
        "file:///tmp/b"
    ));
    assert!(!super::navigate::cross_scheme_to_file(
        "http://a.com/",
        "https://b.com/"
    ));
    // Unparseable source is treated as non-file: block.
    assert!(super::navigate::cross_scheme_to_file(
        "::not-a-url::",
        "file:///etc/passwd"
    ));
}

#[test]
fn navigation_referrer_matrix() {
    let same = |a: &str, b: &str| {
        diting_net::client::HttpClient::navigation_referrer(
            &Url::parse(a).unwrap(),
            &Url::parse(b).unwrap(),
        )
    };
    // Same-origin: full URL, fragment and credentials stripped.
    assert_eq!(
        same("http://example.com/a#frag", "http://example.com/b"),
        "http://example.com/a"
    );
    assert_eq!(
        same("http://user:pw@example.com/a", "http://example.com/b"),
        "http://example.com/a"
    );
    // Cross-origin: origin + '/' only.
    assert_eq!(
        same("http://example.com/a/b?c=1", "http://other.com/d"),
        "http://example.com/"
    );
    // Downgrade and non-HTTP schemes: nothing.
    assert_eq!(same("https://example.com/a", "http://example.com/b"), "");
    assert_eq!(same("file:///tmp/a", "http://example.com/b"), "");
}

#[test]
fn decode_data_uri_variants() {
    assert_eq!(
        super::load::decode_data_uri("data:text/html,%3Cp%3Ehi%3C/p%3E"),
        Some(b"<p>hi</p>".to_vec())
    );
    assert_eq!(
        super::load::decode_data_uri("data:application/js;base64,d2luZG93LmE9MQ=="),
        Some(b"window.a=1".to_vec())
    );
    // Base64 with embedded whitespace is tolerated.
    assert_eq!(
        super::load::decode_data_uri("data:;base64,\n aGk="),
        Some(b"hi".to_vec())
    );
    assert_eq!(super::load::decode_data_uri("data:no-comma"), None);
    assert_eq!(super::load::decode_data_uri("http://example.com/"), None);
}

#[test]
fn escape_for_js_template_literal_blocks_breakouts() {
    // Exact escaped forms: every breakout character becomes a backslash
    // escape, so no unescaped ` or ${ can terminate the literal early.
    assert_eq!(
        super::navigate::escape_for_js_template_literal("a`b${c}"),
        "a\\`b\\${c}"
    );
    assert_eq!(
        super::navigate::escape_for_js_template_literal("x\u{2028}y\u{2029}"),
        "x\\u2028y\\u2029"
    );
    // \n has no dedicated arm; it falls through the generic <0x20 branch.
    assert_eq!(
        super::navigate::escape_for_js_template_literal("\0\r\n"),
        "\\0\\r\\u000a"
    );
    assert_eq!(
        super::navigate::escape_for_js_template_literal("plain"),
        "plain"
    );
}

// ---- history --------------------------------------------------------

#[test]
fn push_history_dedupes_consecutive_and_truncates_forward() {
    let mut p = test_page();
    p.push_history("http://a/1".into());
    p.push_history("http://a/1".into()); // duplicate: ignored
    assert_eq!(p.history, vec!["http://a/1"]);
    p.push_history("http://a/2".into());
    assert_eq!(p.history_index, 1);
    p.set_history_index(0); // go back
    p.push_history("http://a/3".into()); // clobbers forward entry
    assert_eq!(p.history, vec!["http://a/1", "http://a/3"]);
    assert_eq!(p.history_index, 1);
    p.set_history_index(99); // out of bounds: no-op
    assert_eq!(p.history_index, 1);
}

// ---- no-network navigations ------------------------------------------

#[test]
fn user_preload_group_survives_the_running_group() {
    let mut p = test_page();
    p.set_user_preload_scripts(vec!["window.__user = 1;".into()]);
    p.set_preload_scripts(vec![
        "window.__user = 1;".into(),
        "window.__recipe = 1;".into(),
    ]);
    assert_eq!(
        p.user_preload_scripts(),
        ["window.__user = 1;".to_string()].as_slice()
    );
}

#[tokio::test(flavor = "current_thread")]
async fn about_blank_initializes_realm_and_runs_preload_scripts() {
    let mut p = test_page();
    p.set_preload_scripts(vec!["window.__pre = 'yes';".into()]);
    p.navigate("about:blank").await.unwrap();
    assert_eq!(p.lifecycle, LifecycleState::Loaded);
    assert_eq!(p.evaluate("window.__pre"), serde_json::json!("yes"));
    assert_eq!(p.url_string(), "about:blank");
}

#[tokio::test(flavor = "current_thread")]
async fn data_uri_document_executes_script_and_sets_title() {
    let mut p = test_page();
    p.navigate(
        "data:text/html,%3Cscript%3Ewindow.__x%3D'ran'%3C/script%3E%3Ctitle%3ET%3C/title%3E",
    )
    .await
    .unwrap();
    assert_eq!(p.evaluate("window.__x"), serde_json::json!("ran"));
    assert_eq!(p.title(), "T");
}

/// A page left at the production default (`Mock`) still cascades, so
/// stylesheet `display` and `color` reach `innerText` and
/// `getComputedStyle`, but it never builds a box tree: `getBoundingClientRect`
/// stays on the synthetic 100px cell instead of the declared width.
#[cfg(feature = "screenshot")]
#[tokio::test(flavor = "current_thread")]
async fn mock_layout_keeps_cascade_and_synthetic_boxes() {
    let context = Arc::new(BrowserContext::with_storage_and_network(
        "test".into(),
        None,
        false,
        None,
        None,
        true,
        None,
    ));
    let mut p = Page::new("page-test".into(), context);
    assert_eq!(p.layout_policy(), LayoutPolicy::Mock);
    p.navigate(
        "data:text/html,<style>p{display:none}.d{width:400px;color:rgb(1,2,3)}</style><p>secret</p><div class=d>x</div>",
    )
    .await
    .unwrap();
    let text = p
        .evaluate("document.body.innerText")
        .as_str()
        .unwrap_or("")
        .to_string();
    assert!(
        !text.contains("secret"),
        "stylesheet display:none must hide the paragraph, got {text:?}"
    );
    assert!(
        text.contains('x'),
        "the visible div must remain in innerText, got {text:?}"
    );
    assert_eq!(
        p.evaluate("document.querySelector('.d').getBoundingClientRect().width")
            .as_f64(),
        Some(100.0),
        "Mock geometry stays on the synthetic cell, not the declared 400px"
    );
    let color = p
        .evaluate("getComputedStyle(document.querySelector('.d')).color")
        .as_str()
        .unwrap_or("")
        .replace(' ', "");
    assert!(
        color.starts_with("rgb(1,2,3"),
        "Mock cascade must still answer the stylesheet color, got {color}"
    );
}

/// #278: the command-boundary layout release is rev-quiet — a release
/// changes no pixels, so the damage signature's rev half must hold
/// (the band frame cache keeps hitting across it) — and the next
/// geometry read rebuilds byte-identical output from the same DOM.
#[cfg(feature = "screenshot")]
#[tokio::test(flavor = "current_thread")]
async fn release_layout_is_rev_quiet_and_rebuilds_identically() {
    let mut p = test_page();
    p.navigate("data:text/html,%3Cdiv%20id%3Dx%20style%3D%22width%3A120px%3Bheight%3A40px%22%3Eword%3C%2Fdiv%3E")
            .await
            .unwrap();
    let probe = "JSON.stringify(document.getElementById('x').getBoundingClientRect())";
    let first = p.evaluate(probe);
    let rev = p.layout_rev();
    p.release_layout();
    assert_eq!(
        p.layout_rev(),
        rev,
        "release must not move the invalidation rev — no pixels changed"
    );
    let second = p.evaluate(probe);
    assert_eq!(
        second, first,
        "geometry rebuilds identically after the release"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn classic_script_cannot_see_later_parser_scripts() {
    // #120: KISSY-style loaders locate their own <script> by reverse-
    // scanning document.getElementsByTagName('script'). Chrome runs a
    // classic script before the parser has inserted any LATER script
    // elements, so that scan must not see them — with the whole DOM
    // pre-built, the scan would find a later combo <script> and derive a
    // wrong loader base. Dynamically inserted scripts are visible the
    // moment they land, and after the classic phase everything is.
    let port = local_http_server(vec![(
        "/a",
        200,
        "<script>window.__a = document.getElementsByTagName('script').length;\n\
             var d = document.createElement('script');\n\
             d.textContent = 'window.__dyn = document.getElementsByTagName(\"script\").length;';\n\
             document.head.appendChild(d);\n\
             window.__aDyn = document.getElementsByTagName('script').length;</script>\n\
             <script>window.__b = document.getElementsByTagName('script').length;</script>\n\
             <script></script>"
            .to_string(),
    )]);
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/a"))
        .await
        .unwrap();
    // Script A: only itself (later parser scripts B/C hidden; the dynamic
    // script lands after the first count).
    assert_eq!(p.evaluate("window.__a"), serde_json::json!(1.0));
    assert_eq!(p.evaluate("window.__aDyn"), serde_json::json!(2.0));
    // Script B: A + dynamic + itself; C still hidden.
    assert_eq!(p.evaluate("window.__b"), serde_json::json!(3.0));
    // The dynamic script executes via the pump (race vs. the remaining
    // classic scripts — Chrome has the same ambiguity for plain
    // appendChild scripts); the pin is that it ran at all and that its
    // own tag was visible to it (map-absence rule), not its exact count.
    assert_eq!(p.evaluate("window.__dyn >= 2"), serde_json::json!(true));
    assert_eq!(
        p.evaluate("document.getElementsByTagName('script').length"),
        serde_json::json!(4.0)
    );
    assert_eq!(
        p.evaluate("document.scripts.length"),
        serde_json::json!(4.0)
    );
}

/// #120: Chrome's non-standard but load-bearing `zoom` — Tmall-class
/// publish UIs size their whole panel in design coordinates and set
/// `zoom: viewport/1280` on the wrapper. Every declaration-class size
/// (px width/height, the px halves of calc, padding/border/margin,
/// insets, font size, replaced-element naturals and presentational-hint
/// attrs) renders scaled; percentages resolve against the scaled parent
/// box; the factor inherits and nested factors multiply.
/// Layout-dependent (#276 P2-8 side-debt): zoom geometry rides the
/// screenshot-gated layout stack — meaningless without it.
#[cfg(feature = "screenshot")]
#[tokio::test(flavor = "current_thread")]
async fn css_zoom_scales_geometry_and_inherits() {
    let _g = net_test_guard();
    let port = local_http_server(vec![(
            "/z",
            200,
            r#"<html><head><style>
                 #plain { zoom: 0.5; width: 200px; }
                 #kid { width: 50%; height: 30px; }
                 #gk { width: 100px; }
               </style></head><body>
               <div id="plain"><div id="kid"><div id="gk"></div></div></div>
               <div style="zoom:0.5"><div style="zoom:2"><div id="net1" style="width:100px"></div></div></div>
               <div style="zoom:150%"><div id="pct" style="width:100px"></div></div>
               <img id="im" width="100" height="80" style="zoom:0.5">
               <span id="s1">x</span>
               <span style="zoom:2"><span id="s2">x</span></span>
               </body></html>"#
                .to_string(),
        )]);
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/z"))
        .await
        .unwrap();
    let mut w = |sel: &str, prop: &str| {
        p.evaluate(&format!(
            "document.querySelector('{sel}').getBoundingClientRect().{prop}"
        ))
        .as_f64()
        .unwrap()
    };
    // zoom scales the element's own px width; the computed style carries
    // the scaled used value like Chrome's resolved width.
    assert_eq!(w("#plain", "width"), 100.0);
    // Percentages resolve against the SCALED parent content box
    // (200×0.5 = 100 → 50%), and the child's own px height scales.
    assert_eq!(w("#kid", "width"), 50.0);
    assert_eq!(w("#kid", "height"), 15.0);
    // The factor inherits: a grandkid with no zoom of its own still
    // renders at half size.
    assert_eq!(w("#gk", "width"), 50.0);
    // Nested factors multiply: 0.5 × 2 = 1.
    assert_eq!(w("#net1", "width"), 100.0);
    // Percentage syntax folds to the number form.
    assert_eq!(w("#pct", "width"), 150.0);
    // Replaced naturals and presentational-hint attrs scale.
    assert_eq!(w("#im", "width"), 50.0);
    assert_eq!(w("#im", "height"), 40.0);
    // Font size scales with it — the line box of the zoomed span is
    // ~2× its unscaled sibling.
    let (h1, h2) = (w("#s1", "height"), w("#s2", "height"));
    assert!(
        (h2 / h1 - 2.0).abs() < 0.3,
        "zoomed line box {h2} should be ~2x unzoomed {h1}"
    );
    // And the sheet still reports the authored factor to CSSOM readers.
    assert_eq!(
        p.evaluate("getComputedStyle(document.querySelector('#plain')).zoom"),
        serde_json::json!("0.5")
    );
}

/// #120: `font-size: 0` text — the whitespace-killing idiom; Fusion's
/// `.next-input` sets it and its icon `<i>`s inherit — must measure and
/// occupy nothing. rustybuzz shapes size-0 runs at the raw upem scale,
/// so a single 'x' measured ~500 px and PUA icon glyphs ~1000+, blowing
/// every select arrow's 1px table-cell trick out to 2178 px on the Tmall
/// publish page (the form-squeezed-right residual after the zoom fix).
#[tokio::test(flavor = "current_thread")]
async fn font_size_zero_text_occupies_nothing() {
    let port = local_http_server(vec![(
        "/fs0",
        200,
        format!(
            r#"<html><head><style>.ib{{display:inline-block;border:1px solid}}</style></head><body>
               <span class="ib" id="z" style="font-size:0">x</span>
               <span class="ib" id="pua" style="font-size:0">{pua}</span>
               <span class="ib" id="s16" style="font-size:16px">x</span>
               </body></html>"#,
            pua = '\u{e63d}'
        ),
    )]);
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/fs0"))
        .await
        .unwrap();
    let mut w = |id: &str| {
        p.evaluate(&format!(
            "document.getElementById('{id}').getBoundingClientRect().width"
        ))
        .as_f64()
        .unwrap()
    };
    // Zero-size text occupies nothing: the boxes are their 2px borders
    // alone, not the ~500/~1000px raw design-unit advances.
    assert_eq!(w("z"), 2.0);
    assert_eq!(w("pua"), 2.0);
    // The control: 16px text still measures its glyph.
    assert!(w("s16") > 4.0);
}

/// #123: a stylesheet that lands AFTER the first layout runs (KISSY
/// appends its `<link>` from script and the body arrives a beat later)
/// must reach elements that already existed when the poisoned-era run
/// measured them — and must survive DOM churn after landing. The tmall
/// publish page's whole form collapses to min-content when the
/// incremental match cache carries pre-sheet hits forward forever.
#[cfg(feature = "screenshot")]
#[tokio::test(flavor = "current_thread")]
async fn late_stylesheet_applies_to_existing_elements_and_survives_churn() {
    let _g = net_test_guard();
    // ~600 nodes so single-subtree churn stamps stay under the mass
    // gates (4x slots) and the incremental path is the one exercised.
    let rows = (0..150)
        .map(|i| format!("<span class=\"late\" id=\"s{i}\">w</span>"))
        .collect::<Vec<_>>()
        .join("");
    let port = local_http_server(vec![
        (
            "/p",
            200,
            format!(
                "<html><head><style>.late{{color:red}}</style></head><body>\
                     <div id=\"w\">{rows}</div>\
                     <script>\
                     var l=document.createElement('link');\
                     l.rel='stylesheet';l.href='/late.css';\
                     document.head.appendChild(l);\
                     </script></body></html>"
            ),
        ),
        // The late sheet: rules that change BOTH cascade and geometry.
        (
            "/late.css",
            200,
            ".late{display:inline-block;width:50px}#w{display:flex;flex-direction:column}".into(),
        ),
    ]);
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/p"))
        .await
        .unwrap();
    // Wait until the sheet's rules are in CSSOM (fetch + parse done).
    for _ in 0..20 {
        if p.evaluate("document.styleSheets.length").as_f64() == Some(2.0) {
            break;
        }
        let _ = tokio::time::timeout(
            std::time::Duration::from_millis(50),
            p.js.as_mut().unwrap().run_event_loop(),
        )
        .await;
    }
    assert_eq!(
        p.evaluate("document.styleSheets.length").as_f64(),
        Some(2.0),
        "late sheet must be fetched and parsed into CSSOM"
    );
    // The late rules must now apply to elements that predate the sheet
    // (`.late`'s `inline-block` blockifies to `block` under `#w { display: flex }`,
    // CSS Flexbox 1 §4).
    assert_eq!(
        p.evaluate("getComputedStyle(document.getElementById('s0')).display"),
        serde_json::json!("block"),
        "late-sheet cascade must reach pre-existing elements"
    );
    assert_eq!(
        p.evaluate("document.getElementById('s0').getBoundingClientRect().width")
            .as_f64(),
        Some(50.0),
        "late-sheet geometry must reach pre-existing elements"
    );
    // Churn after landing: move the wrapper out and back (React-style
    // re-parent). The re-inserted subtree must keep matching the sheet.
    p.evaluate("var w=document.getElementById('w');var par=w.parentNode;par.removeChild(w);par.appendChild(w)");
    assert_eq!(
        p.evaluate("getComputedStyle(document.getElementById('s7')).display"),
        serde_json::json!("block"),
        "re-inserted subtree must still match the late sheet"
    );
    assert_eq!(
        p.evaluate("document.getElementById('s7').getBoundingClientRect().width")
            .as_f64(),
        Some(50.0),
    );
    // And a full re-render shape: replace the wrapper's children.
    p.evaluate("var w=document.getElementById('w');w.innerHTML=w.innerHTML;");
    assert_eq!(
        p.evaluate("getComputedStyle(document.getElementById('s3')).display"),
        serde_json::json!("block"),
        "innerHTML-rebuilt children must match the late sheet"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn navigate_blank_resets_state() {
    let mut p = test_page();
    p.set_title("stale");
    p.navigate_blank();
    assert_eq!(p.url_string(), "about:blank");
    assert_eq!(p.title(), "");
    assert_eq!(p.lifecycle, LifecycleState::Loaded);
    assert!(p.js.is_none());
}

/// Lazy blank realm: navigating to about:blank defers the realm — the
/// dominant `newPage()` → `goto()` shape must not build a blank realm
/// just to throw it away milliseconds later.
#[tokio::test(flavor = "current_thread")]
async fn blank_navigation_defers_the_realm() {
    let mut p = test_page();
    p.navigate("about:blank").await.unwrap();
    assert!(!p.has_js());
    assert!(p.has_deferred_blank_realm());
}

/// The first eval-side touch materializes the deferred realm with the
/// full eager wiring: the expression evaluates for real, and the preload
/// group (exposeFunction's shape) ran BEFORE it.
#[tokio::test(flavor = "current_thread")]
async fn eval_materializes_the_deferred_blank_realm_with_preloads() {
    let mut p = test_page();
    p.add_preload_script("globalThis.__preload_ran = 41;".to_string());
    p.navigate("about:blank").await.unwrap();
    assert!(!p.has_js());
    let val = p.evaluate("globalThis.__preload_ran + 1");
    assert_eq!(val.as_f64(), Some(42.0));
    assert!(p.has_js());
    assert!(!p.has_deferred_blank_realm());
}

/// The win the deferral exists for: a blank page navigated away before
/// any JS touch never builds the blank realm at all — the landing page
/// still gets exactly one working realm.
#[tokio::test(flavor = "current_thread")]
async fn blank_then_real_navigation_builds_only_the_landing_realm() {
    let port = local_http_server(vec![(
        "/landing",
        200,
        "<html><body><script>globalThis.__landed = (globalThis.__landed||0)+1;</script></body></html>"
            .to_string(),
    )]);
    let mut p = test_page();
    p.navigate("about:blank").await.unwrap();
    assert!(p.has_deferred_blank_realm());
    p.navigate(&format!("http://127.0.0.1:{port}/landing"))
        .await
        .unwrap();
    assert!(!p.has_deferred_blank_realm());
    assert!(p.has_js());
    let val = p.evaluate("globalThis.__landed");
    assert_eq!(val.as_f64(), Some(1.0));
}

#[test]
fn module_eval_budget_parses_override_and_default() {
    assert_eq!(super::scripts::module_eval_budget_from(None), 10_000);
    assert_eq!(
        super::scripts::module_eval_budget_from(Some("not-a-number")),
        10_000
    );
    assert_eq!(
        super::scripts::module_eval_budget_from(Some("30000")),
        30_000
    );
}

#[test]
fn env_init_script_reads_file_and_skips_empty() {
    assert_eq!(super::scripts::env_init_script_from(None), None);
    assert_eq!(
        super::scripts::env_init_script_from(Some("/nonexistent/init.js")),
        None
    );
    let dir = std::env::temp_dir().join("diting_init_script_test");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("probe.js");
    std::fs::write(&path, "window.__probed = true;").unwrap();
    assert_eq!(
        super::scripts::env_init_script_from(Some(path.to_str().unwrap())).as_deref(),
        Some("window.__probed = true;")
    );
    std::fs::write(&path, "   \n").unwrap();
    assert_eq!(
        super::scripts::env_init_script_from(Some(path.to_str().unwrap())),
        None
    );
    std::fs::remove_file(&path).ok();
}

// ---- navigation chains over a local server ---------------------------

#[tokio::test(flavor = "current_thread")]
async fn js_triggered_navigation_chain_lands_on_final_page() {
    let _g = net_test_guard();
    let port = local_http_server(vec![
            ("/a", 200, "<html><script>location.href = '/b';</script></html>".into()),
            ("/b", 200, "<html><head><title>B-Landed</title></head><body><script>window.__here = document.URL;</script></body></html>".into()),
        ]);
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/a"))
        .await
        .unwrap();
    assert_eq!(p.url_string(), format!("http://127.0.0.1:{port}/b"));
    assert_eq!(p.title(), "B-Landed");
    assert!(
        p.evaluate("window.__here")
            .as_str()
            .unwrap()
            .ends_with("/b")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn chain_hop_sets_same_origin_referrer() {
    let _g = net_test_guard();
    let port = local_http_server(vec![
        (
            "/a",
            200,
            "<html><script>location.href = '/b';</script></html>".into(),
        ),
        (
            "/b",
            200,
            "<html><script>window.__ref = document.referrer;</script></html>".into(),
        ),
    ]);
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/a"))
        .await
        .unwrap();
    assert_eq!(
        p.evaluate("window.__ref"),
        serde_json::json!(format!("http://127.0.0.1:{port}/a"))
    );
}

#[tokio::test(flavor = "current_thread")]
async fn cross_origin_chain_referrer_is_origin_only() {
    let _g = net_test_guard();
    // Different ports on 127.0.0.1 are different origins.
    let port_b = local_http_server(vec![(
        "/b",
        200,
        "<html><script>window.__ref = document.referrer;</script></html>".into(),
    )]);
    let port_a = local_http_server(vec![(
        "/a",
        200,
        format!("<html><script>location.href = 'http://127.0.0.1:{port_b}/b';</script></html>"),
    )]);
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port_a}/a"))
        .await
        .unwrap();
    assert_eq!(
        p.evaluate("window.__ref"),
        serde_json::json!(format!("http://127.0.0.1:{port_a}/"))
    );
}

#[tokio::test(flavor = "current_thread")]
async fn direct_navigation_leaves_referrer_empty() {
    let _g = net_test_guard();
    let port = local_http_server(vec![(
        "/a",
        200,
        "<html><script>window.__ref = document.referrer;</script></html>".into(),
    )]);
    let mut p = test_page();
    // An earlier navigation must not leak into the next one's referrer.
    p.navigate(&format!("http://127.0.0.1:{port}/a"))
        .await
        .unwrap();
    p.navigate(&format!("http://127.0.0.1:{port}/a"))
        .await
        .unwrap();
    assert_eq!(p.evaluate("window.__ref"), serde_json::json!(""));
}

// document.domain: the getter mirrors the origin's host (bilibili's
// log-reporter derives its cookie scope from `document.domain.split(".")`
// and died on undefined), and the legacy relaxation setter accepts the
// same host but rejects foreign values.
#[tokio::test(flavor = "current_thread")]
async fn document_domain_getter_and_legacy_setter() {
    let _g = net_test_guard();
    let port = local_http_server(vec![(
            "/a",
            200,
            "<html><script>window.__d = document.domain; document.domain = '127.0.0.1'; window.__relaxed = document.domain; try { document.domain = 'evil.com'; window.__bad = 'no-throw'; } catch (e) { window.__bad = e.name; }</script></html>".into(),
        )]);
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/a"))
        .await
        .unwrap();
    assert_eq!(p.evaluate("window.__d"), serde_json::json!("127.0.0.1"));
    assert_eq!(
        p.evaluate("window.__relaxed"),
        serde_json::json!("127.0.0.1")
    );
    assert_eq!(
        p.evaluate("window.__bad"),
        serde_json::json!("SecurityError")
    );
}

// `el.options = x` on a non-select element is an expando in Chrome (the
// accessor only exists on HTMLSelectElement). The shared-prototype
// getter made it a TypeError instead — bilibili's player binds component
// state that way and its whole init died on it.
#[tokio::test(flavor = "current_thread")]
async fn element_options_assignment_is_expando_off_select() {
    let _g = net_test_guard();
    let port = local_http_server(vec![(
            "/a",
            200,
            "<html><body><div id=d></div><select id=s><option>x</option></select><script>const d = document.getElementById('d'); d.options = {a: 1}; window.__d = d.options.a; window.__len = document.getElementById('s').options.length; try { document.getElementById('s').options = {a: 2}; } catch (e) { window.__sel = 'threw'; }</script></body></html>".into(),
        )]);
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/a"))
        .await
        .unwrap();
    assert_eq!(p.evaluate("window.__d").as_f64().unwrap(), 1.0);
    // select.options stays the live collection, assignment is a silent no-op.
    assert_eq!(p.evaluate("window.__len").as_f64().unwrap(), 1.0);
    assert_eq!(
        p.evaluate("window.__sel === 'threw'"),
        serde_json::json!(false)
    );
    assert_eq!(
        p.evaluate("document.getElementById('s').options.length")
            .as_f64()
            .unwrap(),
        1.0
    );
}

// MSE surface: capability gate → attach handshake (createObjectURL →
// video.src = blob:… → async sourceopen) → SourceBuffer append cycle.
// bilibili's dash-only player leaves the player container empty
// without `window.MediaSource && isTypeSupported(...)` succeeding.
#[tokio::test(flavor = "current_thread")]
async fn mse_stub_attach_handshake_and_append_cycle() {
    let _g = net_test_guard();
    let port = local_http_server(vec![(
            "/a",
            200,
            "<html><body><script>window.__log = []; if (window.MediaSource && MediaSource.isTypeSupported('video/mp4; codecs=\"avc1.42E01E,mp4a.40.2\"')) { const ms = new MediaSource(); const url = URL.createObjectURL(ms); const v = document.createElement('video'); document.body.appendChild(v); v.src = url; ms.addEventListener('sourceopen', function() { const sb = ms.addSourceBuffer('video/mp4; codecs=\"avc1.42E01E\"'); window.__log.push('open:' + ms.readyState + ':' + ms.sourceBuffers.length); sb.addEventListener('updateend', function() { window.__log.push('appended:' + sb.updating); ms.endOfStream(); window.__log.push('eos:' + ms.readyState); }); sb.appendBuffer(new Uint8Array([1,2,3])); }); } else { window.__log.push('no-mse'); }</script></body></html>".into(),
        )]);
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/a"))
        .await
        .unwrap();
    // The handshake is async (sourceopen on a macrotask) and this page
    // has no pending network, so nothing will turn the isolate's event
    // loop after scripts finish — pump it the way wait_for_network_idle
    // does (50ms bounded slices).
    for _ in 0..5 {
        if let Some(js) = p.js.as_mut() {
            let _ = tokio::time::timeout(std::time::Duration::from_millis(50), js.run_event_loop())
                .await;
        }
    }
    let log = p
        .evaluate("window.__log.join('|')")
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(log, "open:open:1|appended:false|eos:ended");
}

#[tokio::test(flavor = "current_thread")]
async fn mse_ladder_derives_buffered_and_fires_readiness_events() {
    let _g = net_test_guard();
    // Hand-built fMP4 mirroring bilibili's muxer: moov with mvex/trex
    // BEFORE trak (default durations ride the trex — the trun carries
    // sizes only), tkhd track 1, mdhd timescale 1000, trex default
    // duration 100; then two moofs (tfdt 0 and 1000, trun count 10
    // each) → ranges [0,1] then coalesced [0,2]. The ladder must fire
    // the Chrome readiness events on the element — bilibili's nano
    // player only mounts from onCanplay.
    let js = "window.__log = []; window.__events = []; \
function u32(n){return [n>>>24&255,n>>>16&255,n>>>8&255,n&255];} \
function box(t){let b=[];for(let i=1;i<arguments.length;i++)b=b.concat(arguments[i]);return [0,0,0,b.length+8].concat(t.split('').map(function(c){return c.charCodeAt(0);}),b);} \
function fb(){return [0,0,0,0];} \
const moov = box('moov', box('mvex', box('trex', fb(), u32(1), u32(0), u32(100), u32(0), u32(0))), box('trak', box('tkhd', fb(), u32(0), u32(0), u32(1), u32(0), u32(0)), box('mdia', box('mdhd', fb(), u32(0), u32(0), u32(1000), u32(0))))); \
const moof0 = box('moof', box('traf', box('tfhd', fb(), u32(1)), box('tfdt', fb(), u32(0)), box('trun', fb(), u32(10)))); \
const moof1 = box('moof', box('traf', box('tfhd', fb(), u32(1)), box('tfdt', fb(), u32(1000)), box('trun', fb(), u32(10)))); \
const ms = new MediaSource(); const url = URL.createObjectURL(ms); \
const v = document.createElement('video'); document.body.appendChild(v); \
['loadstart','durationchange','loadedmetadata','loadeddata','canplay','canplaythrough','progress'].forEach(function(t){v.addEventListener(t,function(){window.__events.push(t);});}); \
v.src = url; \
ms.addEventListener('sourceopen', function(){ \
  const sb = ms.addSourceBuffer('video/mp4'); \
  const segs = [moov, moof0, moof1]; let i = 0; \
  sb.addEventListener('updateend', function(){ \
    if (sb.buffered.length) window.__log.push('b' + i + ':' + sb.buffered.start(0).toFixed(3) + '-' + sb.buffered.end(0).toFixed(3)); \
    i++; \
    if (i < segs.length) { sb.appendBuffer(new Uint8Array(segs[i])); return; } \
    queueMicrotask(function(){ \
      ms.duration = 5; \
      window.__state = 'rs=' + v.readyState + '|nbuf=' + sb.buffered.length + '|' + sb.buffered.start(0).toFixed(3) + '-' + sb.buffered.end(0).toFixed(3) + '|dur=' + v.duration + '|msdur=' + ms.duration + '|net=' + v.networkState + '|HAVE=' + v.HAVE_ENOUGH_DATA + '|seek=' + v.seekable.length + ':' + v.seekable.end(0); \
      window.__ev = window.__events.join(','); \
    }); \
  }); \
  sb.appendBuffer(new Uint8Array(segs[0])); \
});";
    let port = local_http_server(vec![(
        "/a",
        200,
        format!("<html><body><script>{js}</script></body></html>"),
    )]);
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/a"))
        .await
        .unwrap();
    for _ in 0..5 {
        if let Some(js) = p.js.as_mut() {
            let _ = tokio::time::timeout(std::time::Duration::from_millis(50), js.run_event_loop())
                .await;
        }
    }
    let log = p
        .evaluate("window.__log.join('|')")
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        log, "b1:0.000-1.000|b2:0.000-2.000",
        "buffered ranges from bytes, coalesced"
    );
    let state = p
        .evaluate("window.__state || 'unset'")
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        state, "rs=4|nbuf=1|0.000-2.000|dur=5|msdur=5|net=1|HAVE=4|seek=1:5",
        "readiness/network/duration/seekable all derived"
    );
    let ev = p
        .evaluate("window.__ev || 'unset'")
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        ev,
        "loadstart,progress,durationchange,loadedmetadata,loadeddata,canplay,canplaythrough,progress,durationchange",
        "Chrome-shaped readiness ladder on the element"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn sop_blocks_js_navigation_into_file_scheme() {
    let _g = net_test_guard();
    let port = local_http_server(vec![(
        "/a",
        200,
        "<html><script>location.href = 'file:///etc/passwd';</script></html>".into(),
    )]);
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/a"))
        .await
        .unwrap();
    // The chain loop breaks instead of navigating; we stay on /a.
    assert_eq!(p.url_string(), format!("http://127.0.0.1:{port}/a"));
}

#[tokio::test(flavor = "current_thread")]
async fn subresource_gate_blocks_file_script_src() {
    let _g = net_test_guard();
    let port = local_http_server(vec![(
            "/a",
            200,
            "<html><body><script src=\"file:///tmp/evil.js\"></script><script>window.__pwned = 'inline-ran';</script></body></html>".into(),
        )]);
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/a"))
        .await
        .unwrap();
    // The inline script after the file: src still ran, but nothing could
    // have been loaded from file: — assert the page survived and no file
    // fetch shows up in the network log.
    assert_eq!(
        p.evaluate("window.__pwned"),
        serde_json::json!("inline-ran")
    );
    assert!(p.network_events.iter().all(|e| !e.url.starts_with("file:")));
}

#[tokio::test(flavor = "current_thread")]
async fn js_chain_over_limit_reports_too_many_redirects() {
    let _g = net_test_guard();
    let _chain = nav_chain_guard();
    // Every /hopN page redirects to /hop{N+1}: an infinite JS chain that
    // must stop at the default chain limit (10 documents) with
    // TooManyClientNavigations — and the message must not blame HTTP
    // redirects (obscura#664: a message pointing at the wrong layer
    // costs more than none).
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        for _ in 0..64 {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            let path = String::from_utf8_lossy(&buf[..n])
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("/hop0")
                .to_string();
            let next = match path
                .strip_prefix("/hop")
                .and_then(|n| n.parse::<usize>().ok())
            {
                Some(n) => format!("/hop{}", n + 1),
                None => "/hop0".to_string(),
            };
            let body = format!("<html><script>location.href = '{next}';</script></html>");
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.write_all(body.as_bytes());
            let _ = stream.flush();
        }
    });
    let mut p = test_page();
    let err = p
        .navigate(&format!("http://127.0.0.1:{port}/hop0"))
        .await
        .unwrap_err();
    assert!(
        matches!(err, PageError::TooManyClientNavigations(10)),
        "got {err:?}"
    );
    let msg = err.to_string();
    assert!(
        msg.contains("client navigation chain"),
        "message must name the layer: {msg}"
    );
    assert!(
        !msg.starts_with("Too many redirects"),
        "message must not blame HTTP redirects — the server never 3xx'd: {msg}"
    );
    assert!(
        msg.contains("DITING_NAV_CHAIN_LIMIT"),
        "message must name the operator remedy: {msg}"
    );
}

/// obscura#1049 class: a subresource server answering `<script src>`
/// with `Content-Disposition: attachment` still serves the bytes as the
/// script body — real CDN assets do this (LinkedIn's static.licdn.com),
/// and a loader that routes disposition-attachment responses to a
/// "download" branch hands the script engine 0 bytes instead. Our
/// subresource path never inspects the header (only /download and
/// multipart FormData parsing do); this live probe pins that.
#[tokio::test(flavor = "current_thread")]
async fn subresource_script_with_attachment_disposition_executes() {
    let _g = net_test_guard();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        for _ in 0..8 {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            let path = String::from_utf8_lossy(&buf[..n])
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("/")
                .to_string();
            let (extra_headers, body) = if path == "/app.js" {
                (
                    "content-type: application/javascript\r\ncontent-disposition: attachment; filename=\"app.js\"\r\n",
                    "window.__cd = 41;".as_bytes().to_vec(),
                )
            } else {
                (
                    "content-type: text/html\r\n",
                    r#"<html><body><script src="/app.js"></script></body></html>"#
                        .as_bytes()
                        .to_vec(),
                )
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\n{extra_headers}content-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.write_all(&body);
            let _ = stream.flush();
        }
    });
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/"))
        .await
        .unwrap();
    // If the disposition header ever routed the subresource away from the
    // script engine, this reads null (0-byte body) instead of 41.
    assert_eq!(p.evaluate("window.__cd"), serde_json::json!(41.0));
}

/// obscura#664 class: the navigation-chain cap counts documents, not
/// HTTP redirects, and an operator with a legitimate long chain (SSO
/// handover across several providers) must be able to raise it. Env
/// knob, in the shape of `DITING_NAV_TIMEOUT_MS`.
#[tokio::test(flavor = "current_thread")]
async fn nav_chain_limit_env_unblocks_long_chains() {
    let _g = net_test_guard();
    let _chain = nav_chain_guard();
    // Finite chain /hop0 → /hop1 → … → /hop10 (terminal document):
    // 11 documents total, one past the default cap of 10.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        for _ in 0..16 {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            let path = String::from_utf8_lossy(&buf[..n])
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("/hop0")
                .to_string();
            let body = match path
                .strip_prefix("/hop")
                .and_then(|n| n.parse::<usize>().ok())
            {
                Some(10) => "<html><body>done</body></html>".to_string(),
                Some(n) => {
                    format!(
                        "<html><script>location.href = '/hop{}';</script></html>",
                        n + 1
                    )
                }
                None => "/hop0".to_string(),
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.write_all(body.as_bytes());
            let _ = stream.flush();
        }
    });
    // SAFETY: serialized test-only process env mutation.
    unsafe { std::env::set_var("DITING_NAV_CHAIN_LIMIT", "12") };
    let mut p = test_page();
    let res = p.navigate(&format!("http://127.0.0.1:{port}/hop0")).await;
    res.unwrap();
    assert_eq!(p.url_string(), format!("http://127.0.0.1:{port}/hop10"));
}

// ---- wait semantics & network events ---------------------------------

/// A 1KB classic script that sync-XHR's a socket which never answers
/// must return inside the 5s guard, and the script after it must still
/// run. Nintendo's softPickup.js is that shape: the unguarded request
/// held the classic phase for 30s and the footer includes never ran.
#[tokio::test(flavor = "current_thread")]
async fn small_sync_xhr_does_not_skip_the_scripts_after_it() {
    let _g = net_test_guard();
    let stall = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let stall_port = stall.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let mut held: Vec<std::net::TcpStream> = Vec::new();
        while let Ok((stream, _)) = stall.accept() {
            held.push(stream);
        }
    });
    let port = local_http_server(vec![(
        "/a",
        200,
        format!(
            "<html><body>\
             <script>\
               try {{\
                 var x = new XMLHttpRequest();\
                 x.open('GET', 'http://127.0.0.1:{stall_port}/hang', false);\
                 x.send();\
               }} catch (e) {{}}\
               globalThis.__sync = 'back';\
             </script>\
             <script>globalThis.__after = 'ran';</script>\
             ok</body></html>"
        ),
    )]);
    let mut p = test_page();
    let started = std::time::Instant::now();
    p.navigate(&format!("http://127.0.0.1:{port}/a"))
        .await
        .unwrap();
    let elapsed = started.elapsed();
    assert_eq!(p.evaluate("globalThis.__after"), serde_json::json!("ran"));
    assert!(
        elapsed < std::time::Duration::from_secs(12),
        "sync XHR held navigation for {elapsed:?}; the 5s guard should have returned"
    );
}

/// #203 retest shape: a stylesheet whose connection silently dies held
/// the whole commit hostage — navigate() stayed parked in "document
/// received, not yet committed" until the 30s nav deadline. The per-sheet
/// budget must let the document commit without the sheet.
#[tokio::test(flavor = "current_thread")]
async fn dead_stylesheet_cannot_hold_commit_hostage() {
    let _g = net_test_guard();
    let _budget = sheet_budget_guard("300");
    // A socket that accepts and never answers: the fetch connects, then
    // waits on headers that never arrive.
    let stall = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let stall_port = stall.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let mut held: Vec<std::net::TcpStream> = Vec::new();
        while let Ok((stream, _)) = stall.accept() {
            held.push(stream); // parked for the test's lifetime
        }
    });
    let port = local_http_server(vec![(
        "/a",
        200,
        format!(
            "<html><head><link rel=\"stylesheet\" href=\"http://127.0.0.1:{stall_port}/s.css\"></head><body>ok</body></html>"
        ),
    )]);
    let mut p = test_page();
    // Before the budget this returned Err("navigation exceeded …
    // not yet committed") after the full nav deadline.
    p.navigate(&format!("http://127.0.0.1:{port}/a"))
        .await
        .unwrap();
    assert_eq!(p.url_string(), format!("http://127.0.0.1:{port}/a"));
    assert_eq!(
        p.evaluate("document.body.textContent"),
        serde_json::json!("ok")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn subresources_recorded_as_network_events() {
    let _g = net_test_guard();
    let port = local_http_server(vec![
            ("/a", 200, "<html><head><link rel=\"stylesheet\" href=\"/s.css\"></head><body><script src=\"/x.js\"></script></body></html>".into()),
            ("/s.css", 200, "body{color:red}".into()),
            ("/x.js", 200, "window.__js = 'loaded';".into()),
        ]);
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/a"))
        .await
        .unwrap();
    assert_eq!(p.evaluate("window.__js"), serde_json::json!("loaded"));
    let kinds: Vec<&str> = p
        .network_events
        .iter()
        .map(|e| e.resource_type.as_str())
        .collect();
    assert!(kinds.contains(&"Document"), "kinds: {kinds:?}");
    assert!(kinds.contains(&"Stylesheet"), "kinds: {kinds:?}");
    assert!(kinds.contains(&"Script"), "kinds: {kinds:?}");
    // #97: wire-fetched rows carry the transport's outbound header set —
    // the UA/accept defaults the plain client puts on every request.
    for e in p.network_events.iter() {
        assert!(
            e.headers.contains_key("user-agent"),
            "{:?} row must carry its request headers: {:?}",
            e.resource_type,
            e.headers
        );
        assert!(
            e.headers.contains_key("accept"),
            "{:?} row must carry accept: {:?}",
            e.resource_type,
            e.headers
        );
    }
    // request_id is page-id scoped.
    assert!(
        p.network_events
            .iter()
            .all(|e| e.request_id.starts_with("page-test."))
    );
}

#[tokio::test(flavor = "current_thread")]
async fn domcontentloaded_wait_returns_after_scripts_execute() {
    let _g = net_test_guard();
    let port = local_http_server(vec![(
            "/a",
            200,
            "<html><head><title>DCL</title></head><body><script>window.__ran = 'yes';</script></body></html>".into(),
        )]);
    let mut p = test_page();
    p.navigate_with_wait(
        &format!("http://127.0.0.1:{port}/a"),
        crate::lifecycle::WaitUntil::DomContentLoaded,
    )
    .await
    .unwrap();
    // DCL means DOM parsed AND scripts executed.
    assert_eq!(p.evaluate("window.__ran"), serde_json::json!("yes"));
    assert_eq!(p.lifecycle, LifecycleState::DomContentLoaded);
}

// ---- body onload forwarding (byte-WAF challenge prerequisite) ----------

#[tokio::test(flavor = "current_thread")]
async fn body_onload_attribute_handler_runs_on_window_load() {
    let _g = net_test_guard();
    let port = local_http_server(vec![(
        "/a",
        200,
        // `<body onload="...">` is a Window-level handler per HTML spec;
        // the load event fires on window, so the content attribute must
        // be forwarded there or the handler never runs.
        "<html><head></head><body onload=\"window.__bodyOnloadRan = 'yes'\">x</body></html>".into(),
    )]);
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/a"))
        .await
        .unwrap();
    assert_eq!(
        p.evaluate("window.__bodyOnloadRan"),
        serde_json::json!("yes")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn window_load_paths_all_fire() {
    let _g = net_test_guard();
    let port = local_http_server(vec![(
        "/a",
        200,
        "<html><head></head><body><script>\
             window.__viaListener = 'no';\
             window.addEventListener('load', function() { window.__viaListener = 'yes'; });\
             window.onload = function() { window.__viaProperty = 'yes'; };\
             </script></body></html>"
            .into(),
    )]);
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/a"))
        .await
        .unwrap();
    assert_eq!(p.evaluate("window.__viaListener"), serde_json::json!("yes"));
    assert_eq!(p.evaluate("window.__viaProperty"), serde_json::json!("yes"));
}

/// (#37) The load path fires the window.onload property form exactly once
/// (the old code called it directly AND the dispatch wrapper fired it
/// again), hands it a real Event, and flips readyState to complete first
/// like Chrome.
#[tokio::test(flavor = "current_thread")]
async fn window_onload_property_fires_once_with_event() {
    let _g = net_test_guard();
    let port = local_http_server(vec![(
        "/a",
        200,
        "<html><head></head><body><script>\
             window.__n = 0;\
             window.onload = function(e) {\
                 window.__n++;\
                 window.__evt = (e && e.type) || 'none';\
                 window.__rs = document.readyState;\
             };\
             </script></body></html>"
            .into(),
    )]);
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/a"))
        .await
        .unwrap();
    assert_eq!(
        p.evaluate("window.__n").as_f64(),
        Some(1.0),
        "the property form fires exactly once, not direct-call + dispatch"
    );
    assert_eq!(
        p.evaluate("window.__evt"),
        serde_json::json!("load"),
        "the handler receives a real load Event, not a bare argument-less call"
    );
    assert_eq!(
        p.evaluate("window.__rs"),
        serde_json::json!("complete"),
        "readyState is already complete when load fires, like Chrome"
    );
}

/// (#44) Script elements — parser-inserted and dynamically-inserted
/// alike — delay the window load event until they execute. A load
/// listener registered BY a late dynamic script (proxydetect visual
/// suites hang their scheduler on `window.addEventListener("load", …)`
/// from inside pd-lib.js) must catch the event; the old order fired load
/// straight after the parser phase, before the settle loop let dynamic
/// scripts land, so the listener missed the event and the suite never
/// started.
#[tokio::test(flavor = "current_thread")]
async fn load_event_waits_for_dynamically_inserted_scripts() {
    let _g = net_test_guard();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        for _ in 0..8 {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut buf = [0u8; 8192];
            let n = stream.read(&mut buf).unwrap_or(0);
            let path = String::from_utf8_lossy(&buf[..n])
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("/")
                .to_string();
            let (ctype, body) = if path == "/slow.js" {
                // Hold the response well past the parser phase so the
                // script is provably still in flight when DCL fires.
                std::thread::sleep(std::time::Duration::from_millis(300));
                (
                        "application/javascript",
                        "window.__order.push('slow-exec');\
                         window.addEventListener('load', function() { window.__order.push('late-load'); });"
                            .to_string(),
                    )
            } else {
                (
                        "text/html",
                        "<html><head></head><body><script>\
                         window.__order = [];\
                         window.addEventListener('load', function() { window.__order.push('load'); });\
                         var s = document.createElement('script');\
                         s.src = 'http://127.0.0.1:PORT/slow.js';\
                         document.head.appendChild(s);\
                         window.__order.push('appended');\
                         </script></body></html>"
                            .replace("PORT", &port.to_string()),
                    )
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: {ctype}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.write_all(body.as_bytes());
            let _ = stream.flush();
        }
    });
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/a"))
        .await
        .unwrap();
    assert_eq!(
        p.evaluate("JSON.stringify(window.__order)"),
        serde_json::json!("[\"appended\",\"slow-exec\",\"load\",\"late-load\"]"),
        "load must fire after the dynamic script executes, and the \
             listener the script registered must catch the event"
    );
}

/// Byte-WAF JS challenge (juejin.cn class) auto-solves end to end:
/// `<body onload="readygo()">` drives a setInterval PoW over the inline
/// SHA-256 helpers, sets the `_wafchallengeid` answer cookie, and
/// `location.reload()` re-requests with it fast enough to beat the
/// Max-Age=1 window. The local server plays the WAF: no cookie ->
/// challenge page, valid answer -> real page.
#[tokio::test(flavor = "current_thread")]
async fn byte_waf_js_challenge_autosolves() {
    use base64::Engine;
    use sha2::{Digest, Sha256};
    let _g = net_test_guard();

    let prefix: Vec<u8> = (0u8..32).collect();
    let secret = 7u64; // solution lives at i=7
    let expect: Vec<u8> = {
        let mut m = prefix.clone();
        m.extend_from_slice(secret.to_string().as_bytes());
        Sha256::digest(&m).to_vec()
    };
    let cs = serde_json::json!({
        "v": {
            "a": base64::engine::general_purpose::STANDARD.encode(&prefix),
            "b": 1787795373i64,
            "c": base64::engine::general_purpose::STANDARD.encode(&expect),
        },
        "s": base64::engine::general_purpose::STANDARD.encode([9u8; 32]),
    })
    .to_string();

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let served_real = false;
    let challenge_hits = 0u32;
    let log = std::sync::Arc::new(std::sync::Mutex::new((served_real, challenge_hits)));
    let log2 = log.clone();
    let prefix2 = prefix.clone();
    let expect2 = expect.clone();
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        let (mut served_real, mut challenge_hits) = *log2.lock().unwrap();
        while let Ok((mut stream, _)) = listener.accept() {
            let mut buf = [0u8; 16384];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let cookie_hdr = req
                .lines()
                .find(|l| l.to_ascii_lowercase().starts_with("cookie:"))
                .map(|l| l.to_string())
                .unwrap_or_default();
            let passed = cookie_hdr
                .split("_wafchallengeid=")
                .nth(1)
                .and_then(|v| v.split(';').next())
                .map(str::trim)
                .and_then(|v| base64::engine::general_purpose::STANDARD.decode(v).ok())
                .and_then(|raw| serde_json::from_slice::<serde_json::Value>(&raw).ok())
                .and_then(|c| {
                    c.get("d")
                        .and_then(|d| d.as_str())
                        .and_then(|d| base64::engine::general_purpose::STANDARD.decode(d).ok())
                        .map(|answer| {
                            let mut m = prefix2.clone();
                            m.extend_from_slice(&answer);
                            Sha256::digest(&m).to_vec() == expect2
                        })
                })
                .unwrap_or(false);
            let body = if passed {
                served_real = true;
                "<html><head><title>Real Page</title></head><body>unlocked</body></html>"
                    .to_string()
            } else {
                challenge_hits += 1;
                format!(
                    "<html><head><title>challenge</title></head><body onload=\"readygo()\">\
                         <script>window.WAFJS = function(){{}};</script>\
                         <script>{helpers}</script>\
                         <script>function readygo(){{var wci=\"_wafchallengeid\",cs=\"{cs}\",c=JSON.parse(atob(cs)),\
                         prefix=b64tou8a(c.v.a),expect=b64tohex(c.v.c),i=0,\
                         iid=setInterval(function(){{expect===s256(prefix,\"\"+i)&&\
                         (c.d=btoa(\"\"+i),clearInterval(iid),\
                         document.cookie=wci+\"=\"+btoa(JSON.stringify(c))+\"; Max-Age=1\",\
                         window.location.reload()),i++,i>1e6&&clearInterval(iid)}},1)}}</script>\
                         Please wait...</body></html>",
                    helpers = include_str!("../../tests/waf_sha256_helpers.js"),
                    cs = base64::engine::general_purpose::STANDARD.encode(cs.as_bytes()),
                )
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.write_all(body.as_bytes());
            let _ = stream.flush();
            *log2.lock().unwrap() = (served_real, challenge_hits);
        }
    });

    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/"))
        .await
        .unwrap();
    // The challenge page must have auto-passed: readygo ran from the body
    // onload attribute, solved the PoW, and reloaded with the answer.
    assert_eq!(p.evaluate("document.title"), serde_json::json!("Real Page"));
    let (served_real, challenge_hits) = *log.lock().unwrap();
    assert!(served_real, "server never served the real page");
    assert!(challenge_hits >= 1, "challenge was never issued");
}

// ---- suspend / resume ---------------------------------------------------

#[tokio::test(flavor = "current_thread")]
async fn suspend_resume_preserves_dom_and_rebuilds_realm() {
    let mut p = test_page();
    p.navigate(
        "data:text/html,%3Cscript%3Ewindow.__mark%3D'old'%3C/script%3E%3Ctitle%3ECarry%3C/title%3E",
    )
    .await
    .unwrap();
    assert_eq!(p.evaluate("window.__mark"), serde_json::json!("old"));
    p.suspend_js();
    assert!(!p.has_js());
    // DOM survives suspension and stays queryable.
    let title = p
        .with_dom(|dom| {
            dom.query_selector("title")
                .ok()
                .flatten()
                .map(|nid| dom.text_content(nid))
        })
        .flatten();
    assert_eq!(title.as_deref(), Some("Carry"));
    // Static evaluate fallback with no runtime.
    assert_eq!(p.evaluate("document.title"), serde_json::json!("Carry"));
    assert_eq!(
        p.evaluate("window.location.href"),
        serde_json::json!(p.url_string())
    );
    assert_eq!(p.evaluate("1 + 1"), serde_json::Value::Null);
    // Resume rebuilds the realm: page state (window.__mark) is gone —
    // init_js never carries the old realm across.
    p.resume_js();
    assert!(p.has_js());
    assert_eq!(p.evaluate("window.__mark"), serde_json::Value::Null);
    assert_eq!(p.evaluate("document.title"), serde_json::json!("Carry"));
}

// ---- sessionStorage persistence (#678) ---------------------------------

#[tokio::test(flavor = "current_thread")]
async fn session_storage_survives_same_origin_navigation() {
    let _g = net_test_guard();
    let port = local_http_server(vec![
        ("/a", 200, "<html><title>A</title></html>".into()),
        ("/b", 200, "<html><title>B</title></html>".into()),
    ]);
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/a"))
        .await
        .unwrap();
    p.evaluate("sessionStorage.setItem('k', 'v1')");
    assert_eq!(
        p.evaluate("sessionStorage.getItem('k')"),
        serde_json::json!("v1")
    );
    // Same-origin navigation must preserve sessionStorage (reload-like).
    p.navigate(&format!("http://127.0.0.1:{port}/b"))
        .await
        .unwrap();
    assert_eq!(
        p.evaluate("sessionStorage.getItem('k')"),
        serde_json::json!("v1")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn session_storage_survives_suspend_resume() {
    let mut p = test_page();
    p.navigate("data:text/html,<html><title>S</title></html>")
        .await
        .unwrap();
    p.evaluate("sessionStorage.setItem('foo', 'bar')");
    assert_eq!(
        p.evaluate("sessionStorage.getItem('foo')"),
        serde_json::json!("bar")
    );
    // A second target's evaluate parks this realm (suspend_js) and later
    // resumes it via init_js; sessionStorage must survive the round-trip.
    p.suspend_js();
    p.resume_js();
    assert_eq!(
        p.evaluate("sessionStorage.getItem('foo')"),
        serde_json::json!("bar")
    );
}

// Console calls logged before a suspension must survive it (obscura#971
// same hole): the realm drops, but the client reading the console ring
// after a resume still expects everything it hasn't drained yet.
#[tokio::test(flavor = "current_thread")]
async fn console_calls_survive_suspend_resume() {
    let mut p = test_page();
    p.navigate("data:text/html,<html><title>C</title></html>")
        .await
        .unwrap();
    p.evaluate("console.error('pre-suspend')");
    p.suspend_js();
    // The realm is gone here — pre-fix, a take at this point returned
    // empty and the message was destroyed with it.
    p.resume_js();
    p.evaluate("console.error('post-resume')");
    let calls = p.take_pending_console_calls();
    let msgs: Vec<&str> = calls.iter().map(|(_, m, _)| m.as_str()).collect();
    assert_eq!(
        msgs,
        vec!["pre-suspend", "post-resume"],
        "suspension buffer merges ahead of the live realm's calls"
    );
    assert!(
        p.take_pending_console_calls().is_empty(),
        "a take drains both sources"
    );
}

// Console calls logged by the outgoing document must survive the realm
// swap in init_js/navigate_blank the same way suspend_js preserves them —
// Chrome keeps per-tab console history across navigations.
#[tokio::test(flavor = "current_thread")]
async fn console_calls_survive_navigation() {
    let mut p = test_page();
    p.navigate("data:text/html,<html><title>one</title></html>")
        .await
        .unwrap();
    p.evaluate("console.error('pre-nav')");
    // Real navigation path (init_js realm rebuild), not suspend/resume.
    p.navigate("data:text/html,<html><title>two</title></html>")
        .await
        .unwrap();
    let calls = p.take_pending_console_calls();
    let msgs: Vec<&str> = calls.iter().map(|(_, m, _)| m.as_str()).collect();
    assert_eq!(msgs, vec!["pre-nav"], "outgoing document's calls survive");
    assert!(
        p.take_pending_console_calls().is_empty(),
        "navigation buffer drains with the take"
    );
}

// #99: console arguments render as DevTools-shaped previews, never
// "[object Object]" — the tmall report's fileLoader.loadTimeout logged
// its options object and collapsed to a useless string, hiding which
// resource timed out.
#[tokio::test(flavor = "current_thread")]
async fn console_objects_render_structured_previews() {
    let mut p = test_page();
    p.navigate("data:text/html,<html><body><div id='x' class='a b'></div></body></html>")
        .await
        .unwrap();
    p.evaluate(
        r#"(() => {
              const o = {url: 'https://g.alicdn.com/x.js', timeout: 5000, self: null};
              o.self = o;
              console.log('loader', o);
              console.log(document.getElementById('x'));
              console.log(new Map([[1, 'a']]));
              console.log(new Array(25).fill(7));
              console.log(new Error('boom'));
            })()"#,
    );
    let calls = p.take_pending_console_calls();
    let msgs: Vec<&str> = calls.iter().map(|(_, m, _)| m.as_str()).collect();
    assert_eq!(msgs.len(), 5, "{msgs:?}");
    assert!(
        msgs[0].contains("url: \"https://g.alicdn.com/x.js\""),
        "{}",
        msgs[0]
    );
    assert!(msgs[0].contains("timeout: 5000"), "{}", msgs[0]);
    assert!(msgs[0].contains("self: [Circular]"), "{}", msgs[0]);
    assert!(!msgs[0].contains("[object"), "{}", msgs[0]);
    assert_eq!(msgs[1], "<div#x.a.b>");
    assert!(msgs[2].starts_with("Map(1) {1 => \"a\"}"), "{}", msgs[2]);
    assert!(msgs[3].contains("… +5 more"), "{}", msgs[3]);
    assert!(msgs[4].contains("boom"), "{}", msgs[4]);
}

#[tokio::test(flavor = "current_thread")]
async fn session_storage_survives_data_url_navigation() {
    let mut p = test_page();
    p.navigate("data:text/html,<html><title>one</title></html>")
        .await
        .unwrap();
    p.evaluate("sessionStorage.setItem('ticket', 'abc-123')");
    assert_eq!(
        p.evaluate("sessionStorage.getItem('ticket')"),
        serde_json::json!("abc-123")
    );
    p.navigate("data:text/html,<html><title>two</title></html>")
        .await
        .unwrap();
    assert_eq!(
        p.evaluate("sessionStorage.getItem('ticket')"),
        serde_json::json!("abc-123"),
        "data: URL same-origin (opaque) navigation must preserve sessionStorage"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn session_storage_cleared_on_cross_origin_navigation() {
    let _g = net_test_guard();
    let port_a = local_http_server(vec![("/a", 200, "<html><title>A</title></html>".into())]);
    let port_b = local_http_server(vec![("/b", 200, "<html><title>B</title></html>".into())]);
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port_a}/a"))
        .await
        .unwrap();
    p.evaluate("sessionStorage.setItem('k', 'v1')");
    // Different port = different origin: the old store must be discarded,
    // matching per-tab-per-origin semantics.
    p.navigate(&format!("http://127.0.0.1:{port_b}/b"))
        .await
        .unwrap();
    assert_eq!(
        p.evaluate("sessionStorage.getItem('k')"),
        serde_json::Value::Null
    );
    // Cross-origin SSO roundtrip: navigating back to origin A in the same tab
    // MUST restore origin A's sessionStorage while origin B stays isolated.
    p.evaluate("sessionStorage.setItem('kb', 'vb')");
    p.navigate(&format!("http://127.0.0.1:{port_a}/a"))
        .await
        .unwrap();
    assert_eq!(p.evaluate("sessionStorage.getItem('k')"), "v1");
    assert_eq!(
        p.evaluate("sessionStorage.getItem('kb')"),
        serde_json::Value::Null
    );
}

// ---- batch 1: fork_virtual_url + preload push + nav timeout -----------

#[tokio::test(flavor = "current_thread")]
async fn process_pending_navigation_adopts_spa_pushstate_route() {
    let _g = net_test_guard();
    let port = local_http_server(vec![(
        "/app",
        200,
        "<html><body><script>window.__booted = 1;</script></body></html>".into(),
    )]);
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/app"))
        .await
        .unwrap();
    // SPA click handler: renders in place, moves the URL via pushState.
    // (evaluate wraps single expressions only — `return (a; b)` would be
    // a SyntaxError — so the call and the probe run separately.)
    p.evaluate("history.pushState(null, '', '/app/settings')");
    assert_eq!(
        p.evaluate("globalThis.__virtualUrl"),
        serde_json::json!(format!("http://127.0.0.1:{port}/app/settings"))
    );
    // The session pump has no pending navigation to process, but the page
    // still routed itself — that counts (fork_virtual_url.rs).
    assert!(p.process_pending_navigation().await.unwrap());
    assert!(p.url_string().ends_with("/app/settings"));
    assert!(p.history.last().unwrap().ends_with("/app/settings"));
    // Idempotent: adopting the same virtual URL again changes nothing.
    assert!(!p.process_pending_navigation().await.unwrap());
}

#[tokio::test(flavor = "current_thread")]
async fn process_pending_navigation_without_route_returns_false() {
    let _g = net_test_guard();
    let port = local_http_server(vec![(
        "/plain",
        200,
        "<html><body>no scripts</body></html>".into(),
    )]);
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/plain"))
        .await
        .unwrap();
    assert!(!p.process_pending_navigation().await.unwrap());
    assert!(p.url_string().ends_with("/plain"));
}

#[tokio::test(flavor = "current_thread")]
async fn process_pending_navigation_carries_hop1_referrer() {
    let _g = net_test_guard();
    let port = local_http_server(vec![
        (
            "/sender",
            200,
            "<html><body>plain document</body></html>".into(),
        ),
        (
            "/receiver",
            200,
            "<html><script>window.__ref = document.referrer;</script></html>".into(),
        ),
    ]);
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/sender"))
        .await
        .unwrap();
    assert!(p.url_string().ends_with("/sender"));
    // Queue a navigation AFTER navigate() returned, the way a click
    // handler on a live page does — the inner chain is done, so only the
    // session pump's process_pending_navigation can pick it up.
    p.evaluate("setTimeout(() => { location.href = '/receiver'; }, 100)");
    let _ = p.settle_until_idle(3_000).await;
    assert!(p.process_pending_navigation().await.unwrap());
    assert!(p.url_string().ends_with("/receiver"));
    // The page asked for this navigation itself, so unlike direct
    // automation navigations the first hop carries a referrer.
    assert_eq!(
        p.evaluate("window.__ref"),
        serde_json::json!(format!("http://127.0.0.1:{port}/sender"))
    );
}

// ---- obscura#1105: window.history reflects the real session history --

#[tokio::test(flavor = "current_thread")]
async fn history_length_and_back_survive_cross_document_navigation() {
    let _g = net_test_guard();
    let port = local_http_server(vec![
        (
            "/a",
            200,
            "<html><body><script>window.__doc = 'A';</script></body></html>".into(),
        ),
        (
            "/b",
            200,
            "<html><body><script>window.__doc = 'B';</script></body></html>".into(),
        ),
    ]);
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/a"))
        .await
        .unwrap();
    assert_eq!(
        p.evaluate("history.length"),
        serde_json::json!(1.0),
        "first document"
    );
    p.navigate(&format!("http://127.0.0.1:{port}/b"))
        .await
        .unwrap();
    // The runtime was rebuilt for the second document — the seed must
    // carry the first entry over (this read used to be 1, and back()
    // below a silent no-op).
    assert_eq!(p.evaluate("history.length"), serde_json::json!(2.0));
    assert_eq!(p.evaluate("window.__doc"), serde_json::json!("B"));
    p.evaluate("history.back()");
    assert!(p.process_pending_navigation().await.unwrap());
    assert!(p.url_string().ends_with("/a"));
    assert_eq!(p.evaluate("window.__doc"), serde_json::json!("A"));
    assert_eq!(
        p.evaluate("history.length"),
        serde_json::json!(2.0),
        "the back-jump lands on entry 0 of the SAME 2-entry history"
    );
    // The jump moved the cursor; it did not append a third entry.
    assert_eq!(p.history.len(), 2);
    assert_eq!(p.history_index, 0);
    // forward() from the landed document re-enters B — the seeded
    // forward entry jumps too, cursor back to 1, still 2 entries.
    p.evaluate("history.forward()");
    assert!(p.process_pending_navigation().await.unwrap());
    assert!(p.url_string().ends_with("/b"));
    assert_eq!(p.evaluate("window.__doc"), serde_json::json!("B"));
    assert_eq!(p.history.len(), 2);
    assert_eq!(p.history_index, 1);
}

#[tokio::test(flavor = "current_thread")]
async fn push_state_stacks_over_the_seed_and_back_stays_virtual() {
    let _g = net_test_guard();
    let port = local_http_server(vec![
        ("/a", 200, "<html><body>A</body></html>".into()),
        ("/b", 200, "<html><body>B</body></html>".into()),
    ]);
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/a"))
        .await
        .unwrap();
    p.navigate(&format!("http://127.0.0.1:{port}/b"))
        .await
        .unwrap();
    // Same-document entries stack over the seeded cross-document one.
    p.evaluate("history.pushState({x: 1}, '', '/b?page=2')");
    assert_eq!(p.evaluate("history.length"), serde_json::json!(3.0));
    assert_eq!(p.evaluate("history.state"), serde_json::json!({"x": 1}));
    // back() to the document's OWN entry stays virtual: popstate fires,
    // no engine jump queued, no navigation runs.
    p.evaluate("window.__pops = 0");
    p.evaluate("addEventListener('popstate', () => { window.__pops++; })");
    p.evaluate("history.back()");
    p.settle(20).await;
    assert_eq!(p.evaluate("window.__pops"), serde_json::json!(1.0));
    assert!(!p.process_pending_navigation().await.unwrap());
    assert_eq!(p.evaluate("history.state"), serde_json::json!(null));
    // go(-2) crosses into document A's entry: a real engine jump.
    p.evaluate("history.go(-2)");
    assert!(p.process_pending_navigation().await.unwrap());
    assert!(p.url_string().ends_with("/a"));
}

#[tokio::test(flavor = "current_thread")]
async fn same_url_renavigation_dedupe_keeps_length_honest() {
    let _g = net_test_guard();
    let port = local_http_server(vec![("/a", 200, "<html><body>A</body></html>".into())]);
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/a"))
        .await
        .unwrap();
    p.evaluate("location.href = '/a'");
    assert!(p.process_pending_navigation().await.unwrap());
    assert!(p.url_string().ends_with("/a"));
    // push_history dedupes consecutive same-URL entries and the seed
    // honors that (pos stays 0) instead of inventing a phantom back
    // entry the Rust side does not have.
    assert_eq!(p.evaluate("history.length"), serde_json::json!(1.0));
    assert_eq!(p.history.len(), 1);
    assert_eq!(p.history_index, 0);
}

#[tokio::test(flavor = "current_thread")]
async fn add_preload_script_appends_in_order() {
    let _g = net_test_guard();
    let port = local_http_server(vec![(
        "/target",
        200,
        "<html><script>window.__pageRan = (window.__order || '') + 'P';</script></html>".into(),
    )]);
    let mut p = test_page();
    p.add_preload_script("window.__order = (window.__order || '') + '1';".into());
    p.add_preload_script("window.__order = (window.__order || '') + '2';".into());
    p.navigate(&format!("http://127.0.0.1:{port}/target"))
        .await
        .unwrap();
    // Push semantics: both scripts ran, in registration order, before the
    // page's own script.
    assert_eq!(p.evaluate("window.__pageRan"), serde_json::json!("12P"));
    // Both groups carry them: the registered one is what a session
    // recomputes the running one from before its next navigation.
    assert_eq!(p.user_preload_scripts().len(), 2);
    assert_eq!(p.preload_scripts.len(), 2);

    // Remove drops the newest registration holding that source, from both
    // groups; a source nobody registered is refused.
    p.add_preload_script("window.__order = (window.__order || '') + '2';".into());
    assert!(p.remove_preload_script("window.__order = (window.__order || '') + '2';"));
    assert!(!p.remove_preload_script("window.__order = 'nope';"));
    assert_eq!(p.user_preload_scripts().len(), 2);
    assert_eq!(p.preload_scripts.len(), 2);
}

/// The session's recompute path — running group := registered group —
/// keeps the registrations `add_preload_script` made, before and after a
/// remove.
#[tokio::test(flavor = "current_thread")]
async fn preload_script_registrations_survive_the_session_recompute() {
    let _g = net_test_guard();
    let port = local_http_server(vec![(
        "/target",
        200,
        "<html><script>window.__pageRan = (window.__order || '') + 'P';</script></html>".into(),
    )]);
    let url = format!("http://127.0.0.1:{port}/target");
    let one = "window.__order = (window.__order || '') + '1';";
    let two = "window.__order = (window.__order || '') + '2';";
    let mut p = test_page();
    p.add_preload_script(one.into());
    p.add_preload_script(two.into());
    for expected in ["12P", "1P", "P"] {
        let registered = p.user_preload_scripts().to_vec();
        p.set_preload_scripts(registered);
        p.navigate(&url).await.unwrap();
        assert_eq!(p.evaluate("window.__pageRan"), serde_json::json!(expected));
        let _ = p.remove_preload_script(if expected == "12P" { two } else { one });
    }
}

#[test]
fn navigation_timeout_field_overrides_env_default() {
    let mut p = test_page();
    let env_or_default = std::env::var("DITING_NAV_TIMEOUT_MS")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(30_000);
    assert_eq!(p.navigation_timeout().as_millis() as u64, env_or_default);
    p.set_navigation_timeout(Some(1_500));
    assert_eq!(p.navigation_timeout().as_millis() as u64, 1_500);
    p.set_navigation_timeout(None);
    assert_eq!(p.navigation_timeout().as_millis() as u64, env_or_default);
}

// ---- batch 2: network callbacks + response bodies ----------------------

/// Shared recorder for callback tests: on_request/on_response push into
/// these from inside the registry's fire path.
#[derive(Default)]
struct NetLog {
    requests: std::sync::Mutex<Vec<(String, String)>>, // (resource_type, url)
    responses: std::sync::Mutex<Vec<(String, String, usize)>>, // (type, url, body len)
}

#[tokio::test(flavor = "current_thread")]
async fn on_request_and_on_response_fire_for_document_and_subresources() {
    let _g = net_test_guard();
    let port = local_http_server(vec![
        (
            "/page",
            200,
            "<html><head><link rel=stylesheet href='/s.css'></head>\
                 <script src='/j.js'></script></html>"
                .to_string(),
        ),
        ("/s.css", 200, "body{color:red}".into()),
        ("/j.js", 200, "window.__j = 1;".into()),
    ]);
    let log = Arc::new(NetLog::default());
    let mut p = test_page();
    {
        let log = log.clone();
        p.on_request(Arc::new(move |info| {
            log.requests.lock().unwrap().push((
                info.resource_type.as_str().to_string(),
                info.url.to_string(),
            ));
        }));
    }
    {
        let log = log.clone();
        p.on_response(Arc::new(move |info, resp| {
            log.responses.lock().unwrap().push((
                info.resource_type.as_str().to_string(),
                info.url.to_string(),
                resp.body.len(),
            ));
        }));
    }
    p.navigate(&format!("http://127.0.0.1:{port}/page"))
        .await
        .unwrap();

    let reqs = log.requests.lock().unwrap();
    let kinds: Vec<&str> = reqs.iter().map(|(k, _)| k.as_str()).collect();
    assert!(kinds.contains(&"Document"), "requests: {reqs:?}");
    assert!(kinds.contains(&"Script"), "requests: {reqs:?}");
    assert!(kinds.contains(&"Stylesheet"), "requests: {reqs:?}");
    // The document observer saw the fully-built header set, not an empty
    // one: our client always sends User-Agent.
    let resps = log.responses.lock().unwrap();
    assert!(
        resps.iter().any(|(k, _, len)| k == "Document" && *len > 0),
        "responses: {resps:?}"
    );
    assert!(
        resps.iter().any(|(k, _, _)| k == "Stylesheet"),
        "responses: {resps:?}"
    );
}

/// `<base href>` rebases a relative stylesheet the same way it rebases
/// a script. Angular Material ships `<base href="/">` and
/// `href="styles-….css"`; joining that against the document path fetched
/// a 404 under `/components/…` and held commit for the sheet budget.
#[tokio::test(flavor = "current_thread")]
async fn stylesheet_href_resolves_against_base_href() {
    let _g = net_test_guard();
    let port = local_http_server(vec![
        (
            "/components/autocomplete/examples",
            200,
            "<html><head><base href=\"/\"><link rel=\"stylesheet\" href=\"styles.css\"></head>\
             <body><div class=\"box\">x</div></body></html>"
                .into(),
        ),
        ("/styles.css", 200, ".box{position:absolute}".into()),
        (
            "/components/autocomplete/styles.css",
            200,
            ".box{position:fixed}".into(),
        ),
    ]);
    let mut p = test_page();
    p.navigate(&format!(
        "http://127.0.0.1:{port}/components/autocomplete/examples"
    ))
    .await
    .unwrap();
    assert_eq!(
        p.evaluate("document.styleSheets[0].cssRules[0].cssText"),
        serde_json::json!(".box { position: absolute; }")
    );
    assert_eq!(
        p.evaluate("document.styleSheets[0].href"),
        serde_json::json!(format!("http://127.0.0.1:{port}/styles.css"))
    );
}

/// External stylesheets fetched at navigation must reach three places:
/// the cascade (getComputedStyle), document.styleSheets' rule lists, and
/// the `__diting_css` global. Before the ext_sheets plumbing the fetch
/// succeeded but only fed the unused global — computed reads came back
/// as initial values and cssRules was an empty stub.
#[tokio::test(flavor = "current_thread")]
async fn external_stylesheet_applies_and_lists_rules() {
    let _g = net_test_guard();
    let port = local_http_server(vec![
        (
            "/page",
            200,
            "<html><head><link rel=\"stylesheet\" href=\"/s.css\"></head>\
                 <body><div class=\"box\">x</div></body></html>"
                .into(),
        ),
        (
            "/s.css",
            200,
            ".box{position:absolute;left:10px;background-color:#ff0000}".into(),
        ),
    ]);
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/page"))
        .await
        .unwrap();

    // styleSheets lists the loaded sheet with engine-parsed rules.
    assert_eq!(
        p.evaluate("document.styleSheets.length").as_f64(),
        Some(1.0)
    );
    assert_eq!(
        p.evaluate("document.styleSheets[0].href"),
        serde_json::json!(format!("http://127.0.0.1:{port}/s.css"))
    );
    let rules = p
        .evaluate("Array.from(document.styleSheets[0].cssRules, r => r.selectorText)")
        .as_array()
        .expect("cssRules array")
        .clone();
    assert_eq!(rules, vec![serde_json::json!(".box")]);
    // The declaration block round-trips through the same parser the
    // cascade uses, so both readers quote the sheet identically.
    let decls = p
        .evaluate("document.styleSheets[0].cssRules[0].style.getPropertyValue('background-color')")
        .as_str()
        .expect("declaration string")
        .to_string();
    assert_eq!(decls, "#ff0000");

    // The cascade sees the external rules too, not just inline <style>.
    #[cfg(feature = "screenshot")]
    {
        let pos = p
            .evaluate("getComputedStyle(document.querySelector('.box')).position")
            .as_str()
            .expect("position string")
            .to_string();
        assert_eq!(pos, "absolute");
        let bg = p
            .evaluate("getComputedStyle(document.querySelector('.box')).backgroundColor")
            .as_str()
            .expect("color string")
            .to_string();
        assert!(bg.starts_with("rgb(255"), "backgroundColor: {bg}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn viewport_override_drives_media_queries_and_survives_navigation() {
    let _g = net_test_guard();
    let page_html = |body: &'static str| {
        format!(
            "<html><head><style>\
                 @media (max-width:600px) {{ body {{ background-color:#010203 }} }}\
                 </style></head><body>{body}</body></html>"
        )
    };
    let port = local_http_server(vec![
        ("/a", 200, page_html("x")),
        ("/b", 200, page_html("y")),
    ]);
    let mut p = test_page();
    p.set_viewport_override(375.0, 667.0, true, Some(2.625));
    p.navigate(&format!("http://127.0.0.1:{port}/a"))
        .await
        .unwrap();
    // The persona dpr, sampled with no override pinned.
    p.clear_viewport_override();
    let persona_dpr = p.evaluate("devicePixelRatio").as_f64().unwrap();
    p.set_viewport_override(375.0, 667.0, true, Some(2.625));

    // Scripts see the emulated window — inner* and the pinned dpr (CDP
    // deviceScaleFactor semantics: what scripts report, not the persona's
    // panel).
    assert_eq!(p.evaluate("innerWidth").as_f64(), Some(375.0));
    assert_eq!(p.evaluate("innerHeight").as_f64(), Some(667.0));
    assert_eq!(p.evaluate("devicePixelRatio").as_f64(), Some(2.625));
    assert_eq!(
        p.evaluate("matchMedia('(max-width:600px)').matches"),
        serde_json::json!(true)
    );
    // Mobile flips the pointer/hover persona too — those move together
    // or the viewport contradicts maxTouchPoints.
    assert_eq!(
        p.evaluate("matchMedia('(pointer:coarse)').matches"),
        serde_json::json!(true)
    );
    assert_eq!(
        p.evaluate("matchMedia('(hover:none)').matches"),
        serde_json::json!(true)
    );
    assert_eq!(p.evaluate("navigator.maxTouchPoints").as_f64(), Some(5.0));

    // The layout ICB moved with it: the mobile-only rule applied in
    // the cascade (a desktop viewport leaves the background initial).
    let bg = p
        .evaluate("getComputedStyle(document.body).backgroundColor")
        .as_str()
        .expect("color string")
        .to_string();
    assert!(
        bg.starts_with("rgb(1, 2, 3"),
        "mobile media rule applied, got {bg}"
    );

    // Navigation rebuilds the realm and republishes the persona
    // viewport; the override has to be replayed on top or the page
    // silently flips back mid-session.
    p.navigate(&format!("http://127.0.0.1:{port}/b"))
        .await
        .unwrap();
    assert_eq!(p.evaluate("innerWidth").as_f64(), Some(375.0));
    assert_eq!(p.evaluate("devicePixelRatio").as_f64(), Some(2.625));
    assert_eq!(
        p.evaluate("matchMedia('(pointer:coarse)').matches"),
        serde_json::json!(true)
    );

    // Clearing returns the persona viewport, desktop answers, and the
    // persona dpr.
    p.clear_viewport_override();
    let w = p.evaluate("innerWidth").as_f64().unwrap();
    assert!(w > 600.0, "persona viewport restored, got {w}");
    assert_eq!(p.evaluate("devicePixelRatio").as_f64(), Some(persona_dpr));
    assert_eq!(
        p.evaluate("matchMedia('(pointer:coarse)').matches"),
        serde_json::json!(false)
    );
    assert_eq!(p.evaluate("navigator.maxTouchPoints").as_f64(), Some(0.0));
}

/// CDP `setDeviceMetricsOverride` carries its own panel: `screen` reports
/// the emulated screen — all of it available — with the orientation sent.
/// A part left out is back on the persona's. The panel rides the viewport
/// pin's replay and leaves with its clear.
#[tokio::test(flavor = "current_thread")]
async fn screen_override_rides_the_viewport_pin() {
    let _g = net_test_guard();
    let port = local_http_server(vec![
        ("/a", 200, "<html></html>".into()),
        ("/b", 200, "<html></html>".into()),
    ]);
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/a"))
        .await
        .unwrap();
    let text = |p: &mut Page, expr: &str| {
        p.evaluate(expr)
            .as_str()
            .expect("string answer")
            .to_string()
    };
    let panel = |p: &mut Page| {
        text(
            p,
            "[screen.width, screen.height, screen.availWidth, screen.availHeight, \
              screen.orientation.type, screen.orientation.angle].join(' ')",
        )
    };
    let size = |p: &mut Page| {
        text(
            p,
            "[screen.width, screen.height, screen.availWidth, screen.availHeight].join(' ')",
        )
    };
    let persona = panel(&mut p);
    let persona_size = size(&mut p);
    // Capture the persona's default orientation/angle before overriding.
    let hung = persona
        .rsplit(' ')
        .take(2)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>()
        .join(" ");

    // A viewport pin on its own leaves the persona's panel.
    p.set_viewport_override(390.0, 844.0, true, Some(1.0));
    assert_eq!(panel(&mut p), persona);

    p.set_screen_override(Some((390.0, 844.0)), Some(("landscape-primary", 90)));
    assert_eq!(panel(&mut p), "390 844 390 844 landscape-primary 90");
    // The window stays where the pin put it.
    assert_eq!(p.evaluate("innerWidth").as_f64(), Some(390.0));
    assert_eq!(p.evaluate("innerHeight").as_f64(), Some(844.0));

    // Navigation rebuilds the realm and the persona refresh runs first;
    // the pin's replay has to put the panel back on top.
    p.navigate(&format!("http://127.0.0.1:{port}/b"))
        .await
        .unwrap();
    assert_eq!(panel(&mut p), "390 844 390 844 landscape-primary 90");

    // No orientation sent: Chrome answers the display's own way of
    // hanging, whatever shape the panel has — here the persona's.
    p.set_screen_override(Some((844.0, 390.0)), None);
    assert_eq!(panel(&mut p), format!("844 390 844 390 {hung}"));
    p.set_screen_override(Some((390.0, 844.0)), None);
    assert_eq!(panel(&mut p), format!("390 844 390 844 {hung}"));
    // The query still reads the panel's shape, as Chrome's does.
    assert_eq!(
        p.evaluate("matchMedia('(orientation: portrait)').matches"),
        serde_json::json!(true)
    );

    // Each call replaces the whole set: no panel sent is the persona's
    // panel, with the orientation still sent — and the other way round.
    p.set_screen_override(None, Some(("landscape-secondary", 270)));
    assert_eq!(
        panel(&mut p),
        format!("{persona_size} landscape-secondary 270")
    );
    p.set_screen_override(Some((390.0, 844.0)), None);
    assert_eq!(panel(&mut p), format!("390 844 390 844 {hung}"));

    // Re-pinning the window keeps the panel and the orientation: the
    // pin's replay carries both.
    p.set_screen_override(Some((390.0, 844.0)), Some(("portrait-secondary", 180)));
    p.set_viewport_override(414.0, 896.0, true, None);
    assert_eq!(panel(&mut p), "390 844 390 844 portrait-secondary 180");
    assert_eq!(p.evaluate("innerWidth").as_f64(), Some(414.0));

    // `clearDeviceMetricsOverride` returns the persona's panel.
    p.clear_viewport_override();
    assert_eq!(panel(&mut p), persona);
}

/// CDP `setUserAgentOverride`'s `platform` is the one field that replaces:
/// one sent rides every realm rebuild after it, and one left out or empty
/// puts `navigator.platform` back on what the UA says.
#[tokio::test(flavor = "current_thread")]
async fn platform_override_rides_realm_rebuilds_and_clears() {
    let _g = net_test_guard();
    let port = local_http_server(vec![
        ("/a", 200, "<html></html>".into()),
        ("/b", 200, "<html></html>".into()),
    ]);
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/a"))
        .await
        .unwrap();
    let platform = |p: &mut Page| {
        p.evaluate("navigator.platform")
            .as_str()
            .expect("string answer")
            .to_string()
    };
    let windows = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \
                  (KHTML, like Gecko) Chrome/158.0.0.0 Safari/537.36";
    p.set_user_agent_override(windows, None, Some("Linux x86_64"))
        .await;
    assert_eq!(platform(&mut p), "Linux x86_64");

    // A new realm starts from the UA and the pin has to follow it in.
    p.navigate(&format!("http://127.0.0.1:{port}/b"))
        .await
        .unwrap();
    assert_eq!(platform(&mut p), "Linux x86_64");

    // Left out: what the UA says — a Windows UA says Win32.
    p.set_user_agent_override(windows, None, None).await;
    assert_eq!(platform(&mut p), "Win32");
    // Sent again, then emptied.
    p.set_user_agent_override(windows, None, Some("MacIntel"))
        .await;
    assert_eq!(platform(&mut p), "MacIntel");
    p.set_user_agent_override(windows, None, Some("")).await;
    assert_eq!(platform(&mut p), "Win32");
    // The clear holds over a realm rebuild too.
    p.navigate(&format!("http://127.0.0.1:{port}/a"))
        .await
        .unwrap();
    assert_eq!(platform(&mut p), "Win32");
}

/// CDP `setUserAgentOverride`: an empty `userAgent` is the page's own UA
/// again and an `acceptLanguage` left out or empty its own language — in
/// the page and on the wire, pin included — and it stays put over a realm
/// rebuild. What Chrome does; the page kept a stale language here and had
/// no UA to put back.
#[tokio::test(flavor = "current_thread")]
async fn empty_user_agent_override_puts_the_pages_own_back() {
    let _g = net_test_guard();
    let port = local_http_server(vec![
        ("/a", 200, "<html></html>".into()),
        ("/b", 200, "<html></html>".into()),
    ]);
    let mut p = test_page();
    let url = |path: &str| format!("http://127.0.0.1:{port}{path}");
    p.navigate(&url("/a")).await.unwrap();
    // What the page speaks, and what its document went on the wire as.
    let spoken = |p: &mut Page| -> Vec<String> {
        p.evaluate("[navigator.userAgent, navigator.language, navigator.languages.join(',')]")
            .as_array()
            .expect("an array")
            .iter()
            .map(|value| value.as_str().expect("text").to_string())
            .collect()
    };
    let wire = |p: &Page| -> Vec<String> {
        let document = p
            .network_events
            .iter()
            .find(|event| event.resource_type == "Document")
            .expect("a document row");
        ["user-agent", "accept-language"]
            .map(|name| document.headers.get(name).cloned().unwrap_or_default())
            .to_vec()
    };
    let pinned = |p: &Page| {
        p.http_client
            .lang_pinned
            .load(std::sync::atomic::Ordering::Relaxed)
    };
    let own = (spoken(&mut p), wire(&p), pinned(&p));

    p.set_user_agent_override("Probe/1", Some("fr-CA"), Some("Win32"))
        .await;
    assert_eq!(spoken(&mut p), ["Probe/1", "fr-CA", "fr-CA,fr"]);
    assert!(pinned(&p));
    p.navigate(&url("/b")).await.unwrap();
    assert_eq!(wire(&p), ["Probe/1", "fr-CA"]);

    // The language left out, then sent empty: the page's own again, pin
    // included, and the UA stays.
    for language in [None, Some("")] {
        p.set_user_agent_override("Probe/1", language, None).await;
        let back = spoken(&mut p);
        assert_eq!(back[0], "Probe/1");
        assert_eq!(&back[1..], &own.0[1..], "{language:?}");
        assert_eq!(pinned(&p), own.2, "{language:?}");
    }
    p.navigate(&url("/a")).await.unwrap();
    assert_eq!(
        wire(&p),
        ["Probe/1".to_string(), own.1[1].clone()],
        "the header follows"
    );

    // The UA sent empty: the page's own, on its own and with a language.
    p.set_user_agent_override("", None, None).await;
    assert_eq!(spoken(&mut p), own.0);
    p.set_user_agent_override("", Some("de-DE"), None).await;
    let mut expected = own.0.clone();
    expected[1..].clone_from_slice(&["de-DE".to_string(), "de-DE,de".to_string()]);
    assert_eq!(spoken(&mut p), expected);
    p.set_user_agent_override("", Some(""), None).await;
    assert_eq!(spoken(&mut p), own.0);
    assert_eq!(pinned(&p), own.2);
    // And over a realm rebuild the page is what it was.
    p.navigate(&url("/b")).await.unwrap();
    assert_eq!((spoken(&mut p), wire(&p)), (own.0, own.1));
}

/// Native `navigator.geolocation` must NOT fabricate hardcoded coordinates (old
/// Frankfurt 50.1109, 8.6821 default) when no override is configured: default
/// calls invoke the error callback with `PERMISSION_DENIED` (code 1), while an
/// explicit `set_geolocation_override` returns those exact coordinates natively,
/// moves `permissions.query({name:'geolocation'})` to `"granted"`, and survives
/// navigations.
#[tokio::test(flavor = "current_thread")]
async fn geolocation_denies_by_default_and_native_override_survives_navigation() {
    let _g = net_test_guard();
    let port = local_http_server(vec![
        ("/a", 200, "<html></html>".into()),
        ("/b", 200, "<html></html>".into()),
    ]);
    let probe = r#"(() => {
        window.__geoOut = null;
        let errSeen = null;
        let okSeen = null;
        navigator.geolocation.getCurrentPosition(
            (pos) => { okSeen = [pos.coords.latitude, pos.coords.longitude, pos.coords.accuracy]; },
            (err) => { errSeen = { code: err.code, msg: err.message, pd: err.PERMISSION_DENIED }; }
        );
        const fnStr = Function.prototype.toString.call(navigator.geolocation.getCurrentPosition);
        navigator.permissions.query({ name: 'geolocation' }).then((st) => {
            window.__geoOut = JSON.stringify({ okSeen, errSeen, perm: st.state, fnStr });
        });
    })()"#;

    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/a"))
        .await
        .unwrap();
    let _ = p.evaluate(probe);
    p.pump_event_loop_slice(50).await;
    let def: serde_json::Value =
        serde_json::from_str(p.evaluate("window.__geoOut").as_str().unwrap()).unwrap();
    assert!(
        def["okSeen"].is_null(),
        "default must not fabricate coords: {def}"
    );
    assert_eq!(def["errSeen"]["code"], 1);
    assert_eq!(def["perm"], "prompt");
    assert!(def["fnStr"].as_str().unwrap().contains("[native code]"));

    p.set_geolocation_override(Some((32.0603, 118.7969, 15.0)));
    p.navigate(&format!("http://127.0.0.1:{port}/b"))
        .await
        .unwrap();
    let _ = p.evaluate(probe);
    p.pump_event_loop_slice(50).await;
    let ov: serde_json::Value =
        serde_json::from_str(p.evaluate("window.__geoOut").as_str().unwrap()).unwrap();
    assert_eq!(ov["okSeen"], serde_json::json!([32.0603, 118.7969, 15]));
    assert!(ov["errSeen"].is_null());
    assert_eq!(ov["perm"], "granted");
    assert!(ov["fnStr"].as_str().unwrap().contains("[native code]"));

    p.set_geolocation_override(None);
    let _ = p.evaluate(probe);
    p.pump_event_loop_slice(50).await;
    let cleared: serde_json::Value =
        serde_json::from_str(p.evaluate("window.__geoOut").as_str().unwrap()).unwrap();
    assert!(cleared["okSeen"].is_null());
    assert_eq!(cleared["errSeen"]["code"], 1);
    assert_eq!(cleared["perm"], "prompt");
}

/// #151 (obscura#1101 absorption): touch emulation swaps the capability
/// face only — pointer/hover answers + maxTouchPoints — never the
/// viewport, and survives navigation + viewport re-pins.
#[tokio::test(flavor = "current_thread")]
async fn touch_emulation_swaps_capability_face_and_survives_realm_rebuilds() {
    let _g = net_test_guard();
    let port = local_http_server(vec![
        ("/a", 200, "<html></html>".into()),
        ("/b", 200, "<html></html>".into()),
    ]);
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/a"))
        .await
        .unwrap();

    // Desktop baseline.
    assert_eq!(p.evaluate("navigator.maxTouchPoints").as_f64(), Some(0.0));
    assert_eq!(
        p.evaluate("matchMedia('(pointer:coarse)').matches"),
        serde_json::json!(false)
    );

    // Enable: interaction answers and touch points move; the viewport
    // and the prefers-* preferences do NOT (narrower than the mobile
    // table).
    let before = p.evaluate("innerWidth + 'x' + innerHeight");
    p.set_touch_emulation(true, 3);
    assert_eq!(p.evaluate("navigator.maxTouchPoints").as_f64(), Some(3.0));
    assert_eq!(
        p.evaluate("matchMedia('(pointer:coarse) and (hover:none)').matches"),
        serde_json::json!(true)
    );
    assert_eq!(
        p.evaluate("matchMedia('(prefers-color-scheme:dark)').matches"),
        serde_json::json!(false)
    );
    assert_eq!(p.evaluate("innerWidth + 'x' + innerHeight"), before);

    // The pin outranks the device class: a viewport re-pin (and its
    // clear) must not reset the touch points, and disabling falls back
    // to the class's own story — 0 desktop, 5 under a mobile pin.
    p.set_viewport_override(375.0, 667.0, false, None);
    assert_eq!(p.evaluate("navigator.maxTouchPoints").as_f64(), Some(3.0));
    p.set_touch_emulation(false, 3);
    assert_eq!(p.evaluate("navigator.maxTouchPoints").as_f64(), Some(0.0));
    assert_eq!(
        p.evaluate("matchMedia('(pointer:coarse)').matches"),
        serde_json::json!(false)
    );
    p.set_viewport_override(375.0, 667.0, true, None);
    p.set_touch_emulation(true, 1);
    assert_eq!(p.evaluate("navigator.maxTouchPoints").as_f64(), Some(1.0));
    p.set_touch_emulation(false, 1);
    assert_eq!(p.evaluate("navigator.maxTouchPoints").as_f64(), Some(5.0));
    p.clear_viewport_override();

    // The pin survives navigation — the realm rebuild replays it, or
    // the page silently flips back mid-session.
    p.set_touch_emulation(true, 2);
    p.navigate(&format!("http://127.0.0.1:{port}/b"))
        .await
        .unwrap();
    assert_eq!(p.evaluate("navigator.maxTouchPoints").as_f64(), Some(2.0));
    assert_eq!(
        p.evaluate("matchMedia('(pointer:coarse)').matches"),
        serde_json::json!(true)
    );
}

#[tokio::test(flavor = "current_thread")]
async fn off_request_detaches_observer() {
    let _g = net_test_guard();
    let port = local_http_server(vec![("/x", 200, "<html></html>".into())]);
    let log = Arc::new(NetLog::default());
    let mut p = test_page();
    let id = {
        let log = log.clone();
        p.on_request(Arc::new(move |info| {
            log.requests.lock().unwrap().push((
                info.resource_type.as_str().to_string(),
                info.url.to_string(),
            ));
        }))
    };
    assert!(p.off_request(id));
    // Double detach is a visible no-op.
    assert!(!p.off_request(id));
    p.navigate(&format!("http://127.0.0.1:{port}/x"))
        .await
        .unwrap();
    assert!(log.requests.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "current_thread")]
async fn document_body_retrievable_and_take_removes() {
    let _g = net_test_guard();
    let port = local_http_server(vec![(
        "/doc",
        200,
        "<html><head><title>BodyStore</title></head><body>MARKER-42</body></html>".into(),
    )]);
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/doc"))
        .await
        .unwrap();
    let doc_event = p
        .network_events
        .iter()
        .find(|e| e.resource_type == "Document")
        .expect("document network event");
    let rid = doc_event.request_id.clone();
    let stored = p.get_response_body(&rid).expect("stored document body");
    assert!(!stored.base64_encoded);
    assert!(stored.body.contains("MARKER-42"), "{}", stored.body);
    // take_response_body_raw hands over the bytes and drops the entry.
    let raw = p.take_response_body_raw(&rid).expect("raw bytes");
    assert!(String::from_utf8_lossy(&raw).contains("MARKER-42"));
    assert!(p.get_response_body(&rid).is_none());
    assert!(p.take_response_body_raw(&rid).is_none());
}

#[tokio::test(flavor = "current_thread")]
async fn alias_response_body_renames_entry() {
    let _g = net_test_guard();
    let port = local_http_server(vec![("/d", 200, "<html>ALIAS-ME</html>".into())]);
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/d"))
        .await
        .unwrap();
    let rid = p
        .network_events
        .iter()
        .find(|e| e.resource_type == "Document")
        .unwrap()
        .request_id
        .clone();
    // Chrome's requestId === loaderId convention (upstream #340).
    p.alias_response_body(&rid, "loader-1");
    assert!(p.get_response_body("loader-1").is_some());
    assert!(p.get_response_body(&rid).is_some());
}

#[tokio::test(flavor = "current_thread")]
async fn binary_body_stored_base64_and_take_is_byte_exact() {
    let _g = net_test_guard();
    // Non-text Content-Type forces base64 storage; the expectation is the
    // exact wire bytes (a Rust String holds UTF-8, so chars >= 0x80 are
    // sent as their multi-byte encodings — take must return those, lossless).
    let bin: String = vec![0u8, 159, 146, 150, 255, 1, 2]
        .into_iter()
        .map(|b| b as char)
        .collect();
    let wire_bytes = bin.as_bytes().to_vec();
    let port = local_http_server_typed(vec![
        ("/bin", 200, "application/octet-stream", bin),
        (
            "/host",
            200,
            "text/html",
            "<html><script src='/bin'></script></html>".into(),
        ),
    ]);
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/host"))
        .await
        .unwrap();
    let rid = p
        .network_events
        .iter()
        .find(|e| e.url.ends_with("/bin"))
        .expect("script event for binary body")
        .request_id
        .clone();
    let stored = p.get_response_body(&rid).expect("binary body stored");
    assert!(stored.base64_encoded, "octet-stream must store base64");
    let raw = p.take_response_body_raw(&rid).expect("raw bytes");
    assert_eq!(raw, wire_bytes);
}

#[tokio::test(flavor = "current_thread")]
async fn declared_gbk_document_stores_decoded_text() {
    let _g = net_test_guard();
    // Chrome 152 raw CDP returns a declared-GBK page as decoded text with
    // base64Encoded=false (verified 2026-09-02, obscura #791) — the same
    // policy now governs the store, so getResponseBody hands back 中文.
    let gbk: Vec<u8> = vec![0xD6, 0xD0, 0xCE, 0xC4, b'-', b't', b'a', b'i', b'l'];
    let mut headers = std::collections::HashMap::new();
    headers.insert(
        "content-type".to_string(),
        "text/html; charset=gbk".to_string(),
    );
    let mut p = test_page();
    let rid = p.record_network_event_with_body(
        "http://127.0.0.1:1/gbk",
        "GET",
        "Document",
        200,
        &headers,
        &std::collections::HashMap::new(),
        &gbk,
    );
    let stored = p.get_response_body(&rid).expect("gbk body stored");
    assert!(!stored.base64_encoded, "declared GBK must decode to text");
    assert_eq!(stored.body, "中文-tail");
}

#[tokio::test(flavor = "current_thread")]
async fn undecodable_text_bodies_still_store_base64() {
    let _g = net_test_guard();
    // Opaque bytes under a text-ish MIME (Chrome 152 verified for JSON)
    // and invalid bytes under a declared UTF-8 label both travel base64.
    let mut headers = std::collections::HashMap::new();
    headers.insert("content-type".to_string(), "application/json".to_string());
    let mut p = test_page();
    let rid = p.record_network_event_with_body(
        "http://127.0.0.1:1/badjson",
        "GET",
        "XHR",
        200,
        &headers,
        &std::collections::HashMap::new(),
        &[0xFF],
    );
    let stored = p.get_response_body(&rid).expect("json body stored");
    assert!(stored.base64_encoded, "undecodable JSON must store base64");
    assert_eq!(p.take_response_body_raw(&rid).unwrap(), vec![0xFF]);

    let mut headers = std::collections::HashMap::new();
    headers.insert(
        "content-type".to_string(),
        "text/plain; charset=utf-8".to_string(),
    );
    let rid = p.record_network_event_with_body(
        "http://127.0.0.1:1/badtxt",
        "GET",
        "Document",
        200,
        &headers,
        &std::collections::HashMap::new(),
        &[b'a', 0xFF, b'b'],
    );
    let stored = p.get_response_body(&rid).expect("txt body stored");
    assert!(
        stored.base64_encoded,
        "invalid declared-UTF-8 must store base64"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn charsetless_text_stores_decoded_1252_text() {
    let _g = net_test_guard();
    // Chrome 152 verified: text/plain without a charset — and no
    // Content-Type at all — still return text (windows-1252 is total).
    let bytes: Vec<u8> = vec![0x81, 0x8D];
    let mut headers = std::collections::HashMap::new();
    headers.insert("content-type".to_string(), "text/plain".to_string());
    let mut p = test_page();
    let rid = p.record_network_event_with_body(
        "http://127.0.0.1:1/nocharset",
        "GET",
        "Document",
        200,
        &headers,
        &std::collections::HashMap::new(),
        &bytes,
    );
    let stored = p.get_response_body(&rid).expect("plain body stored");
    assert!(!stored.base64_encoded);
    assert_eq!(stored.body, "\u{0081}\u{008D}");

    let rid = p.record_network_event_with_body(
        "http://127.0.0.1:1/noct",
        "GET",
        "Document",
        200,
        &std::collections::HashMap::new(),
        &std::collections::HashMap::new(),
        &bytes,
    );
    let stored = p.get_response_body(&rid).expect("noct body stored");
    assert!(!stored.base64_encoded);
    assert_eq!(stored.body, "\u{0081}\u{008D}");
}

#[tokio::test(flavor = "current_thread")]
async fn js_fetch_declared_gbk_stores_decoded_text() {
    let _g = net_test_guard();
    let gbk: Vec<u8> = vec![0xD6, 0xD0, 0xCE, 0xC4, b'-', b't', b'a', b'i', b'l'];
    let host = "<html><script>\
                     fetch('/api').then(r => r.text()).then(t => { window.__got = t; });\
                     </script></html>"
        .as_bytes()
        .to_vec();
    let port = local_http_server_bytes(vec![
        ("/app", 200, "text/html", host),
        ("/api", 200, "text/html; charset=gbk", gbk.clone()),
    ]);
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/app"))
        .await
        .unwrap();
    assert!(p.evaluate("window.__got").is_string());
    p.sync_js_network_events();
    let ev = p
        .network_events
        .iter()
        .find(|e| e.url.ends_with("/api"))
        .expect("fetch network event after sync");
    let rid = ev.request_id.clone();
    let stored = p.get_response_body(&rid).expect("fetch body stored");
    assert!(
        !stored.base64_encoded,
        "declared GBK fetch must decode to text"
    );
    assert_eq!(stored.body, "中文-tail");
}

#[tokio::test(flavor = "current_thread")]
async fn js_fetch_surfaces_as_network_event_with_body() {
    let _g = net_test_guard();
    let port = local_http_server(vec![
        (
            "/app",
            200,
            "<html><script>\
                 fetch('/api').then(r => r.text()).then(t => { window.__got = t; });\
                 </script></html>"
                .into(),
        ),
        ("/api", 200, "{\"v\": 7}".into()),
    ]);
    let log = Arc::new(NetLog::default());
    let mut p = test_page();
    {
        let log = log.clone();
        p.on_response(Arc::new(move |info, resp| {
            log.responses.lock().unwrap().push((
                info.resource_type.as_str().to_string(),
                info.url.to_string(),
                resp.body.len(),
            ));
        }));
    }
    p.navigate(&format!("http://127.0.0.1:{port}/app"))
        .await
        .unwrap();
    assert_eq!(p.evaluate("window.__got"), serde_json::json!("{\"v\": 7}"));

    // Script-initiated traffic fires the page's observers too…
    let resps = log.responses.lock().unwrap();
    assert!(
        resps
            .iter()
            .any(|(k, u, _)| k == "Fetch" && u.ends_with("/api")),
        "responses: {resps:?}"
    );
    drop(resps);

    // …and syncs into the page's network events with a fetch-{N} id whose
    // body resolves through the JS-side store.
    p.sync_js_network_events();
    let ev = p
        .network_events
        .iter()
        .find(|e| e.url.ends_with("/api"))
        .expect("fetch network event after sync");
    assert_eq!(ev.resource_type, "Fetch");
    assert!(ev.request_id.starts_with("fetch-"), "{}", ev.request_id);
    // #97: the Fetch row carries the walk's outbound header set — the
    // browser defaults scripted requests send (sec-fetch-* the WAFs key
    // on) plus any customs the page set.
    assert!(
        ev.headers.contains_key("accept"),
        "fetch row request headers: {:?}",
        ev.headers
    );
    assert!(
        ev.headers.contains_key("sec-fetch-site"),
        "fetch row request headers: {:?}",
        ev.headers
    );
    let stored = p.get_response_body(&ev.request_id).expect("fetch body");
    assert!(!stored.base64_encoded);
    assert_eq!(stored.body, "{\"v\": 7}");
    // Idempotent drain.
    p.sync_js_network_events();
    assert_eq!(
        p.network_events
            .iter()
            .filter(|e| e.url.ends_with("/api"))
            .count(),
        1
    );
}

/// WebIDL ByteString coercion on the wire: XHR setRequestHeader and
/// fetch()'s plain-object headers must stringify numeric values before
/// the transport sees them. A raw JSON number in the header map made the
/// transport's string-typed deserialization reject the WHOLE header
/// group — Content-Type went with it and the platform read the body as
/// non-JSON (XHS 2026-10-12 report). The /__echo route returns the raw
/// request head, so this pins what actually went on the wire.
#[tokio::test(flavor = "current_thread")]
async fn numeric_request_headers_stringify_before_the_wire() {
    let _g = net_test_guard();
    let port = local_http_server(vec![
        (
            "/app",
            200,
            "<html><script>\
                 (async () => {\
                   const x = new XMLHttpRequest();\
                   x.open('POST', '/__echo?via=xhr');\
                   x.setRequestHeader('content-type', 'application/json');\
                   x.setRequestHeader('X-t', 1760000000000);\
                   const done = new Promise(r => { x.onloadend = r; });\
                   x.send('{}');\
                   await done;\
                   const fr = await fetch('/__echo?via=fetch', {\
                     method: 'POST',\
                     headers: { 'content-type': 'application/json', 'X-t2': 1760000000001 },\
                     body: '{}',\
                   });\
                   window.__out = JSON.stringify({\
                     xhr: x.responseText.toLowerCase(),\
                     fetch: (await fr.text()).toLowerCase(),\
                   });\
                 })();\
                 </script></html>"
                .into(),
        ),
        ("/__echo", 200, String::new()),
    ]);
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/app"))
        .await
        .unwrap();
    let mut out = serde_json::Value::Null;
    for _ in 0..50 {
        out = p.evaluate("window.__out");
        if out.is_string() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let out = out.as_str().unwrap_or("").to_string();
    assert!(!out.is_empty(), "echo round-trips never settled: {out:?}");
    let parsed: serde_json::Value = serde_json::from_str(&out).expect("window.__out JSON");
    let xhr = parsed["xhr"].as_str().unwrap_or_default().to_lowercase();
    let fetch = parsed["fetch"].as_str().unwrap_or_default().to_lowercase();
    assert!(
        xhr.contains("x-t: 1760000000000"),
        "XHR numeric header must stringify: {xhr}"
    );
    assert!(
        xhr.contains("content-type: application/json"),
        "XHR header group must survive a numeric sibling: {xhr}"
    );
    assert!(
        fetch.contains("x-t2: 1760000000001"),
        "fetch numeric header must stringify: {fetch}"
    );
    assert!(
        fetch.contains("content-type: application/json"),
        "fetch header group must survive a numeric sibling: {fetch}"
    );
}

/// #101 fixture: routes answer instantly except those whose path
/// starts with a `hang` prefix — those are accepted, read, and never
/// answered (the "WAF holds the connection open" shape that eats a
/// navigation deadline from the inside).
fn hanging_http_server(routes: Vec<(&'static str, &'static str)>, hang: Vec<&'static str>) -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut stream) = conn else { continue };
            let (routes, hang) = (routes.clone(), hang.clone());
            std::thread::spawn(move || {
                use std::io::{Read, Write};
                let mut buf = [0u8; 4096];
                let Ok(n) = stream.read(&mut buf) else { return };
                let head = String::from_utf8_lossy(&buf[..n]).to_string();
                let path = head
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/")
                    .to_string();
                if hang.iter().any(|h| path.starts_with(h)) {
                    // Hold the socket open, never answer: the test's
                    // navigation deadline fires and the aborted future
                    // drops the connection.
                    std::thread::sleep(std::time::Duration::from_secs(30));
                    return;
                }
                let body = routes
                    .iter()
                    .find(|(p, _)| path.starts_with(p))
                    .map(|(_, b)| b.to_string())
                    .unwrap_or_else(|| "404".into());
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
            });
        }
    });
    port
}

/// #102 fixture: paths listed in `redirects` answer 302 with a relative
/// `Location` (the shape real sites send); everything else answers 200.
/// Thread-per-connection, same skeleton as `hanging_http_server`.
fn redirecting_http_server(redirects: Vec<(&'static str, &'static str)>) -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut stream) = conn else { continue };
            let redirects = redirects.clone();
            std::thread::spawn(move || {
                use std::io::{Read, Write};
                let mut buf = [0u8; 4096];
                let Ok(n) = stream.read(&mut buf) else { return };
                let head = String::from_utf8_lossy(&buf[..n]).to_string();
                let path = head
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/")
                    .to_string();
                if let Some((_, location)) = redirects.iter().find(|(p, _)| path.starts_with(p)) {
                    let resp = format!(
                        "HTTP/1.1 302 Found\r\nlocation: {}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                        location
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    return;
                }
                let resp = "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok".to_string();
                let _ = stream.write_all(resp.as_bytes());
            });
        }
    });
    port
}

/// #102: the document fetch's redirect trail survives on the page —
/// `redirect_chain[0]` is the URL the navigation asked for, `url` is
/// where the document actually came from. A login bounce, a rewritten
/// parameter error and a direct landing are only distinguishable from
/// that trail — and a direct navigation must not inherit the previous
/// document's.
#[tokio::test(flavor = "current_thread")]
async fn redirect_chain_rides_navigation_and_resets() {
    let _g = net_test_guard();
    // Two hops on purpose: /bounce → /hop → /final exercises the whole
    // trail, not just one leg.
    let port = redirecting_http_server(vec![("/bounce", "/hop"), ("/hop", "/final")]);
    let mut p = test_page();

    p.navigate(&format!("http://127.0.0.1:{port}/final"))
        .await
        .unwrap();
    assert!(
        p.redirect_chain.is_empty(),
        "direct landing must have no trail: {:?}",
        p.redirect_chain
    );

    p.navigate(&format!("http://127.0.0.1:{port}/bounce"))
        .await
        .unwrap();
    assert_eq!(
        p.redirect_chain,
        vec![
            format!("http://127.0.0.1:{port}/bounce"),
            format!("http://127.0.0.1:{port}/hop"),
        ],
        "trail in order, [0] = requested URL"
    );
    let via_record = p.navigation_record().redirect_chain;
    assert_eq!(
        via_record, p.redirect_chain,
        "the record is the page's trail"
    );
    assert!(
        p.url_string().ends_with("/final"),
        "landed document is the tail of the chain: {}",
        p.url_string()
    );
}

/// #101: a deadline during the document fetch must (a) name the phase
/// that died, (b) name the document that is actually live, and (c)
/// roll the optimistic url back so /network's url, /state's
/// location.href and eval's realm keep describing the same (old) page.
/// The reported failure mode was a network face sitting on the new URL
/// while eval still read the old document — same page, two truths.
#[tokio::test(flavor = "current_thread")]
async fn nav_timeout_fetch_in_flight_names_phase_and_rolls_back_url() {
    let _g = net_test_guard();
    let port = hanging_http_server(
        vec![("/ok", "<html><body>old</body></html>")],
        vec!["/hang"],
    );
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/ok"))
        .await
        .unwrap();
    let epoch_before = p.navigation_epoch;
    p.set_navigation_timeout(Some(600));
    let err = p
        .navigate(&format!("http://127.0.0.1:{port}/hang"))
        .await
        .expect_err("a hung fetch must hit the deadline");
    let msg = err.to_string();
    assert!(msg.contains("navigation exceeded 600ms deadline"), "{msg}");
    assert!(msg.contains("document fetch in flight"), "{msg}");
    assert!(
        msg.contains(&format!("active document: http://127.0.0.1:{port}/ok")),
        "{msg}"
    );
    assert!(
        msg.contains("/hang"),
        "the requested url must be named: {msg}"
    );
    assert!(
        msg.contains(&format!("navigation #{}", epoch_before + 1)),
        "{msg}"
    );
    // The failed attempt must not shadow the live document.
    assert_eq!(p.url_string(), format!("http://127.0.0.1:{port}/ok"));
    assert!(
        p.realm_epoch < p.navigation_epoch,
        "the realm must predate the failed attempt"
    );
    // And every face agrees: the realm still runs the old document.
    assert_eq!(p.evaluate("location.pathname"), serde_json::json!("/ok"));
}

/// #101's other phase: the document arrived and committed (init_js
/// ran, the realm swapped) but a hanging subresource holds the load
/// event past the deadline. The new document IS the live page now —
/// the url stays, the phase says committed, and the Document row
/// attributes to the generation that fetched it.
#[tokio::test(flavor = "current_thread")]
async fn nav_timeout_after_commit_keeps_new_document() {
    let _g = net_test_guard();
    let doc = "<html><head><script src=\"/hang.js\"></script></head><body>new</body></html>";
    let port = hanging_http_server(vec![("/doc", doc)], vec!["/hang"]);
    let mut p = test_page();
    p.set_navigation_timeout(Some(800));
    let err = p
        .navigate(&format!("http://127.0.0.1:{port}/doc"))
        .await
        .expect_err("a load blocked on a hung subresource must hit the deadline");
    let msg = err.to_string();
    assert!(msg.contains("document committed"), "{msg}");
    assert_eq!(p.url_string(), format!("http://127.0.0.1:{port}/doc"));
    assert_eq!(p.realm_epoch, p.navigation_epoch);
    assert_eq!(p.evaluate("location.pathname"), serde_json::json!("/doc"));
    assert!(
        p.network_events
            .iter()
            .any(|e| e.resource_type == "Document" && e.nav == p.navigation_epoch),
        "the Document row must attribute to the current generation"
    );
}

/// #101: rows attribute to the navigation generation that issued them
/// — the live attempt's log and the outgoing document's carried log
/// are separable by `nav`, script-initiated rows included (drained at
/// the top of the next navigation, before the epoch bump, they keep
/// the outgoing document's generation).
#[tokio::test(flavor = "current_thread")]
async fn network_rows_attribute_to_navigation_generation() {
    let _g = net_test_guard();
    let port = local_http_server(vec![
        (
            "/one",
            200,
            "<html><script>\
                 fetch('/api').then(r => r.text()).then(t => { window.__got = t; });\
                 </script></html>"
                .into(),
        ),
        ("/api", 200, "7".into()),
        ("/two", 200, "<html><body>two</body></html>".into()),
    ]);
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/one"))
        .await
        .unwrap();
    assert_eq!(p.evaluate("window.__got"), serde_json::json!("7"));
    let first = p.navigation_epoch;

    p.navigate(&format!("http://127.0.0.1:{port}/two"))
        .await
        .unwrap();
    assert_eq!(p.navigation_epoch, first + 1);
    assert_eq!(p.realm_epoch, p.navigation_epoch);
    // Every row of the live attempt carries the current generation…
    assert!(!p.network_events.is_empty());
    assert!(
        p.network_events.iter().all(|e| e.nav == p.navigation_epoch),
        "rows: {:?}",
        p.network_events
            .iter()
            .map(|e| (e.url.as_str(), e.nav))
            .collect::<Vec<_>>()
    );
    // …and the outgoing document's rows — its document fetch and its
    // script-initiated /api call — carried into the CDP buffer keep
    // their own generation.
    assert!(
        p.carried_network_events
            .iter()
            .any(|e| e.url.ends_with("/one") && e.nav == first)
    );
    assert!(
        p.carried_network_events
            .iter()
            .any(|e| e.url.ends_with("/api") && e.nav == first),
        "script rows drained at the next navigation must keep the old generation"
    );
}

/// Recording origin for #116: serves a canned /app document and echoes
/// the /probe request's own head back as the body, logging every
/// request head verbatim so a test can assert both WHAT went out on
/// the wire and HOW MANY times (the no-double-transport guarantee).
/// Its sole caller is the #116 stealth-page test.
fn recording_echo_origin() -> (u16, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let log_clone = log.clone();
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        for _ in 0..64 {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut buf = [0u8; 8192];
            let n = stream.read(&mut buf).unwrap_or(0);
            let head = String::from_utf8_lossy(&buf[..n]).to_string();
            let path = head
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("/")
                .to_string();
            let body = if path == "/probe" {
                // Echo the request head (minus the request line) so the
                // caller can assert headers as seen by the origin.
                head.lines()
                    .skip(1)
                    .take_while(|l| !l.is_empty())
                    .map(|l| l.to_ascii_lowercase())
                    .collect::<Vec<_>>()
                    .join("\n")
            } else {
                "<html><script>\
                     fetch('/probe').then(r => r.text()).then(t => { window.__got = t; });\
                     </script></html>"
                    .to_string()
            };
            log_clone.lock().unwrap().push(head);
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.write_all(body.as_bytes());
            let _ = stream.flush();
        }
    });
    (port, log)
}

/// #116 end to end: on a stealth page the JS fetch() hop rides the wreq
/// emulation stack — the same handshake the document above it rode.
/// The echo body landing in window.__got proves the response resolves
/// the promise through the new Buffered path; the recorded head proves
/// the request carried the fetch()-shaped Fetch-Metadata trio (the
/// plain main hop sends no sec-fetch-* at all), and exactly
/// ONE /probe hit proves the successful stealth hop short-circuits
/// plain instead of burning both transports.
#[tokio::test(flavor = "current_thread")]
async fn stealth_page_script_fetch_rides_wreq_transport() {
    let _g = net_test_guard();
    let (port, log) = recording_echo_origin();
    let context = Arc::new(BrowserContext::with_storage_and_network(
        "test-stealth".into(),
        None,
        true, // stealth → rides_stealth on the context client
        None,
        None,
        true,
        None,
    ));
    let mut p = Page::new("page-test".into(), context);
    p.navigate(&format!("http://127.0.0.1:{port}/app"))
        .await
        .unwrap();

    let got = p
        .evaluate("window.__got")
        .as_str()
        .expect("stealth-hop fetch must resolve the promise")
        .to_string();
    assert!(
        got.contains("sec-fetch-dest: empty") && got.contains("sec-fetch-mode: cors"),
        "echo body must be the fetch-shaped request head, got: {got}"
    );

    let log = log.lock().unwrap();
    let probes: Vec<&String> = log.iter().filter(|h| h.contains(" /probe ")).collect();
    assert_eq!(probes.len(), 1, "one transport per hop, log: {log:?}");
    let probe = probes[0].to_ascii_lowercase();
    assert!(
        probe.contains("sec-fetch-dest: empty")
            && probe.contains("sec-fetch-mode: cors")
            && probe.contains("sec-fetch-site: same-origin"),
        "the wire must carry the fetch-shaped Fetch-Metadata trio: {probe}"
    );
    assert!(
        !probe.contains("sec-fetch-dest: document"),
        "the transport's navigation-shaped default must not ride a scripted fetch: {probe}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn clear_response_bodies_drops_page_and_js_stores() {
    let _g = net_test_guard();
    let port = local_http_server(vec![
        (
            "/app",
            200,
            "<html><script>fetch('/a1').then(r => r.text());</script></html>".into(),
        ),
        ("/a1", 200, "one".into()),
    ]);
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/app"))
        .await
        .unwrap();
    let doc_rid = p
        .network_events
        .iter()
        .find(|e| e.resource_type == "Document")
        .unwrap()
        .request_id
        .clone();
    assert!(p.get_response_body(&doc_rid).is_some());
    p.sync_js_network_events();
    let fetch_rid = p
        .network_events
        .iter()
        .find(|e| e.url.ends_with("/a1"))
        .unwrap()
        .request_id
        .clone();
    assert!(p.get_response_body(&fetch_rid).is_some());

    p.clear_response_bodies();
    assert!(p.get_response_body(&doc_rid).is_none());
    assert!(p.get_response_body(&fetch_rid).is_none());
}

// ---- import maps (upstream 34373c3) ----------------------------------

#[tokio::test(flavor = "current_thread")]
async fn parser_import_map_before_first_module_controls_resolution() {
    let _g = net_test_guard();
    let port = local_http_server_typed(vec![
        (
            "/app/index.html",
            200,
            "text/html",
            r#"<html><head>
                <script type="importmap">{"imports":{"ordered":"./before.js"}}</script>
                <script type="module">
                    import { value } from "ordered";
                    globalThis.__parser_import_map_value = value;
                </script>
                <script type="importmap">{"imports":{"ordered":"./after.js"}}</script>
            </head><body></body></html>"#
                .into(),
        ),
        (
            "/app/before.js",
            200,
            "application/javascript",
            "export const value = 'before-first-module';".into(),
        ),
        (
            "/app/after.js",
            200,
            "application/javascript",
            "export const value = 'later-map';".into(),
        ),
    ]);
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/app/index.html"))
        .await
        .unwrap();
    assert_eq!(
        p.evaluate("globalThis.__parser_import_map_value"),
        serde_json::json!("before-first-module")
    );
}

/// A route `import()` whose module is still evaluating past the 3s
/// settle cap must land before navigate returns. The cap used to cut
/// the pump while the graph was in flight, and the toolbar was read
/// as the page (Angular Material's table examples).
#[tokio::test(flavor = "current_thread")]
async fn dynamic_import_past_the_settle_cap_still_lands() {
    let _g = net_test_guard();
    let port = local_http_server_typed(vec![
        (
            "/",
            200,
            "text/html",
            r#"<html><body>
                <script type="module">
                    window.__ready = "shell";
                    setTimeout(() => {
                        import("./slow.js").then(m => { window.__ready = m.msg; });
                    }, 0);
                </script>
            </body></html>"#
                .into(),
        ),
        (
            "/slow.js",
            200,
            "application/javascript",
            "await new Promise(r => setTimeout(r, 4000)); export const msg = \"landed\";".into(),
        ),
    ]);
    let mut p = test_page();
    let started = std::time::Instant::now();
    p.navigate(&format!("http://127.0.0.1:{port}/"))
        .await
        .unwrap();
    assert_eq!(
        p.evaluate("window.__ready"),
        serde_json::json!("landed"),
        "import() still evaluating at the 3s cap must finish"
    );
    assert!(
        started.elapsed() >= std::time::Duration::from_millis(4000),
        "the module's 4s wait must have actually elapsed"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn later_import_map_adds_unrelated_rule_without_rebinding_resolved_rule() {
    let _g = net_test_guard();
    let port = local_http_server_typed(vec![
            ("/app/index.html", 200, "text/html",
             r#"<html><head>
                <script type="importmap">{"imports":{"fixed":"./before.js"}}</script>
                <script type="module">
                    import { value } from "fixed";
                    globalThis.__first_map_value = value;
                </script>
                <script type="importmap">{"imports":{"fixed":"./after.js","later":"./later.js"}}</script>
                <script type="module">
                    import { value as fixed } from "fixed";
                    import { value as later } from "later";
                    globalThis.__later_map_values = [fixed, later];
                </script>
            </head><body></body></html>"#.into()),
            ("/app/before.js", 200, "application/javascript", "export const value = 'before-first-module';".into()),
            ("/app/later.js", 200, "application/javascript", "export const value = 'later-map';".into()),
        ]);
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/app/index.html"))
        .await
        .unwrap();
    assert_eq!(
        p.evaluate("globalThis.__first_map_value"),
        serde_json::json!("before-first-module")
    );
    assert_eq!(
        p.evaluate("globalThis.__later_map_values"),
        serde_json::json!(["before-first-module", "later-map"])
    );
    // after.js must never have been fetched: the second map's rebind of
    // "fixed" was discarded because the first module already resolved it.
    let urls: Vec<&str> = p.network_events.iter().map(|e| e.url.as_str()).collect();
    assert!(
        !urls.iter().any(|u| u.ends_with("/after.js")),
        "urls: {urls:?}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn dynamically_inserted_import_map_controls_later_dynamic_import() {
    let _g = net_test_guard();
    let port = local_http_server_typed(vec![
        (
            "/app/index.html",
            200,
            "text/html",
            r#"<html><head></head><body>
                <script>
                    const map = document.createElement("script");
                    map.type = "importmap";
                    map.textContent = JSON.stringify({imports:{dynamicName:"./later.js"}});
                    document.head.appendChild(map);
                    import("dynamicName")
                        .then(module => globalThis.__dynamic_map_value = module.value)
                        .catch(error => globalThis.__dynamic_map_value = error.message);
                </script>
            </body></html>"#
                .into(),
        ),
        (
            "/app/later.js",
            200,
            "application/javascript",
            "export const value = 'later-map';".into(),
        ),
    ]);
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/app/index.html"))
        .await
        .unwrap();
    assert_eq!(
        p.evaluate("globalThis.__dynamic_map_value"),
        serde_json::json!("later-map")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn later_base_element_does_not_rebase_an_earlier_import_map() {
    let _g = net_test_guard();
    let port = local_http_server_typed(vec![
        (
            "/app/index.html",
            200,
            "text/html",
            r#"<html><head>
                <script type="importmap">{"imports":{"fixed":"./before.js"}}</script>
                <base href="/assets/">
                <script type="module">
                    import { value } from "fixed";
                    globalThis.__temporal_base_value = value;
                </script>
            </head><body></body></html>"#
                .into(),
        ),
        (
            "/assets/before.js",
            200,
            "application/javascript",
            "export const value = 'wrong-base';".into(),
        ),
        (
            "/app/before.js",
            200,
            "application/javascript",
            "export const value = 'before-first-module';".into(),
        ),
    ]);
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/app/index.html"))
        .await
        .unwrap();
    assert_eq!(
        p.evaluate("globalThis.__temporal_base_value"),
        serde_json::json!("before-first-module")
    );
}

// ---- script-phase overrun (weixin DCL hang; v0.3.1 report P1-3) -------

/// Env-knob guard discipline (obscura#853 family) for the script-deadline
/// knob: a leaked small deadline would truncate a concurrently running
/// navigation's script phase too.
#[allow(dead_code)] // the guard field is never read; holding it is the effect
struct ScriptDeadlineGuard(std::sync::MutexGuard<'static, ()>);
impl Drop for ScriptDeadlineGuard {
    fn drop(&mut self) {
        // SAFETY: serialized test-only process env mutation.
        unsafe { std::env::remove_var("DITING_SCRIPT_DEADLINE_MS") };
    }
}
static SCRIPT_DEADLINE_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
fn script_deadline_guard(ms: &str) -> ScriptDeadlineGuard {
    let guard = SCRIPT_DEADLINE_ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    // SAFETY: serialized test-only process env mutation.
    unsafe { std::env::set_var("DITING_SCRIPT_DEADLINE_MS", ms) };
    ScriptDeadlineGuard(guard)
}

/// Same discipline for the module-eval budget knob.
#[allow(dead_code)] // the guard field is never read; holding it is the effect
struct ModuleEvalGuard(std::sync::MutexGuard<'static, ()>);
impl Drop for ModuleEvalGuard {
    fn drop(&mut self) {
        // SAFETY: serialized test-only process env mutation.
        unsafe { std::env::remove_var("DITING_MODULE_EVAL_TIMEOUT_MS") };
    }
}
static MODULE_EVAL_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
fn module_eval_guard(ms: &str) -> ModuleEvalGuard {
    let guard = MODULE_EVAL_ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    // SAFETY: serialized test-only process env mutation.
    unsafe { std::env::set_var("DITING_MODULE_EVAL_TIMEOUT_MS", ms) };
    ModuleEvalGuard(guard)
}

/// Vite lists every chunk as its own `<script type=module>`, entry last.
/// Serial fetch inside the module-phase deadline skipped that entry
/// (AdaptTable RTL: the table never mounted). Parallel download keeps the
/// entry body, and a fresh eval budget runs it after the slow siblings.
#[tokio::test(flavor = "current_thread")]
async fn parallel_module_scripts_still_run_the_entry_past_a_slow_sibling() {
    let _net = net_test_guard();
    let _deadline = script_deadline_guard("2000");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for _ in 0..8 {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            std::thread::spawn(move || {
                use std::io::{Read, Write};
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).unwrap_or(0);
                let path = String::from_utf8_lossy(&buf[..n])
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/")
                    .to_string();
                if path == "/slow-a.js" || path == "/slow-b.js" {
                    std::thread::sleep(std::time::Duration::from_millis(1500));
                }
                let (ctype, body) = match path.as_str() {
                    "/slow-a.js" => (
                        "application/javascript",
                        "globalThis.__seen=(globalThis.__seen?globalThis.__seen+',':'')+'a';",
                    ),
                    "/slow-b.js" => (
                        "application/javascript",
                        "globalThis.__seen=(globalThis.__seen?globalThis.__seen+',':'')+'b';",
                    ),
                    "/entry.js" => (
                        "application/javascript",
                        "globalThis.__seen=(globalThis.__seen?globalThis.__seen+',':'')+'entry';",
                    ),
                    _ => (
                        "text/html",
                        "<html><body>\
                         <script type=\"module\" src=\"/slow-a.js\"></script>\
                         <script type=\"module\" src=\"/slow-b.js\"></script>\
                         <script type=\"module\" src=\"/entry.js\"></script>\
                         </body></html>",
                    ),
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: {ctype}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            });
        }
    });
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/"))
        .await
        .unwrap();
    assert_eq!(
        p.evaluate("globalThis.__seen"),
        serde_json::json!("a,b,entry"),
        "the entry module must run after its slow siblings, in document order"
    );
}

/// Regression (weixin article pages; v0.3.1 Windows report P1-3): when
/// the classic script phase overran its deadline, the exec watchdog's
/// terminate_execution stayed pending past its phase — the module phase
/// no-opped and the `<load-events>` script failed silently, so
/// readyState was wedged in "loading" forever and DOMContentLoaded
/// never fired. The phase boundary now disarms (and thereby heals) the
/// isolate before the load lifecycle runs. Chrome semantics: a killed
/// script ends the script, not the document's load lifecycle.
#[tokio::test(flavor = "current_thread")]
async fn script_phase_overrun_still_fires_load_lifecycle() {
    let _net = net_test_guard();
    let _deadline = script_deadline_guard("1500");
    // Pad the spinner past the 10 KB threshold so the 5s per-script
    // guard applies — the phase watchdog (deadline + 1s) terminates it
    // well before that, which is exactly the overrun shape the bug had.
    let pad = " ".repeat(10_100);
    let spinner = format!("var pad = '{pad}'; while (true) {{}}");
    let port = local_http_server_typed(vec![(
        "/hang.html",
        200,
        "text/html",
        format!(
            r#"<html><head>
                    <script>window.__dcl__ = false;
                        document.addEventListener('DOMContentLoaded', function() {{ window.__dcl__ = true; }});</script>
                    <script>{spinner}</script>
                    <script>window.__after_spin__ = true;</script>
                </head><body>body text</body></html>"#
        ),
    )]);
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/hang.html"))
        .await
        .unwrap();
    assert_eq!(
        p.evaluate("document.readyState"),
        serde_json::json!("complete"),
        "an overrun classic phase must not wedge the load lifecycle"
    );
    assert_eq!(p.evaluate("window.__dcl__"), serde_json::json!(true));
    // The script after the spinner is skipped by design — the deadline
    // bounds the classic phase. What must survive is the lifecycle.
    assert_eq!(p.evaluate("window.__after_spin__"), serde_json::Value::Null);
}

/// #79's other half: one HANGING fetch must not kill the classic phase.
/// The fetch loop used to collect() all-or-nothing, so the bodies that
/// already arrived were discarded, and the exec loop's deadline check
/// (shared with fetch) insta-tripped — 15/16 landed bodies plus every
/// inline script died with the hanging 16th URL. Now the fetch phase
/// keeps what arrived and execution runs on a fresh budget.
#[tokio::test(flavor = "current_thread")]
async fn fetch_overrun_keeps_arrived_bodies_and_inline_scripts() {
    let _net = net_test_guard();
    let _deadline = script_deadline_guard("1000");
    // Hanging endpoint: accept, read the request, never answer.
    let hang = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let hang_port = hang.local_addr().unwrap().port();
    std::thread::spawn(move || {
        use std::io::Read as _;
        for _ in 0..2 {
            let Ok((mut stream, _)) = hang.accept() else {
                return;
            };
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            std::thread::sleep(std::time::Duration::from_secs(30));
        }
    });
    let port = local_http_server_typed(vec![
        (
            "/doc.html",
            200,
            "text/html",
            format!(
                r#"<html><head>
                        <script src="http://127.0.0.1:{hang_port}/hang.js"></script>
                        <script src="/fast.js"></script>
                        <script>window.__inline = 41;</script>
                    </head><body>ok</body></html>"#
            ),
        ),
        (
            "/fast.js",
            200,
            "application/javascript",
            "window.__fast = 'ran';".to_string(),
        ),
    ]);
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/doc.html"))
        .await
        .unwrap();
    assert_eq!(
        p.evaluate("window.__fast"),
        serde_json::json!("ran"),
        "the arrived fast body must execute, not die with the hanging URL"
    );
    assert_eq!(
        p.evaluate("window.__inline"),
        serde_json::json!(41.0),
        "inline scripts need no fetch — they must survive a fetch overrun"
    );
    assert_eq!(
        p.evaluate("document.readyState"),
        serde_json::json!("complete")
    );
}

/// The deadline's other edge: a parse-blocking script whose response has
/// STARTED but whose body is still flowing past the deadline is a slow
/// network, not a dead server — Chrome waits for it, and so must we (the
/// transport's own read-stall timeout ends a body that stops). x.com behind
/// a slow proxy: the vendor bundle was live at 10s and got dropped, main.js
/// ran without it, and the app showed its script-load-failure page.
#[tokio::test(flavor = "current_thread")]
async fn slow_but_live_blocking_script_outlives_the_fetch_deadline() {
    let _net = net_test_guard();
    let _deadline = script_deadline_guard("500");
    // Headers at once, then the body in pieces over ~2s.
    let slow = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let slow_port = slow.local_addr().unwrap().port();
    std::thread::spawn(move || {
        use std::io::{Read as _, Write as _};
        let Ok((mut stream, _)) = slow.accept() else {
            return;
        };
        let mut buf = [0u8; 4096];
        let _ = stream.read(&mut buf);
        let body = "window.__vendor = 'loaded'; /* ".to_string() + &"x".repeat(4000) + " */";
        let _ = write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/javascript\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        let _ = stream.flush();
        for chunk in body.as_bytes().chunks(body.len() / 8 + 1) {
            std::thread::sleep(std::time::Duration::from_millis(250));
            let _ = stream.write_all(chunk);
            let _ = stream.flush();
        }
    });
    let port = local_http_server_typed(vec![
        (
            "/doc.html",
            200,
            "text/html",
            format!(
                r#"<html><head>
                        <script src="http://127.0.0.1:{slow_port}/vendor.js"></script>
                        <script src="/main.js"></script>
                    </head><body>ok</body></html>"#
            ),
        ),
        (
            "/main.js",
            200,
            "application/javascript",
            "window.__main = window.__vendor === 'loaded' ? 'with-vendor' : 'without-vendor';"
                .to_string(),
        ),
    ]);
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/doc.html"))
        .await
        .unwrap();
    assert_eq!(p.evaluate("window.__vendor"), serde_json::json!("loaded"));
    assert_eq!(
        p.evaluate("window.__main"),
        serde_json::json!("with-vendor"),
        "the script after the slow one must see it, in document order"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn trickling_blocking_script_yields_before_nav_deadline_so_arrived_scripts_and_load_run() {
    let _net = net_test_guard();
    let _deadline = script_deadline_guard("500");
    // Sends HTTP 200 headers immediately (`started == true`) then trickles past
    // the page's navigation timeout (`3_000ms`). `execute_scripts` must bound
    // `fetch_backstop` inside `nav_deadline` so arrived scripts, inline scripts,
    // `DOMContentLoaded`, and `window.onload` still run cleanly.
    let trickle = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let trickle_port = trickle.local_addr().unwrap().port();
    std::thread::spawn(move || {
        use std::io::{Read as _, Write as _};
        let Ok((mut stream, _)) = trickle.accept() else {
            return;
        };
        let mut buf = [0u8; 4096];
        let _ = stream.read(&mut buf);
        let _ = write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/javascript\r\nContent-Length: 8192\r\nConnection: close\r\n\r\n/* start */"
        );
        let _ = stream.flush();
        std::thread::sleep(std::time::Duration::from_secs(10));
    });
    let port = local_http_server_typed(vec![
        (
            "/doc.html",
            200,
            "text/html",
            format!(
                r#"<html><head>
                        <script src="http://127.0.0.1:{trickle_port}/trickle.js"></script>
                        <script src="/fast.js"></script>
                        <script>
                            window.__dcl = false;
                            window.__loaded = false;
                            document.addEventListener('DOMContentLoaded', function() {{ window.__dcl = true; }});
                            window.addEventListener('load', function() {{ window.__loaded = true; }});
                        </script>
                    </head><body>ok</body></html>"#
            ),
        ),
        (
            "/fast.js",
            200,
            "application/javascript",
            "window.__fast = 'arrived';".to_string(),
        ),
    ]);
    let mut p = test_page();
    p.set_navigation_timeout(Some(3_000));
    p.navigate(&format!("http://127.0.0.1:{port}/doc.html"))
        .await
        .expect("navigation must finish cleanly inside nav_deadline instead of timing out");
    assert_eq!(p.evaluate("window.__fast"), serde_json::json!("arrived"));
    assert_eq!(p.evaluate("window.__dcl"), serde_json::json!(true));
    assert_eq!(p.evaluate("window.__loaded"), serde_json::json!(true));
    assert_eq!(
        p.evaluate("document.readyState"),
        serde_json::json!("complete")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn round48_slow_but_live_module_script_outlives_the_fetch_deadline() {
    let _net = net_test_guard();
    let _deadline = script_deadline_guard("500");
    // Sends HTTP 200 headers immediately (`started == true`) and streams the ES
    // module body over ~1.4s — matching multi-megabyte SPA bundles over slow
    // links (e.g. 6MB+ Vite/Vue entrypoints). Must outlive the 500ms soft
    // fetch deadline and record pure-ESM arrivals in `nav_progress`.
    let slow = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let slow_port = slow.local_addr().unwrap().port();
    std::thread::spawn(move || {
        use std::io::{Read as _, Write as _};
        let Ok((mut stream, _)) = slow.accept() else {
            return;
        };
        let mut buf = [0u8; 4096];
        let _ = stream.read(&mut buf);
        let body = "window.__esm_app = 'hydrated'; /* ".to_string() + &"x".repeat(4000) + " */";
        let _ = write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/javascript\r\nAccess-Control-Allow-Origin: *\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        let _ = stream.flush();
        for chunk in body.as_bytes().chunks(body.len() / 6 + 1) {
            std::thread::sleep(std::time::Duration::from_millis(220));
            let _ = stream.write_all(chunk);
            let _ = stream.flush();
        }
    });
    let port = local_http_server_typed(vec![(
        "/doc.html",
        200,
        "text/html",
        format!(
            r#"<html><head>
                    <script type="module" src="http://127.0.0.1:{slow_port}/app.mjs"></script>
                </head><body>ok</body></html>"#
        ),
    )]);
    let mut p = test_page();
    let progress = p.nav_progress();
    p.navigate(&format!("http://127.0.0.1:{port}/doc.html"))
        .await
        .unwrap();
    assert_eq!(
        p.evaluate("window.__esm_app"),
        serde_json::json!("hydrated"),
        "slow-but-live ES module entry must not be killed at script_deadline"
    );
    assert!(
        progress.script_arrivals() >= 1 && !progress.script_zero_progress(),
        "pure-ESM page must report arrived module scripts in nav_progress"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn round48_trickling_module_script_yields_before_nav_deadline_so_arrived_modules_and_load_run()
 {
    let _net = net_test_guard();
    let _deadline = script_deadline_guard("500");
    let trickle = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let trickle_port = trickle.local_addr().unwrap().port();
    std::thread::spawn(move || {
        use std::io::{Read as _, Write as _};
        let Ok((mut stream, _)) = trickle.accept() else {
            return;
        };
        let mut buf = [0u8; 4096];
        let _ = stream.read(&mut buf);
        let _ = write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/javascript\r\nAccess-Control-Allow-Origin: *\r\nContent-Length: 8192\r\nConnection: close\r\n\r\n/* start */"
        );
        let _ = stream.flush();
        std::thread::sleep(std::time::Duration::from_secs(10));
    });
    let port = local_http_server_typed(vec![
        (
            "/doc.html",
            200,
            "text/html",
            format!(
                r#"<html><head>
                        <script type="module" src="http://127.0.0.1:{trickle_port}/trickle.mjs"></script>
                        <script type="module" src="/fast.mjs"></script>
                        <script>
                            window.__dcl = false;
                            window.__loaded = false;
                            document.addEventListener('DOMContentLoaded', function() {{ window.__dcl = true; }});
                            window.addEventListener('load', function() {{ window.__loaded = true; }});
                        </script>
                    </head><body>ok</body></html>"#
            ),
        ),
        (
            "/fast.mjs",
            200,
            "application/javascript",
            "window.__fast_mod = 'arrived';".to_string(),
        ),
    ]);
    let mut p = test_page();
    p.set_navigation_timeout(Some(3_000));
    p.navigate(&format!("http://127.0.0.1:{port}/doc.html"))
        .await
        .expect("navigation with trickling module must finish cleanly inside nav_deadline");
    assert_eq!(
        p.evaluate("window.__fast_mod"),
        serde_json::json!("arrived")
    );
    assert_eq!(p.evaluate("window.__dcl"), serde_json::json!(true));
    assert_eq!(p.evaluate("window.__loaded"), serde_json::json!(true));
    assert_eq!(
        p.evaluate("document.readyState"),
        serde_json::json!("complete")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn round48_speculative_modulepreload_does_not_stall_entry_module_and_hands_off_inflight() {
    let _net = net_test_guard();
    let _deadline = script_deadline_guard("5000");
    // 1. An unused `<link rel="modulepreload">` that hangs without sending headers.
    let hung = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let hung_port = hung.local_addr().unwrap().port();
    std::thread::spawn(move || {
        use std::io::Read as _;
        if let Ok((mut stream, _)) = hung.accept() {
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            std::thread::sleep(std::time::Duration::from_secs(10));
        }
    });
    // 2. A needed `<link rel="modulepreload">` dep that takes 700ms (past the
    //    400ms ASYNC_ONLY_GRACE) and counts HTTP hits to prove zero-abort handoff.
    let dep_hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let dep_hits_bg = dep_hits.clone();
    let slow_dep = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let slow_dep_port = slow_dep.local_addr().unwrap().port();
    std::thread::spawn(move || {
        use std::io::{Read as _, Write as _};
        for _ in 0..3 {
            let Ok((mut stream, _)) = slow_dep.accept() else {
                break;
            };
            dep_hits_bg.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            let body = "export const depVal = 'from-slow-dep';";
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/javascript\r\nAccess-Control-Allow-Origin: *\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.flush();
            std::thread::sleep(std::time::Duration::from_millis(700));
            let _ = stream.write_all(body.as_bytes());
            let _ = stream.flush();
        }
    });
    let port = local_http_server_typed(vec![
        (
            "/doc.html",
            200,
            "text/html",
            format!(
                r#"<html><head>
                        <link rel="modulepreload" href="http://127.0.0.1:{hung_port}/hung-unused.mjs">
                        <link rel="modulepreload" href="http://127.0.0.1:{slow_dep_port}/dep.mjs">
                        <script type="module" src="/entry.mjs"></script>
                    </head><body>ok</body></html>"#
            ),
        ),
        (
            "/entry.mjs",
            200,
            "application/javascript",
            format!(
                "import {{ depVal }} from 'http://127.0.0.1:{slow_dep_port}/dep.mjs';\nwindow.__entry_result = depVal;"
            ),
        ),
    ]);
    let t0 = std::time::Instant::now();
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/doc.html"))
        .await
        .unwrap();
    let elapsed_ms = t0.elapsed().as_millis();
    assert_eq!(
        p.evaluate("window.__entry_result"),
        serde_json::json!("from-slow-dep"),
        "entry module must receive the slow preloaded dependency"
    );
    assert!(
        elapsed_ms < 3_500,
        "hung speculative modulepreload must not stall navigation to the 5000ms deadline (took {elapsed_ms}ms)"
    );
    assert_eq!(
        dep_hits.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "in-flight modulepreload must be handed off without aborting and re-requesting"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn dynamic_module_bootloader_reuses_modulepreload_without_parser_module_tags() {
    let _net = net_test_guard();
    let _deadline = script_deadline_guard("5000");
    // 1. An unused `<link rel="modulepreload">` that hangs without sending headers.
    let hung = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let hung_port = hung.local_addr().unwrap().port();
    std::thread::spawn(move || {
        use std::io::Read as _;
        if let Ok((mut stream, _)) = hung.accept() {
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            std::thread::sleep(std::time::Duration::from_secs(10));
        }
    });
    // 2. A needed `<link rel="modulepreload">` served with `charset=utf-8` (like
    //    major CDNs) taking 700ms and counting hits to prove zero-abort handoff
    //    when NO parser `<script type="module">` tags exist in the document.
    let dep_hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let dep_hits_bg = dep_hits.clone();
    let slow_dep = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let slow_dep_port = slow_dep.local_addr().unwrap().port();
    std::thread::spawn(move || {
        use std::io::{Read as _, Write as _};
        for _ in 0..3 {
            let Ok((mut stream, _)) = slow_dep.accept() else {
                break;
            };
            dep_hits_bg.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            let body = "export const depVal = 'from-dynamic-preload-dep';";
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/javascript; charset=utf-8\r\nAccess-Control-Allow-Origin: *\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.flush();
            std::thread::sleep(std::time::Duration::from_millis(700));
            let _ = stream.write_all(body.as_bytes());
            let _ = stream.flush();
        }
    });
    let port = local_http_server_typed(vec![
        (
            "/doc.html",
            200,
            "text/html",
            format!(
                r#"<html><head>
                        <link rel="modulepreload" href="http://127.0.0.1:{hung_port}/hung-unused.mjs">
                        <link rel="modulepreload" href="http://127.0.0.1:{slow_dep_port}/dep.mjs">
                        <script>
                            var s = document.createElement('script');
                            s.type = 'module';
                            s.setAttribute('async', '');
                            s.src = '/entry.mjs';
                            document.head.appendChild(s);
                        </script>
                    </head><body>ok</body></html>"#
            ),
        ),
        (
            "/entry.mjs",
            200,
            "application/javascript; charset=utf-8",
            format!(
                "import {{ depVal }} from 'http://127.0.0.1:{slow_dep_port}/dep.mjs';\nwindow.__dyn_entry_result = depVal;"
            ),
        ),
    ]);
    let t0 = std::time::Instant::now();
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/doc.html"))
        .await
        .unwrap();
    let elapsed_ms = t0.elapsed().as_millis();
    assert_eq!(
        p.evaluate("window.__dyn_entry_result"),
        serde_json::json!("from-dynamic-preload-dep"),
        "dynamically injected async module must receive the preloaded dependency"
    );
    assert!(
        elapsed_ms < 3_500,
        "unused hung modulepreload must be aborted once dynamic import settles (took {elapsed_ms}ms)"
    );
    assert_eq!(
        dep_hits.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "modulepreload must be preserved and handed off to dynamic <script type=module> without abort/refetch"
    );
}

/// The per-script 5s guard's other half: a script killed by ITS OWN
/// watchdog (not the phase deadline's) used to leave V8's termination
/// flag pending, so every later script on the page died instantly —
/// guarded ones logged "killed after 5s" for spins they never ran,
/// unguarded ones errored, module evals came back "Uncaught null"
/// (weixin article pages: one genuine spinner, 30+ collateral kills).
/// The kill site now cancels the termination; the scripts after a killed
/// one keep running, exactly like Chrome.
#[tokio::test(flavor = "current_thread")]
async fn per_script_guard_kill_does_not_poison_later_scripts() {
    let _net = net_test_guard();
    // Generous phase deadline so the exec watchdog never fires here —
    // the ONLY termination in play is the spinner's own 5s guard.
    let _deadline = script_deadline_guard("20000");
    let pad = " ".repeat(10_100);
    let spinner = format!("var pad = '{pad}'; while (true) {{}}");
    let port = local_http_server_typed(vec![
        (
            "/spin.html",
            200,
            "text/html",
            format!(
                r#"<html><head>
                        <script>window.__dcl__ = false;
                            document.addEventListener('DOMContentLoaded', function() {{ window.__dcl__ = true; }});</script>
                        <script>{spinner}</script>
                        <script>window.__after_spin__ = 'ran';</script>
                        <script src="/late.js"></script>
                    </head><body>body text</body></html>"#
            ),
        ),
        (
            "/late.js",
            200,
            "application/javascript",
            "window.__late_external__ = 'ran';".to_string(),
        ),
    ]);
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/spin.html"))
        .await
        .unwrap();
    // The killed spinner ends the spinner — nothing else.
    assert_eq!(
        p.evaluate("window.__after_spin__"),
        serde_json::json!("ran"),
        "the inline script after a guard-killed one must still run"
    );
    assert_eq!(
        p.evaluate("window.__late_external__"),
        serde_json::json!("ran"),
        "the external script after a guard-killed one must still run"
    );
    assert_eq!(
        p.evaluate("document.readyState"),
        serde_json::json!("complete")
    );
    assert_eq!(p.evaluate("window.__dcl__"), serde_json::json!(true));
}

/// Regression (module half of the same weixin hang): a module whose
/// top-level spins forever pinned the session thread inside V8 —
/// `mod_evaluate` runs the top-level synchronously, the tokio budget
/// around it only wraps futures, so neither the module budget nor the
/// 30s navigation deadline could ever fire and the HTTP caller got no
/// answer at all (>2min, no response). The eval now runs under a V8
/// watchdog 250ms past the budget; the killed module ends the module,
/// never the page's load lifecycle.
#[tokio::test(flavor = "current_thread")]
async fn module_top_level_spin_cannot_wedge_navigation() {
    let _net = net_test_guard();
    let _budget = module_eval_guard("1000");
    let port = local_http_server_typed(vec![(
            "/mod.html",
            200,
            "text/html",
            r#"<html><head>
                <script>window.__dcl__ = false;
                    document.addEventListener('DOMContentLoaded', function() { window.__dcl__ = true; });</script>
                <script type="module">while (true) {}</script>
            </head><body>body text</body></html>"#
                .to_string(),
        )]);
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/mod.html"))
        .await
        .unwrap();
    assert_eq!(
        p.evaluate("document.readyState"),
        serde_json::json!("complete"),
        "a spinning module top-level must not wedge the load lifecycle"
    );
    assert_eq!(p.evaluate("window.__dcl__"), serde_json::json!(true));
}

// Network.setBlockedURLs must reach render-path fetches too (the
// obscura 97ff86d / #890 same-hole): the band-image pump shares the
// hard-block list the static script/stylesheet loaders already enforce,
// so a matched URL never opens a connection. The unblocked sibling in
// the same batch is the negative control — it must still arrive.
#[cfg(feature = "screenshot")]
#[allow(clippy::await_holding_lock)]
#[tokio::test(flavor = "current_thread")]
async fn blocked_urls_stop_band_image_fetches() {
    let _net = net_test_guard();
    // A server that records every request path it serves.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
    let recorder = seen.clone();
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="4"/>"#;
        for _ in 0..8 {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut buf = [0u8; 2048];
            let n = stream.read(&mut buf).unwrap_or(0);
            let path = String::from_utf8_lossy(&buf[..n])
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("/")
                .to_string();
            recorder.lock().unwrap().push(path);
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: image/svg+xml\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                svg.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.write_all(svg);
            let _ = stream.flush();
        }
    });

    let mut p = test_page();
    p.set_blocked_urls(vec!["*blocked.svg*".to_string()]);
    p.fetch_band_images(vec![
        format!("http://127.0.0.1:{port}/blocked.svg"),
        format!("http://127.0.0.1:{port}/allowed.svg"),
    ])
    .await;

    let served = seen.lock().unwrap().clone();
    assert!(
        served.iter().all(|path| path == "/allowed.svg"),
        "a setBlockedURLs match must not open a render-path connection, served: {served:?}"
    );
    assert_eq!(
        served.len(),
        1,
        "the unblocked sibling in the batch must still load (negative control)"
    );
}

/// A bare SVG document navigated as a document: Chrome sizes the root
/// svg at 100%x100% of the viewport with no body UA margin. Author
/// width/height attributes on the root stay authoritative.
#[cfg(feature = "screenshot")]
#[tokio::test(flavor = "current_thread")]
async fn svg_document_root_fills_viewport() {
    let _g = net_test_guard();
    let bare = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 512 512"><rect width="512" height="512" fill="#0d1520"/></svg>"##.to_string();
    let authored =
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20" viewBox="0 0 512 512"/>"#
            .to_string();
    let port = local_http_server_typed(vec![
        ("/bare.svg", 200, "image/svg+xml", bare),
        ("/authored.svg", 200, "image/svg+xml", authored),
    ]);
    let mut p = test_page();
    p.set_viewport_override(300.0, 200.0, false, None);
    p.navigate(&format!("http://127.0.0.1:{port}/bare.svg"))
        .await
        .unwrap();
    // x=0 pins the body UA margin as reset; 300x200 pins the injected
    // viewport intrinsic (not the 512x512 viewBox, not 300x150).
    assert_eq!(
        p.evaluate("document.querySelector('svg').getBoundingClientRect().x")
            .as_f64(),
        Some(0.0),
        "body margin must be reset"
    );
    assert_eq!(
        p.evaluate("document.querySelector('svg').getBoundingClientRect().y")
            .as_f64(),
        Some(0.0)
    );
    assert_eq!(
        p.evaluate("document.querySelector('svg').getBoundingClientRect().width")
            .as_f64(),
        Some(300.0)
    );
    assert_eq!(
        p.evaluate("document.querySelector('svg').getBoundingClientRect().height")
            .as_f64(),
        Some(200.0)
    );

    // Author attrs on the document root win over the injection.
    p.navigate(&format!("http://127.0.0.1:{port}/authored.svg"))
        .await
        .unwrap();
    assert_eq!(
        p.evaluate("document.querySelector('svg').getBoundingClientRect().width")
            .as_f64(),
        Some(40.0)
    );
    assert_eq!(
        p.evaluate("document.querySelector('svg').getBoundingClientRect().height")
            .as_f64(),
        Some(20.0)
    );
}

// ---- non-HTML document pipeline (moli#514 class) ---------------------

#[test]
fn text_document_classification() {
    for mime in [
        "text/plain",
        "text/csv",
        "text/css",
        "text/javascript",
        "application/json",
        "application/javascript",
        "application/xml",
        "text/xml",
        "application/rss+xml",
        "application/atom+xml",
        "application/ld+json",
    ] {
        assert!(
            super::navigate::renders_as_text_document(mime),
            "{mime} must render as text"
        );
    }
    for mime in [
        "text/html",
        "application/xhtml+xml",
        "image/svg+xml",
        "image/png",
        "",
    ] {
        assert!(
            !super::navigate::renders_as_text_document(mime),
            "{mime} must not render as text"
        );
    }
}

#[test]
fn plain_text_document_wraps_pre_verbatim() {
    let dom = super::navigate::plain_text_document("a < b && c > d\nsecond line");
    let pre = dom
        .query_selector("body > pre")
        .unwrap()
        .expect("pre wrapper");
    assert_eq!(dom.text_content(pre), "a < b && c > d\nsecond line");
    assert!(
        dom.query_selector("b").unwrap().is_none(),
        "markup-looking text must stay inert"
    );
}

/// moli#514 同洞: a text/plain response must surface as a `<pre>`
/// document with `document.contentType` from the response header — not
/// the "text/html" the URL sniffing used to invent.
#[tokio::test(flavor = "current_thread")]
async fn text_plain_navigation_wraps_pre_and_reports_content_type() {
    let _g = net_test_guard();
    let port = local_http_server_typed(vec![
        (
            "/log",
            200,
            "text/plain; charset=utf-8",
            "first line <notatag>\nsecond & line".to_string(),
        ),
        (
            "/data",
            200,
            "application/json",
            "{\"a\": 1}\n{\"b\": 2}".to_string(),
        ),
    ]);
    let mut p = test_page();

    p.navigate(&format!("http://127.0.0.1:{port}/log"))
        .await
        .unwrap();
    assert_eq!(
        p.evaluate("document.contentType").as_str(),
        Some("text/plain")
    );
    assert_eq!(
        p.evaluate("document.body.firstElementChild.tagName")
            .as_str(),
        Some("PRE")
    );
    assert_eq!(
        p.evaluate("document.body.textContent").as_str(),
        Some("first line <notatag>\nsecond & line"),
        "source must survive verbatim — newlines and markup chars included"
    );
    assert_eq!(
        p.evaluate("document.querySelector('notatag')").as_str(),
        None
    );

    p.navigate(&format!("http://127.0.0.1:{port}/data"))
        .await
        .unwrap();
    assert_eq!(
        p.evaluate("document.contentType").as_str(),
        Some("application/json")
    );
    assert_eq!(
        p.evaluate("document.body.firstElementChild.tagName")
            .as_str(),
        Some("PRE")
    );
    assert_eq!(
        p.evaluate("document.body.textContent").as_str(),
        Some("{\"a\": 1}\n{\"b\": 2}")
    );
}

/// Regression face: text/html keeps the HTML pipeline — no `<pre>`
/// wrapper, and contentType comes from the header, not URL sniffing.
#[tokio::test(flavor = "current_thread")]
async fn html_response_stays_on_html_pipeline() {
    let _g = net_test_guard();
    let port = local_http_server_typed(vec![(
        "/feed.xml",
        200,
        "text/html",
        "<html><body><p>real html</p></body></html>".to_string(),
    )]);
    let mut p = test_page();
    // The .xml extension used to make contentType report
    // "application/xml"; the response header wins in Chrome.
    p.navigate(&format!("http://127.0.0.1:{port}/feed.xml"))
        .await
        .unwrap();
    assert_eq!(
        p.evaluate("document.contentType").as_str(),
        Some("text/html")
    );
    assert_eq!(
        p.evaluate("document.querySelector('p').textContent")
            .as_str(),
        Some("real html")
    );
    assert_eq!(
        p.evaluate("document.body.firstElementChild.tagName")
            .as_str(),
        Some("P")
    );
}

// ---- #66 busy-storm freeze -------------------------------------------

/// The under-budget burner (issue #66's shape): depth-bounded mutual
/// recursion inside an interval callback whose busy time stays below
/// every watchdog budget — settle never fires, no RangeError (bounded
/// depth), the loop never idles. Before the fix this pinned the session
/// thread for its whole life (measured 45-48% of a core, zero watchdog
/// fires). After: the trailing busy window trips the throttle, the pump
/// runs bounded 50ms bursts instead of free-running, and a navigation
/// unfreezes.
#[tokio::test(flavor = "current_thread")]
async fn busy_storm_freezes_park_and_navigation_unfreezes() {
    let _g = busy_limit_guard("2");
    let mut p = test_page();
    // 46ms busy per 50ms tick: nominal 92% duty, but in-engine timer
    // dispatch adds ~30-40ms per tick (measured: a 36/40 burner lands
    // at ~46% real duty), so this sits ~55-60% actual — safely over the
    // 40% freeze line with margin on both sides.
    p.navigate(
            "data:text/html,%3Cscript%3Evar%20mark%3D0%3Bfunction%20a%28n%29%7Bmark%2B%2B%3Bif%28n%3C%3D0%29return%200%3Breturn%20b%28n-1%29%7Dfunction%20b%28n%29%7Bmark%2B%2B%3Bif%28n%3C%3D0%29return%200%3Breturn%20a%28n-1%29%7DsetInterval%28function%28%29%7Bvar%20t%3DDate.now%28%29%3Bwhile%28Date.now%28%29-t%3C46%29%7Ba%28250%29%7D%7D%2C50%29%3C%2Fscript%3E",
        )
        .await
        .unwrap();

    // Drive the idle pump like the session loop does until the 2s busy
    // window closes. The burner keeps the loop non-idle, and its real
    // in-engine duty (~55%) is what the window must catch — nominal
    // duty is a lie once timer dispatch latency is paid.
    let t0 = std::time::Instant::now();
    while !p.js_busy_frozen() && t0.elapsed() < std::time::Duration::from_secs(6) {
        p.pump_event_loop_slice(200).await;
    }
    assert!(p.js_busy_frozen(), "burner must trip the busy freeze");
    // The freeze is accounting-driven, not termination-driven: no
    // watchdog ever fired on this realm.
    assert_eq!(p.js.as_ref().unwrap().watchdog_fired_total(), 0);

    // Frozen realm throttles instead of running free: cumulative active
    // time grows (forward progress — a parked realm could never finish
    // module loads, which is how #203's page stuck half-rendered), but
    // bounded to the 50ms burst of a 300ms slice. Watchdog still armed
    // inside every burst, and a burner that pins V8 sync would trip it.
    let active = p.js.as_ref().unwrap().v8_active_ns();
    p.pump_event_loop_slice(300).await;
    let gained_throttled = p.js.as_ref().unwrap().v8_active_ns() - active;
    assert!(
        gained_throttled > 0,
        "throttled realm must still make forward progress"
    );
    assert!(
        gained_throttled <= 150_000_000,
        "throttled burst must stay bounded (≤150ms of a 300ms slice), gained {}ms",
        gained_throttled / 1_000_000
    );

    // session_console face: the freeze left an error entry.
    let entries = p.take_pending_console_calls();
    assert!(
        entries
            .iter()
            .any(|(level, msg, _)| level == "error" && msg.contains("throttled")),
        "freeze must explain itself in the console ring, got {:?}",
        entries
    );

    // Unfreeze: a document swap rebuilds the realm and clears the flag;
    // fresh JS runs again.
    p.navigate("data:text/html,%3Cscript%3Ewindow.__revived%3D1%3C/script%3E")
        .await
        .unwrap();
    assert!(!p.js_busy_frozen());
    assert_eq!(p.evaluate("window.__revived").as_f64(), Some(1.0));
}

/// #66 command probe (2026-11-02, tmall publish): a legitimately heavy
/// editor trips the duty freeze with real work (publish.htm's flush()
/// queues run 6.4s per call, sustained >40% duty — five freezes in one
/// edit session) and re-feeds its queue, so the #240 cool-burst never
/// fired: the realm sat at 25% for life and the click-triggered
/// 图片空间 picker dispatched but never rendered. A session command
/// must lift the freeze for a full-speed slice (Chrome never throttles
/// a page the user is driving), and a still-hot realm must re-freeze
/// one duty window after the last command — the parked-burner
/// containment #66 was built for stays intact.
#[tokio::test(flavor = "current_thread")]
async fn busy_frozen_command_probe_lifts_then_hot_realm_refreezes() {
    let _g = busy_limit_guard("2");
    let mut p = test_page();
    p.navigate(
            "data:text/html,%3Cscript%3Evar%20mark%3D0%3Bfunction%20a%28n%29%7Bmark%2B%2B%3Bif%28n%3C%3D0%29return%200%3Breturn%20b%28n-1%29%7Dfunction%20b%28n%29%7Bmark%2B%2B%3Bif%28n%3C%3D0%29return%200%3Breturn%20a%28n-1%29%7DsetInterval%28function%28%29%7Bvar%20t%3DDate.now%28%29%3Bwhile%28Date.now%28%29-t%3C46%29%7Ba%28250%29%7D%7D%2C50%29%3C%2Fscript%3E",
        )
        .await
        .unwrap();
    let t0 = std::time::Instant::now();
    while !p.js_busy_frozen() && t0.elapsed() < std::time::Duration::from_secs(6) {
        p.pump_event_loop_slice(200).await;
    }
    assert!(p.js_busy_frozen(), "burner must trip the busy freeze first");

    // 11f token-bucket contract: the probe no longer LIFTS the freeze —
    // the realm stays frozen throughout and the command buys one
    // full-speed slice priced out of the budget. Seed the budget the way
    // frozen-slice accrual would have: a parked realm reaches the cap
    // long before any interactive command arrives.
    p.probe_budget_ns = 4_000_000_000;
    p.note_command_arrived();
    let active = p.js.as_ref().unwrap().v8_active_ns();
    p.pump_event_loop_slice(300).await;
    let gained = p.js.as_ref().unwrap().v8_active_ns() - active;
    assert!(
        p.js_busy_frozen(),
        "the freeze must stay ENGAGED through the probe — lifting it is what let polling clients defeat containment"
    );
    assert!(
        gained > 150_000_000,
        "probe slice must run full speed (>150ms of a 300ms slice), gained {}ms",
        gained / 1_000_000
    );
    // Upfront, cancellation-safe pricing: the slice's own length left the
    // budget before the pump started.
    assert!(
        p.probe_budget_ns <= 4_000_000_000 - 300_000_000,
        "the probe must pay the slice price upfront, budget {}ms left",
        p.probe_budget_ns / 1_000_000
    );
}

/// False-positive guard: a page parked on a long timer is never idle,
/// but its poll-execution time is ~zero — the busy window must not
/// freeze it.
#[tokio::test(flavor = "current_thread")]
async fn parked_timer_page_never_freezes() {
    let _g = busy_limit_guard("2");
    let mut p = test_page();
    p.navigate(
            "data:text/html,%3Cscript%3Ewindow.__ticked%3D0%3BsetTimeout(function()%7Bwindow.__ticked%3D1%7D%2C10000)%3C/script%3E",
        )
        .await
        .unwrap();
    let t0 = std::time::Instant::now();
    while t0.elapsed() < std::time::Duration::from_secs(3) {
        p.pump_event_loop_slice(200).await;
        assert!(
            !p.js_busy_frozen(),
            "a parked 10s timer must never trip the freeze"
        );
    }
    // The timer is still pending (not yet fired) and the realm is alive.
    assert_eq!(p.evaluate("window.__ticked").as_f64(), Some(0.0));
}

/// #100's kill mechanism: the idle pump drives 200ms slices, and the old
/// +500ms watchdog headroom terminated any synchronous task running
/// longer than ~700ms mid-flight. react-dom 16 sets its executionContext
/// bits around render/commit with no finally, so a mid-commit terminate
/// poisoned the realm permanently (#327 storm, every setState dead, input
/// write-back gone on the Tmall publish page). A legitimate multi-second
/// task inside one pump slice must now run to completion — no watchdog
/// fire, mark intact. The busy loop is counted, not Date.now()-driven: a
/// ~1.2e9-iteration loop runs ~1.2s — well past the old 700ms kill line,
/// well under the 5.2s arm, with zero clock reads. Date.now() inside
/// timer callbacks has its own intermittent failure (#108) that would
/// make this test flake for unrelated reasons.
#[tokio::test(flavor = "current_thread")]
async fn pump_slice_spares_multi_second_task() {
    let mut p = test_page();
    p.navigate(
            "data:text/html,%3Cscript%3Ewindow.__mark%3D0%3BsetTimeout%28function%28%29%7Bvar%20n%3D0%3Bfor%28var%20i%3D0%3Bi%3C1.2e9%3Bi%2B%2B%29%7Bn%2B%3Di%7Dwindow.__mark%3D1%7D%2C1500%29%3C%2Fscript%3E",
        )
        .await
        .unwrap();
    let t0 = std::time::Instant::now();
    while t0.elapsed() < std::time::Duration::from_secs(8) {
        p.pump_event_loop_slice(200).await;
        if p.evaluate("window.__mark").as_f64() == Some(1.0) {
            break;
        }
    }
    assert_eq!(
        p.evaluate("window.__mark").as_f64(),
        Some(1.0),
        "a multi-second synchronous task must survive 200ms pump slices"
    );
    assert_eq!(
        p.js.as_ref().unwrap().watchdog_fired_total(),
        0,
        "the pump watchdog must not terminate legitimate long tasks (#100)"
    );
}

/// #252: three latent-intercept debts pinned in one drive — the paused
/// view never carries the internal base64-body marker (a header Chrome
/// would never send), a Fulfilled fetch records a real network event
/// (it used to read as "never happened"), and the fetch entry throws
/// Chrome's TypeError face on an unparseable URL (the op gate now fails
/// closed as the backstop).
#[tokio::test(flavor = "current_thread")]
async fn intercept_fulfill_strips_marker_and_records_network_event() {
    let _g = net_test_guard();
    let port = local_http_server(vec![("/app", 200, "<html><body>ok</body></html>".into())]);
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/app"))
        .await
        .unwrap();

    let (tx, mut rx) = tokio::sync::mpsc::channel(64);
    p.set_fetch_intercept(Some(tx));
    let target = format!("http://127.0.0.1:{port}/x");
    let marker_target = target.clone();
    tokio::spawn(async move {
        let req = rx.recv().await.expect("pause must arrive");
        assert!(
            !req.headers.keys().any(|k| k == "__diting_body_b64"),
            "the internal base64-body marker must not leak into the paused view: {:?}",
            req.headers
        );
        assert_eq!(req.url, marker_target);
        let _ = req
            .resolver
            .send(diting_js::ops::InterceptResolution::Fulfill {
                status: 200,
                headers: [("content-type".to_string(), "text/plain".to_string())]
                    .into_iter()
                    .collect(),
                body: b"fulfilled!".to_vec(),
            });
    });

    let info = p
            .evaluate_remote(
                &format!(
                    "fetch('{target}', {{ method: 'POST', body: new Uint8Array([1,2,3]) }}) \
                     .then(function(r) {{ return r.text().then(function(t) {{ return r.status + ':' + t; }}); }}, \
                           function(e) {{ return 'ERR:' + e.name; }})"
                ),
                true,
                true,
            )
            .await;
    let out = info
        .value
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default();
    assert_eq!(
        out, "200:fulfilled!",
        "the fulfilled body must reach the page"
    );

    p.sync_js_network_events();
    let fulfilled = p
        .network_events
        .iter()
        .find(|e| e.url.ends_with("/x"))
        .unwrap_or_else(|| {
            panic!(
                "a fulfilled fetch must record a network event: {:?}",
                p.network_events.iter().map(|e| &e.url).collect::<Vec<_>>()
            )
        });
    assert_eq!(fulfilled.status, 200);

    // Face pin: per WebIDL §3.2.4.3 / Fetch §5.5, `fetch()` rejects its
    // returned Promise with Chrome's TypeError for an unparseable URL —
    // failing closed before any op involvement.
    let face_info = p
        .evaluate_remote(
            "fetch('http://[').then(function(){ return 'resolved'; }, \
                 function(e){ return e.name + '|' + e.message; })",
            true,
            true,
        )
        .await;
    let face = face_info
        .value
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default();
    assert_eq!(
        face, "TypeError|Failed to parse URL from http://[",
        "Chrome face: {face}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn link_stylesheet_media_filtering_and_document_status() {
    let _g = net_test_guard();
    let html = "<!doctype html><html><head>\
        <link rel='stylesheet' media='not all' href='/never-all.css'>\
        <link rel='stylesheet' media='print' href='/print-only.css'>\
        <link rel='alternate stylesheet' href='/alt.css'>\
        <link rel='stylesheet' media='(prefers-color-scheme: dark)' href='/dark.css'>\
        <link rel='stylesheet' media='screen' href='/screen.css'>\
        </head><body><p id='probe'>Visible</p></body></html>";
    let port = local_http_server_typed(vec![
        ("/doc", 201, "text/html", html.to_string()),
        (
            "/never-all.css",
            200,
            "text/css",
            "#probe { display: none !important; }".to_string(),
        ),
        (
            "/print-only.css",
            200,
            "text/css",
            "#probe { display: none !important; }".to_string(),
        ),
        (
            "/alt.css",
            200,
            "text/css",
            "#probe { display: none !important; }".to_string(),
        ),
        (
            "/dark.css",
            200,
            "text/css",
            "#probe { display: none !important; }".to_string(),
        ),
        (
            "/screen.css",
            200,
            "text/css",
            "#probe { font-weight: 700; }".to_string(),
        ),
    ]);
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/doc"))
        .await
        .unwrap();
    assert_eq!(p.document_status(), Some(201));
    let md = p.export_rendered_markdown(None);
    assert!(
        md.contains("Visible"),
        "non-matching media stylesheets must not hide screen content: {md}"
    );
    let fetched_urls: Vec<&str> = p.network_events.iter().map(|e| e.url.as_str()).collect();
    assert!(
        fetched_urls.iter().any(|u| u.ends_with("/screen.css")),
        "matching screen stylesheet must be fetched: {fetched_urls:?}"
    );
    for skipped in ["/never-all.css", "/print-only.css", "/alt.css", "/dark.css"] {
        assert!(
            !fetched_urls.iter().any(|u| u.ends_with(skipped)),
            "non-matching stylesheet {skipped} must not block or fetch during light screen load: {fetched_urls:?}"
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn nav_timeout_during_stylesheet_fetch_keeps_committed_document() {
    let _g = net_test_guard();
    let _budget = sheet_budget_guard("5000");
    let stall = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let stall_port = stall.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let mut held: Vec<std::net::TcpStream> = Vec::new();
        while let Ok((stream, _)) = stall.accept() {
            held.push(stream);
        }
    });
    let doc = format!(
        "<html><head><link rel=\"stylesheet\" href=\"http://127.0.0.1:{stall_port}/hang.css\"></head><body><h1>Headline</h1></body></html>"
    );
    let port = local_http_server(vec![("/doc", 200, doc)]);
    let mut p = test_page();
    p.set_navigation_timeout(Some(450));
    let err = p
        .navigate(&format!("http://127.0.0.1:{port}/doc"))
        .await
        .expect_err("hanging stylesheet past nav_timeout must surface deadline error");
    let msg = err.to_string();
    assert!(
        msg.contains("document committed"),
        "parsed HTML must commit before stylesheet await: {msg}"
    );
    assert_eq!(p.url_string(), format!("http://127.0.0.1:{port}/doc"));
    assert_eq!(p.document_status(), Some(200));
    assert_eq!(
        p.evaluate("document.querySelector('h1').textContent"),
        serde_json::json!("Headline")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn client_redirect_timeout_keeps_first_hop_committed_document() {
    let _g = net_test_guard();
    let stall = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let stall_port = stall.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let mut held: Vec<std::net::TcpStream> = Vec::new();
        while let Ok((stream, _)) = stall.accept() {
            held.push(stream);
        }
    });

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        for _ in 0..8 {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            let path = String::from_utf8_lossy(&buf[..n])
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("/")
                .to_string();
            if path == "/entry" {
                let resp = format!(
                    "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{port}/landing\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.write_all(resp.as_bytes());
            } else {
                let body = format!(
                    "<html><body><main>Primary Content</main><script>location.href='http://127.0.0.1:{stall_port}/sync';</script></body></html>"
                );
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            }
            let _ = stream.flush();
        }
    });

    let mut p = test_page();
    p.set_navigation_timeout(Some(700));
    let err = p
        .navigate(&format!("http://127.0.0.1:{port}/entry"))
        .await
        .expect_err("hung client redirect hop must hit deadline");
    let msg = err.to_string();
    assert!(
        msg.contains("document committed"),
        "committed first hop must be reported as committed: {msg}"
    );
    assert_eq!(p.url_string(), format!("http://127.0.0.1:{port}/landing"));
    assert_eq!(
        p.redirect_chain,
        vec![format!("http://127.0.0.1:{port}/entry")],
        "first hop HTTP redirect trail must survive aborted client redirect"
    );
    assert_eq!(p.document_status(), Some(200));
    assert_eq!(
        p.evaluate("document.querySelector('main').textContent"),
        serde_json::json!("Primary Content")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn module_script_transitive_graphs_preload_concurrently_and_dedup_shared_deps() {
    let _net = net_test_guard();
    let shared_hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let shared_hits_srv = shared_hits.clone();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for _ in 0..24 {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let shared_hits_conn = shared_hits_srv.clone();
            std::thread::spawn(move || {
                use std::io::{Read, Write};
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).unwrap_or(0);
                let path = String::from_utf8_lossy(&buf[..n])
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/")
                    .to_string();
                if path.starts_with("/dep-") || path == "/shared.js" {
                    if path == "/shared.js" {
                        shared_hits_conn.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(350));
                }
                let (ctype, body) = match path.as_str() {
                    "/m1.js" => (
                        "application/javascript",
                        "import { v } from './dep-1.js'; import { s } from './shared.js'; globalThis.__order.push(v + ':' + s);".to_string(),
                    ),
                    "/m2.js" => (
                        "application/javascript",
                        "import { v } from './dep-2.js'; import { s } from './shared.js'; globalThis.__order.push(v + ':' + s);".to_string(),
                    ),
                    "/m3.js" => (
                        "application/javascript",
                        "import { v } from './dep-3.js'; import { s } from './shared.js'; globalThis.__order.push(v + ':' + s);".to_string(),
                    ),
                    "/dep-1.js" => ("application/javascript", "export const v = 'one';".to_string()),
                    "/dep-2.js" => ("application/javascript", "export const v = 'two';".to_string()),
                    "/dep-3.js" => ("application/javascript", "export const v = 'three';".to_string()),
                    "/shared.js" => ("application/javascript", "export const s = 'S';".to_string()),
                    _ => (
                        "text/html",
                        "<html><body><script>globalThis.__order = [];</script>\
                         <script type=\"module\" src=\"/m1.js\"></script>\
                         <script type=\"module\" src=\"/m2.js\"></script>\
                         <script type=\"module\" src=\"/m3.js\"></script>\
                         <script type=\"module\">import { s } from './shared.js'; globalThis.__order.push('inline:' + s);</script>\
                         </body></html>"
                            .to_string(),
                    ),
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: {ctype}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            });
        }
    });

    let mut p = test_page();
    let t0 = std::time::Instant::now();
    p.navigate(&format!("http://127.0.0.1:{port}/"))
        .await
        .unwrap();
    let elapsed = t0.elapsed();
    assert_eq!(
        p.evaluate("globalThis.__order"),
        serde_json::json!(["one:S", "two:S", "three:S", "inline:S"]),
        "module roots must evaluate in exact document order after concurrent graph preload"
    );
    assert_eq!(
        shared_hits.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "shared transitive dependency must be fetched once across concurrent module graphs"
    );
    // Serial graph loading would take >= 4 * 350ms = 1400ms on deps alone;
    // concurrent batch preloading finishes all 4 graphs in ~1x 350ms RTT.
    assert!(
        elapsed < std::time::Duration::from_millis(1200),
        "concurrent module graph preload took {elapsed:?} (expected < 1200ms)"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn round20_stylesheet_status_mime_charset_and_import_cascade() {
    let _net = net_test_guard();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for _ in 0..16 {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            std::thread::spawn(move || {
                use std::io::{Read, Write};
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).unwrap_or(0);
                let path = String::from_utf8_lossy(&buf[..n])
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/")
                    .to_string();
                let (status, extra_hdr, ctype, body): (&str, &str, &str, Vec<u8>) = match path
                    .as_str()
                {
                    "/missing.css" => (
                        "404 Not Found",
                        "",
                        "text/css",
                        b"#probe { display: none !important; }".to_vec(),
                    ),
                    "/nosniff.css" => (
                        "200 OK",
                        "x-content-type-options: nosniff\r\n",
                        "text/plain",
                        b"#probe { display: none !important; }".to_vec(),
                    ),
                    "/soft404.css" => (
                        "200 OK",
                        "",
                        "text/html",
                        b"#probe { display: none !important; }".to_vec(),
                    ),
                    "/main.css" => {
                        let mut bytes =
                            b"@charset \"gbk\";\n@import \"./sub/child.css\" screen;\n".to_vec();
                        bytes.extend_from_slice(b"#probe { font-family: \"\xCB\xCE\xCC\xE5\"; }");
                        ("200 OK", "", "text/css", bytes)
                    }
                    "/sub/child.css" => (
                        "200 OK",
                        "",
                        "text/css",
                        b"#probe { color: rgb(12, 34, 56); }".to_vec(),
                    ),
                    _ => (
                        "200 OK",
                        "",
                        "text/html; charset=utf-8",
                        b"<!DOCTYPE html><html><head>\
                              <link rel='stylesheet' href='/missing.css'>\
                              <link rel='stylesheet' href='/nosniff.css'>\
                              <link rel='stylesheet' href='/soft404.css'>\
                              <link rel='stylesheet' href='/main.css'>\
                              </head><body><p id='probe'>Visible</p></body></html>"
                            .to_vec(),
                    ),
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\n{extra_hdr}content-type: {ctype}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body);
            });
        }
    });

    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/"))
        .await
        .unwrap();
    let res = p.evaluate(
        "(() => {\
            const cs = getComputedStyle(document.getElementById('probe'));\
            return { display: cs.display, color: cs.color, family: cs.fontFamily };\
        })()",
    );
    assert_eq!(res["display"], serde_json::json!("block"));
    assert_eq!(res["color"], serde_json::json!("rgb(12, 34, 56)"));
    assert!(
        res["family"].as_str().unwrap_or("").contains("宋体"),
        "expected GBK @charset font-family, got: {res:?}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn round20_interleaved_defer_and_module_import_meta_resolve_json_css_and_redirect_url() {
    let _net = net_test_guard();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for _ in 0..24 {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            std::thread::spawn(move || {
                use std::io::{Read, Write};
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).unwrap_or(0);
                let path = String::from_utf8_lossy(&buf[..n])
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/")
                    .to_string();
                if path == "/redir-mod.js" {
                    let resp = format!(
                        "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{port}/real-dir/mod.js\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    return;
                }
                let (ctype, body) = match path.as_str() {
                    "/d1.js" => ("application/javascript", "globalThis.__order.push('d1');".to_string()),
                    "/d2.js" => ("application/javascript", "globalThis.__order.push('d2');".to_string()),
                    "/mapped-target.js" => ("text/javascript", "export const ok = true;".to_string()),
                    "/cfg.json" => ("application/json", r#"{"version":20,"tag":"ok"}"#.to_string()),
                    "/box.css" => ("text/css", "#box { color: rgb(7, 8, 9); }".to_string()),
                    "/real-dir/mod.js" => (
                        "text/javascript",
                        "import { sub } from './sub.js';\nexport const metaUrl = import.meta.url;\nexport const resolvedSub = import.meta.resolve('./sub.js');\nexport const childVal = sub;\n".to_string(),
                    ),
                    "/real-dir/sub.js" => (
                        "text/javascript",
                        "export const sub = 'from-real-dir';".to_string(),
                    ),
                    _ => (
                        "text/html",
                        r#"<!DOCTYPE html><html><head>
                        <script type="importmap">{"imports":{"mapped-pkg":"/mapped-target.js"}}</script>
                        <script>globalThis.__order = [];</script>
                        <script defer>globalThis.__order.push('inline-defer-is-sync');</script>
                        <script type="application/x-javascript">globalThis.__order.push('x-js');</script>
                        <script language="javascript1.5">globalThis.__order.push('lang-js15');</script>
                        <script type="   ">globalThis.__order.push('BAD-WS-TYPE');</script>
                        <script language="vbscript">globalThis.__order.push('BAD-VBS');</script>
                        <script for="btn" event="onclick">globalThis.__order.push('BAD-FOR-EVENT');</script>
                        <script for="window" event="onload()">globalThis.__order.push('win-onload');</script>
                        <script defer src="/d1.js"></script>
                        <script type="module">
                            import cfg from "/cfg.json" with { type: "json" };
                            import sheet from "/box.css" with { type: "css" };
                            import { metaUrl, resolvedSub, childVal } from "/redir-mod.js";
                            document.adoptedStyleSheets = [sheet];
                            globalThis.__order.push('mod1');
                            globalThis.__modFacts = {
                                resolvedPkg: import.meta.resolve("mapped-pkg"),
                                cfg: cfg,
                                metaUrl: metaUrl,
                                resolvedSub: resolvedSub,
                                childVal: childVal,
                            };
                        </script>
                        <script defer src="/d2.js"></script>
                        <script>globalThis.__order.push('sync-last');</script>
                        </head><body><div id="box">Box</div></body></html>"#
                            .to_string(),
                    ),
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: {ctype}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            });
        }
    });

    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/"))
        .await
        .unwrap();
    assert_eq!(
        p.evaluate("globalThis.__order"),
        serde_json::json!([
            "inline-defer-is-sync",
            "x-js",
            "lang-js15",
            "win-onload",
            "sync-last",
            "d1",
            "mod1",
            "d2"
        ])
    );
    let facts = p.evaluate("globalThis.__modFacts");
    assert_eq!(
        facts["resolvedPkg"],
        serde_json::json!(format!("http://127.0.0.1:{port}/mapped-target.js"))
    );
    assert_eq!(facts["cfg"]["version"], serde_json::json!(20));
    assert_eq!(facts["cfg"]["tag"], serde_json::json!("ok"));
    assert_eq!(
        facts["metaUrl"],
        serde_json::json!(format!("http://127.0.0.1:{port}/real-dir/mod.js"))
    );
    assert_eq!(
        facts["resolvedSub"],
        serde_json::json!(format!("http://127.0.0.1:{port}/real-dir/sub.js"))
    );
    assert_eq!(facts["childVal"], serde_json::json!("from-real-dir"));
    assert_eq!(
        p.evaluate("getComputedStyle(document.getElementById('box')).color"),
        serde_json::json!("rgb(7, 8, 9)")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn round20_history_replace_state_structured_clone_location_replace_meta_refresh_and_prefetch_reuse()
 {
    let _g = net_test_guard();
    let doc_hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let doc_hits_srv = doc_hits.clone();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for _ in 0..16 {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let hits = doc_hits_srv.clone();
            std::thread::spawn(move || {
                use std::io::{Read, Write};
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).unwrap_or(0);
                let path = String::from_utf8_lossy(&buf[..n])
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/")
                    .to_string();
                if path == "/prefetched" {
                    hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
                let body = match path.as_str() {
                    "/a" => "<html><body>Doc A</body></html>",
                    "/b" => "<html><body>Doc B</body></html>",
                    "/c" => "<html><body>Doc C</body></html>",
                    "/meta" => {
                        "<html><head><meta http-equiv='refresh' content='0; url=/meta-dest'></head><body></body></html>"
                    }
                    "/meta-dest" => "<html><body>Meta Dest</body></html>",
                    _ => "<html><body>Other</body></html>",
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            });
        }
    });

    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/a"))
        .await
        .unwrap();

    // 1. Structured clone on pushState + DataCloneError on non-cloneable function
    let clone_check = p.evaluate(
        "(() => {\
            const src = { a: 1, nested: [2] };\
            history.pushState(src, '', '/step1');\
            src.a = 999;\
            src.nested.push(3);\
            let cloneErr = '';\
            try { history.pushState(() => {}, '', '/bad'); } catch (e) { cloneErr = e.name; }\
            return { stateA: history.state.a, nestedLen: history.state.nested.length, cloneErr };\
        })()",
    );
    assert_eq!(clone_check["stateA"], serde_json::json!(1));
    assert_eq!(clone_check["nestedLen"], serde_json::json!(1));
    assert_eq!(clone_check["cloneErr"], serde_json::json!("DataCloneError"));
    assert!(p.sync_virtual_url());
    assert_eq!(p.history.len(), 2);

    // 2. replaceState replaces active session-history entry instead of appending
    p.evaluate("history.replaceState({ a: 2 }, '', '/step2')");
    assert!(p.sync_virtual_url());
    assert_eq!(p.history.len(), 2);
    assert!(p.history[1].ends_with("/step2"));

    // 3. location.replace replaces active cross-document history entry
    p.evaluate("location.replace('/c')");
    assert!(p.process_pending_navigation().await.unwrap());
    assert!(p.url_string().ends_with("/c"));
    assert_eq!(p.history.len(), 2);
    assert_eq!(p.evaluate("history.length"), serde_json::json!(2.0));

    // 4. <meta http-equiv="refresh"> replaces rather than pushing a redirect stub entry
    p.navigate(&format!("http://127.0.0.1:{port}/meta"))
        .await
        .unwrap();
    assert!(p.url_string().ends_with("/meta-dest"));
    assert_eq!(p.history.len(), 3);
    assert!(p.history[2].ends_with("/meta-dest"));

    // 5. Tier-1 -> Tier-2 prefetched document reuse performs 0 network GETs
    let pref_url = format!("http://127.0.0.1:{port}/prefetched");
    let mut headers = std::collections::HashMap::new();
    headers.insert(
        "content-type".to_string(),
        "text/html; charset=utf-8".to_string(),
    );
    p.set_prefetched_document(
        pref_url.clone(),
        diting_net::Response {
            url: url::Url::parse(&pref_url).unwrap(),
            status: 200,
            headers,
            body: b"<!DOCTYPE html><html><body><script>document.body.dataset.hydrated='yes';</script></body></html>".to_vec(),
            redirected_from: Vec::new(),
            redirect_hops: Vec::new(),
            request_headers: std::collections::HashMap::new(),
            from_cache: false,
            via_proxy: false,
        },
    );
    p.navigate(&pref_url).await.unwrap();
    assert_eq!(
        doc_hits.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "prefetched Tier-1 response must be consumed without a second GET"
    );
    assert_eq!(
        p.evaluate("document.body.dataset.hydrated"),
        serde_json::json!("yes")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn round23_structured_clone_messageport_transfer_broadcast_channel_shared_and_module_workers()
{
    let _g = net_test_guard();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let listener_x = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port_x = listener_x.local_addr().unwrap().port();

    std::thread::spawn(move || {
        for _ in 0..16 {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            std::thread::spawn(move || {
                use std::io::{Read, Write};
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).unwrap_or(0);
                let path = String::from_utf8_lossy(&buf[..n])
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/")
                    .to_string();
                let (ct, body) = match path.as_str() {
                    "/dep.js" => ("text/javascript", "export const DEP = 40;"),
                    "/mod-worker.js" => (
                        "text/javascript",
                        "import { DEP } from './dep.js';\n\
                         const two = await Promise.resolve(2);\n\
                         function strictProbe() { return this === undefined; }\n\
                         let impScriptsErr = '';\n\
                         try { importScripts('./dep.js'); } catch (e) { impScriptsErr = e.name; }\n\
                         self.onmessage = (ev) => {\n\
                           const hasPort = ev.ports && ev.ports.length === 1;\n\
                           if (hasPort) ev.ports[0].postMessage('via-port:' + (DEP + two));\n\
                           self.postMessage({ sum: DEP + two, name: self.name, strict: strictProbe(), impScriptsErr, metaUrl: import.meta.url });\n\
                         };",
                    ),
                    "/shared-mod.js" => (
                        "text/javascript",
                        "import { DEP } from './dep.js';\n\
                         self.addEventListener('connect', (ev) => {\n\
                           const p = ev.ports[0];\n\
                           p.postMessage({ isME: ev instanceof MessageEvent, name: self.name, dep: DEP });\n\
                         });",
                    ),
                    "/same-frame" => (
                        "text/html",
                        "<!DOCTYPE html><html><body><script>\
                         const bc = new BroadcastChannel('r23-chan');\
                         bc.onmessage = (e) => { window.__sameFrameMsg = e.origin + '|' + e.data; };\
                         </script></body></html>",
                    ),
                    _ => ("text/html", "<!DOCTYPE html><html><body>main</body></html>"),
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: {ct}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            });
        }
    });

    std::thread::spawn(move || {
        for _ in 0..4 {
            let Ok((mut stream, _)) = listener_x.accept() else {
                return;
            };
            use std::io::{Read, Write};
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf);
            let body = "<!DOCTYPE html><html><body><script>\
                        const bc = new BroadcastChannel('r23-chan');\
                        bc.onmessage = () => { window.__xFrameLeaked = true; };\
                        bc.postMessage('from-cross-origin');\
                        </script></body></html>";
            let resp = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });

    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/"))
        .await
        .unwrap();

    // 1. structuredClone boxed primitives, Error subclasses, MessagePort illegal ctor & transfer neutering
    let sc_res = p
        .evaluate_remote(
            "(() => new Promise((resolve) => {\
                const b = structuredClone(new Boolean(false));\
                const n = structuredClone(new Number(42));\
                const s = structuredClone(new String('hi'));\
                const bi = structuredClone(Object(9n));\
                const te = new TypeError('bad-type', { cause: new RangeError('out-of-range') });\
                const ce = structuredClone(te);\
                let illegalMp = '';\
                try { new MessagePort(); } catch (e) { illegalMp = e.name; }\
                const ch = new MessageChannel();\
                ch.port1.postMessage('queued-before-transfer');\
                const moved = structuredClone(ch.port2, { transfer: [ch.port2] });\
                let doubleTransferErr = '';\
                try { structuredClone(ch.port2, { transfer: [ch.port2] }); } catch (e) { doubleTransferErr = e.name; }\
                moved.onmessage = (ev) => {\
                    resolve({\
                        boxedOk: typeof b === 'object' && b.valueOf() === false && typeof n === 'object' && n.valueOf() === 42 && typeof s === 'object' && s.valueOf() === 'hi' && typeof bi === 'object' && bi.valueOf() === 9n,\
                        errOk: ce instanceof TypeError && ce.name === 'TypeError' && ce.message === 'bad-type' && ce.cause instanceof RangeError && ce.cause.message === 'out-of-range',\
                        illegalMp,\
                        distinctPort: moved !== ch.port2 && moved instanceof MessagePort,\
                        doubleTransferErr,\
                        handoffData: ev.data\
                    });\
                };\
            }))()",
            true,
            true,
        )
        .await
        .value
        .unwrap();
    assert_eq!(sc_res["boxedOk"], serde_json::json!(true));
    assert_eq!(sc_res["errOk"], serde_json::json!(true));
    assert_eq!(sc_res["illegalMp"], serde_json::json!("TypeError"));
    assert_eq!(sc_res["distinctPort"], serde_json::json!(true));
    assert_eq!(
        sc_res["doubleTransferErr"],
        serde_json::json!("DataCloneError")
    );
    assert_eq!(
        sc_res["handoffData"],
        serde_json::json!("queued-before-transfer")
    );

    // 2. Module Worker + transferred MessagePort + SharedWorker options & option-mismatch error + BroadcastChannel partitioning
    let worker_res = p
        .evaluate_remote(
            &format!(
                "(() => new Promise((resolve) => {{\
                    const mainLogs = [];\
                    const mainBc = new BroadcastChannel('r23-chan');\
                    mainBc.onmessage = (e) => mainLogs.push(e.origin + ':' + e.data);\
                    const fSame = document.createElement('iframe');\
                    fSame.src = '/same-frame';\
                    const fCross = document.createElement('iframe');\
                    fCross.src = 'http://127.0.0.1:{port_x}/x';\
                    const fSand = document.createElement('iframe');\
                    fSand.setAttribute('sandbox', 'allow-scripts');\
                    fSand.srcdoc = `<script>const b=new BroadcastChannel('r23-chan');b.postMessage('from-sandbox');</script>`;\
                    document.body.append(fSame, fCross, fSand);\
                    setTimeout(() => {{\
                        mainBc.postMessage('hello-same');\
                        const w = new Worker('/mod-worker.js', {{ type: 'module', name: 'mod-w' }});\
                        const mch = new MessageChannel();\
                        let portReply = '';\
                        mch.port1.onmessage = (pe) => {{ portReply = pe.data; }};\
                        w.onmessage = (we) => {{\
                            const sw1 = new SharedWorker('/shared-mod.js', {{ type: 'module', name: 'sw-r23' }});\
                            sw1.port.onmessage = (se) => {{\
                                const swMismatch = new SharedWorker('/shared-mod.js', {{ type: 'classic', name: 'sw-r23' }});\
                                swMismatch.onerror = (ee) => {{\
                                    ee.preventDefault();\
                                    resolve({{\
                                        worker: we.data,\
                                        portReply,\
                                        shared: se.data,\
                                        mismatchErrored: true,\
                                        sameFrameMsg: fSame.contentWindow.__sameFrameMsg || '',\
                                        mainLogs\
                                    }});\
                                }};\
                            }};\
                        }};\
                        setTimeout(() => w.postMessage('go', [mch.port2]), 60);\
                    }}, 120);\
                }}))()"
            ),
            true,
            true,
        )
        .await
        .value
        .unwrap();

    assert_eq!(worker_res["worker"]["sum"], serde_json::json!(42));
    assert_eq!(worker_res["worker"]["name"], serde_json::json!("mod-w"));
    assert_eq!(worker_res["worker"]["strict"], serde_json::json!(true));
    assert_eq!(
        worker_res["worker"]["impScriptsErr"],
        serde_json::json!("TypeError")
    );
    assert_eq!(
        worker_res["worker"]["metaUrl"],
        serde_json::json!(format!("http://127.0.0.1:{port}/mod-worker.js"))
    );
    assert_eq!(worker_res["portReply"], serde_json::json!("via-port:42"));
    assert_eq!(worker_res["shared"]["isME"], serde_json::json!(true));
    assert_eq!(worker_res["shared"]["name"], serde_json::json!("sw-r23"));
    assert_eq!(worker_res["shared"]["dep"], serde_json::json!(40));
    assert_eq!(worker_res["mismatchErrored"], serde_json::json!(true));
    assert_eq!(
        worker_res["sameFrameMsg"],
        serde_json::json!(format!("http://127.0.0.1:{port}|hello-same"))
    );
    assert_eq!(
        worker_res["mainLogs"],
        serde_json::json!(Vec::<String>::new()),
        "cross-origin and sandboxed opaque iframes must not leak into top-level BroadcastChannel partition"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn round23_csp_sri_corp_and_frame_ancestors_enforcement() {
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD as B64;
    use sha2::{Digest, Sha256, Sha384};

    let _g = net_test_guard();
    let listener_a = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port_a = listener_a.local_addr().unwrap().port();
    let listener_b = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port_b = listener_b.local_addr().unwrap().port();

    let good_js = "window.__sriGood = 'loaded';";
    let good_sha256 = B64.encode(Sha256::digest(good_js.as_bytes()));
    let good_sha384 = B64.encode(Sha384::digest(good_js.as_bytes()));
    let bad_sha384 = B64.encode(Sha384::digest(b"wrong-bytes"));

    let main_html = format!(
        "<!DOCTYPE html><html><head>\
         <style>body {{ background-color: rgb(200, 0, 0); }}</style>\
         <style nonce=\"css123\">#styled {{ color: rgb(12, 34, 56); }}</style>\
         </head><body>\
         <div id=\"styled\">hello</div>\
         <script>window.__inlineBlocked = true;</script>\
         <script nonce=\"ok123\">\
           window.__inlineAllowed = true;\
           window.__errs = [];\
         </script>\
         <script src=\"http://127.0.0.1:{port_b}/blocked-csp.js\" onerror=\"window.__errs.push('csp-ext')\"></script>\
         <script src=\"/good-sri.js\" integrity=\"sha256-AAAA sha384-{good_sha384}\"></script>\
         <script src=\"/tampered-sri.js\" integrity=\"sha256-{good_sha256} sha384-{bad_sha384}\" onerror=\"window.__errs.push('sri-bad')\"></script>\
         <iframe id=\"f_denied\" src=\"/framed-denied\"></iframe>\
         <iframe id=\"f_meta\" src=\"/framed-meta\"></iframe>\
         </body></html>"
    );
    let corp_html = format!(
        "<!DOCTYPE html><html><body>\
         <script>window.__corpErr = false;</script>\
         <script src=\"http://127.0.0.1:{port_b}/corp-so.js\" onerror=\"window.__corpErr = true\"></script>\
         </body></html>"
    );
    let good_js_srv = good_js.to_string();

    std::thread::spawn(move || {
        for _ in 0..24 {
            let Ok((mut stream, _)) = listener_a.accept() else {
                return;
            };
            let main_html = main_html.clone();
            let corp_html = corp_html.clone();
            let good_js_srv = good_js_srv.clone();
            std::thread::spawn(move || {
                use std::io::{Read, Write};
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).unwrap_or(0);
                let path = String::from_utf8_lossy(&buf[..n])
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/")
                    .to_string();
                let (extra_hdrs, ct, body): (&str, &str, String) = match path.as_str() {
                    "/csp" => (
                        "content-security-policy: default-src 'self'; script-src 'self' 'unsafe-inline' 'nonce-ok123'; script-src-attr 'unsafe-inline'; style-src 'self' 'nonce-css123'; connect-src 'self'\r\n",
                        "text/html",
                        main_html,
                    ),
                    "/good-sri.js" | "/tampered-sri.js" => (
                        "",
                        "text/javascript",
                        good_js_srv,
                    ),
                    "/api" => ("", "application/json", "{\"ok\":true}".to_string()),
                    "/framed-denied" => (
                        "content-security-policy: frame-ancestors 'none'\r\n",
                        "text/html",
                        "<!DOCTYPE html><html><body><span id='secret'>denied</span></body></html>".to_string(),
                    ),
                    "/framed-meta" => (
                        "",
                        "text/html",
                        "<!DOCTYPE html><html><head><meta http-equiv='Content-Security-Policy' content=\"frame-ancestors 'none'\"></head><body><span id='inside'>ok</span></body></html>".to_string(),
                    ),
                    "/corp-test" => ("", "text/html", corp_html),
                    _ => ("", "text/html", "<html></html>".to_string()),
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\n{extra_hdrs}content-type: {ct}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            });
        }
    });

    std::thread::spawn(move || {
        for _ in 0..16 {
            let Ok((mut stream, _)) = listener_b.accept() else {
                return;
            };
            std::thread::spawn(move || {
                use std::io::{Read, Write};
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).unwrap_or(0);
                let path = String::from_utf8_lossy(&buf[..n])
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/")
                    .to_string();
                let (extra_hdrs, ct, body) = match path.as_str() {
                    "/blocked-csp.js" => ("", "text/javascript", "window.__cspExtRan = true;"),
                    "/corp-so.js" => (
                        "cross-origin-resource-policy: same-origin\r\n",
                        "text/javascript",
                        "window.__corpRan = true;",
                    ),
                    "/api" => (
                        "access-control-allow-origin: *\r\n",
                        "application/json",
                        "{\"cross\":true}",
                    ),
                    _ => ("", "text/plain", "ok"),
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\n{extra_hdrs}content-type: {ct}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            });
        }
    });

    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port_a}/csp"))
        .await
        .unwrap();

    let csp_sri_facts = p
        .evaluate_remote(
            &format!(
                "(() => (async () => {{\
                    const sameOk = await fetch('/api').then(r => r.ok).catch(() => false);\
                    const crossBlocked = await fetch('http://127.0.0.1:{port_b}/api').then(() => false).catch(e => e instanceof TypeError);\
                    const sriFetchOk = await fetch('/good-sri.js', {{ integrity: 'sha384-{good_sha384}' }}).then(r => r.ok).catch(() => false);\
                    const sriFetchBad = await fetch('/good-sri.js', {{ integrity: 'sha384-{bad_sha384}' }}).then(() => false).catch(e => e instanceof TypeError);\
                    const fDeniedDoc = document.getElementById('f_denied').contentDocument;\
                    const fMetaInside = document.getElementById('f_meta').contentDocument?.getElementById('inside')?.textContent || '';\
                    return {{\
                        inlineBlocked: !!window.__inlineBlocked,\
                        inlineAllowed: !!window.__inlineAllowed,\
                        cspExtRan: !!window.__cspExtRan,\
                        sriGood: window.__sriGood || '',\
                        errs: window.__errs,\
                        styledColor: getComputedStyle(document.getElementById('styled')).color,\
                        unnoncedBg: getComputedStyle(document.body).backgroundColor,\
                        sameOk,\
                        crossBlocked,\
                        sriFetchOk,\
                        sriFetchBad,\
                        deniedNull: fDeniedDoc === null,\
                        fMetaInside\
                    }};\
                }})())()"
            ),
            true,
            true,
        )
        .await
        .value
        .unwrap();

    assert_eq!(csp_sri_facts["inlineBlocked"], serde_json::json!(false));
    assert_eq!(csp_sri_facts["inlineAllowed"], serde_json::json!(true));
    assert_eq!(csp_sri_facts["cspExtRan"], serde_json::json!(false));
    assert_eq!(csp_sri_facts["sriGood"], serde_json::json!("loaded"));
    let errs = csp_sri_facts["errs"].as_array().unwrap();
    assert!(errs.contains(&serde_json::json!("csp-ext")));
    assert!(errs.contains(&serde_json::json!("sri-bad")));
    assert_eq!(
        csp_sri_facts["styledColor"],
        serde_json::json!("rgb(12, 34, 56)")
    );
    assert_ne!(
        csp_sri_facts["unnoncedBg"],
        serde_json::json!("rgb(200, 0, 0)")
    );
    assert_eq!(csp_sri_facts["sameOk"], serde_json::json!(true));
    assert_eq!(csp_sri_facts["crossBlocked"], serde_json::json!(true));
    assert_eq!(csp_sri_facts["sriFetchOk"], serde_json::json!(true));
    assert_eq!(csp_sri_facts["sriFetchBad"], serde_json::json!(true));
    assert_eq!(csp_sri_facts["deniedNull"], serde_json::json!(true));
    assert_eq!(csp_sri_facts["fMetaInside"], serde_json::json!("ok"));

    // CORP `same-origin` enforcement on cross-origin `no-cors` script and fetch()
    p.navigate(&format!("http://127.0.0.1:{port_a}/corp-test"))
        .await
        .unwrap();
    let corp_facts = p
        .evaluate_remote(
            &format!(
                "(() => (async () => {{\
                    const fetchBlocked = await fetch('http://127.0.0.1:{port_b}/corp-so.js', {{ mode: 'no-cors' }}).then(() => false).catch(e => e instanceof TypeError);\
                    return {{ corpRan: !!window.__corpRan, corpErr: !!window.__corpErr, fetchBlocked }};\
                }})())()"
            ),
            true,
            true,
        )
        .await
        .value
        .unwrap();
    assert_eq!(corp_facts["corpRan"], serde_json::json!(false));
    assert_eq!(corp_facts["corpErr"], serde_json::json!(true));
    assert_eq!(corp_facts["fetchBlocked"], serde_json::json!(true));
}

#[tokio::test(flavor = "current_thread")]
async fn round24_cors_crossorigin_script_and_stylesheet_send_origin_and_dedup_modules() {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    let _g = net_test_guard();

    let cdn_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let cdn_port = cdn_listener.local_addr().unwrap().port();
    let doc_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let doc_port = doc_listener.local_addr().unwrap().port();
    let expected_origin = format!("http://127.0.0.1:{doc_port}");

    let expected_origin_cdn = expected_origin.clone();
    std::thread::spawn(move || {
        for stream in cdn_listener.incoming().flatten() {
            let expected_origin = expected_origin_cdn.clone();
            std::thread::spawn(move || {
                let mut stream = stream;
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let got_origin = req
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.eq_ignore_ascii_case("origin")
                            .then(|| v.trim().to_string())
                    })
                    .unwrap_or_default();
                let origin_ok = got_origin == expected_origin;
                // Only emit ACAO when Origin was sent — mimics real CDNs
                // (CloudFront/Fastly/Canva/Globo).
                let acao_hdr = if origin_ok && path != "/no-acao.js" {
                    format!("access-control-allow-origin: {expected_origin}\r\nvary: Origin\r\n")
                } else {
                    String::new()
                };
                let (ct, body) = match path {
                    "/cors.css" => ("text/css", "#styled { color: rgb(11, 22, 33); }"),
                    "/cors.js" => ("application/javascript", "window.__corsJs = true;"),
                    "/no-acao.js" => ("application/javascript", "window.__noAcaoRan = true;"),
                    "/parser-no-nonce.js" => (
                        "application/javascript",
                        "window.__parserNoNonceRan = true;",
                    ),
                    "/dyn-chunk.js" => ("application/javascript", "window.__dynChunkRan = true;"),
                    "/dup-mod.mjs" => (
                        "application/javascript",
                        "window.__modCount = (window.__modCount || 0) + 1;",
                    ),
                    _ => ("text/plain", "ok"),
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\n{acao_hdr}cache-control: max-age=300\r\ncontent-type: {ct}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            });
        }
    });

    std::thread::spawn(move || {
        for stream in doc_listener.incoming().flatten() {
            std::thread::spawn(move || {
                let mut stream = stream;
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let html = format!(
                    "<!doctype html><html><head>\
                     <link rel=\"stylesheet\" href=\"http://127.0.0.1:{cdn_port}/cors.css\" crossorigin=\"anonymous\">\
                     <script nonce=\"boot24\">window.__modLoads = 0;</script>\
                     <script nonce=\"boot24\" src=\"http://127.0.0.1:{cdn_port}/cors.js\" crossorigin=\"anonymous\"></script>\
                     <script nonce=\"boot24\" src=\"http://127.0.0.1:{cdn_port}/no-acao.js\" crossorigin=\"anonymous\" onerror=\"window.__blockedNoAcao = true\"></script>\
                     <script nonce=\"boot24\" type=\"module\" src=\"http://127.0.0.1:{cdn_port}/dup-mod.mjs\" onload=\"window.__modLoads++\"></script>\
                     <script nonce=\"boot24\" type=\"module\" src=\"http://127.0.0.1:{cdn_port}/dup-mod.mjs\" onload=\"window.__modLoads++\"></script>\
                     <script nonce=\"boot24\" type=\"module\" src=\"http://127.0.0.1:{cdn_port}/dup-mod.mjs\" onload=\"window.__modLoads++\"></script>\
                     <script src=\"http://127.0.0.1:{cdn_port}/parser-no-nonce.js\" onerror=\"window.__parserBlocked = true\"></script>\
                     </head><body><div id=\"styled\">hello</div></body></html>"
                );
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-security-policy: script-src 'nonce-boot24' 'strict-dynamic' http://127.0.0.1:{cdn_port}; script-src-attr 'unsafe-inline'\r\ncontent-type: text/html; charset=utf-8\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{html}",
                    html.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            });
        }
    });

    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{doc_port}/"))
        .await
        .unwrap();

    let facts = p
        .evaluate_remote(
            &format!(
                "(() => (async () => {{\
                    await new Promise((res, rej) => {{\
                        const s = document.createElement('script');\
                        s.src = 'http://127.0.0.1:{cdn_port}/dyn-chunk.js';\
                        s.crossOrigin = 'anonymous';\
                        s.onload = () => res(true);\
                        s.onerror = () => rej(new Error('dyn-chunk blocked'));\
                        document.head.appendChild(s);\
                    }});\
                    return {{ \
                        corsJs: !!window.__corsJs, \
                        noAcaoRan: !!window.__noAcaoRan, \
                        blockedNoAcao: !!window.__blockedNoAcao, \
                        parserNoNonceRan: !!window.__parserNoNonceRan, \
                        dynChunkRan: !!window.__dynChunkRan, \
                        styledColor: getComputedStyle(document.getElementById('styled')).color, \
                        modCount: window.__modCount || 0, \
                        modLoads: window.__modLoads || 0 \
                    }};\
                }})())()"
            ),
            true,
            true,
        )
        .await
        .value
        .unwrap();
    assert_eq!(facts["corsJs"], serde_json::json!(true));
    assert_eq!(facts["noAcaoRan"], serde_json::json!(false));
    assert_eq!(facts["blockedNoAcao"], serde_json::json!(true));
    assert_eq!(facts["parserNoNonceRan"], serde_json::json!(false));
    assert_eq!(facts["dynChunkRan"], serde_json::json!(true));
    assert_eq!(facts["styledColor"], serde_json::json!("rgb(11, 22, 33)"));
    assert_eq!(facts["modCount"], serde_json::json!(1));
    assert_eq!(facts["modLoads"], serde_json::json!(3));
}

#[tokio::test(flavor = "current_thread")]
async fn round24_custom_elements_adopted_sheets_and_sw_extendable_message() {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    let _g = net_test_guard();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let mut stream = stream;
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let (ct, body) = match path {
                    "/sw.js" => (
                        "application/javascript",
                        "self.addEventListener('install', e => e.waitUntil(self.skipWaiting()));\
                         self.addEventListener('activate', e => e.waitUntil(self.clients.claim()));\
                         self.addEventListener('message', e => {\
                           const hasWU = typeof e.waitUntil === 'function';\
                           e.waitUntil(Promise.resolve('ok'));\
                           if (e.ports && e.ports[0]) {\
                             e.ports[0].postMessage({ hasWU, origin: e.origin, echo: e.data.cmd, clientId: e.source && e.source.id });\
                           }\
                           if (e.source && typeof e.source.postMessage === 'function') {\
                             e.source.postMessage({ fromSource: true, cmd: e.data.cmd });\
                           }\
                         });",
                    ),
                    _ => (
                        "text/html; charset=utf-8",
                        "<!doctype html><html><body>\
                         <x-card id=\"c1\"></x-card>\
                         <x-card id=\"c2\"></x-card>\
                         <svg><x-card></x-card></svg>\
                         </body></html>",
                    ),
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: {ct}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            });
        }
    });

    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/"))
        .await
        .unwrap();

    let eval_res = p
        .evaluate_remote(
            "(() => (async () => {\
              try {\
                const hostSheet = new CSSStyleSheet();\
                hostSheet.replaceSync(':host { color: rgb(4, 5, 6); } .inner { background-color: rgb(7, 8, 9); }');\
                const extraSheet = new CSSStyleSheet();\
                extraSheet.replaceSync('.inner { color: rgb(10, 20, 30); }');\
                const unusedSheet = new CSSStyleSheet();\
                let upgraded = 0;\
                class XCard extends HTMLElement {\
                    constructor() {\
                        super();\
                        upgraded++;\
                        const sr = this.attachShadow({ mode: 'open' });\
                        sr.innerHTML = '<span class=\"inner\">hi</span>';\
                        sr.adoptedStyleSheets = [hostSheet];\
                        sr.adoptedStyleSheets = [...sr.adoptedStyleSheets, extraSheet];\
                    }\
                }\
                customElements.define('x-card', XCard);\
                unusedSheet.replaceSync(':host { color: rgb(255, 0, 0); }');\
                const c1 = document.getElementById('c1');\
                const inner1 = c1.shadowRoot.querySelector('.inner');\
                const hostColorBefore = getComputedStyle(c1).color;\
                const innerBg = getComputedStyle(inner1).backgroundColor;\
                const innerColor = getComputedStyle(inner1).color;\
                hostSheet.replaceSync(':host { color: rgb(40, 50, 60); } .inner { background-color: rgb(7, 8, 9); }');\
                const hostColorAfter = getComputedStyle(c1).color;\
                const det = document.createElement('div');\
                det.innerHTML = '<x-card></x-card>';\
                customElements.upgrade(det);\
                const detUpgraded = det.firstElementChild instanceof XCard;\
                const reg = await navigator.serviceWorker.register('/sw.js');\
                await navigator.serviceWorker.ready;\
                const ch = new MessageChannel();\
                const portReply = new Promise(r => { ch.port1.onmessage = e => r(e.data); });\
                const srcReply = new Promise(r => { navigator.serviceWorker.addEventListener('message', e => r(e.data), { once: true }); });\
                reg.active.postMessage({ cmd: 'ping' }, [ch.port2]);\
                const [pr, sr] = await Promise.all([portReply, srcReply]);\
                return { upgraded, detUpgraded, hostColorBefore, hostColorAfter, innerBg, innerColor, pr, sr };\
              } catch (e) { return { err: String(e), stack: e && e.stack }; }\
            })())()",
            true,
            true,
        )
        .await;
    let facts = eval_res
        .value
        .clone()
        .unwrap_or_else(|| panic!("expected value, got: {eval_res:?}"));
    assert!(
        facts.get("err").is_none(),
        "JS error: {facts:?}; net_events={:?}",
        p.network_events_since(0)
    );

    assert_eq!(facts["upgraded"], serde_json::json!(3));
    assert_eq!(facts["detUpgraded"], serde_json::json!(true));
    assert_eq!(facts["hostColorBefore"], serde_json::json!("rgb(4, 5, 6)"));
    assert_eq!(
        facts["hostColorAfter"],
        serde_json::json!("rgb(40, 50, 60)")
    );
    assert_eq!(facts["innerBg"], serde_json::json!("rgb(7, 8, 9)"));
    assert_eq!(facts["innerColor"], serde_json::json!("rgb(10, 20, 30)"));
    assert_eq!(facts["pr"]["hasWU"], serde_json::json!(true));
    assert_eq!(
        facts["pr"]["origin"],
        serde_json::json!(format!("http://127.0.0.1:{port}"))
    );
    assert_eq!(facts["pr"]["echo"], serde_json::json!("ping"));
    assert_eq!(
        facts["pr"]["clientId"],
        serde_json::json!("client-document-1")
    );
    assert_eq!(facts["sr"]["fromSource"], serde_json::json!(true));
    assert_eq!(facts["sr"]["cmd"], serde_json::json!("ping"));
}

#[tokio::test(flavor = "current_thread")]
async fn round38_link_preload_as_script_dedups_wire_fetches_and_nonblocking_async_wave() {
    let _net = net_test_guard();
    let hits = std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::<
        String,
        usize,
    >::new()));
    let hits_srv = hits.clone();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for _ in 0..32 {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let hits_conn = hits_srv.clone();
            std::thread::spawn(move || {
                use std::io::{Read, Write};
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).unwrap_or(0);
                let path = String::from_utf8_lossy(&buf[..n])
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/")
                    .to_string();
                *hits_conn.lock().unwrap().entry(path.clone()).or_insert(0) += 1;
                if path == "/slow-async.js" {
                    std::thread::sleep(std::time::Duration::from_millis(350));
                } else if path == "/lazy.js" {
                    std::thread::sleep(std::time::Duration::from_millis(80));
                }
                let (ctype, body) = match path.as_str() {
                    "/boot.js" => (
                        "application/javascript",
                        "globalThis.__log.push('boot:' + Math.round(performance.now()));\
                         const s = document.createElement('script'); s.src = '/lazy.js';\
                         document.head.appendChild(s);\
                         const l2 = document.createElement('link'); l2.rel = 'preload'; l2.as = 'script'; l2.href = '/dyn.js';\
                         document.head.appendChild(l2);\
                         const s2 = document.createElement('script'); s2.src = '/dyn.js';\
                         document.head.appendChild(s2);"
                            .to_string(),
                    ),
                    "/lazy.js" => (
                        "application/javascript",
                        "globalThis.__log.push('lazy');".to_string(),
                    ),
                    "/dyn.js" => (
                        "application/javascript",
                        "globalThis.__log.push('dyn');".to_string(),
                    ),
                    "/defer.js" => (
                        "application/javascript",
                        "globalThis.__log.push('defer');".to_string(),
                    ),
                    "/slow-async.js" => (
                        "application/javascript",
                        "globalThis.__log.push('slow-async');".to_string(),
                    ),
                    _ => (
                        "text/html",
                        "<!doctype html><html><head>\
                         <link rel=\"preload\" as=\"script\" href=\"/boot.js\">\
                         <link rel=\"preload\" as=\"script\" href=\"/lazy.js\">\
                         <script>globalThis.__log = ['inline'];</script>\
                         <script src=\"/boot.js\"></script>\
                         <script defer src=\"/defer.js\"></script>\
                         <script async src=\"/slow-async.js\"></script>\
                         </head><body></body></html>"
                            .to_string(),
                    ),
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: {ctype}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            });
        }
    });

    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/"))
        .await
        .unwrap();
    let log = p.evaluate("globalThis.__log");
    let entries: Vec<String> = log
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect();
    assert_eq!(entries[0], "inline");
    assert!(
        entries[1].starts_with("boot:"),
        "sync boot.js must run before defer/async, got {entries:?}"
    );
    let defer_pos = entries
        .iter()
        .position(|e| e == "defer")
        .expect("defer ran");
    let async_pos = entries
        .iter()
        .position(|e| e == "slow-async")
        .expect("same-site slow-async ran");
    assert!(
        defer_pos < async_pos,
        "defer script must run before slow async wave settles: {entries:?}"
    );
    assert!(
        entries.iter().any(|e| e == "lazy"),
        "preloaded lazy.js must execute: {entries:?}"
    );
    assert!(
        entries.iter().any(|e| e == "dyn"),
        "dynamically preloaded dyn.js must execute: {entries:?}"
    );

    let counts = hits.lock().unwrap();
    assert_eq!(
        counts.get("/boot.js").copied().unwrap_or(0),
        1,
        "boot.js declared as both <script src> and <link rel=preload as=script> must hit the wire once: {counts:?}"
    );
    assert_eq!(
        counts.get("/lazy.js").copied().unwrap_or(0),
        1,
        "lazy.js declared as <link rel=preload as=script> then loaded dynamically must hit the wire once: {counts:?}"
    );
    assert_eq!(
        counts.get("/dyn.js").copied().unwrap_or(0),
        1,
        "JS-inserted <link rel=preload as=script> followed by dynamic <script> must hit the wire once: {counts:?}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn round41_pre_parse_cn_geo_redirect_aborts_before_commit() {
    let mut p = test_page();
    p.set_abort_on_cn_geo_redirect(true);
    let mut headers = std::collections::HashMap::new();
    headers.insert(
        "content-type".to_string(),
        "text/html; charset=utf-8".to_string(),
    );
    let resp = diting_net::Response {
        url: Url::parse("https://www.microsoft.com/zh-cn").unwrap(),
        status: 200,
        headers,
        body: b"<html><head><script>window.__ran = 1;</script></head><body>CN</body></html>"
            .to_vec(),
        redirected_from: vec![
            Url::parse("https://microsoft.com/").unwrap(),
            Url::parse("https://www.microsoft.com/").unwrap(),
        ],
        redirect_hops: Vec::new(),
        request_headers: std::collections::HashMap::new(),
        from_cache: false,
        via_proxy: false,
    };
    p.set_prefetched_document("https://microsoft.com/".to_string(), resp);

    let err = p
        .navigate("https://microsoft.com/")
        .await
        .expect_err("CN geo-redirect must abort before parse/commit when armed");
    match err {
        PageError::CnGeoRedirect {
            requested,
            landed,
            redirect_chain,
        } => {
            assert_eq!(requested, "https://microsoft.com/");
            assert_eq!(landed, "https://www.microsoft.com/zh-cn");
            assert_eq!(
                redirect_chain,
                vec![
                    "https://microsoft.com/",
                    "https://www.microsoft.com/",
                    "https://www.microsoft.com/zh-cn",
                ]
            );
        }
        other => panic!("expected PageError::CnGeoRedirect, got {other:?}"),
    }
    assert!(
        !p.nav_progress().committed(),
        "aborted CN geo-redirect must not parse HTML or commit the localized page"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn round49_fetch_request_ids_unique_across_realms_and_total_body_cap_evicts_lru() {
    let _g = net_test_guard();
    let big_a = "A".repeat(4096);
    let big_b = "B".repeat(4096);
    let port = local_http_server(vec![
        (
            "/p1",
            200,
            format!(
                "<html><body><script>fetch('/f1').then(r => r.text());</script>{big_a}</body></html>"
            ),
        ),
        ("/f1", 200, "one".into()),
        (
            "/p2",
            200,
            format!(
                "<html><body><script>fetch('/f2').then(r => r.text());</script>{big_b}</body></html>"
            ),
        ),
        ("/f2", 200, "two".into()),
    ]);
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/p1"))
        .await
        .unwrap();
    p.sync_js_network_events();
    let f1_id = p
        .network_events
        .iter()
        .find(|e| e.url.ends_with("/f1"))
        .expect("f1 event")
        .request_id
        .clone();

    p.navigate(&format!("http://127.0.0.1:{port}/p2"))
        .await
        .unwrap();
    p.sync_js_network_events();
    let f2_id = p
        .network_events
        .iter()
        .find(|e| e.url.ends_with("/f2"))
        .expect("f2 event")
        .request_id
        .clone();
    assert_ne!(
        f1_id, f2_id,
        "script fetch request_ids must stay unique across realm rebuilds"
    );

    // Total-byte cap evicts older retained response bodies without requiring
    // entry count to reach 128.
    let saved = std::env::var_os("DITING_NETWORK_BODY_BUFFER_TOTAL_BYTES");
    // SAFETY: serialized test-only process env mutation.
    unsafe { std::env::set_var("DITING_NETWORK_BODY_BUFFER_TOTAL_BYTES", "6000") };
    let r1 = p.record_network_event_with_body(
        "http://example.test/1",
        "GET",
        "Document",
        200,
        &std::collections::HashMap::new(),
        &std::collections::HashMap::new(),
        big_a.as_bytes(),
    );
    assert!(p.get_response_body(&r1).is_some());
    let r2 = p.record_network_event_with_body(
        "http://example.test/2",
        "GET",
        "Document",
        200,
        &std::collections::HashMap::new(),
        &std::collections::HashMap::new(),
        big_b.as_bytes(),
    );
    match saved {
        Some(v) => unsafe { std::env::set_var("DITING_NETWORK_BODY_BUFFER_TOTAL_BYTES", v) },
        None => unsafe { std::env::remove_var("DITING_NETWORK_BODY_BUFFER_TOTAL_BYTES") },
    }
    assert!(
        p.get_response_body(&r1).is_none(),
        "oldest body should be evicted once total retained bytes exceed cap"
    );
    assert!(p.get_response_body(&r2).is_some());

    // navigate_blank drops retained bodies alongside the realm.
    p.navigate_blank();
    assert!(p.get_response_body(&r2).is_none());
}

#[tokio::test(flavor = "current_thread")]
async fn round38_sync_virtual_url_blocks_cross_origin_and_file_spoofing() {
    let _g = net_test_guard();
    let port = local_http_server(vec![("/app", 200, "<html><body>ok</body></html>".into())]);
    let mut p = test_page();
    let start_url = format!("http://127.0.0.1:{port}/app");
    p.navigate(&start_url).await.unwrap();

    // Hostile JS spoofing __virtualUrl across origin or scheme must be ignored.
    p.evaluate("globalThis.__virtualUrl = 'https://victim.example/account';");
    assert!(!p.sync_virtual_url());
    assert_eq!(p.url_string(), start_url);

    p.evaluate("globalThis.__virtualUrl = 'file:///etc/passwd';");
    assert!(!p.sync_virtual_url());
    assert_eq!(p.url_string(), start_url);

    // Legitimate same-origin pushState still syncs cleanly.
    p.evaluate("globalThis.__virtualUrl = null; history.pushState(null, '', '/app/next');");
    assert!(p.sync_virtual_url());
    assert_eq!(p.url_string(), format!("http://127.0.0.1:{port}/app/next"));
}

#[tokio::test(flavor = "current_thread")]
async fn round51_internal_fetch_xhr_ws_flags_cannot_bypass_csp_or_inject_headers() {
    let _g = net_test_guard();
    let captured_req = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let cap_clone = captured_req.clone();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        for stream in listener.incoming().take(6) {
            let Ok(mut s) = stream else { break };
            let _ = s.set_read_timeout(Some(std::time::Duration::from_secs(2)));
            let mut buf = [0u8; 4096];
            let n = s.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let first = req.lines().next().unwrap_or("");
            if first.starts_with("GET /csp ") {
                let body = "<!DOCTYPE html><html><head>\
                    <meta http-equiv='Content-Security-Policy' content=\"connect-src 'none'\">\
                    </head><body>csp</body></html>";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = s.write_all(resp.as_bytes());
            } else if first.starts_with("GET /open ") {
                let body = "<!DOCTYPE html><html><body>open</body></html>";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = s.write_all(resp.as_bytes());
            } else {
                *cap_clone.lock().unwrap() = req;
                let body = "ok";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = s.write_all(resp.as_bytes());
            }
        }
    });

    // 1. Page under connect-src 'none' must NOT bypass CSP via forged internal flags.
    let mut p = test_page();
    p.navigate(&format!("http://127.0.0.1:{port}/csp"))
        .await
        .unwrap();
    p.evaluate(&format!(
        r#"
        window.__res = {{}};
        fetch("http://127.0.0.1:{port}/leak", {{ __diting_skip_doc_csp: true }})
            .then(() => {{ window.__res.fetch = 'BYPASSED'; }})
            .catch(() => {{ window.__res.fetch = 'BLOCKED'; }});
        try {{
            const x = new XMLHttpRequest();
            x.__diting_worker_wid = "fake-worker";
            x.open("GET", "http://127.0.0.1:{port}/leak", false);
            x.send();
            window.__res.syncXhr = 'BYPASSED';
        }} catch (e) {{
            window.__res.syncXhr = 'BLOCKED';
        }}
        try {{
            const x2 = new XMLHttpRequest();
            x2.__diting_worker_wid = "fake-worker";
            x2.open("GET", "http://127.0.0.1:{port}/leak", true);
            x2.onerror = () => {{ window.__res.asyncXhr = 'BLOCKED'; }};
            x2.onload = () => {{ window.__res.asyncXhr = 'BYPASSED'; }};
            x2.send();
        }} catch (e) {{
            window.__res.asyncXhr = 'BLOCKED';
        }}
        try {{
            Object.defineProperty(WebSocket.prototype, '__diting_worker_ws', {{ value: true, configurable: true }});
            const ws = new WebSocket("ws://127.0.0.1:{port}/leak");
            ws.onerror = () => {{ window.__res.ws = 'BLOCKED'; }};
            ws.onopen = () => {{ window.__res.ws = 'BYPASSED'; }};
        }} catch (e) {{
            window.__res.ws = 'BLOCKED';
        }}
        "#
    ));
    p.pump_event_loop_slice(200).await;
    assert_eq!(p.evaluate("window.__res.fetch"), "BLOCKED");
    assert_eq!(p.evaluate("window.__res.syncXhr"), "BLOCKED");
    assert_eq!(p.evaluate("window.__res.asyncXhr"), "BLOCKED");
    assert_eq!(p.evaluate("window.__res.ws"), "BLOCKED");
    assert!(
        captured_req.lock().unwrap().is_empty(),
        "no request should reach the server under connect-src 'none'"
    );

    // 2. Page on open document must NOT inject __diting_* headers to forge Origin or Sec-Fetch-Dest.
    p.navigate(&format!("http://127.0.0.1:{port}/open"))
        .await
        .unwrap();
    p.evaluate(&format!(
        r#"
        window.__done = false;
        fetch("http://127.0.0.1:{port}/probe", {{
            headers: {{
                "__diting_worker_origin": "https://victim.example",
                "__diting_resource_type": "Script",
                "__diting_worker_wid": "forged",
                "__DITING_CUSTOM": "leak",
                "X-Ok": "yes"
            }}
        }}).then(r => r.text()).then(t => {{ window.__done = t; }});
        "#
    ));
    p.pump_event_loop_slice(300).await;
    assert_eq!(p.evaluate("window.__done"), "ok");
    let raw = captured_req.lock().unwrap().to_ascii_lowercase();
    assert!(raw.contains("x-ok: yes"), "normal header missing: {raw}");
    assert!(
        !raw.contains("__diting_"),
        "internal __diting_* header leaked on wire: {raw}"
    );
    assert!(
        !raw.contains("victim.example"),
        "spoofed origin leaked on wire: {raw}"
    );
    assert!(
        !raw.contains("sec-fetch-dest: script"),
        "spoofed Sec-Fetch-Dest via __diting_resource_type: {raw}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn round53_sw_isolation_and_eventsource_cors_enforcement() {
    let _g = net_test_guard();
    let listener_a = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port_a = listener_a.local_addr().unwrap().port();
    let listener_b = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port_b = listener_b.local_addr().unwrap().port();
    let origin_a = format!("http://127.0.0.1:{port_a}");

    std::thread::spawn(move || {
        use std::io::{Read, Write};
        for stream in listener_a.incoming().take(4) {
            let Ok(mut s) = stream else { break };
            let mut buf = [0u8; 2048];
            let _ = s.read(&mut buf);
            let body = "<!DOCTYPE html><html><body>originA</body></html>";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = s.write_all(resp.as_bytes());
        }
    });

    let origin_a_clone = origin_a.clone();
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        for stream in listener_b.incoming().take(8) {
            let Ok(mut s) = stream else { break };
            let _ = s.set_read_timeout(Some(std::time::Duration::from_secs(2)));
            let mut buf = [0u8; 4096];
            let n = s.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let first = req.lines().next().unwrap_or("");
            if first.starts_with("GET /victim ") {
                let body = "<!DOCTYPE html><html><body>victim</body></html>";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = s.write_all(resp.as_bytes());
            } else if first.starts_with("GET /sw.js ") {
                let body = "/* victim-secret-sw */\nself.addEventListener('fetch', () => {});";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/javascript\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = s.write_all(resp.as_bytes());
            } else if first.starts_with("GET /sse-no-cors ") {
                let body = "data: secret-data\n\n";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = s.write_all(resp.as_bytes());
            } else if first.starts_with("GET /sse-star ") {
                let body = "data: star-secret\n\n";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nAccess-Control-Allow-Origin: *\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = s.write_all(resp.as_bytes());
            } else if first.starts_with("GET /sse-ok ") {
                let body = "data: allowed-event\n\n";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nAccess-Control-Allow-Origin: {origin_a_clone}\r\nAccess-Control-Allow-Credentials: true\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = s.write_all(resp.as_bytes());
            }
        }
    });

    // 1. Register a legitimate ServiceWorker on origin B via standard Web API
    //    (and verify untrusted page JS cannot reach internal `_OPS`).
    let mut p = test_page();
    let victim_scope = format!("http://127.0.0.1:{port_b}/");
    let victim_script = format!("http://127.0.0.1:{port_b}/sw.js");
    p.navigate(&format!("http://127.0.0.1:{port_b}/victim"))
        .await
        .unwrap();
    assert_eq!(p.evaluate("typeof globalThis._OPS"), "undefined");
    p.evaluate(
        "window.__swReg = 'pending'; \
         navigator.serviceWorker.register('/sw.js').then(\
             r => { window.__swReg = r.scope; }, \
             e => { window.__swReg = 'ERR:' + e; }\
         );",
    );
    p.pump_event_loop_slice(250).await;
    assert_eq!(
        p.evaluate("window.__swReg"),
        victim_scope,
        "same-origin SW registration must succeed on origin B"
    );
    p.evaluate(
        "window.__swList = null; \
         navigator.serviceWorker.getRegistrations().then(rs => { window.__swList = rs.map(r => r.scope); });",
    );
    p.pump_event_loop_slice(100).await;
    assert_eq!(
        p.evaluate("window.__swList"),
        serde_json::json!([victim_scope]),
        "same-origin SW must be visible on origin B"
    );

    // 2. Navigate to cross-origin A: must NOT see, overwrite, or delete origin B's SW.
    p.navigate(&format!("http://127.0.0.1:{port_a}/attacker"))
        .await
        .unwrap();
    p.evaluate(
        "window.__swListA = null; \
         navigator.serviceWorker.getRegistrations().then(rs => { window.__swListA = rs.map(r => r.scope); });",
    );
    p.evaluate(&format!(
        "window.__swCrossReg = 'pending'; \
         navigator.serviceWorker.register({victim_script:?}, {{ scope: {victim_scope:?} }}).then(\
             () => {{ window.__swCrossReg = 'ALLOWED'; }}, \
             e => {{ window.__swCrossReg = e.name || 'ERR'; }}\
         );"
    ));
    p.pump_event_loop_slice(150).await;
    assert_eq!(
        p.evaluate("window.__swListA"),
        serde_json::json!([]),
        "cross-origin A must not read origin B's SW registrations"
    );
    assert_eq!(
        p.evaluate("window.__swCrossReg"),
        "SecurityError",
        "cross-origin A must not register/overwrite origin B's SW"
    );

    // 3. Cross-origin EventSource CORS enforcement from origin A -> origin B.
    p.evaluate(&format!(
        r#"
        window.__sse = {{ noCors: 'pending', starCred: 'pending', okCred: 'pending' }};
        const es1 = new EventSource("http://127.0.0.1:{port_b}/sse-no-cors");
        es1.onmessage = e => {{ window.__sse.noCors = 'LEAK:' + e.data; es1.close(); }};
        es1.onerror = () => {{ if (window.__sse.noCors === 'pending') window.__sse.noCors = 'BLOCKED'; es1.close(); }};

        const es2 = new EventSource("http://127.0.0.1:{port_b}/sse-star", {{ withCredentials: true }});
        es2.onmessage = e => {{ window.__sse.starCred = 'LEAK:' + e.data; es2.close(); }};
        es2.onerror = () => {{ if (window.__sse.starCred === 'pending') window.__sse.starCred = 'BLOCKED'; es2.close(); }};

        const es3 = new EventSource("http://127.0.0.1:{port_b}/sse-ok", {{ withCredentials: true }});
        es3.onmessage = e => {{ window.__sse.okCred = 'OK:' + e.data; es3.close(); }};
        es3.onerror = () => {{ if (window.__sse.okCred === 'pending') window.__sse.okCred = 'ERR'; es3.close(); }};
        "#
    ));
    p.pump_event_loop_slice(350).await;
    assert_eq!(p.evaluate("window.__sse.noCors"), "BLOCKED");
    assert_eq!(p.evaluate("window.__sse.starCred"), "BLOCKED");
    assert_eq!(p.evaluate("window.__sse.okCred"), "OK:allowed-event");

    // 4. Return to origin B: original SW must remain intact and unpoisoned.
    p.navigate(&format!("http://127.0.0.1:{port_b}/victim"))
        .await
        .unwrap();
    p.evaluate(
        "window.__swListB = null; \
         navigator.serviceWorker.getRegistrations().then(rs => { window.__swListB = rs.map(r => r.scope); });",
    );
    p.pump_event_loop_slice(100).await;
    assert_eq!(
        p.evaluate("window.__swListB"),
        serde_json::json!([victim_scope])
    );
}

#[tokio::test(flavor = "current_thread")]
async fn spa_hydration_skeleton_aria_busy_swap_settles_and_static_exits_fast() {
    // 1. Static page with zero pending fetches/timers settles immediately
    //    (even if static markup carries a stale aria-busy="true").
    let mut static_page = test_page();
    static_page
        .navigate("data:text/html,<!doctype html><html><body><main aria-busy='true'><p>Static Content</p></main></body></html>")
        .await
        .unwrap();
    let t0 = std::time::Instant::now();
    static_page.wait_dom_stable(0, 5_000).await;
    let static_elapsed = t0.elapsed();
    assert!(
        static_elapsed < std::time::Duration::from_millis(250),
        "static page with zero pending work must settle immediately, took {static_elapsed:?}"
    );

    // 2. SPA with aria-busy="true" skeleton swapped out after async microtask/timer chain
    //    must settle to the hydrated final content (never stopping on "Loading...").
    let mut spa = test_page();
    spa.navigate("about:blank").await.unwrap();
    spa.evaluate(concat!(
        "document.body.innerHTML = '<main id=\"app\" aria-busy=\"true\">",
        "<div class=\"skeleton\">Loading dashboard analytics cards and recent metrics...</div>",
        "</main>';",
        "setTimeout(() => {",
        "  Promise.resolve().then(() => {",
        "    setTimeout(() => {",
        "      const app = document.getElementById('app');",
        "      app.removeAttribute('aria-busy');",
        "      app.innerHTML = '<h1>Quarterly Report</h1><p>Net Revenue: $4.2M</p>';",
        "    }, 180);",
        "  });",
        "}, 120);"
    ));
    spa.wait_dom_stable(0, 6_000).await;
    let md = spa.export_rendered_markdown(None);
    assert!(
        md.contains("Quarterly Report") && md.contains("$4.2M"),
        "expected hydrated SPA content after skeleton swap, got:\n{md}"
    );
    assert!(
        !md.contains("Loading dashboard"),
        "skeleton placeholder must be replaced before settle finishes:\n{md}"
    );

    // 3. Same skeleton-swap contract under settle_content_stable (wait_until: "done").
    let mut spa2 = test_page();
    spa2.navigate("about:blank").await.unwrap();
    spa2.evaluate(concat!(
        "document.body.innerHTML = '<section id=\"feed\" aria-busy=\"true\">Loading feed...</section>';",
        "setTimeout(() => {",
        "  const f = document.getElementById('feed');",
        "  f.setAttribute('aria-busy', 'false');",
        "  f.innerHTML = '<article><h2>Live Feed Ready</h2></article>';",
        "}, 150);"
    ));
    spa2.settle_content_stable(0, 5_000).await;
    let md2 = spa2.export_rendered_markdown(None);
    assert!(
        md2.contains("Live Feed Ready") && !md2.contains("Loading feed"),
        "settle_content_stable must wait out aria-busy skeleton swap, got:\n{md2}"
    );
}

#[cfg(feature = "screenshot")]
#[tokio::test(flavor = "current_thread")]
async fn markdown_shadow_dom_slot_same_origin_iframe_live_forms_and_inert_filtering() {
    let html = concat!(
        "<!doctype html><html><head><style>",
        ".disp-none { display: none; }",
        ".vis-hide { visibility: hidden; }",
        ".vis-show { visibility: visible; }",
        "</style></head><body>",
        "<main>",
        "<x-card><span slot='heading'>Slotted Title</span></x-card>",
        "<iframe srcdoc='<!doctype html><html><body><p>Iframe Article Body</p><a href=\"/docs\">Frame Docs</a></body></html>'></iframe>",
        "<form>",
        "<input id='user' type='text' value='stale-user'>",
        "<input id='pw' type='password' value='s3cr3t-init'>",
        "<input id='agree' type='checkbox'>",
        "<textarea id='bio'>stale-bio</textarea>",
        "<select id='tier'><option value='free'>Free Tier</option><option value='pro'>Pro Tier</option></select>",
        "</form>",
        "<div inert><p>Inert Trap Text</p></div>",
        "<dialog><p>Closed Dialog Trap</p></dialog>",
        "<div role='dialog' aria-hidden='true'><p>Hidden Modal Trap</p></div>",
        "<div class='disp-none'><p>Display None Trap</p></div>",
        "<div class='vis-hide'>Hidden Parent Text <span class='vis-show'>Visible Descendant Text</span></div>",
        "</main>",
        "<script>",
        "const card = document.querySelector('x-card');",
        "const sr = card.attachShadow({ mode: 'open' });",
        "sr.innerHTML = '<h2><slot name=\"heading\"></slot></h2><p>Shadow Inner Copy</p>';",
        "document.getElementById('user').value = 'alice-live';",
        "document.getElementById('pw').value = 'top-secret-password';",
        "document.getElementById('agree').checked = true;",
        "document.getElementById('bio').value = 'live bio notes';",
        "document.getElementById('tier').selectedIndex = 1;",
        "</script>",
        "</body></html>"
    );

    let mut page = test_page();
    page.navigate(&format!("data:text/html,{html}"))
        .await
        .unwrap();
    let md = page.export_rendered_markdown(None);

    // Shadow DOM + <slot> + same-origin <iframe> content appear cleanly.
    assert!(
        md.contains("Slotted Title"),
        "slotted content missing: {md}"
    );
    assert!(
        md.contains("Shadow Inner Copy"),
        "shadow DOM copy missing: {md}"
    );
    assert!(
        md.contains("Iframe Article Body") && md.contains("Frame Docs"),
        "same-origin iframe content missing: {md}"
    );

    // Live JS-mutated form controls appear, and password is redacted.
    assert!(
        md.contains("alice-live") && !md.contains("stale-user"),
        "live input.value must win over stale attribute: {md}"
    );
    assert!(
        !md.contains("top-secret-password") && !md.contains("s3cr3t-init"),
        "password input value must never leak into Markdown: {md}"
    );
    assert!(
        md.contains("☑"),
        "live checkbox.checked must render ☑: {md}"
    );
    assert!(
        md.contains("live bio notes") && !md.contains("stale-bio"),
        "live textarea.value must win: {md}"
    );
    assert!(
        md.contains("☑ Pro Tier") && !md.contains("☑ Free Tier"),
        "live select.selectedIndex must mark selected option label: {md}"
    );

    // Visibility & inert filtering: hidden/inert/closed-dialog traps suppressed;
    // visibility:visible child inside visibility:hidden parent preserved.
    assert!(
        !md.contains("Inert Trap Text"),
        "inert subtree leaked: {md}"
    );
    assert!(
        !md.contains("Closed Dialog Trap"),
        "closed <dialog> leaked: {md}"
    );
    assert!(
        !md.contains("Hidden Modal Trap"),
        "aria-hidden dialog leaked: {md}"
    );
    assert!(
        !md.contains("Display None Trap"),
        "display:none text leaked: {md}"
    );
    assert!(
        !md.contains("Hidden Parent Text"),
        "visibility:hidden parent text leaked: {md}"
    );
    assert!(
        md.contains("Visible Descendant Text"),
        "visibility:visible descendant must be preserved: {md}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn cross_origin_navigation_resets_response_body_bytes_counter() {
    let _guard = net_test_guard();
    let big_body = format!("<html><body><p>{}</p></body></html>", "A".repeat(450_000));

    async fn serve_once(body: String) -> u16 {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = [0u8; 2048];
                let _ = sock.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });
        port
    }

    let mut page = test_page();
    let mut ports = Vec::new();
    for _ in 0..6 {
        ports.push(serve_once(big_body.clone()).await);
    }

    // 6 × ~450 KiB = ~2.7 MiB across distinct origins (> 2 MiB MAX_RESPONSE_BODY_BYTES).
    // Because each cross-origin navigation must reset `response_body_bytes = 0`,
    // the 6th origin's document body must still be captured instead of silently dropped.
    for (idx, port) in ports.into_iter().enumerate() {
        let url = format!("http://127.0.0.1:{port}/page{idx}");
        page.navigate(&url).await.unwrap();
        assert!(
            page.response_body_bytes <= 500_000,
            "nav #{idx}: response_body_bytes leaked across cross-origin nav: {}",
            page.response_body_bytes
        );
        assert_eq!(
            page.response_bodies.len(),
            1,
            "nav #{idx}: document response body should be captured after cross-origin reset"
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn pipelined_css_imports_overlap_slow_sibling_and_preserve_cascade_order() {
    let _guard = net_test_guard();
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let import_started_before_slow_done =
        std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let slow_done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag_in = import_started_before_slow_done.clone();
    let slow_in = slow_done.clone();

    tokio::spawn(async move {
        for _ in 0..5 {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let flag = flag_in.clone();
            let slow = slow_in.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first = req.lines().next().unwrap_or("");
                let (ct, body) = if first.starts_with("GET /index.html ") {
                    (
                        "text/html; charset=utf-8",
                        "<!doctype html><html><head>\
                         <link rel='stylesheet' href='/fast.css'>\
                         <link rel='stylesheet' href='/slow.css'>\
                         <style>@import '/inline-imp.css';</style>\
                         </head><body><div id='t'>hi</div></body></html>"
                            .to_string(),
                    )
                } else if first.starts_with("GET /fast.css ") {
                    (
                        "text/css; charset=utf-8",
                        "@import '/fast-imp.css'; #t { width: 111px; }".to_string(),
                    )
                } else if first.starts_with("GET /fast-imp.css ") {
                    if !slow.load(std::sync::atomic::Ordering::Acquire) {
                        flag.store(true, std::sync::atomic::Ordering::Release);
                    }
                    (
                        "text/css; charset=utf-8",
                        "#t { padding-left: 17px; }".to_string(),
                    )
                } else if first.starts_with("GET /slow.css ") {
                    tokio::time::sleep(tokio::time::Duration::from_millis(220)).await;
                    slow.store(true, std::sync::atomic::Ordering::Release);
                    (
                        "text/css; charset=utf-8",
                        "#t { width: 222px; }".to_string(),
                    )
                } else if first.starts_with("GET /inline-imp.css ") {
                    if !slow.load(std::sync::atomic::Ordering::Acquire) {
                        flag.store(true, std::sync::atomic::Ordering::Release);
                    }
                    (
                        "text/css; charset=utf-8",
                        "#t { height: 77px; }".to_string(),
                    )
                } else {
                    ("text/plain", "not found".to_string())
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });

    let mut page = test_page();
    page.navigate(&format!("http://127.0.0.1:{port}/index.html"))
        .await
        .unwrap();

    assert!(
        import_started_before_slow_done.load(std::sync::atomic::Ordering::Acquire),
        "fast sheet / inline <style> @import must begin before slow sibling stylesheet finishes"
    );
    let cs = page.evaluate(
        "(() => { const s = getComputedStyle(document.getElementById('t')); return s.width + '|' + s.paddingLeft + '|' + s.height; })()",
    );
    assert_eq!(
        cs.as_str(),
        Some("222px|17px|77px"),
        "cascade order across fast.css -> slow.css -> inline @import must be preserved: {cs}"
    );
}

#[test]
fn default_script_deadline_scales_adaptively_with_nav_budget() {
    use super::scripts::default_script_deadline_ms;
    assert_eq!(default_script_deadline_ms(5_000), 6_000);
    assert_eq!(default_script_deadline_ms(15_000), 6_000);
    assert_eq!(default_script_deadline_ms(30_000), 12_000);
    assert_eq!(default_script_deadline_ms(42_000), 14_000);
    assert_eq!(default_script_deadline_ms(90_000), 14_000);
}

#[tokio::test]
async fn disable_css_skips_parser_and_dynamic_stylesheets_and_dcl_honors_explicit_wait() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let css_hits = Arc::new(AtomicUsize::new(0));
    let css_hits_srv = css_hits.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let hits = css_hits_srv.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                if path.ends_with(".css") {
                    hits.fetch_add(1, Ordering::SeqCst);
                }
                let (ct, body) = match path {
                    "/index.html" => (
                        "text/html",
                        r#"<!doctype html><html><head>
                            <link rel="stylesheet" href="/parser.css">
                            <style>@import url('/imported.css');</style>
                        </head><body>
                            <div id="out">init</div>
                            <script>
                                const l = document.createElement('link');
                                l.rel = 'stylesheet';
                                l.href = '/dynamic.css';
                                l.onload = () => { document.getElementById('out').dataset.sheet = 'loaded'; };
                                document.head.appendChild(l);
                                setTimeout(() => { document.getElementById('out').textContent = 'delayed-ok'; }, 180);
                            </script>
                        </body></html>"#,
                    ),
                    _ => ("text/css", "body { color: red; }"),
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });

    let mut page = test_page();
    page.set_disable_css(true);
    page.navigate_with_wait(
        &format!("http://127.0.0.1:{port}/index.html"),
        crate::lifecycle::WaitUntil::DomContentLoaded,
    )
    .await
    .unwrap();
    page.settle_for_wait_until(
        crate::lifecycle::WaitUntil::DomContentLoaded,
        Some(400),
        2_000,
    )
    .await;

    assert_eq!(
        css_hits.load(Ordering::SeqCst),
        0,
        "disable_css must skip parser, @import, and dynamic stylesheet fetches"
    );
    let result = page.evaluate(
        "document.getElementById('out').textContent + '|' + document.getElementById('out').dataset.sheet",
    );
    assert_eq!(
        result.as_str(),
        Some("delayed-ok|loaded"),
        "dynamic stylesheet must still fire load and DCL wait_ms must settle delayed timers: {result}"
    );
    server.abort();
}

#[tokio::test]
async fn cross_origin_no_cors_img_omits_origin_persists_cookies_and_records_image_type() {
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::sync::Mutex;

    // Minimal valid 1x1 transparent PNG.
    const PNG_1X1: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F,
        0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];

    // Cross-origin image server (different port = different origin, same site).
    let captured_reqs: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let cap_srv = captured_reqs.clone();
    let img_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let img_port = img_listener.local_addr().unwrap().port();
    let img_srv = tokio::spawn(async move {
        while let Ok((mut sock, _)) = img_listener.accept().await {
            let cap = cap_srv.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let raw = String::from_utf8_lossy(&buf[..n]).to_string();
                let path = raw
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/")
                    .to_string();
                let lower = raw.to_ascii_lowercase();
                let has_origin = lower.lines().any(|l| l.starts_with("origin:"));
                cap.lock().await.push((path.clone(), lower));
                let head = if path.starts_with("/show") {
                    if has_origin {
                        // Mimic JD qr.m.jd.com CORS branch: drops QRCodeKey & wlfstk_smdl.
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nAccess-Control-Allow-Origin: *\r\nSet-Cookie: guid=1; Path=/\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            PNG_1X1.len()
                        )
                    } else {
                        // Standard no-cors image response: sets QRCodeKey + wlfstk_smdl.
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nSet-Cookie: guid=1; Path=/\r\nSet-Cookie: QRCodeKey=AAEA_OK; HttpOnly; Path=/\r\nSet-Cookie: wlfstk_smdl=TOKEN_OK; Path=/\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            PNG_1X1.len()
                        )
                    }
                } else {
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nAccess-Control-Allow-Origin: *\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        PNG_1X1.len()
                    )
                };
                let _ = sock.write_all(head.as_bytes()).await;
                let _ = sock.write_all(PNG_1X1).await;
            });
        }
    });

    // Main login page server.
    let page_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let page_port = page_listener.local_addr().unwrap().port();
    let page_html = format!(
        r#"<!doctype html><html><body>
        <script>
            window.__done = 0;
            const qr = document.createElement('img');
            qr.id = 'passport-main-qrcode-img';
            qr.onload = () => {{ window.__done += 1; }};
            qr.src = 'http://127.0.0.1:{img_port}/show?appid=133&size=147';
            document.body.appendChild(qr);

            const corsImg = document.createElement('img');
            corsImg.crossOrigin = 'anonymous';
            corsImg.onload = () => {{ window.__done += 10; }};
            corsImg.src = 'http://127.0.0.1:{img_port}/cors-img';
            document.body.appendChild(corsImg);
        </script>
        </body></html>"#
    );
    let page_srv = tokio::spawn(async move {
        while let Ok((mut sock, _)) = page_listener.accept().await {
            let body = page_html.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let _ = sock.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });

    let mut page = test_page();
    page.navigate(&format!("http://127.0.0.1:{page_port}/login"))
        .await
        .unwrap();
    for _ in 0..30 {
        page.pump_event_loop_slice(30).await;
        if page.evaluate("window.__done").as_f64() == Some(11.0) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    page.sync_js_network_events();

    let done_val = page.evaluate("window.__done");
    assert_eq!(
        done_val.as_f64(),
        Some(11.0),
        "both no-cors and cors cross-origin <img> loads must succeed (got {done_val:?})"
    );

    let reqs = captured_reqs.lock().await;
    let (_, show_req) = reqs
        .iter()
        .find(|(p, _)| p.starts_with("/show"))
        .expect("no-cors /show request must hit image server");
    assert!(
        !show_req.lines().any(|l| l.starts_with("origin:")),
        "cross-origin no-cors <img> must NOT send Origin header: {show_req}"
    );
    assert!(
        show_req.contains("sec-fetch-mode: no-cors"),
        "expected sec-fetch-mode: no-cors: {show_req}"
    );
    assert!(
        show_req.contains("sec-fetch-dest: image"),
        "expected sec-fetch-dest: image: {show_req}"
    );
    assert!(
        show_req
            .lines()
            .any(|l| l.starts_with("accept:") && l.contains("image/")),
        "expected image Accept header: {show_req}"
    );

    let (_, cors_req) = reqs
        .iter()
        .find(|(p, _)| p.starts_with("/cors-img"))
        .expect("cors /cors-img request must hit image server");
    assert!(
        cors_req.lines().any(|l| l.starts_with("origin:")),
        "cross-origin <img crossorigin=anonymous> MUST send Origin header: {cors_req}"
    );
    assert!(
        cors_req.contains("sec-fetch-mode: cors"),
        "expected sec-fetch-mode: cors: {cors_req}"
    );

    let jar_url = url::Url::parse(&format!("http://127.0.0.1:{img_port}/check")).unwrap();
    let cookie_hdr = page.http_client.cookie_jar.get_cookie_header(&jar_url);
    assert!(
        cookie_hdr.contains("QRCodeKey=AAEA_OK") && cookie_hdr.contains("wlfstk_smdl=TOKEN_OK"),
        "no-cors <img> Set-Cookie headers must land in jar: {cookie_hdr}"
    );

    let show_ev = page
        .network_events
        .iter()
        .find(|e| e.url.contains("/show?appid=133"))
        .expect("network_events must record /show request");
    assert_eq!(
        show_ev.resource_type, "Image",
        "no-cors <img> request must be classified as Image, not Fetch"
    );

    page_srv.abort();
    img_srv.abort();
}

#[cfg(feature = "screenshot")]
#[tokio::test(flavor = "current_thread")]
async fn cross_origin_iframe_renders_fetched_img_bitmap_not_grey_placeholder() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let _g = net_test_guard();
    // Valid 1x1 solid bright-red (#eb1919) PNG encoded inline.
    const RED_PNG: &[u8] = &[
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 2,
        0, 0, 0, 144, 119, 83, 222, 0, 0, 0, 12, 73, 68, 65, 84, 120, 156, 99, 120, 45, 41, 9, 0,
        3, 16, 1, 30, 56, 130, 246, 148, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
    ];
    let red_png = Arc::new(RED_PNG.to_vec());

    // Origin B (iframe host): serves `/frame.html` with relative `<img src="/red.png">`
    // and serves `/red.png` as binary image/png.
    let listener_b = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port_b = listener_b.local_addr().unwrap().port();
    let red_png_b = Arc::clone(&red_png);
    let srv_b = tokio::spawn(async move {
        for _ in 0..8 {
            let Ok((mut s, _)) = listener_b.accept().await else {
                break;
            };
            let png = Arc::clone(&red_png_b);
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                if path.starts_with("/red.png") {
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        png.len()
                    );
                    let _ = s.write_all(hdr.as_bytes()).await;
                    let _ = s.write_all(&png).await;
                } else {
                    let body = r#"<!doctype html><html><body style="margin:0;background:#ffffff"><img src="/red.png" width="64" height="64" style="display:block"></body></html>"#;
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = s.write_all(hdr.as_bytes()).await;
                    let _ = s.write_all(body.as_bytes()).await;
                }
            });
        }
    });

    // Origin A (top host on a distinct port -> genuine cross-origin iframe).
    let port_a = local_http_server_typed(vec![(
        "/",
        200,
        "text/html",
        format!(
            r#"<!doctype html><html><body style="margin:0;width:240px;height:240px;background:#ffffff"><iframe id="xo" src="http://127.0.0.1:{port_b}/frame.html" style="position:absolute;left:20px;top:20px;width:120px;height:120px;border:0"></iframe></body></html>"#
        ),
    )]);

    let mut page = test_page();
    page.set_viewport_override(240.0, 240.0, false, Some(1.0));
    page.navigate(&format!("http://127.0.0.1:{port_a}/"))
        .await
        .expect("navigate origin A");

    // Verify genuine cross-origin isolation (`contentDocument === null`).
    assert_eq!(
        page.evaluate("document.getElementById('xo').contentDocument === null"),
        serde_json::json!(true)
    );

    let frame = page
        .capture_rgba(crate::page::CaptureRgbaRequest {
            width: Some(240),
            height: Some(240),
            scale: 1.0,
            full_page: false,
            selector: None,
            selector_all: false,
            clip: None,
        })
        .await
        .expect("capture_rgba");
    // Sample center of `<img src="/red.png">` inside the iframe at (20+32, 20+32) = (52, 52).
    let idx = (52usize * frame.width as usize + 52usize) * 4;
    let px = &frame.rgba[idx..idx + 4];
    assert!(
        px[0] > 210 && px[1] < 50 && px[2] < 50,
        "cross-origin iframe <img> must paint real red bitmap (not grey placeholder), got {px:?}"
    );
    srv_b.abort();
}

#[tokio::test(flavor = "current_thread")]
async fn accept_language_nul_does_not_panic_and_two_pages_keep_independent_intl_locales() {
    let _g = net_test_guard();
    let port = local_http_server(vec![
        ("/a", 200, "<html><body>page-a</body></html>".into()),
        ("/b", 200, "<html><body>page-b</body></html>".into()),
    ]);
    let url_a = format!("http://127.0.0.1:{port}/a");
    let url_b = format!("http://127.0.0.1:{port}/b");

    let mut page_fr = test_page();
    let mut page_ja = test_page();

    // Embedded NUL in `acceptLanguage` must be sanitized and never panic on navigation.
    page_fr
        .set_user_agent_override("", Some("fr-FR\0,fr;q=0.9"), None)
        .await;
    page_fr
        .navigate(&url_a)
        .await
        .expect("navigation with NUL-sanitized acceptLanguage must succeed");

    // Second page navigates with a distinct locale; `init_js` must bind per-realm
    // without clobbering `page_fr`'s Intl default locale via process-global ICU mutation.
    page_ja
        .set_user_agent_override("", Some("ja-JP,ja;q=0.9"), None)
        .await;
    page_ja
        .navigate(&url_b)
        .await
        .expect("second page navigation must succeed");

    assert_eq!(
        page_fr.evaluate("navigator.language"),
        serde_json::json!("fr-FR")
    );
    assert_eq!(
        page_fr.evaluate("Intl.DateTimeFormat().resolvedOptions().locale"),
        serde_json::json!("fr-FR")
    );
    assert_eq!(
        page_ja.evaluate("navigator.language"),
        serde_json::json!("ja-JP")
    );
    assert_eq!(
        page_ja.evaluate("Intl.DateTimeFormat().resolvedOptions().locale"),
        serde_json::json!("ja-JP")
    );

    // Rebuilding `page_ja`'s realm (top of this thread's V8 isolate stack)
    // must keep both pages' per-realm Intl locales intact and independent.
    page_ja.navigate(&url_a).await.unwrap();
    assert_eq!(
        page_fr.evaluate("Intl.DateTimeFormat().resolvedOptions().locale"),
        serde_json::json!("fr-FR")
    );
    assert_eq!(
        page_ja.evaluate("Intl.DateTimeFormat().resolvedOptions().locale"),
        serde_json::json!("ja-JP")
    );

    // Drop `page_ja` before rebuilding `page_fr` to preserve V8's per-thread
    // LIFO `OwnedIsolate` drop order, then verify pure-NUL `acceptLanguage`
    // falls back safely without panicking.
    drop(page_ja);
    page_fr.set_user_agent_override("", Some("\0"), None).await;
    page_fr
        .navigate(&url_a)
        .await
        .expect("pure-NUL acceptLanguage must not panic");
}

#[cfg(feature = "screenshot")]
#[tokio::test(flavor = "current_thread")]
async fn p1_36_scrolled_page_resized_and_selector_all_captures_keep_iframe_aligned() {
    let _g = net_test_guard();
    let port_b = local_http_server_typed(vec![(
        "/frame.html",
        200,
        "text/html",
        r#"<!doctype html><html><body style="margin:0;background:#ff0000"></body></html>"#.into(),
    )]);
    let port_a = local_http_server_typed(vec![(
        "/",
        200,
        "text/html",
        format!(
            r#"<!doctype html><html><body style="margin:0;width:240px;height:1200px;background:#ffffff">
            <div id="marker" style="position:absolute;left:10px;top:10px;width:40px;height:20px;background:#00ff00"></div>
            <iframe id="ifr" src="http://127.0.0.1:{port_b}/frame.html" style="position:absolute;left:20px;top:100px;width:100px;height:100px;border:0"></iframe>
            </body></html>"#
        ),
    )]);

    let mut page = test_page();
    page.set_viewport_override(240.0, 240.0, false, Some(1.0));
    page.navigate(&format!("http://127.0.0.1:{port_a}/"))
        .await
        .expect("navigate origin A");

    // Scroll well past the iframe (y=100..200) so subtracting live scrollY would shift it off-screen.
    page.evaluate("window.scrollTo(0, 400)");
    assert_eq!(page.evaluate("window.scrollY").as_f64(), Some(400.0));

    // 1. Capture with explicit width/height (`resized == true`): base capture zeros scroll to (0, 0),
    // so iframe at document (20, 100) must composite at (70, 150) — NOT shifted by -400.
    let resized_frame = page
        .capture_rgba(crate::page::CaptureRgbaRequest {
            width: Some(240),
            height: Some(240),
            scale: 1.0,
            full_page: false,
            selector: None,
            selector_all: false,
            clip: None,
        })
        .await
        .expect("resized capture_rgba");
    let idx = (150usize * resized_frame.width as usize + 70usize) * 4;
    let px = &resized_frame.rgba[idx..idx + 4];
    assert!(
        px[0] > 210 && px[1] < 50 && px[2] < 50,
        "resized capture on scrolled page must composite iframe at document (70,150), got {px:?}"
    );

    // 2. Capture with `selector_all: true` (no width/height resize): base capture also zeros scroll,
    // so iframe must still composite at document (70, 150).
    let sel_all_frame = page
        .capture_rgba(crate::page::CaptureRgbaRequest {
            width: None,
            height: None,
            scale: 1.0,
            full_page: false,
            selector: Some("#marker"),
            selector_all: true,
            clip: None,
        })
        .await
        .expect("selector_all capture_rgba");
    let idx2 = (150usize * sel_all_frame.width as usize + 70usize) * 4;
    let px2 = &sel_all_frame.rgba[idx2..idx2 + 4];
    assert!(
        px2[0] > 210 && px2[1] < 50 && px2[2] < 50,
        "selector_all capture on scrolled page must composite iframe at document (70,150), got {px2:?}"
    );
}

#[cfg(feature = "screenshot")]
#[tokio::test(flavor = "current_thread")]
async fn p2_9_cross_origin_iframe_img_prefetch_sends_iframe_referer() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let _g = net_test_guard();
    const RED_PNG: &[u8] = &[
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 2,
        0, 0, 0, 144, 119, 83, 222, 0, 0, 0, 12, 73, 68, 65, 84, 120, 156, 99, 120, 45, 41, 9, 0,
        3, 16, 1, 30, 56, 130, 246, 148, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
    ];
    let red_png = Arc::new(RED_PNG.to_vec());
    let seen_img_referer = Arc::new(std::sync::Mutex::new(None::<String>));

    // Origin B (CAPTCHA-style CDN): rejects `/puzzle.png` with 403 unless `Referer`
    // matches Origin B's iframe document URL (`http://127.0.0.1:{port_b}/widget.html`).
    let listener_b = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port_b = listener_b.local_addr().unwrap().port();
    let expected_ref = format!("http://127.0.0.1:{port_b}/widget.html");
    let red_png_b = Arc::clone(&red_png);
    let seen_ref_b = Arc::clone(&seen_img_referer);
    let expected_ref_srv = expected_ref.clone();
    let srv_b = tokio::spawn(async move {
        for _ in 0..8 {
            let Ok((mut s, _)) = listener_b.accept().await else {
                break;
            };
            let png = Arc::clone(&red_png_b);
            let seen_ref = Arc::clone(&seen_ref_b);
            let exp_ref = expected_ref_srv.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                if path.starts_with("/puzzle.png") {
                    let referer = req.lines().find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.eq_ignore_ascii_case("referer")
                            .then(|| v.trim().to_string())
                    });
                    *seen_ref.lock().unwrap() = referer.clone();
                    if referer.as_deref() == Some(exp_ref.as_str()) {
                        let hdr = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            png.len()
                        );
                        let _ = s.write_all(hdr.as_bytes()).await;
                        let _ = s.write_all(&png).await;
                    } else {
                        let _ = s
                            .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                            .await;
                    }
                } else {
                    let body = r#"<!doctype html><html><body style="margin:0;background:#ffffff"><img src="/puzzle.png" width="64" height="64" style="display:block"></body></html>"#;
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = s.write_all(hdr.as_bytes()).await;
                    let _ = s.write_all(body.as_bytes()).await;
                }
            });
        }
    });

    let port_a = local_http_server_typed(vec![(
        "/",
        200,
        "text/html",
        format!(
            r#"<!doctype html><html><body style="margin:0;width:240px;height:240px;background:#ffffff"><iframe id="xo" src="http://127.0.0.1:{port_b}/widget.html" style="position:absolute;left:20px;top:20px;width:120px;height:120px;border:0"></iframe></body></html>"#
        ),
    )]);

    let mut page = test_page();
    page.set_viewport_override(240.0, 240.0, false, Some(1.0));
    page.navigate(&format!("http://127.0.0.1:{port_a}/"))
        .await
        .expect("navigate origin A");

    let frame = page
        .capture_rgba(crate::page::CaptureRgbaRequest {
            width: Some(240),
            height: Some(240),
            scale: 1.0,
            full_page: false,
            selector: None,
            selector_all: false,
            clip: None,
        })
        .await
        .expect("capture_rgba");
    assert_eq!(
        seen_img_referer.lock().unwrap().as_deref(),
        Some(expected_ref.as_str()),
        "cross-origin iframe <img> prefetch must send iframe doc_url as Referer, not host page URL"
    );
    let idx = (52usize * frame.width as usize + 52usize) * 4;
    let px = &frame.rgba[idx..idx + 4];
    assert!(
        px[0] > 210 && px[1] < 50 && px[2] < 50,
        "Referer-gated iframe <img> must paint real red bitmap, got {px:?}"
    );
    srv_b.abort();
}
