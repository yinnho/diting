//! Rendered-text read for `/fetch`: how long the browser tier keeps pumping
//! a page whose text is still empty, the SPA-shell probes, and the innerText
//! read itself.

use super::fetch_splice::collapse_whitespace;

/// Read the rendered text content from the live DOM (after JS has run).
/// When `selector` is given, return that element's innerText; otherwise the
/// whole body. This reflects JS-filled content (WeChat/SPA), unlike parsing
/// the initial HTML snapshot.
/// #66: how long the browser tier keeps pumping a page whose text is still
/// empty. crates.io (an Ember SPA) returns from navigation with a bare shell
/// — body.innerText "" — and renders its ~5k chars a few seconds later; the
/// extraction ran in between and answered 200 with an empty body, which an
/// agent can only treat as a failure. A long body returns at once. A short
/// shell keeps pumping only while a timer or fetch can still land inside
/// the next few seconds (quotes.toscrape.com `?delay=3000` paints after
/// load). A finished shell, or a page whose next timer is further out,
/// pays nothing.
const EMPTY_TEXT_GRACE_MS: u64 = 6_000;
/// Characters. ASCII pages under this are "short"; a longer body is done.
/// Counted in chars, not bytes: a Chinese nav shell is ~1100 characters
/// and ~1800 UTF-8 bytes, and the byte check used to treat that shell as
/// the finished document (Arco's component page).
const SHORT_TEXT_CHARS: usize = 1_200;
/// A title-only shell. Doc sites (EUI, PrimeNG) used to be read after the
/// app painted; giving up on the first empty sample is what made them
/// regress. Anything longer than a title is a finished short page, unless
/// an Angular `router-outlet` is still empty — the toolbar alone crosses
/// this line (Angular Material's is ~246 chars) before the route mounts.
const SHELL_BYTES: usize = 200;
/// Extra grace while that outlet is empty and a module or timer can still
/// fill it. The 6s short-text grace returns the toolbar if the examples
/// import starts during the gap after the sidenav graph evaluates.
const ROUTE_SHELL_GRACE_MS: u64 = 15_000;
/// Grace for the long-shell trap: doc sites (docusaurus class — EUI) paint
/// a multi-KB sidebar/nav first, so the body passes the "not short" bar
/// while `main` is still an empty route outlet. An empty main is not by
/// itself a work signal (a wedged realm must not idle the whole route
/// grace), so it pumps this long and then accepts the shell. Docusaurus
/// pages whose SSR HTML fails hydration (React #418/#423) fall back to a
/// full client render — cold loads through a proxy need the full window.
const MAIN_OUTLET_GRACE_MS: u64 = 8_000;
/// `settle_quiet` window. A 3s delayed paint is still pending; a 5s
/// heartbeat is not, so the grace does not idle out on analytics timers.
const SOON_WORK_MS: u64 = 3_500;
/// Extended grace for a short shell (`< SHORT_TEXT_CHARS`) that has a small
/// number of pending one-shot `setTimeout`s (`1..=4`, zero `setInterval`s)
/// within 11s — e.g. intentional delayed-render pages (`setTimeout(render, 10000)`).
/// Non-short pages and interval/storm pages never enter this branch.
const DELAYED_SHELL_GRACE_MS: u64 = 11_000;

/// Maximum hold on a non-short page (`>= SHORT_TEXT_CHARS`) while active
/// scripted `fetch()`/XHR or dynamic chunk/script requests are still in flight.
const IN_FLIGHT_NET_GRACE_MS: u64 = 3_500;
/// Active scripted fetch age cap for `in_flight_network` so long-poll/SSE
/// connections older than 5s never block extraction.
const IN_FLIGHT_NET_MAX_AGE_MS: u64 = 5_000;

/// A body under [`SHORT_TEXT_CHARS`]. Byte length is only a fast path:
/// anything past four bytes per character cannot still be short, and a
/// pure-ASCII page never pays for a char walk.
fn rendered_text_is_short(text: &str) -> bool {
    if text.len() < SHORT_TEXT_CHARS {
        return true;
    }
    if text.len() >= SHORT_TEXT_CHARS * 4 {
        return false;
    }
    text.chars().count() < SHORT_TEXT_CHARS
}

/// Snapshot of page-readiness signals collected once per settlement tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ReadinessSignals {
    text_bytes: usize,
    text_short: bool,
    router_outlet_empty: bool,
    main_outlet_empty: bool,
    pending_module: bool,
    in_flight_network: bool,
    soon_work: bool,
    delayed_oneshot: bool,
}

impl ReadinessSignals {
    fn unfilled(self) -> bool {
        self.router_outlet_empty || self.main_outlet_empty
    }

    fn grace_budget(self) -> std::time::Duration {
        let ms = if self.unfilled() && (self.pending_module || self.soon_work) {
            ROUTE_SHELL_GRACE_MS
        } else if self.main_outlet_empty {
            MAIN_OUTLET_GRACE_MS
        } else if self.text_short && self.delayed_oneshot {
            DELAYED_SHELL_GRACE_MS
        } else {
            EMPTY_TEXT_GRACE_MS
        };
        std::time::Duration::from_millis(ms)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReadinessDecision {
    /// Content meets all readiness criteria and can be returned immediately.
    Ready,
    /// Grace budget expired; return the best content rendered so far.
    GraceExpired,
    /// Keep pumping the event loop; payload names the active hold reason.
    Wait(&'static str),
}

/// Pure readiness state-machine transition shared by Markdown and text fetch
/// extraction. Keeps every hold/exit rule explicit and unit-testable.
fn decide_readiness(signals: ReadinessSignals, elapsed: std::time::Duration) -> ReadinessDecision {
    if elapsed >= signals.grace_budget() {
        return ReadinessDecision::GraceExpired;
    }
    if signals.pending_module {
        return ReadinessDecision::Wait("pending_module");
    }
    if signals.main_outlet_empty {
        return ReadinessDecision::Wait("main_outlet_empty");
    }
    if signals.in_flight_network
        && elapsed < std::time::Duration::from_millis(IN_FLIGHT_NET_GRACE_MS)
    {
        return ReadinessDecision::Wait("in_flight_network");
    }
    if !signals.text_short {
        return ReadinessDecision::Ready;
    }
    // Title-only shells (< SHELL_BYTES) keep pumping for the whole grace.
    // A quiet short page past SHELL_BYTES with filled outlets exits at once.
    if signals.text_bytes >= SHELL_BYTES
        && !signals.soon_work
        && !signals.delayed_oneshot
        && !signals.unfilled()
    {
        return ReadinessDecision::Ready;
    }
    if signals.router_outlet_empty {
        ReadinessDecision::Wait("router_outlet_empty")
    } else if signals.soon_work || signals.delayed_oneshot {
        ReadinessDecision::Wait("soon_work")
    } else {
        ReadinessDecision::Wait("short_shell")
    }
}

/// Collect all JS-side readiness signals in a single V8 evaluation per tick:
/// - `router_outlet_empty`: Angular `<router-outlet>` has no rendered sibling
/// - `main_outlet_empty`: Docusaurus-class `main`/`[role=main]` has < 40 chars
/// - `soon_work`: in-flight fetch, queued macrotask, or timer within `SOON_WORK_MS`
fn probe_readiness_signals(page: &mut crate::page::Page, text: &str) -> ReadinessSignals {
    let pending_module = page
        .inner
        .js
        .as_ref()
        .is_some_and(|js| js.has_pending_module_load());
    let now_ms = diting::diting_net::client::epoch_ms();
    let in_flight_network =
        page.inner
            .scripted_in_flight()
            .iter()
            .any(|f| now_ms.saturating_sub(f.dispatched_at_ms) < IN_FLIGHT_NET_MAX_AGE_MS)
            || page.inner.js.as_ref().is_some_and(|js| {
                js.has_pending_dynamic_imports() || js.has_pending_dynamic_scripts()
            });
    let expr = format!(
        "(function(){{\
            var ro=document.querySelectorAll('router-outlet');\
            var rEmpty=ro.length>0;\
            for(var i=0;i<ro.length;i++){{\
                var n=ro[i].nextElementSibling;\
                if(n&&n.tagName!=='ROUTER-OUTLET'){{rEmpty=false;break;}}\
            }}\
            var m=document.querySelector('main,[role=main]');\
            var mEmpty=!!m&&((m.innerText||'').replace(/\\s+/g,' ').trim().length<40);\
            var quiet=globalThis.__diting_settle_quiet?!!globalThis.__diting_settle_quiet({SOON_WORK_MS}):true;\
            var st=globalThis.__MT_STATE?globalThis.__MT_STATE():null;\
            var w=st&&st.wheel;\
            var dly=!!(w&&w.heap>0&&w.heap<=4&&!w.intervals&&w.armedIn!==null&&w.armedIn<={DELAYED_SHELL_GRACE_MS});\
            return (rEmpty?1:0)|(mEmpty?2:0)|(!quiet?4:0)|(dly?8:0);\
        }})()"
    );
    let v = page.evaluate(&expr);
    let mask = v
        .as_u64()
        .or_else(|| {
            v.as_f64()
                .filter(|f| f.is_finite() && *f >= 0.0)
                .map(|f| f as u64)
        })
        .unwrap_or(0);
    ReadinessSignals {
        text_bytes: text.len(),
        text_short: rendered_text_is_short(text),
        router_outlet_empty: (mask & 1) != 0,
        main_outlet_empty: (mask & 2) != 0,
        pending_module,
        in_flight_network,
        soon_work: pending_module || in_flight_network || (mask & 4) != 0,
        delayed_oneshot: (mask & 8) != 0,
    }
}

async fn wait_for_rendered_content(
    page: &mut crate::page::Page,
    max_budget: std::time::Duration,
    mut extract: impl FnMut(&mut crate::page::Page) -> String,
) -> String {
    let started = std::time::Instant::now();
    loop {
        // Keep this string. A second DOM walk of the same document
        // (GitHub, WHATWG) is what pushes the response past the client
        // read timeout after the navigation deadline already fired.
        let text = extract(page);
        let elapsed = started.elapsed();
        if elapsed >= max_budget {
            return text;
        }
        let signals = probe_readiness_signals(page, &text);
        match decide_readiness(signals, elapsed) {
            ReadinessDecision::Ready | ReadinessDecision::GraceExpired => return text,
            ReadinessDecision::Wait(reason) => {
                let rem_ms = max_budget.saturating_sub(started.elapsed()).as_millis() as u64;
                if rem_ms == 0 {
                    return text;
                }
                tracing::debug!(
                    reason,
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    text_bytes = signals.text_bytes,
                    "fetch_text: waiting for rendered content"
                );
                page.pump_event_loop_slice(rem_ms.min(250)).await;
            }
        }
    }
}

pub(super) async fn wait_for_rendered_markdown(
    page: &mut crate::page::Page,
    selector: Option<&str>,
    max_budget: std::time::Duration,
) -> String {
    wait_for_rendered_content(page, max_budget, |p| p.export_rendered_markdown(selector)).await
}

pub(super) async fn wait_for_rendered_text(
    page: &mut crate::page::Page,
    selector: Option<&str>,
    max_budget: std::time::Duration,
) -> String {
    wait_for_rendered_content(page, max_budget, |p| rendered_text(p, selector)).await
}

pub(super) fn rendered_text(page: &mut crate::page::Page, selector: Option<&str>) -> String {
    // innerText now carries rendered-text semantics itself (script/style/
    // display:none excluded, block boundaries as newlines), so no DOM
    // mutation is needed here — the old workaround blanked script text by
    // destructively rewriting textContent before reading.
    let js = match selector {
        Some(sel) => {
            let escaped = sel
                .replace('\\', "\\\\")
                .replace('`', "\\`")
                .replace('$', "\\$");
            format!(
                "(function(){{var el=document.querySelector(`{escaped}`);return el?el.innerText:'';}})()"
            )
        }
        None => {
            // WeChat articles ship the full body server-rendered inside
            // #js_content but keep it visibility:hidden until their module JS
            // reveals it — body.innerText is then just the title/byline shell
            // (v0.3.1 report P1-3: 133 chars where the article is 981). Per
            // spec a not-rendered element's own innerText is its textContent,
            // so the container read still carries the article. GitHub does
            // the same with `.markdown-body`: the README is in the DOM, an
            // ancestor is still hidden, and body.innerText is only the nav.
            // Append any such container the body text does not already
            // contain, and put document.title on the front when the heading
            // never made it into the rendered text (example.com's h1).
            "(function(){var b=document.body?document.body.innerText:'';\
             function addFrames(doc,depth){if(!doc||depth>3)return;\
             var frames=doc.querySelectorAll('iframe');var n=frames.length<8?frames.length:8;\
             for(var i=0;i<n;i++){var child=null;try{child=frames[i].contentDocument;}catch(e){}\
             if(!child||!child.body)continue;var a=child.body.innerText||'';\
             var probe=a.trim().slice(0,80);if(probe&&b.indexOf(probe)<0)b+='\\n'+a;\
             addFrames(child,depth+1);}}\
             addFrames(document,0);\
             var links=document.querySelectorAll('nav a, aside a');\
             var lim=links.length<400?links.length:400;var extra=[];\
             for(var k=0;k<lim;k++){var t=(links[k].textContent||'').replace(/[ \\t\\n\\r\\f]+/g,' ').trim();\
             if(t.length>1&&t.length<80&&b.indexOf(t)<0)extra.push(t);}\
             if(extra.length)b+='\\n'+extra.join('\\n');\
             var feet=document.querySelectorAll('footer');\
             var fm=feet.length<3?feet.length:3;var nb=null;\
             for(var f=0;f<fm;f++){\
             var ft=(feet[f].innerText||feet[f].textContent||'').replace(/^[ \\t\\r\\n\\f]+|[ \\t\\r\\n\\f]+$/g,'');\
             if(!ft)continue;\
             if(nb===null)nb=b.replace(/[ \\t\\n\\r\\f]+/g,' ').toLowerCase();\
             var fn=ft.replace(/[ \\t\\n\\r\\f]+/g,' ').toLowerCase();\
             var head=fn.slice(0,60);var tail=fn.slice(Math.max(0,fn.length-60));\
             if(nb.indexOf(head)<0||(tail!==head&&nb.indexOf(tail)<0))b+='\\n'+ft;}\
             var nodes=document.querySelectorAll('article.markdown-body,.markdown-body,#readme,#js_content,article,main,.theme-doc-markdown');\
             if(nodes.length>8)nodes=Array.prototype.slice.call(nodes,0,8);\
             for(var i=0;i<nodes.length;i++){var a=nodes[i].innerText||'';var probe=a.trim().slice(0,80);\
             if(probe&&b.indexOf(probe)<0)b+='\\n'+a;}\
             var title=(document.title||'').trim();\
             if(title&&b.indexOf(title)<0)b=title+'\\n'+b;\
             return b;})()"
                .to_string()
        }
    };
    let raw = page.evaluate(&js).as_str().unwrap_or("").to_string();
    // Collapse runs of whitespace (heavy SPA pages produce lots of blank
    // lines from empty layout containers) — keeps the output tight.
    collapse_whitespace(&raw)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{
        decide_readiness, rendered_text_is_short, ReadinessDecision, ReadinessSignals,
        DELAYED_SHELL_GRACE_MS, EMPTY_TEXT_GRACE_MS, IN_FLIGHT_NET_GRACE_MS, MAIN_OUTLET_GRACE_MS,
        ROUTE_SHELL_GRACE_MS, SHELL_BYTES,
    };

    #[test]
    fn chinese_nav_shell_is_still_short() {
        let shell = "开发指南".repeat(200);
        assert!(shell.len() > 1_200);
        assert!(shell.chars().count() < 1_200);
        assert!(rendered_text_is_short(&shell));
        assert!(!rendered_text_is_short(&"a".repeat(1_200)));
    }

    #[test]
    fn readiness_state_machine_covers_all_spa_and_static_transitions() {
        let base = ReadinessSignals {
            text_bytes: 2_000,
            text_short: false,
            router_outlet_empty: false,
            main_outlet_empty: false,
            pending_module: false,
            in_flight_network: false,
            soon_work: false,
            delayed_oneshot: false,
        };
        // Long filled page is immediately ready.
        assert_eq!(
            decide_readiness(base, Duration::ZERO),
            ReadinessDecision::Ready
        );

        // Long page with an in-flight dynamic module waits until module finishes or 6s grace.
        let mod_hold = ReadinessSignals {
            pending_module: true,
            soon_work: true,
            ..base
        };
        assert_eq!(
            decide_readiness(mod_hold, Duration::from_millis(500)),
            ReadinessDecision::Wait("pending_module")
        );
        assert_eq!(
            decide_readiness(mod_hold, Duration::from_millis(EMPTY_TEXT_GRACE_MS)),
            ReadinessDecision::GraceExpired
        );

        // Docusaurus-class shell: long sidebar but empty <main> gets 8s grace (15s if soon_work).
        let main_quiet = ReadinessSignals {
            main_outlet_empty: true,
            ..base
        };
        assert_eq!(
            decide_readiness(main_quiet, Duration::from_millis(7_000)),
            ReadinessDecision::Wait("main_outlet_empty")
        );
        assert_eq!(
            decide_readiness(main_quiet, Duration::from_millis(MAIN_OUTLET_GRACE_MS)),
            ReadinessDecision::GraceExpired
        );
        let main_active = ReadinessSignals {
            soon_work: true,
            ..main_quiet
        };
        assert_eq!(
            decide_readiness(main_active, Duration::from_millis(MAIN_OUTLET_GRACE_MS)),
            ReadinessDecision::Wait("main_outlet_empty")
        );
        assert_eq!(
            decide_readiness(main_active, Duration::from_millis(ROUTE_SHELL_GRACE_MS)),
            ReadinessDecision::GraceExpired
        );

        // Quiet short static page (>= SHELL_BYTES) exits immediately without idling 6s.
        let short_quiet = ReadinessSignals {
            text_bytes: SHELL_BYTES,
            text_short: true,
            ..base
        };
        assert_eq!(
            decide_readiness(short_quiet, Duration::from_millis(10)),
            ReadinessDecision::Ready
        );

        // Title-only shell (< SHELL_BYTES) waits even when quiet; Angular router-outlet waits too.
        let title_only = ReadinessSignals {
            text_bytes: 40,
            text_short: true,
            ..base
        };
        assert_eq!(
            decide_readiness(title_only, Duration::from_millis(10)),
            ReadinessDecision::Wait("short_shell")
        );
        let angular_shell = ReadinessSignals {
            text_bytes: 300,
            text_short: true,
            router_outlet_empty: true,
            soon_work: true,
            ..base
        };
        assert_eq!(
            decide_readiness(angular_shell, Duration::from_millis(10_000)),
            ReadinessDecision::Wait("router_outlet_empty")
        );

        // Short shell with a pending one-shot delayed timer waits up to DELAYED_SHELL_GRACE_MS,
        // while a non-short page ignores delayed_oneshot and exits immediately.
        let delayed_short = ReadinessSignals {
            text_bytes: 260,
            text_short: true,
            delayed_oneshot: true,
            ..base
        };
        assert_eq!(
            decide_readiness(delayed_short, Duration::from_millis(8_000)),
            ReadinessDecision::Wait("soon_work")
        );
        assert_eq!(
            decide_readiness(delayed_short, Duration::from_millis(DELAYED_SHELL_GRACE_MS)),
            ReadinessDecision::GraceExpired
        );
        let delayed_long = ReadinessSignals {
            delayed_oneshot: true,
            ..base
        };
        assert_eq!(
            decide_readiness(delayed_long, Duration::ZERO),
            ReadinessDecision::Ready
        );

        let inflight_long = ReadinessSignals {
            in_flight_network: true,
            soon_work: true,
            ..base
        };
        assert_eq!(
            decide_readiness(inflight_long, Duration::from_millis(500)),
            ReadinessDecision::Wait("in_flight_network")
        );
        assert_eq!(
            decide_readiness(inflight_long, Duration::from_millis(IN_FLIGHT_NET_GRACE_MS)),
            ReadinessDecision::Ready
        );
    }
}
