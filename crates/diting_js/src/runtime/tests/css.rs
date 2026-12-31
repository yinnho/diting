//! CSSOM 写面：规则树/样式表采纳/container query/counter/pseudo
#[cfg(feature = "screenshot")]
use super::super::*;
use super::common::setup_runtime;

/// moli#282: an @container condition must answer against the nearest
/// container ancestor's solved geometry — the arm styles the element when
/// the container is wide enough, not when it is narrow or absent. Before
/// this batch the arms parsed but never matched, exactly moli's repro.
#[cfg(feature = "screenshot")]
#[test]
fn container_query_gates_by_container_geometry() {
    let mut rt = setup_runtime(
        "<html><head><style>\
             #cqbox { container-type: inline-size; width: 300px; }\
             .inner { color: rgb(0, 0, 255); }\
             @container (min-width: 200px) { .inner { color: rgb(255, 0, 0); } }\
             </style></head><body>\
             <div id='cqbox'><div class='inner' id='i1'>x</div></div>\
             <div style='width: 100px; container-type: inline-size'><div class='inner' id='i2'>y</div></div>\
             <div class='inner' id='i3'>z</div>\
             </body></html>",
    );
    let out = rt
            .evaluate(
                "['i1','i2','i3'].map(id => getComputedStyle(document.getElementById(id)).color).join('|')",
            )
            .unwrap();
    assert_eq!(
        out,
        serde_json::json!("rgb(255, 0, 0)|rgb(0, 0, 255)|rgb(0, 0, 255)"),
        "300px container passes min-width:200px; the 100px container and the container-less element do not"
    );
    // The container properties themselves read back through gCS.
    let face = rt
        .evaluate(
            "[getComputedStyle(document.getElementById('cqbox')).containerType,\
                  getComputedStyle(document.getElementById('i1')).containerType,\
                  getComputedStyle(document.getElementById('i1')).containerName].join('|')",
        )
        .unwrap();
    assert_eq!(face, serde_json::json!("inline-size|normal|none"));
}

/// Container-query units bake against the answering container's border
/// box: 10cqw of a 300px container is 30px.
#[cfg(feature = "screenshot")]
#[test]
fn container_query_units_bake_against_container_size() {
    let mut rt = setup_runtime(
        "<html><head><style>\
             #cqbox { container-type: inline-size; width: 300px; }\
             @container (min-width: 10px) { #p { padding-left: 10cqw; } }\
             </style></head><body><div id='cqbox'><div id='p'>x</div></div></body></html>",
    );
    assert_eq!(
        rt.evaluate("getComputedStyle(document.getElementById('p')).paddingLeft")
            .unwrap(),
        serde_json::json!("30px"),
    );
}

/// A named @container answers only against containers carrying the name:
/// a NEARER anonymous container must not satisfy it — the lookup walks
/// up to the named one (here 400px wide, so the 200px condition fires).
#[cfg(feature = "screenshot")]
#[test]
fn container_query_named_walks_past_nearer_anonymous() {
    let mut rt = setup_runtime(
        "<html><head><style>\
             .item { color: rgb(0, 0, 255); }\
             @container side (min-width: 200px) { .item { color: rgb(255, 0, 0); } }\
             </style></head><body>\
             <div style='container-type: inline-size; container-name: side; width: 400px'>\
               <div style='container-type: inline-size; width: 100px'><div class='item' id='a'>x</div></div>\
             </div>\
             <div style='container-type: inline-size; width: 400px'><div class='item' id='b'>y</div></div>\
             </body></html>",
    );
    let out = rt
        .evaluate(
            "['a','b'].map(id => getComputedStyle(document.getElementById(id)).color).join('|')",
        )
        .unwrap();
    assert_eq!(
        out,
        serde_json::json!("rgb(255, 0, 0)|rgb(0, 0, 255)"),
        "a: named lookup reaches the 400px 'side' container past the nearer 100px one; b has no 'side' ancestor"
    );
}

/// `:scope` must bind to the element a query is rooted at — the archify
/// viewer's Intent Trace does `container.querySelector(':scope > svg')`
/// and used to get null back, killing its IIFU with a TypeError.
#[test]
fn scope_pseudo_class_binds_to_query_root() {
    let mut rt = setup_runtime(
        r#"<div id="a"><svg id="direct"></svg><div><svg id="deep"></svg></div></div>
               <div id="b"><svg id="other"></svg></div>"#,
    );
    let direct = rt
        .evaluate("document.getElementById('a').querySelector(':scope > svg') ? 'yes' : 'no'")
        .unwrap();
    assert_eq!(direct, serde_json::json!("yes"));

    let deep_excluded = rt
        .evaluate("document.getElementById('a').querySelectorAll(':scope > svg').length")
        .unwrap();
    assert_eq!(deep_excluded.as_f64().unwrap() as i64, 1);

    // :scope in matches() is the element itself — the feature-detect idiom.
    let self_match = rt
        .evaluate("document.getElementById('a').matches(':scope')")
        .unwrap();
    assert_eq!(self_match, serde_json::json!(true));
    let class_match = rt
        .evaluate("document.getElementById('a').matches(':scope#a')")
        .unwrap();
    assert_eq!(class_match, serde_json::json!(true));

    // Document-rooted :scope means the document element (html).
    let doc_scope = rt
        .evaluate("document.querySelector(':scope') === document.documentElement")
        .unwrap();
    assert_eq!(doc_scope, serde_json::json!(true));
}

/// #171: removing a `<style>` element must drop its rules from the next
/// style resolution. The collected css bytes change with the removal, so
/// the match cache's css key rotates and a fresh full match runs — but
/// the contract is behavioral: computed color falls back the moment the
/// sheet's element leaves the document, whether it left by removeChild,
/// by clearing innerHTML, or by being detached and re-added (the
/// re-add must restyle, proving the removal truly dropped the hits).
#[cfg(feature = "screenshot")]
#[tokio::test(flavor = "current_thread")]
async fn style_element_removal_drops_its_rules() {
    let mut rt = setup_runtime(
        "<html><head></head><body><div id=\"x\">t</div><div id=\"y\">u</div></body></html>",
    );
    let out = rt
        .evaluate(
            r#"(() => {
                    const cs = (id) => getComputedStyle(document.getElementById(id)).color;
                    const mk = (sel) => {
                        const s = document.createElement('style');
                        s.textContent = sel + '{color:rgb(255, 0, 0)}';
                        document.head.appendChild(s);
                        return s;
                    };
                    const a = mk('#x');
                    const before = cs('x');
                    a.parentNode.removeChild(a);
                    const afterRemove = cs('x');
                    const b = mk('#y');
                    const beforeClear = cs('y');
                    document.head.innerHTML = '';
                    const afterClear = cs('y');
                    const c = mk('#x');
                    const reAddedBefore = cs('x');
                    c.parentNode.removeChild(c);
                    document.head.appendChild(c);
                    const reAdded = cs('x');
                    return {before, afterRemove, beforeClear, afterClear, reAddedBefore, reAdded};
                })()"#,
        )
        .unwrap();

    assert_eq!(
        out,
        serde_json::json!({
            "before": "rgb(255, 0, 0)",
            "afterRemove": "rgb(0, 0, 0)",
            "beforeClear": "rgb(255, 0, 0)",
            "afterClear": "rgb(0, 0, 0)",
            "reAddedBefore": "rgb(255, 0, 0)",
            "reAdded": "rgb(255, 0, 0)",
        })
    );
}

/// #121: HTMLStyleElement.sheet. CKEditor's appendStyleText returns
/// `styleEl.sheet` and its wysiwyg editable setup reads `.ownerNode`
/// off that sheet — an undefined sheet killed the whole editor mount
/// at setMode('wysiwyg'). Chrome semantics pinned here: a connected
/// <style> owns a sheet (rules parsed, ownerNode = the element, stable
/// identity), a detached one reads null, a <link rel=stylesheet> is
/// null until its fetch lands, and the element's sheet is the same
/// object document.styleSheets lists.
#[tokio::test(flavor = "current_thread")]
async fn style_element_sheet_reflects_owner_node_and_rules() {
    let mut rt = setup_runtime("<html><head></head><body></body></html>");
    let out = rt
        .evaluate(
            r#"(() => {
                    const style = document.createElement('style');
                    style.textContent = '.a { color: rgb(1, 2, 3); } .b { margin: 0; }';
                    document.head.appendChild(style);
                    const s1 = style.sheet;
                    const link = document.createElement('link');
                    link.rel = 'stylesheet';
                    link.href = '/not-yet-loaded.css';
                    document.head.appendChild(link);
                    const detached = document.createElement('style');
                    return {
                        hasSheet: s1 != null,
                        ownerIsEl: !!s1 && s1.ownerNode === style,
                        rules: s1 ? String(s1.cssRules.length) : 'none',
                        stableIdentity: s1 === style.sheet,
                        linkPendingNull: link.sheet == null,
                        detachedNull: detached.sheet == null,
                        inDocSheets: Array.from(document.styleSheets).includes(s1),
                        probeTagNull: document.body.sheet == null,
                    };
                })()"#,
        )
        .unwrap();

    assert_eq!(
        out,
        serde_json::json!({
            "hasSheet": true,
            "ownerIsEl": true,
            "rules": "2",
            "stableIdentity": true,
            "linkPendingNull": true,
            "detachedNull": true,
            "inDocSheets": true,
            "probeTagNull": true,
        })
    );
}

/// A dynamically inserted `<link rel=stylesheet>` must fetch its sheet,
/// expose it through document.styleSheets, and fire the element's `load`
/// event. The event is the load-bearing part: webpack's mini-css chunk
/// runtime (d.f.miniCss) resolves chunk promises from it with no timeout
/// — without it, tmall pc-shop-webapp's lazy routes render a styled
/// blank page (router parked at navigation:"loading", Component never
/// attached).
#[allow(clippy::await_holding_lock)] // the env guard must span the await — that's the serialization
#[tokio::test(flavor = "current_thread")]
async fn dynamic_stylesheet_link_fires_load_and_registers_sheet() {
    let _env_guard = crate::PRIVATE_NET_ENV_LOCK.lock().unwrap();
    // SAFETY: serialized test-only process env mutation.
    unsafe { std::env::set_var("DITING_ALLOW_PRIVATE_NETWORK", "1") };

    let css = "#probe { color: rgb(4, 5, 6); }";
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        let (mut stream, _) = listener.accept().unwrap();
        let mut buf = [0u8; 4096];
        let _ = stream.read(&mut buf).unwrap();
        let resp = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/css\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
            css.len(),
            css
        );
        stream.write_all(resp.as_bytes()).unwrap();
        stream.flush().unwrap();
    });

    let mut rt = setup_runtime("<html><body><p id=\"probe\">x</p></body></html>");
    rt.set_url(&format!("http://127.0.0.1:{}/page", port));
    let result = rt
            .call_function_on_remote(
                r#"async () => {
                    const link = document.createElement('link');
                    link.rel = 'stylesheet';
                    link.href = '/sheet.css';
                    let heardListener = 'no';
                    link.addEventListener('load', () => { heardListener = 'yes'; }, { once: true });
                    const loaded = new Promise(r => { link.onload = () => r('fired'); });
                    document.head.appendChild(link);
                    const how = await loaded;
                    const sheet = Array.from(document.styleSheets).find(s => (s.href || '').endsWith('/sheet.css'));
                    return {
                        how,
                        heardListener,
                        sheet: String(sheet != null),
                        rules: sheet ? String(sheet.cssRules.length) : 'none',
                    };
                }"#,
                None,
                &[],
                true,
                true,
            )
            .await
            .unwrap();

    // The landed sheet must also reach the cascade (layout cache drop on
    // ext_sheet_put). Cascade reads are screenshot-feature ops.
    #[cfg(feature = "screenshot")]
    let color = rt
        .evaluate("getComputedStyle(document.getElementById('probe')).color")
        .unwrap();
    // SAFETY: serialized test-only process env mutation.
    unsafe { std::env::remove_var("DITING_ALLOW_PRIVATE_NETWORK") };

    let v = result.value.unwrap();
    assert_eq!(v["how"], serde_json::json!("fired"));
    assert_eq!(v["heardListener"], serde_json::json!("yes"));
    assert_eq!(v["sheet"], serde_json::json!("true"));
    assert_eq!(v["rules"], serde_json::json!("1"));
    #[cfg(feature = "screenshot")]
    assert_eq!(color, serde_json::json!("rgb(4, 5, 6)"));
}

/// href-change reentry (HTML §the-link-element "whenever an href is set,
/// changed… run these steps"): a connected link whose href attribute is
/// rewritten must restart its fetch and fire load again. The reentry
/// trigger rides the set_attribute op's `sh` payload bit — the regression
/// this locks is the decision living tree-side, since a JS-side triage
/// reading isConnected/tagName can silently drift from the op's write path.
#[allow(clippy::await_holding_lock)] // the env guard must span the await — that's the serialization
#[tokio::test(flavor = "current_thread")]
async fn stylesheet_link_href_rewrite_refetches() {
    let _env_guard = crate::PRIVATE_NET_ENV_LOCK.lock().unwrap();
    // SAFETY: serialized test-only process env mutation.
    unsafe { std::env::set_var("DITING_ALLOW_PRIVATE_NETWORK", "1") };

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        for css in ["#a { color: rgb(1, 1, 1); }", "#a { color: rgb(2, 2, 2); }"] {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf).unwrap();
            let resp = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/css\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                css.len(),
                css
            );
            stream.write_all(resp.as_bytes()).unwrap();
            stream.flush().unwrap();
        }
    });

    let mut rt = setup_runtime("<html><head></head><body><p id=\"a\">x</p></body></html>");
    rt.set_url(&format!("http://127.0.0.1:{}/page", port));
    let result = rt
        .call_function_on_remote(
            r#"async () => {
                    const link = document.createElement('link');
                    link.rel = 'stylesheet';
                    let loads = 0;
                    link.addEventListener('load', () => loads++);
                    link.href = '/one.css';
                    document.head.appendChild(link);
                    await new Promise(r => {
                        const t = setInterval(() => { if (loads >= 1) { clearInterval(t); r(); } }, 5);
                    });
                    // Rewrite the attribute (not the IDL) — the reentry must
                    // ride the attribute op's sh payload bit.
                    link.setAttribute('href', '/two.css');
                    await new Promise(r => {
                        const t = setInterval(() => { if (loads >= 2) { clearInterval(t); r(); } }, 5);
                    });
                    return loads;
                }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();
    // SAFETY: serialized test-only process env mutation.
    unsafe { std::env::remove_var("DITING_ALLOW_PRIVATE_NETWORK") };
    assert_eq!(result.value.unwrap(), serde_json::json!(2));
}

/// The failure side of the same contract: a stylesheet link whose fetch
/// fails fires `error` (both the on* property and listeners), never a
/// phantom `load`.
#[allow(clippy::await_holding_lock)] // the env guard must span the await — that's the serialization
#[tokio::test(flavor = "current_thread")]
async fn dynamic_stylesheet_link_fires_error_on_failed_fetch() {
    let _env_guard = crate::PRIVATE_NET_ENV_LOCK.lock().unwrap();
    // SAFETY: serialized test-only process env mutation.
    unsafe { std::env::set_var("DITING_ALLOW_PRIVATE_NETWORK", "1") };

    // Bind then drop: the port answers connection-refused.
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let p = l.local_addr().unwrap().port();
        drop(l);
        p
    };

    let mut rt = setup_runtime("<html><body></body></html>");
    rt.set_url(&format!("http://127.0.0.1:{}/page", port));
    let result = rt
        .call_function_on_remote(
            r#"async () => {
                    const link = document.createElement('link');
                    link.rel = 'stylesheet';
                    link.href = '/missing.css';
                    let sawLoad = false;
                    link.addEventListener('load', () => { sawLoad = true; }, { once: true });
                    const failed = new Promise(r => { link.onerror = () => r('fired'); });
                    document.head.appendChild(link);
                    const how = await failed;
                    return { how, sawLoad: String(sawLoad) };
                }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();
    // SAFETY: serialized test-only process env mutation.
    unsafe { std::env::remove_var("DITING_ALLOW_PRIVATE_NETWORK") };

    let v = result.value.unwrap();
    assert_eq!(v["how"], serde_json::json!("fired"));
    assert_eq!(v["sawLoad"], serde_json::json!("false"));
}

/// #259: `<link rel=preload>` fires `load`/`error` like a stylesheet
/// link — it never applies a sheet, only warms the fetch and reports
/// settle. data: URLs settle as a 0ms task (no network); the warming
/// parks the body in the ext-sheet cache so the `<link rel=stylesheet>`
/// that follows the preload settles instantly off it.
#[allow(clippy::await_holding_lock)] // the env guard must span the await — that's the serialization
#[tokio::test(flavor = "current_thread")]
async fn preload_link_fires_load_and_warms_the_sheet_cache() {
    let _env_guard = crate::PRIVATE_NET_ENV_LOCK.lock().unwrap();
    // SAFETY: serialized test-only process env mutation.
    unsafe { std::env::set_var("DITING_ALLOW_PRIVATE_NETWORK", "1") };

    let css = "#probe { color: rgb(1, 2, 3); }";
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        let (mut stream, _) = listener.accept().unwrap();
        let mut buf = [0u8; 4096];
        let _ = stream.read(&mut buf).unwrap();
        let resp = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/css\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
            css.len(),
            css
        );
        stream.write_all(resp.as_bytes()).unwrap();
        stream.flush().unwrap();
    });

    let mut rt = setup_runtime("<html><body></body></html>");
    rt.set_url(&format!("http://127.0.0.1:{}/page", port));
    let result = rt
        .call_function_on_remote(
            r#"async () => {
                    const dataLink = document.createElement('link');
                    dataLink.rel = 'preload'; dataLink.as = 'style';
                    dataLink.href = 'data:text/css,body{}';
                    const dataDone = new Promise(r => { dataLink.onload = () => r('fired'); });
                    document.head.appendChild(dataLink);
                    const dataHow = await dataDone;

                    const pre = document.createElement('link');
                    pre.rel = 'preload'; pre.as = 'style';
                    pre.href = '/sheet.css';
                    let preSawError = false;
                    pre.addEventListener('error', () => { preSawError = true; }, { once: true });
                    const preDone = new Promise(r => { pre.onload = () => r('fired'); });
                    document.head.appendChild(pre);
                    const preHow = await preDone;

                    // The warmed body settles the follow-up stylesheet link
                    // through the cache (no second hit on the one-shot server).
                    const sheet = document.createElement('link');
                    sheet.rel = 'stylesheet';
                    sheet.href = '/sheet.css';
                    const sheetDone = new Promise(r => { sheet.onload = () => r('fired'); });
                    document.head.appendChild(sheet);
                    const sheetHow = await sheetDone;

                    return { dataHow, preHow, preSawError: String(preSawError), sheetHow,
                             sheetCount: String(document.styleSheets.length) };
                }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();
    // SAFETY: serialized test-only process env mutation.
    unsafe { std::env::remove_var("DITING_ALLOW_PRIVATE_NETWORK") };

    let v = result.value.unwrap();
    assert_eq!(v["dataHow"], serde_json::json!("fired"));
    assert_eq!(v["preHow"], serde_json::json!("fired"));
    assert_eq!(v["preSawError"], serde_json::json!("false"));
    assert_eq!(v["sheetHow"], serde_json::json!("fired"));
    // Preload alone never registers a sheet — the follow-up link does.
    assert_eq!(v["sheetCount"], serde_json::json!("1"));
}

/// #259 failure side: a preload whose fetch fails fires `error`, never a
/// phantom `load` — the waiter's retry logic runs on the same signal a
/// browser gives it.
#[allow(clippy::await_holding_lock)] // the env guard must span the await — that's the serialization
#[tokio::test(flavor = "current_thread")]
async fn preload_link_fires_error_on_failed_fetch() {
    let _env_guard = crate::PRIVATE_NET_ENV_LOCK.lock().unwrap();
    // SAFETY: serialized test-only process env mutation.
    unsafe { std::env::set_var("DITING_ALLOW_PRIVATE_NETWORK", "1") };

    // Bind then drop: the port answers connection-refused.
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let p = l.local_addr().unwrap().port();
        drop(l);
        p
    };

    let mut rt = setup_runtime("<html><body></body></html>");
    rt.set_url(&format!("http://127.0.0.1:{}/page", port));
    let result = rt
        .call_function_on_remote(
            r#"async () => {
                    const pre = document.createElement('link');
                    pre.rel = 'preload'; pre.as = 'style';
                    pre.href = '/missing.css';
                    let sawLoad = false;
                    pre.addEventListener('load', () => { sawLoad = true; }, { once: true });
                    const failed = new Promise(r => { pre.onerror = () => r('fired'); });
                    document.head.appendChild(pre);
                    const how = await failed;
                    return { how, sawLoad: String(sawLoad) };
                }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();
    // SAFETY: serialized test-only process env mutation.
    unsafe { std::env::remove_var("DITING_ALLOW_PRIVATE_NETWORK") };

    let v = result.value.unwrap();
    assert_eq!(v["how"], serde_json::json!("fired"));
    assert_eq!(v["sawLoad"], serde_json::json!("false"));
}

/// DOMTokenList.supports() must answer for the lists the spec gives
/// supported tokens (<link> relList, iframe sandbox, and a/area/form
/// relList = noopener/noreferrer/opener - measured in Chrome 145,
/// htmlreflect-truth tokens: supports('preload') is false there, NOT a
/// throw) and throw for the rest (classList, link.sizes). Resource loaders feature-probe via
/// relList.supports("preload") — an unguarded throw there aborts the
/// whole load chain (2captcha's turnstile loader died exactly this way).
#[tokio::test(flavor = "current_thread")]
async fn tokenlist_supported_sets_match_spec() {
    let mut rt = setup_runtime(
        r##"<html><body><a id="x" href="#">a</a><iframe id="f" sandbox="allow-scripts"></iframe><link id="l" rel="stylesheet" href="s.css"></body></html>"##,
    );
    let result = rt
            .evaluate_remote(
                r#"(() => {
                    const out = {};
                    const link = document.getElementById("l");
                    const anchor = document.getElementById("x");
                    const frame = document.getElementById("f");
                    out.linkPreload = link.relList.supports("preload");
                    out.linkModulepreload = link.relList.supports("modulepreload");
                    out.linkNonsense = link.relList.supports("nonsense");
                    try { out.anchorPreload = anchor.relList.supports("preload"); out.anchorNoopener = anchor.relList.supports("noopener"); out.anchorThrows = false; }
                    catch (e) { out.anchorThrows = e instanceof TypeError; }
                    out.sandboxScripts = frame.sandbox.supports("allow-scripts");
                    out.sandboxBogus = frame.sandbox.supports("allow-bogus");
                    try { document.body.classList.supports("x"); out.classThrows = false; }
                    catch (e) { out.classThrows = e instanceof TypeError; }
                    return JSON.stringify(out);
                })()"#,
                false,
                true,
            )
            .await
            .unwrap();
    assert_eq!(
        result.value.unwrap(),
        serde_json::json!(
            r#"{"linkPreload":true,"linkModulepreload":true,"linkNonsense":false,"anchorPreload":false,"anchorNoopener":true,"anchorThrows":false,"sandboxScripts":true,"sandboxBogus":false,"classThrows":true}"#
        ),
        "supported-token sets must match the spec/Chrome shape per element kind"
    );
}

// CSS custom properties end-to-end (#229 residue): --* declared in a
// stylesheet must (a) feed var() substitution in the cascade, (b) be
// readable back through getComputedStyle().getPropertyValue('--*')
// case-sensitively, and (c) survive the inline-style round-trip without
// the kebab-lowercase pass corrupting --mainColor into --main-color.
// background-image rides along raw (longhand only).
#[test]
#[cfg(feature = "screenshot")]
fn test_custom_properties_and_var_substitution() {
    let mut rt = setup_runtime(
        r#"<html><head><style>
          :root { --brand: rgb(200, 10, 10); --card-w: 120px; }
          .card { width: var(--card-w); color: var(--brand); background-image: linear-gradient(to right, var(--brand), blue); }
          .fallback { color: var(--missing, rgb(9, 9, 9)); }
        </style></head><body>
        <div class="card" id="c">x</div>
        <div class="fallback" id="f">y</div>
        </body></html>"#,
    );
    let out = rt
            .evaluate(
                r#"JSON.stringify({
                    color: getComputedStyle(document.getElementById('c')).color,
                    bg: getComputedStyle(document.getElementById('c')).backgroundImage,
                    rootVar: getComputedStyle(document.getElementById('c')).getPropertyValue('--brand'),
                    inheritedVar: getComputedStyle(document.getElementById('c')).getPropertyValue('--card-w'),
                    fallback: getComputedStyle(document.getElementById('f')).color,
                    camelInline: (function() {
                        document.body.style.setProperty('--mainColor', '#123456');
                        return getComputedStyle(document.body).getPropertyValue('--mainColor');
                    })(),
                })"#,
            )
            .unwrap();
    println!("custom props diagnostics: {out}");
    let v: serde_json::Value = serde_json::from_str(out.as_str().unwrap()).unwrap();
    assert_eq!(
        v["color"],
        serde_json::json!("rgb(200, 10, 10)"),
        "var() substitutes in the cascade"
    );
    assert_eq!(
        v["bg"],
        serde_json::json!("linear-gradient(to right, rgb(200, 10, 10), rgb(0, 0, 255))"),
        "vars substitute AND stops re-serialize Chrome-style (#17: blue → rgb(0, 0, 255))"
    );
    assert_eq!(
        v["rootVar"],
        serde_json::json!("rgb(200, 10, 10)"),
        "--brand readable on descendants"
    );
    assert_eq!(
        v["inheritedVar"],
        serde_json::json!("120px"),
        "--card-w inherits from :root"
    );
    assert_eq!(
        v["fallback"],
        serde_json::json!("rgb(9, 9, 9)"),
        "var() fallback applies"
    );
    assert_eq!(
        v["camelInline"],
        serde_json::json!("#123456"),
        "--mainColor survives case-sensitively"
    );
}

#[test]
fn test_cssom_setter_rejects_invalid_length_values() {
    // #148: invalid values are silent no-ops that keep the previous
    // declaration (Chrome headless ground truth: style.left='NaNpx'
    // reads back ''). The door covers the pure length/percentage family;
    // custom properties and judgement-proof values stay permissive.
    let mut rt = setup_runtime(r#"<div id="el"></div>"#);
    let result = rt.evaluate(r#"
            const s = document.getElementById('el').style;
            s.left = 'NaNpx';
            const nanRejected = s.left;
            s.left = '10px';
            s.left = 'banana';
            const keepOld = s.left;
            const moreRejects = (() => {
                s.top = 'undefinedpx'; const a = s.top;
                s.top = 'Infinitypx'; const b = s.top;
                s.top = '[object Object]'; const c = s.top;
                s.top = '10'; const d = s.top;
                s.top = '10pxpx'; const e = s.top;
                return [a, b, c, d, e];
            })();
            s.left = '0';
            const zero = s.left;
            s.width = '-5.5%';
            const pct = s.width;
            s.left = 'auto';
            const auto = s.left;
            s.margin = '5px 10px';
            const shorthand = s.margin;
            s.paddingTop = 'calc(10px + 2em)';
            const calc = s.paddingTop;
            s.borderTopWidth = 'thin';
            const thin = s.borderTopWidth;
            s.setProperty('--x', 'NaNpx anything');
            const custom = s.getPropertyValue('--x');
            s.cssText = 'left: NaNpx; color: red';
            const partial = s.cssText;
            return [nanRejected, keepOld, moreRejects, zero, pct, auto, shorthand, calc, thin, custom, partial];
        "#).unwrap();
    assert_eq!(
        result,
        serde_json::json!([
            "",
            "10px",
            ["", "", "", "", ""],
            "0",
            "-5.5%",
            "auto",
            "5px 10px",
            "calc(2em + 10px)",
            "thin",
            "NaNpx anything",
            "color: red;"
        ])
    );
}

#[test]
fn test_style_attribute_syncs_both_directions() {
    // CSSStyleDeclaration was in-memory only: parsed inline styles were
    // invisible to el.style.*, and el.style.x = … never reached the
    // attribute or serialization.
    let mut rt = setup_runtime(r#"<div id="el" style="color: red"></div>"#);
    let result = rt
        .evaluate(
            r#"
            const el = document.getElementById('el');
            const before = el.style.color;
            el.style.color = 'blue';
            const attrAfterSet = el.getAttribute('style');
            el.setAttribute('style', 'margin: 5px');
            const margin = el.style.margin;
            const colorGone = el.style.color;
            el.style.removeProperty('margin');
            return [before, attrAfterSet, margin, colorGone, el.getAttribute('style')];
        "#,
        )
        .unwrap();
    assert_eq!(
        result,
        serde_json::json!(["red", "color: blue;", "5px", "", ""])
    );
}

/// #196: the CSSOM face of the display gate — a replaced element
/// (textarea) VISIBLE at parse time must vanish when the page hides it
/// with a runtime `style.display = 'none'` write. The write rides the
/// same restyle → recascade → layout-rebuild path as an attribute, and
/// build_replaced_leaf's gate closes every attach site, so the control
/// loses its box (gBCR/offsets zero) instead of painting its value —
/// the raw `<style …>` template text baidu/sina ship in hidden
/// textareas.
#[cfg(feature = "screenshot")]
#[test]
fn test_cssom_display_none_write_hides_replaced_element() {
    let mut rt = setup_runtime(
        r#"<html><body><textarea id="ta">&lt;style id="css_result"&gt;#ftCon{display:none}&lt;/style&gt;</textarea><p id="p">hello</p></body></html>"#,
    );
    let result = rt
        .evaluate(
            r#"
            const ta = document.getElementById("ta");
            const before = [ta.getBoundingClientRect().width, ta.getBoundingClientRect().height];
            ta.style.display = "none";
            const after = [ta.getBoundingClientRect().width, ta.getBoundingClientRect().height,
                           ta.offsetWidth, ta.offsetHeight];
            const p = document.getElementById("p").getBoundingClientRect();
            return [before[0] > 0, before[1] > 0, after, p.height > 0];
        "#,
        )
        .unwrap();
    let parts = result.as_array().expect("array result");
    assert_eq!(
        parts[0],
        serde_json::json!(true),
        "visible at parse: real box before the write"
    );
    assert_eq!(parts[1], serde_json::json!(true));
    assert_eq!(
        parts[2],
        serde_json::json!([0, 0, 0, 0]),
        "CSSOM display:none write must rebuild layout to a hidden box"
    );
    assert_eq!(
        parts[3],
        serde_json::json!(true),
        "rest of the page keeps rendering"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn test_style_element_load_event_on_insert() {
    // blitz#863 family 3: a dynamically connected <style> fires `load` as a
    // task (diting's CSS parser drops @import, so there is nothing to wait
    // for beyond the element's own text). Initial-markup <style> elements
    // come through __prepareInitialStylesheets instead — page.rs invokes it
    // before the script loop (see initial_parse_stylesheets_fire_load test).
    let mut rt = setup_runtime("<html><head></head><body></body></html>");
    let script = r#"async () => {
        const s = document.createElement('style');
        s.textContent = '.x { color: red; }';
        const fired = new Promise(r => s.addEventListener('load', (e) =>
            r([e.type, e instanceof Event, e.target === s, e.bubbles])));
        document.head.appendChild(s);
        await Promise.race([fired, new Promise(r => setTimeout(r, 2000))]);
        return fired;
    }"#;
    let result = rt
        .call_function_on_remote(script, None, &[], true, true)
        .await
        .unwrap();
    assert_eq!(
        result.value.unwrap(),
        serde_json::json!(["load", true, true, false])
    );
}

/// Batch-78 leftover: initial-parse `<style>`/`<link rel=stylesheet>` also
/// fire `load`. In Chrome those events are queued as tasks once each sheet
/// applies, and an inline script registering a listener during the parse
/// still catches them — page.rs reproduces that ordering by invoking
/// __prepareInitialStylesheets BEFORE the script loop, so the 0ms tasks land
/// between script executions. This test mirrors the exact page.rs sequence:
/// initial-sheets call, then an "inline script" registering listeners, then
/// the pump. The <link> leg rides the async fetch here (no navigation
/// prefetch in this harness — production hits the ext-sheet fast path).
#[allow(clippy::await_holding_lock)] // the env guard must span the await — that's the serialization
#[tokio::test(flavor = "current_thread")]
async fn initial_parse_stylesheets_fire_load_for_early_inline_scripts() {
    let _env_guard = crate::PRIVATE_NET_ENV_LOCK.lock().unwrap();
    // SAFETY: serialized test-only process env mutation.
    unsafe { std::env::set_var("DITING_ALLOW_PRIVATE_NETWORK", "1") };

    let css = ".x { color: rgb(9, 9, 9); }";
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        let (mut stream, _) = listener.accept().unwrap();
        let mut buf = [0u8; 4096];
        let _ = stream.read(&mut buf).unwrap();
        let resp = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/css\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
            css.len(),
            css
        );
        stream.write_all(resp.as_bytes()).unwrap();
        stream.flush().unwrap();
    });

    let mut rt = setup_runtime(
        "<html><head>\
         <style id=\"s\">.x { color: red; }</style>\
         <link id=\"l\" rel=\"stylesheet\" href=\"/sheet.css\">\
         </head><body></body></html>",
    );
    rt.set_url(&format!("http://127.0.0.1:{}/page", port));

    // Exactly the line page.rs runs before the script loop.
    rt.execute_script(
        "<initial-sheets>",
        "if (typeof __prepareInitialStylesheets === 'function') __prepareInitialStylesheets();",
    )
    .unwrap();
    // The "inline script": execute_script is synchronous (no event-loop
    // pump), so these listeners land before the queued 0ms tasks fire.
    rt.execute_script(
        "<inline-1>",
        "globalThis.__heard = []; \
         for (const id of ['s', 'l']) { \
           const el = document.getElementById(id); \
           el.addEventListener('load', (e) => { \
             globalThis.__heard.push([id, e.type, e.target === el, e.bubbles]); \
           }); \
         }",
    )
    .unwrap();

    let result = rt
        .call_function_on_remote(
            r#"async () => {
                await new Promise(r => setTimeout(r, 1500));
                const h = globalThis.__heard || [];
                const pick = (id) => h.find(x => x[0] === id) || null;
                return [pick('s'), pick('l')];
            }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();
    // SAFETY: serialized test-only process env mutation.
    unsafe { std::env::remove_var("DITING_ALLOW_PRIVATE_NETWORK") };

    let v = result.value.unwrap();
    assert_eq!(
        v,
        serde_json::json!([["s", "load", true, false], ["l", "load", true, false]]),
        "both initial-parse sheets fire load, catchable by an earlier inline script"
    );
}

/// innerHTML-connected markup gets the same style-load treatment as
/// appendChild-inserted markup: the setter queues the 0ms task, and a
/// listener attached synchronously after the innerHTML write still catches
/// it (no pump happens in between).
#[tokio::test(flavor = "current_thread")]
async fn inner_html_style_element_fires_load() {
    let mut rt = setup_runtime("<html><head></head><body><div id=\"host\"></div></body></html>");
    let script = r#"async () => {
        const host = document.getElementById('host');
        host.innerHTML = '<style id="is">.y { color: blue; }</style>';
        const s = document.getElementById('is');
        const fired = new Promise(r => s.addEventListener('load', (e) =>
            r([e.type, e.target === s])));
        await Promise.race([fired, new Promise(r => setTimeout(r, 2000))]);
        return fired;
    }"#;
    let result = rt
        .call_function_on_remote(script, None, &[], true, true)
        .await
        .unwrap();
    assert_eq!(result.value.unwrap(), serde_json::json!(["load", true]));
}

/// Generated content v1 (batch 99): ::before/::after boxes synthesize into
/// layout. Block pseudos grow the host (the Bootstrap 3 clearfix family —
/// `display:table` coerces to block for flow presence), inline pseudos
/// merge onto the adjacent text run without adding a line, attr() resolves
/// against the host, and content:none cascades but produces no box.
#[cfg(feature = "screenshot")]
#[test]
fn generated_content_before_after_layout() {
    let mut rt = setup_runtime(
        r#"<style>
          body{margin:0}
          .grow::after{content:"";display:block;height:20px}
          .tbl::before{content:"";display:table;height:15px}
          .merge li::before{content:"• "}
          .attr::after{content:attr(data-tip)}
          .none::after{content:none}
        </style>
        <ul class="merge"><li id="li">one</li></ul>
        <ul><li id="liCtrl">one</li></ul>
        <div id="grow" class="grow"></div>
        <div id="tbl" class="tbl"></div>
        <div id="attr" class="attr" data-tip="abc"></div>
        <div id="none" class="none"></div>"#,
    );
    let v = rt
        .evaluate(
            r#"
            const h = (id) => Math.round(document.getElementById(id).getBoundingClientRect().height);
            return { li: h('li'), liCtrl: h('liCtrl'), grow: h('grow'), tbl: h('tbl'), attr: h('attr'), none: h('none') };
        "#,
        )
        .unwrap();
    assert_eq!(
        v["li"], v["liCtrl"],
        "inline ::before merges onto the adjacent run: no extra line"
    );
    assert_eq!(
        v["grow"],
        serde_json::json!(20),
        "block ::after with a height grows the host (clearfix box)"
    );
    assert_eq!(
        v["tbl"],
        serde_json::json!(15),
        "display:table pseudos coerce to block: flow presence, not the table walk"
    );
    assert!(
        v["attr"].as_f64().unwrap_or(0.0) >= 10.0,
        "attr() content on a childless host still produces a line"
    );
    assert_eq!(
        v["none"],
        serde_json::json!(0),
        "content:none cascades but produces no box"
    );
}

/// Batch 105 + #19: counter()/counters() numbering — the css-lists-3 §4.3
/// worked example's canonical shapes: flat 1..n, nested ol joins "3.1", the
/// li after the nested list continues the OUTER counter (inner counter
/// never reaches following siblings of its creator's parent), and a sibling
/// ol restarts because reset shadows previous-sibling-origin counters
/// (§4.4.2). The ::before face keeps the functional shape (#19), so the
/// numbering itself is asserted by width-parity against literal-content
/// controls — identical construction (same rule shape, same merge into the
/// li's text run), so widths are equal iff resolution produced exactly the
/// control's text.
#[cfg(feature = "screenshot")]
#[test]
fn counters_numbering_scoping_and_restart() {
    let mut rt = setup_runtime(
        r#"<style>
          ol{counter-reset:item;list-style:none;margin:0;padding:0}
          li{margin:0;padding:0}
          li::before{counter-increment:item;content:counters(item,".") " "}
          li.m1::before{content:"1 "}
          li.m31::before{content:"3.1 "}
          li.m4::before{content:"4 "}
        </style>
        <ol>
          <li id="a">alpha</li>
          <li id="b">beta</li>
          <li id="c">gamma<ol><li id="d">delta</li></ol></li>
          <li id="e">epsilon</li>
        </ol>
        <ol><li id="f">zeta</li></ol>
        <ol><li class="m1" id="ca">alpha</li></ol>
        <ol><li class="m31" id="cd">delta</li></ol>
        <ol><li class="m4" id="ce">epsilon</li></ol>
        <ol><li class="m1" id="cf">zeta</li></ol>"#,
    );
    let read = |rt: &mut JsRuntime, expr: &str| -> String {
        match rt.evaluate(expr) {
            Ok(serde_json::Value::String(s)) => s,
            other => panic!("{expr} -> {other:?}"),
        }
    };
    // #19: every ::before face serves the authored functional shape.
    for id in ["a", "b", "c", "d", "e", "f"] {
        assert_eq!(
            read(
                &mut rt,
                &format!(
                    "getComputedStyle(document.getElementById('{id}'),'::before').getPropertyValue('content')"
                )
            ),
            r#"counters(item, ".") " ""#,
            "{id} face"
        );
    }
    let width = |rt: &mut JsRuntime, id: &str| -> f64 {
        rt.evaluate(&format!(
            "document.getElementById('{id}').getBoundingClientRect().width"
        ))
        .unwrap()
        .as_f64()
        .unwrap_or(-1.0)
    };
    let parity = |rt: &mut JsRuntime, probe: &str, ctl: &str| {
        let (p, c) = (width(rt, probe), width(rt, ctl));
        assert!(
            (p - c).abs() < 0.5,
            "{probe} resolved text width {p} != {ctl} {c}"
        );
    };
    parity(&mut rt, "a", "ca");
    parity(&mut rt, "d", "cd");
    parity(&mut rt, "e", "ce");
    parity(&mut rt, "f", "cf");
}

/// Batch 105 + #19: counter style formatting, implicit-zero counters,
/// same-element reset+increment composition (reset then increment → 6), and
/// the gCS faces keeping the source shape functional (Chrome parity). The
/// resolved values ride `content_resolved` (invisible to JS by design), so
/// the formatting is asserted by width-parity against literal-content
/// control spans — equal widths iff resolution produced the control's text.
#[cfg(feature = "screenshot")]
#[test]
fn counter_styles_composition_and_host_face() {
    let mut rt = setup_runtime(
        r#"<style>
          .r::before{content:counter(x, upper-roman) " "}
          .rc::before{content:"III "}
          .al::before{content:counter(y, lower-alpha) " "}
          .ci::before{content:counter(n) " "}
          .cic::before{content:"6 "}
          .z::before{content:counter(ghost)}
          .zc::before{content:"0"}
          #h{content:counter(w, upper-roman) " " attr(data-k)}
        </style>
        <div style="counter-reset:x 3"><span class="r"></span></div>
        <div><span class="rc"></span></div>
        <div style="counter-reset:y"><span class="al"></span></div>
        <span class="ci" style="counter-reset:n 5;counter-increment:n"></span><span class="cic"></span>
        <span class="z"></span><span class="zc"></span>
        <span id="h" data-k="K"></span>"#,
    );
    let read = |rt: &mut JsRuntime, expr: &str| -> String {
        match rt.evaluate(expr) {
            Ok(serde_json::Value::String(s)) => s,
            other => panic!("{expr} -> {other:?}"),
        }
    };
    let face = |rt: &mut JsRuntime, sel: &str| -> String {
        read(
            rt,
            &format!(
                "getComputedStyle(document.querySelector('{sel}'),'::before').getPropertyValue('content')"
            ),
        )
    };
    // #19: functional shape, both counter() spellings.
    assert_eq!(face(&mut rt, ".r"), r#"counter(x, upper-roman) " ""#);
    assert_eq!(face(&mut rt, ".al"), r#"counter(y, lower-alpha) " ""#);
    assert_eq!(face(&mut rt, ".ci"), r#"counter(n) " ""#);
    assert_eq!(face(&mut rt, ".z"), "counter(ghost)");
    // Host face: source shape round-trips functional notation.
    assert_eq!(
        read(
            &mut rt,
            "getComputedStyle(document.getElementById('h')).content"
        ),
        "counter(w, upper-roman) \" \" attr(data-k)"
    );
    let width = |rt: &mut JsRuntime, sel: &str| -> f64 {
        rt.evaluate(&format!(
            "document.querySelector('{sel}').getBoundingClientRect().width"
        ))
        .unwrap()
        .as_f64()
        .unwrap_or(-1.0)
    };
    let parity = |rt: &mut JsRuntime, probe: &str, ctl: &str| {
        let (p, c) = (width(rt, probe), width(rt, ctl));
        assert!(
            (p - c).abs() < 0.5,
            "{probe} resolved text width {p} != {ctl} {c}"
        );
    };
    parity(&mut rt, ".r", ".rc"); // reset to 3 renders upper-roman III
    parity(&mut rt, ".ci", ".cic"); // reset 5 then increment on the same element
    parity(&mut rt, ".z", ".zc"); // a name never reset resolves to 0
}

/// #19 (Chrome-diff battery): the pseudo's computed content keeps its
/// functional shape — Chrome's gCS serves `counter(c) ". "` while the box
/// renders `1. `. The flattened text lives on `content_resolved` for the
/// box builder and never leaks into the CSSOM face.
#[cfg(feature = "screenshot")]
#[test]
fn pseudo_content_functional_shape_and_render() {
    let mut rt = setup_runtime(
        r#"<style>
          li{counter-increment:c}
          li::before{content:counter(c) ". "}
          li.one::before{content:"1. "}
        </style>
        <ul style="list-style:none;margin:0;padding:0">
          <li id="a">x</li>
          <li class="one" id="ctl">x</li>
        </ul>"#,
    );
    let read = |rt: &mut JsRuntime, expr: &str| -> String {
        match rt.evaluate(expr) {
            Ok(serde_json::Value::String(s)) => s,
            other => panic!("{expr} -> {other:?}"),
        }
    };
    // The battery face: functional shape, counter unresolved.
    assert_eq!(
        read(
            &mut rt,
            "getComputedStyle(document.getElementById('a'),'::before').getPropertyValue('content')"
        ),
        r#"counter(c) ". ""#
    );
    // Literal strings keep their plain quoted face.
    assert_eq!(
        read(
            &mut rt,
            "getComputedStyle(document.getElementById('ctl'),'::before').getPropertyValue('content')"
        ),
        r#""1. ""#
    );
    // And the box still renders the resolved `1. ` (width parity against
    // the literal control: same merge into the same li text run).
    let widths: Vec<f64> = ["a", "ctl"]
        .into_iter()
        .map(|id| {
            rt.evaluate(&format!(
                "document.getElementById('{id}').getBoundingClientRect().width"
            ))
            .unwrap()
            .as_f64()
            .unwrap_or(-1.0)
        })
        .collect();
    assert!(
        (widths[0] - widths[1]).abs() < 0.5,
        "resolved counter text width {:?} != literal control {:?}",
        widths[0],
        widths[1]
    );
}

/// Batch 105 + #19: quotes — the gCS face keeps the open-quote/close-quote
/// keywords (the glyph is a walk-time used value: it depends on the
/// document-position quote depth, which a computed value cannot see). The
/// depth-pair selection, the `quotes: none` emptying and the property-less
/// curly default are asserted by width-parity against literal-glyph
/// controls with identical box shapes.
#[cfg(feature = "screenshot")]
#[test]
fn quotes_depth_pairs_none_and_default() {
    let mut rt = setup_runtime(
        r#"<style>
          .o::before{content:open-quote}
          .o::after{content:close-quote}
          #nn{quotes:none}
          #nn::before{content:open-quote}
          #dd::before{content:open-quote}
          #dd::after{content:close-quote}
          .kc::before{content:"«"}
          .kc::after{content:"»"}
          .ki::before{content:"‹"}
          .ki::after{content:"›"}
          .kd::before{content:"“"}
          .kd::after{content:"”"}
        </style>
        <div style="quotes: '«' '»' '‹' '›'">
          <span class="o" id="oo"><span class="o" id="oi"></span></span>
          <span class="kc" id="ck"><span class="ki"></span></span>
          <span class="ki" id="ci"></span>
        </div>
        <span id="dd"></span><span class="kd" id="cd"></span>
        <span id="nn"></span><span id="bare"></span>"#,
    );
    let read = |rt: &mut JsRuntime, expr: &str| -> String {
        match rt.evaluate(expr) {
            Ok(serde_json::Value::String(s)) => s,
            other => panic!("{expr} -> {other:?}"),
        }
    };
    let face = |rt: &mut JsRuntime, id: &str, pseudo: &str| -> String {
        read(
            rt,
            &format!(
                "getComputedStyle(document.getElementById('{id}'),'{pseudo}').getPropertyValue('content')"
            ),
        )
    };
    // #19: the keywords persist on every face — outer, inner, none, default.
    for id in ["oo", "oi", "dd", "nn"] {
        assert_eq!(face(&mut rt, id, "::before"), "open-quote", "{id} face");
    }
    for id in ["oo", "oi", "dd"] {
        assert_eq!(face(&mut rt, id, "::after"), "close-quote", "{id} face");
    }
    let width = |rt: &mut JsRuntime, id: &str| -> f64 {
        rt.evaluate(&format!(
            "document.getElementById('{id}').getBoundingClientRect().width"
        ))
        .unwrap()
        .as_f64()
        .unwrap_or(-1.0)
    };
    let parity = |rt: &mut JsRuntime, probe: &str, ctl: &str| {
        let (p, c) = (width(rt, probe), width(rt, ctl));
        assert!(
            (p - c).abs() < 0.5,
            "{probe} resolved glyph width {p} != {ctl} {c}"
        );
    };
    // Inner: depth-1 pair ‹›; outer: depth-0 pair «» around the inner box.
    parity(&mut rt, "oi", "ci");
    parity(&mut rt, "oo", "ck");
    // Property-less default is the curly double pair.
    parity(&mut rt, "dd", "cd");
    // quotes:none renders nothing — the span stays empty-width like a
    // pseudo-less bare span.
    parity(&mut rt, "nn", "bare");
}

#[tokio::test(flavor = "current_thread")]
async fn test_css_supports_probes() {
    // CSS.supports routes to the Rust @supports evaluator. doudian probes
    // it ~15k times during boot; a throw or a wrong answer there detours
    // the app into polyfill paths.
    let mut rt = setup_runtime("<html><body></body></html>");
    let script = r#"() => [
            CSS.supports('display', 'flex'),
            CSS.supports('display', 'not-a-real-value'),
            CSS.supports('(display: flex)'),
            CSS.supports('(display: bogus)'),
            CSS.supports('not (display: flex)'),
            CSS.supports('not (display: bogus)'),
            CSS.supports('(display: flex) and (display: bogus)'),
            CSS.supports('(display: flex) or (display: bogus)'),
            CSS.supports(':hover'),
            CSS.supports(':bogus-pseudo'),
            // #20: these three stay FALSE on purpose — Chrome says true,
            // but the engine has none of the layout behind them (anchor
            // positioning resolution, subgrid track inheritance — taffy
            // pins no subgrid, scroll-timeline sampling). Saying true
            // would flip feature-detected pages onto paths this layout
            // cannot honor; the honest answer routes them to working
            // fallbacks. Flip ONLY when the layout lands.
            CSS.supports('anchor-name', '--a'),
            CSS.supports('grid-template-columns', 'subgrid'),
            CSS.supports('animation-timeline', 'scroll()'),
        ]"#;
    let result = rt
        .call_function_on_remote(script, None, &[], true, true)
        .await
        .unwrap();
    assert_eq!(
        result.value.unwrap(),
        serde_json::json!([
            true, false, true, false, false, true, false, true, true, false, false, false, false
        ])
    );
}

#[tokio::test(flavor = "current_thread")]
async fn test_nth_child_of_selector_and_register_property() {
    // Chrome truth (headless Chrome, 2026-10-22).
    let mut rt = setup_runtime(
        "<html><body><ul><li class=a>1<li>2<li class=a>3<li class=a>4</ul></body></html>",
    );
    let v = rt
            .evaluate(
                "(() => { const r = [];
                  for (const sel of ['li:nth-child(2 of .a)', 'li:nth-child(2n of .a)', 'li:nth-child(odd of .a)', 'li:nth-last-child(1 of .a)'])
                    r.push([...document.querySelectorAll(sel)].map(e => e.textContent).join());
                  const T = (f) => { try { f(); return 'ok'; } catch (e) { return e.name; } };
                  r.push(CSS.registerProperty.length);
                  r.push(T(() => CSS.registerProperty({ name: '--a', syntax: '*' })));
                  r.push(T(() => CSS.registerProperty({ name: 'a', syntax: '*', inherits: false })));
                  r.push(T(() => CSS.registerProperty({ name: '--b', syntax: '*', inherits: false })));
                  r.push(T(() => CSS.registerProperty({ name: '--b', syntax: '*', inherits: false })));
                  r.push(T(() => CSS.registerProperty({ name: '--c', syntax: '<length>', inherits: false })));
                  r.push(T(() => CSS.registerProperty({ name: '--d', syntax: '<length>', inherits: false, initialValue: 'red' })));
                  r.push(T(() => CSS.registerProperty({ name: '--e', syntax: '<length>', inherits: false, initialValue: '2em' })));
                  r.push(T(() => CSS.registerProperty({ name: '--f', syntax: '<bogus>', inherits: false, initialValue: '1' })));
                  r.push(T(() => CSS.registerProperty({ name: '--g', syntax: '<length>|auto', inherits: true, initialValue: '10px' })));
                  const cs = getComputedStyle(document.documentElement);
                  r.push(cs.getPropertyValue('--g') + '|' + JSON.stringify(cs.getPropertyValue('--b')));
                  return r.join('\\n'); })()",
            )
            .unwrap();
    // CSS Properties & Values 1 (2025): `inherits` defaults to `true` and
    // `initialValue` is optional for any syntax (defaulting to guaranteed-invalid),
    // matching WPT `css/css-properties-values-api/register-property.html`.
    assert_eq!(
        v,
        "3\n3\n1,4\n4\n1\nok\nSyntaxError\nok\nInvalidModificationError\nok\nSyntaxError\nSyntaxError\nSyntaxError\nok\n10px|\"\""
    );
}

#[tokio::test(flavor = "current_thread")]
async fn test_adopted_stylesheets_join_the_cascade() {
    // Chrome truth (headless Chrome, 2026-10-22): constructable sheets
    // adopted by the document / a shadow root style the page; edits to an
    // adopted sheet and removal from the list are live; insertRule
    // defaults to index 0.
    let mut rt = setup_runtime("<html><body><p id=p>x</p><div id=host></div></body></html>");
    let v = rt
            .evaluate(
                "(() => { const r = []; const c = (i) => getComputedStyle(document.getElementById(i)).color;
                  r.push(c('p'));
                  const s = new CSSStyleSheet(); s.replaceSync('#p{color:red}');
                  document.adoptedStyleSheets = [s]; r.push(c('p'));
                  s.replaceSync('#p{color:blue}'); r.push(c('p'));
                  s.insertRule('#p{color:green}'); r.push(c('p'));
                  document.adoptedStyleSheets = []; r.push(c('p'));
                  const sr = host.attachShadow({ mode: 'open' }); sr.innerHTML = '<b id=q>q</b>';
                  const t = new CSSStyleSheet(); t.replaceSync('b{color:red}'); sr.adoptedStyleSheets = [t];
                  r.push(getComputedStyle(sr.getElementById('q')).color);
                  let err = 'none'; try { document.adoptedStyleSheets = [{}]; } catch (e) { err = e.name; }
                  r.push(err);
                  return r.join('|'); })()",
            )
            .unwrap();
    assert_eq!(
        v,
        "rgb(0, 0, 0)|rgb(255, 0, 0)|rgb(0, 0, 255)|rgb(0, 0, 255)|rgb(0, 0, 0)|rgb(255, 0, 0)|TypeError"
    );
}

/// A shadow-adopted `:host` custom property is readable on the host.
/// Chrome 157: `getComputedStyle(host).getPropertyValue('--reading')` is the
/// declared value, quotes included.
#[tokio::test(flavor = "current_thread")]
async fn test_shadow_adopted_host_custom_property() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let v = rt
        .evaluate(
            r#"(() => {
              class G extends HTMLElement {
                connectedCallback() {
                  const shadow = this.attachShadow({ mode: 'open' });
                  const sheet = new CSSStyleSheet();
                  sheet.replaceSync(":host{--reading:'72%';--status:'运行中'}");
                  shadow.adoptedStyleSheets = [sheet];
                  shadow.innerHTML = '<div class="val"></div>';
                }
              }
              customElements.define('g-host', G);
              const el = document.createElement('g-host');
              document.body.appendChild(el);
              const cs = getComputedStyle(el);
              return cs.getPropertyValue('--reading').trim() + '|' + cs.getPropertyValue('--status').trim();
            })()"#,
        )
        .unwrap();
    assert_eq!(v, "'72%'|'运行中'");
}

#[tokio::test(flavor = "current_thread")]
async fn test_shadow_adopted_shared_sheet_dedups_host_tokens() {
    let mut rt = setup_runtime("<html><body><div id='a'></div><div id='b'></div></body></html>");
    let v = rt
        .evaluate(
            r#"(() => {
              const shared = new CSSStyleSheet();
              shared.replaceSync(':host{color:rgb(10, 20, 30)} .inner{color:rgb(40, 50, 60)}');
              const a = document.getElementById('a');
              const b = document.getElementById('b');
              const sa = a.attachShadow({ mode: 'open' });
              const sb = b.attachShadow({ mode: 'open' });
              sa.adoptedStyleSheets = [shared];
              sb.adoptedStyleSheets = [shared];
              const noSyntheticAttr = !a.hasAttribute('data-diting-css-host')
                && !b.hasAttribute('data-diting-css-host');
              const c1 = getComputedStyle(a).color + '|' + getComputedStyle(b).color;
              sa.adoptedStyleSheets = [];
              const c2 = getComputedStyle(a).color + '|' + getComputedStyle(b).color;
              return [noSyntheticAttr, c1, c2, a.hasAttribute('data-diting-css-host')].join('::');
            })()"#,
        )
        .unwrap();
    assert_eq!(
        v,
        "true::rgb(10, 20, 30)|rgb(10, 20, 30)::rgb(0, 0, 0)|rgb(10, 20, 30)::false"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn test_shadow_stylesheets_do_not_bleed_into_light_dom_or_sibling_shadows() {
    let mut rt = setup_runtime(
        "<html><body>\
         <div id='light-h' class='c-heading-4'>What's new</div>\
         <div id='host-a'></div>\
         <div id='host-b'></div>\
         </body></html>",
    );
    let v = rt
        .evaluate(
            r#"(() => {
              const sa = document.getElementById('host-a').attachShadow({ mode: 'open' });
              sa.innerHTML = '<style>.c-heading-4 { display: none; } .only-a { color: rgb(12, 34, 56); }</style>'
                + '<div id="in-a" class="c-heading-4">Hidden inside A</div><span id="sp-a" class="only-a">A</span>';
              const sb = document.getElementById('host-b').attachShadow({ mode: 'open' });
              sb.innerHTML = '<div id="in-b" class="c-heading-4">Visible inside B</div><span id="sp-b" class="only-a">B</span>';
              const sheetB = new CSSStyleSheet();
              sheetB.replaceSync('div { display: none; }');
              sb.adoptedStyleSheets = [sheetB];
              const lightDisp = getComputedStyle(document.getElementById('light-h')).display;
              const inADisp = getComputedStyle(sa.getElementById('in-a')).display;
              const inBDisp = getComputedStyle(sb.getElementById('in-b')).display;
              const spAColor = getComputedStyle(sa.getElementById('sp-a')).color;
              const spBColor = getComputedStyle(sb.getElementById('sp-b')).color;
              sb.adoptedStyleSheets = [];
              const inBAfterClear = getComputedStyle(sb.getElementById('in-b')).display;
              return [lightDisp, inADisp, inBDisp, spAColor, spBColor, inBAfterClear].join('|');
            })()"#,
        )
        .unwrap();
    assert_eq!(
        v, "block|none|none|rgb(12, 34, 56)|rgb(0, 0, 0)|block",
        "W3C CSS Scoping §3.1: shadow <style> and shadowRoot.adoptedStyleSheets must stay tree-scoped"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn test_adopted_stylesheets_100_shadow_hosts_scale_and_isolation() {
    let mut rt = setup_runtime("<html><body><div id='root'></div></body></html>");
    let v = rt
        .evaluate(
            r#"(() => {
              const s1 = new CSSStyleSheet();
              s1.replaceSync(':host{color:rgb(11, 22, 33)} .p{color:rgb(1, 2, 3)}');
              const s2 = new CSSStyleSheet();
              s2.replaceSync(':host{color:rgb(44, 55, 66)}');
              const root = document.getElementById('root');
              const g1 = [], g2 = [];
              for (let i = 0; i < 100; i++) {
                const el = document.createElement('div');
                const sr = el.attachShadow({ mode: 'open' });
                sr.innerHTML = '<span class="p">item</span>';
                sr.adoptedStyleSheets = [s1];
                root.appendChild(el);
                g1.push(el);
              }
              for (let i = 0; i < 20; i++) {
                const el = document.createElement('div');
                const sr = el.attachShadow({ mode: 'open' });
                sr.innerHTML = '<span class="p">item</span>';
                sr.adoptedStyleSheets = [s2];
                root.appendChild(el);
                g2.push(el);
              }
              const anySyntheticAttr = g1.some((e) => e.hasAttribute('data-diting-css-host'))
                || g2.some((e) => e.hasAttribute('data-diting-css-host'));
              const c1 = getComputedStyle(g1[0]).color + '|' + getComputedStyle(g1[99]).color;
              const c2 = getComputedStyle(g2[0]).color + '|' + getComputedStyle(g2[19]).color;
              const innerColors = getComputedStyle(g1[99].shadowRoot.querySelector('.p')).color
                + '|' + getComputedStyle(g2[19].shadowRoot.querySelector('.p')).color;
              g1[0].shadowRoot.adoptedStyleSheets = [];
              const afterClear = getComputedStyle(g1[0]).color + '|' + getComputedStyle(g1[99]).color
                + '|' + getComputedStyle(g1[0].shadowRoot.querySelector('.p')).color
                + '|' + getComputedStyle(g1[99].shadowRoot.querySelector('.p')).color;
              return JSON.stringify({
                anySyntheticAttr,
                c1,
                c2,
                innerColors,
                afterClear,
              });
            })()"#,
        )
        .unwrap();
    let o: serde_json::Value = serde_json::from_str(v.as_str().unwrap()).unwrap();
    assert_eq!(o["anySyntheticAttr"], false);
    assert_eq!(o["c1"], "rgb(11, 22, 33)|rgb(11, 22, 33)");
    assert_eq!(o["c2"], "rgb(44, 55, 66)|rgb(44, 55, 66)");
    assert_eq!(o["innerColors"], "rgb(1, 2, 3)|rgb(44, 55, 66)");
    assert_eq!(
        o["afterClear"],
        "rgb(0, 0, 0)|rgb(11, 22, 33)|rgb(0, 0, 0)|rgb(1, 2, 3)"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn test_cssom_rule_tree_and_style_sheet_writes_reach_the_cascade() {
    // Chrome truth (headless Chrome, 2026-10-22): rule classes/types,
    // cssText spelling, nested rules, insertRule errors, and insertRule on a
    // <style> sheet restyling the page (the CSS-in-JS path).
    let mut rt = setup_runtime(
        "<html><head><style id=st>
              @import url(\"other.css\") screen;
              a,b  >  i{color:red}
              @media (min-width:100px) and (max-width:9000px){p{margin-top:3px}}
              @layer base,theme;
              @layer base{d{color:green}}
              @keyframes spin{from{opacity:0}to{opacity:1}}
              @property --x{syntax:\"<length>\";inherits:false;initial-value:0px}
             </style></head><body><p id=p>x</p></body></html>",
    );
    let v = rt
            .evaluate(
                "(() => { const sh = document.getElementById('st').sheet; const r = [];
                  r.push([...sh.cssRules].map(x => x.constructor.name + ':' + x.type).join());
                  const F = n => [...sh.cssRules].find(x => x.constructor.name === n);
                  r.push(sh.cssRules[1].cssText);
                  const m = F('CSSMediaRule');
                  r.push(m.cssText.replace(/\\n/g, '~'));
                  r.push(m.conditionText + '|' + m.cssRules.length + '|' + m.cssRules[0].selectorText + '|' + (m.parentStyleSheet === sh));
                  r.push(F('CSSLayerStatementRule').cssText + '|' + F('CSSLayerBlockRule').name);
                  r.push(F('CSSKeyframesRule').name + '|' + F('CSSKeyframesRule').cssRules[0].keyText + '|' + F('CSSKeyframesRule').cssRules[1].keyText);
                  r.push(F('CSSPropertyRule').name + '|' + F('CSSPropertyRule').syntax + '|' + F('CSSPropertyRule').inherits + '|' + F('CSSPropertyRule').initialValue);
                  r.push(F('CSSImportRule').href + '|' + F('CSSImportRule').media.mediaText);
                  const T = f => { try { return String(f()); } catch (e) { return e.name; } };
                  r.push(T(() => sh.insertRule('not a rule')) + ',' + T(() => sh.insertRule('p{color:red}', 999)) + ',' + T(() => sh.deleteRule(999)) + ',' + T(() => sh.insertRule('p{color:red}', 0)));
                  const p = document.getElementById('p'); const before = getComputedStyle(p).color;
                  sh.insertRule('#p{color:rgb(1,2,3)}', sh.cssRules.length);
                  r.push(before + '->' + getComputedStyle(p).color);
                  sh.deleteRule(sh.cssRules.length - 1); r.push(getComputedStyle(p).color);
                  m.insertRule('#p{margin-top:7px}'); r.push(getComputedStyle(p).marginTop);
                  const cs = new CSSStyleSheet(); cs.replaceSync('x{color:red}y{color:blue}'); r.push(cs.cssRules.length + ' ' + cs.cssRules[1].cssText);
                  return r.join('|'); })()",
            )
            .unwrap();
    assert_eq!(
        v,
        "CSSImportRule:3,CSSStyleRule:1,CSSMediaRule:4,CSSLayerStatementRule:0,CSSLayerBlockRule:0,CSSKeyframesRule:7,CSSPropertyRule:0\
|a, b > i { color: red; }\
|@media (min-width: 100px) and (max-width: 9000px) {~  p { margin-top: 3px; }~}\
|(min-width: 100px) and (max-width: 9000px)|1|p|true\
|@layer base, theme;|base\
|spin|0%|100%\
|--x|<length>|false|0px\
|other.css|screen\
|SyntaxError,IndexSizeError,IndexSizeError,HierarchyRequestError\
|rgb(0, 0, 0)->rgb(1, 2, 3)\
|rgb(0, 0, 0)\
|7px\
|2 y { color: blue; }"
    );
}

#[tokio::test]
async fn test_at_scope_roots_rules_and_honours_the_lower_bound() {
    // Chrome truth: rules inside @scope (root) only hit descendants of the
    // root, `:scope` is the root itself, and `to (limit)` stops at the limit.
    let mut rt = setup_runtime(
        "<html><head><style>
              @scope (.s) { p { color: red } :scope { margin-top: 7px } }
              @scope (.t) to (.lim) { em { color: blue } }
             </style></head><body>
              <div class=s id=r><p id=in>x</p></div><p id=out>y</p>
              <div class=t><em id=e1>a</em><div class=lim><em id=e2>b</em></div></div>
             </body></html>",
    );
    let v = rt
            .evaluate(
                "(() => { const c = i => getComputedStyle(document.getElementById(i));
                  return [c('in').color, c('out').color, c('r').marginTop, c('e1').color, c('e2').color].join('|'); })()",
            )
            .unwrap();
    assert_eq!(
        v,
        "rgb(255, 0, 0)|rgb(0, 0, 0)|7px|rgb(0, 0, 255)|rgb(0, 0, 0)"
    );
}

/// cssom_sheets.js ratchet split (JS-SURFACE-PLAN step 3): StyleSheet /
/// CSSStyleSheet, the document.styleSheets backing and adoptedStyleSheets
/// left bootstrap.js. Pins the inheritance surgery, per-element sheet
/// identity, StyleSheetList shape, and that the lexical-const helpers did
/// not mint window properties.
#[test]
fn cssom_sheets_identity_list_and_adoption() {
    let mut rt = setup_runtime(
        "<html><head><style id='s'>a{color:red}b{margin:0}</style></head><body></body></html>",
    );
    let out = rt
        .evaluate(
            r#"
        (function () {
            var el = document.getElementById('s');
            var sh = el.sheet;
            var list = document.styleSheets;
            var ctorThrows = false;
            try { new StyleSheet(); } catch (e) { ctorThrows = e instanceof TypeError; }
            var c = new CSSStyleSheet();
            var detached = document.createElement('style').sheet;
            document.adoptedStyleSheets = [c];
            var bad = null;
            try { document.adoptedStyleSheets = [{}]; } catch (e) { bad = e.constructor.name; }
            var names = Object.getOwnPropertyNames(globalThis);
            return JSON.stringify({
                same: el.sheet === sh, owner: sh.ownerNode === el, rules: sh.cssRules.length,
                listLen: list.length, listItem: list.item(0) === sh, listIdx: list[0] === sh,
                notArray: typeof list.push, ctorThrows: ctorThrows,
                inherit: c instanceof StyleSheet && c instanceof CSSStyleSheet,
                type: sh.type, detached: detached, adopted: document.adoptedStyleSheets.length,
                bad: bad,
                leak: ['_sheetList','_elementSheet','_sheetFromCssText','_extSheetBodies','_parseSheetRules']
                        .filter(function (n) { return names.indexOf(n) >= 0; }),
            });
        })()
        "#,
        )
        .unwrap();
    let v: serde_json::Value = serde_json::from_str(out.as_str().unwrap()).unwrap();
    assert_eq!(v["same"], true, "{v}");
    assert_eq!(v["owner"], true);
    assert_eq!(v["rules"], 2);
    assert_eq!(v["listLen"], 1);
    assert_eq!(v["listItem"], true);
    assert_eq!(v["listIdx"], true);
    assert_eq!(v["notArray"], "undefined");
    assert_eq!(v["ctorThrows"], true);
    assert_eq!(v["inherit"], true);
    assert_eq!(v["type"], "text/css");
    assert!(v["detached"].is_null());
    assert_eq!(v["adopted"], 1);
    assert_eq!(v["bad"], "TypeError");
    assert_eq!(
        v["leak"],
        serde_json::json!([]),
        "helpers must stay lexical consts"
    );
}

#[cfg(feature = "screenshot")]
#[tokio::test(flavor = "current_thread")]
async fn test_export_markdown_styles_ignores_burst_freeze_and_sees_late_unhide() {
    let mut rt = setup_runtime(
        "<html><head><style>.veil { display: none; }</style></head>\
         <body><div id='shell' class='veil'><p id='msg'>Hydrated</p></div>\
         <div id='filler'></div></body></html>",
    );
    rt.evaluate(
        r#"(() => {
          const filler = document.getElementById('filler');
          for (let i = 0; i < 650; i++) {
            filler.appendChild(document.createElement('span'));
          }
          // Warm Mock/OnDemand style cache while #shell is still display:none.
          void getComputedStyle(document.getElementById('shell')).display;
          // Simulate SPA hydration revealing #shell after >600 nodes exist.
          const shell = document.getElementById('shell');
          shell.classList.remove('veil');
          filler.appendChild(document.createElement('span'));
          void getComputedStyle(filler).display;
        })()"#,
    )
    .unwrap();
    let styles = rt.export_markdown_styles().expect("styles exported");
    let shell_nid = rt
        .state
        .borrow()
        .dom
        .as_ref()
        .unwrap()
        .query_selector("#shell")
        .unwrap()
        .expect("#shell exists");
    let shell_style = styles.get(&shell_nid).expect("#shell style present");
    assert!(
        !shell_style.display_none,
        "export_markdown_styles must run a fresh cascade and not read frozen pre-hydration caches"
    );
}

#[cfg(feature = "screenshot")]
#[tokio::test(flavor = "current_thread")]
async fn test_computed_display_blockification_for_oof_float_and_flex_grid_items() {
    let mut rt = setup_runtime(
        "<html><head><style>\
         .sr { position: absolute; width: 1px; height: 1px; overflow: hidden; }\
         .fl { float: left; }\
         </style></head><body>\
         <a id='btn' href='/p'>Explore<span id='sr' class='sr'> Explore</span></a>\
         <span id='fl' class='fl'>Floated</span>\
         <div style='display:flex'><a id='fx-a' href='/x'><span>A</span> B</a><span id='fx-if' style='display:inline-flex'>IF</span><div style='display:contents'><span id='fx-contents-kid'>CK</span></div></div>\
         <div style='display:grid'><span id='gr-ib' style='display:inline-block'>IB</span></div>\
         </body></html>",
    );
    let got = rt
        .evaluate(
            r#"(() => {
              const d = id => getComputedStyle(document.getElementById(id)).display;
              const srCs = getComputedStyle(document.getElementById('sr'));
              return [
                srCs.display,
                srCs.width,
                srCs.height,
                d('fl'),
                d('fx-a'),
                d('fx-if'),
                d('fx-contents-kid'),
                d('gr-ib'),
              ];
            })()"#,
        )
        .unwrap();
    assert_eq!(
        got,
        serde_json::json!([
            "block", "1px", "1px", "block", "block", "flex", "block", "block"
        ]),
        "CSS 2.2 §9.7 / Display 3 §2.7 / Flexbox §4 / Grid §6.1 blockification"
    );
}

#[cfg(feature = "screenshot")]
#[tokio::test(flavor = "current_thread")]
async fn test_adopted_sheets_and_rule_style_decl_live_sync() {
    let mut rt = setup_runtime(
        "<html><body><section id='left'></section><section id='right'></section><div id='doc-t' class='doc-target'></div></body></html>",
    );
    let got = rt
        .evaluate(
            r#"(() => {
              const roots = ['left', 'right'].map(id =>
                document.getElementById(id).attachShadow({ mode: 'open' }));
              const targets = roots.map(root => {
                const t = root.appendChild(document.createElement('div'));
                t.className = 'shared-target';
                return t;
              });
              const sheet = new CSSStyleSheet();
              sheet.replaceSync('.shared-target { display: block; width: 100px; color: rgb(1, 2, 3); }');
              roots.forEach(root => { root.adoptedStyleSheets = [sheet]; });
              const initial = targets.map(t => [getComputedStyle(t).color, getComputedStyle(t).width]);

              sheet.replaceSync('.shared-target { display: block; width: 200px; color: rgb(4, 5, 6); }');
              const afterReplace = targets.map(t => [getComputedStyle(t).color, getComputedStyle(t).width]);

              const decl = sheet.cssRules[0].style;
              const parentMatches = decl.parentRule === sheet.cssRules[0];
              decl.width = '300px';
              decl.color = 'rgb(7, 8, 9)';
              const afterDeclEdit = targets.map(t => [getComputedStyle(t).color, getComputedStyle(t).width]);

              sheet.disabled = true;
              const afterDisable = targets.map(t => getComputedStyle(t).width);
              sheet.disabled = false;
              const afterReenable = targets.map(t => getComputedStyle(t).width);

              const docSheet = new CSSStyleSheet();
              document.adoptedStyleSheets = [docSheet];
              docSheet.insertRule('.doc-target { color: rgb(11, 22, 33); }', 0);
              const docAfterInsert = getComputedStyle(document.getElementById('doc-t')).color;
              docSheet.cssRules[0].style.setProperty('color', 'rgb(44, 55, 66)');
              const docAfterSetProp = getComputedStyle(document.getElementById('doc-t')).color;

              return {
                parentMatches,
                initial,
                afterReplace,
                afterDeclEdit,
                afterDisable,
                afterReenable,
                docAfterInsert,
                docAfterSetProp,
              };
            })()"#,
        )
        .unwrap();
    assert_eq!(got["parentMatches"], serde_json::json!(true));
    assert_eq!(
        got["initial"],
        serde_json::json!([["rgb(1, 2, 3)", "100px"], ["rgb(1, 2, 3)", "100px"]])
    );
    assert_eq!(
        got["afterReplace"],
        serde_json::json!([["rgb(4, 5, 6)", "200px"], ["rgb(4, 5, 6)", "200px"]])
    );
    assert_eq!(
        got["afterDeclEdit"],
        serde_json::json!([["rgb(7, 8, 9)", "300px"], ["rgb(7, 8, 9)", "300px"]])
    );
    assert_ne!(got["afterDisable"], serde_json::json!(["300px", "300px"]));
    assert_eq!(got["afterReenable"], serde_json::json!(["300px", "300px"]));
    assert_eq!(got["docAfterInsert"], serde_json::json!("rgb(11, 22, 33)"));
    assert_eq!(got["docAfterSetProp"], serde_json::json!("rgb(44, 55, 66)"));
}

#[cfg(feature = "screenshot")]
#[tokio::test(flavor = "current_thread")]
async fn test_style_element_disabled_and_dom_text_override_after_cssom() {
    let mut rt = setup_runtime(
        "<html><head><style id='s'>#p { color: rgb(10, 20, 30); }</style></head><body><div id='p'>Hi</div></body></html>",
    );
    let got = rt
        .evaluate(
            r#"(() => {
              const s = document.getElementById('s');
              const p = document.getElementById('p');
              const c0 = getComputedStyle(p).color;

              s.sheet.insertRule('#p { color: rgb(40, 50, 60); }', 1);
              const cAfterInsert = getComputedStyle(p).color;
              const lenAfterInsert = s.sheet.cssRules.length;

              s.disabled = true;
              const cDisabled = getComputedStyle(p).color;
              s.disabled = false;
              const cReenabled = getComputedStyle(p).color;

              s.textContent = '#p { color: rgb(70, 80, 90); }';
              const cAfterTextContent = getComputedStyle(p).color;
              const lenAfterTextContent = s.sheet.cssRules.length;

              s.firstChild.data = '#p { color: rgb(10, 20, 30); }';
              const cAfterCharData = getComputedStyle(p).color;

              return {
                c0,
                cAfterInsert,
                lenAfterInsert,
                cDisabled,
                cReenabled,
                cAfterTextContent,
                lenAfterTextContent,
                cAfterCharData,
              };
            })()"#,
        )
        .unwrap();
    assert_eq!(got["c0"], serde_json::json!("rgb(10, 20, 30)"));
    assert_eq!(got["cAfterInsert"], serde_json::json!("rgb(40, 50, 60)"));
    assert_eq!(got["lenAfterInsert"], serde_json::json!(2));
    assert_ne!(got["cDisabled"], serde_json::json!("rgb(40, 50, 60)"));
    assert_eq!(got["cReenabled"], serde_json::json!("rgb(40, 50, 60)"));
    assert_eq!(
        got["cAfterTextContent"],
        serde_json::json!("rgb(70, 80, 90)")
    );
    assert_eq!(got["lenAfterTextContent"], serde_json::json!(1));
    assert_eq!(got["cAfterCharData"], serde_json::json!("rgb(10, 20, 30)"));
}

#[cfg(feature = "screenshot")]
#[tokio::test(flavor = "current_thread")]
async fn test_adopted_stylesheets_incremental_updates_and_unadopted_noop() {
    let mut rt = setup_runtime(
        "<html><body><div id='root'></div><div id='a'></div><div id='b'></div></body></html>",
    );
    let got = rt
        .evaluate(
            r#"(() => {
              const shared = new CSSStyleSheet();
              shared.replaceSync(':host { color: rgb(10, 20, 30); } .box { color: rgb(1, 2, 3); }');
              const root = document.getElementById('root');
              const hosts = [];
              for (let i = 0; i < 60; i++) {
                const el = document.createElement('div');
                const sr = el.attachShadow({ mode: 'open' });
                sr.innerHTML = '<span class="box">x</span>';
                sr.adoptedStyleSheets = [shared];
                root.appendChild(el);
                hosts.push(el);
              }
              const a = document.getElementById('a');
              const sa = a.attachShadow({ mode: 'open' });
              sa.innerHTML = '<span class="box">a</span>';
              const b = document.getElementById('b');
              const sb = b.attachShadow({ mode: 'open' });
              sb.innerHTML = '<span class="box">b</span>';
              sb.adoptedStyleSheets = [shared];

              // Mutating unadopted sheets must not disturb adopted hosts.
              const s1 = new CSSStyleSheet();
              s1.replaceSync(':host { color: rgb(100, 0, 0); } .box { color: rgb(101, 0, 0); }');
              s1.insertRule('.unused { color: rgb(9, 9, 9); }', 1);
              s1.deleteRule(1);
              s1.disabled = true;
              s1.disabled = false;
              for (let i = 0; i < 150; i++) {
                const tmp = new CSSStyleSheet();
                tmp.replaceSync(':host { color: rgb(1, 1, 1); } .x { display: block; }');
              }

              const s2 = new CSSStyleSheet();
              s2.replaceSync(':host { color: rgb(0, 120, 0); } .box { color: rgb(0, 121, 0); }');

              // Multi-step adoption transitions on `a` while `b` stays untouched.
              sa.adoptedStyleSheets = [s1];
              const step1 = [
                getComputedStyle(a).color,
                getComputedStyle(sa.querySelector('.box')).color,
                getComputedStyle(b).color,
              ];
              s1.disabled = true;
              const disabled1 = [
                getComputedStyle(a).color,
                getComputedStyle(sa.querySelector('.box')).color,
              ];
              s1.disabled = false;
              const reenabled1 = [
                getComputedStyle(a).color,
                getComputedStyle(sa.querySelector('.box')).color,
              ];

              sa.adoptedStyleSheets = [s1, s2];
              const step2 = [
                getComputedStyle(a).color,
                getComputedStyle(sa.querySelector('.box')).color,
              ];
              sa.adoptedStyleSheets = [s2];
              const step3 = [
                getComputedStyle(a).color,
                getComputedStyle(sa.querySelector('.box')).color,
              ];
              sa.adoptedStyleSheets = [];
              const cleared = [
                getComputedStyle(a).color,
                getComputedStyle(sa.querySelector('.box')).color,
                getComputedStyle(b).color,
              ];

              // Mutating a sheet shared across 61 hosts updates all of them.
              shared.replaceSync(':host { color: rgb(77, 88, 99); } .box { color: rgb(44, 55, 66); }');
              const sharedUpdated = [
                getComputedStyle(hosts[0]).color,
                getComputedStyle(hosts[59]).color,
                getComputedStyle(hosts[59].shadowRoot.querySelector('.box')).color,
                getComputedStyle(b).color,
              ];

              return { step1, disabled1, reenabled1, step2, step3, cleared, sharedUpdated };
            })()"#,
        )
        .unwrap();
    assert_eq!(
        got["step1"],
        serde_json::json!(["rgb(100, 0, 0)", "rgb(101, 0, 0)", "rgb(10, 20, 30)"])
    );
    assert_eq!(
        got["disabled1"],
        serde_json::json!(["rgb(0, 0, 0)", "rgb(0, 0, 0)"])
    );
    assert_eq!(
        got["reenabled1"],
        serde_json::json!(["rgb(100, 0, 0)", "rgb(101, 0, 0)"])
    );
    assert_eq!(
        got["step2"],
        serde_json::json!(["rgb(0, 120, 0)", "rgb(0, 121, 0)"])
    );
    assert_eq!(
        got["step3"],
        serde_json::json!(["rgb(0, 120, 0)", "rgb(0, 121, 0)"])
    );
    assert_eq!(
        got["cleared"],
        serde_json::json!(["rgb(0, 0, 0)", "rgb(0, 0, 0)", "rgb(10, 20, 30)"])
    );
    assert_eq!(
        got["sharedUpdated"],
        serde_json::json!([
            "rgb(77, 88, 99)",
            "rgb(77, 88, 99)",
            "rgb(44, 55, 66)",
            "rgb(77, 88, 99)"
        ])
    );
}

#[test]
fn round38_css_decl_canonicalizes_numeric_values_and_important_priority() {
    let mut rt = setup_runtime("<html><body></body></html>");
    let got = rt
        .evaluate(
            r#"(() => {
              // Exact jQuery 1.x support.opacity feature detection (Amazon/Alibaba).
              const div = document.createElement('div');
              div.innerHTML = "<a href='/a' style='color:red;float:left;opacity:.55;'>a</a>";
              const a = div.getElementsByTagName('a')[0];
              const jqOpacity = a.style.opacity;
              const jqMatches = /^0.55$/.test(a.style.opacity);
              const jqCssText = a.style.cssText;

              // Canonical <number>, <percentage>, <integer>, invalid rejection.
              const el = document.createElement('div');
              el.setAttribute('style', 'color: red !important; opacity: .5 ! important; z-index: +12; flex-grow: .25; order: -3;');
              const parsed = {
                color: el.style.color,
                colorPrio: el.style.getPropertyPriority('color'),
                opacity: el.style.opacity,
                opacityPrio: el.style.getPropertyPriority('opacity'),
                zIndex: el.style.zIndex,
                flexGrow: el.style.flexGrow,
                order: el.style.order,
                cssText: el.style.cssText,
              };

              // setProperty priority & invalid value/priority rejection.
              el.style.opacity = 'bogus';
              const afterInvalidOpacity = el.style.opacity;
              el.style.setProperty('opacity', '1.00', 'IMPORTANT');
              const afterImp = [el.style.opacity, el.style.getPropertyPriority('opacity')];
              el.style.setProperty('opacity', '0.5', 'not-valid');
              const afterBadPrio = [el.style.opacity, el.style.getPropertyPriority('opacity')];
              el.style.setProperty('opacity', '0.5 !important');
              const afterInlineBang = [el.style.opacity, el.style.getPropertyPriority('opacity')];
              el.style.opacity = '-0';
              const afterNegZero = [el.style.opacity, el.style.getPropertyPriority('opacity')];
              el.style.opacity = '.5%';
              const pctOpacity = el.style.opacity;
              el.style.flexGrow = '-1';
              const afterNegFlex = el.style.flexGrow;
              el.style.zIndex = '1.5';
              const afterFloatZ = el.style.zIndex;
              el.style.setProperty('color', 'blue', 'important');
              const blueImp = [el.style.color, el.style.getPropertyPriority('color'), el.getAttribute('style').includes('color: blue !important')];
              el.style.removeProperty('color');
              const afterRemoveColor = [el.style.color, el.style.getPropertyPriority('color')];

              return {
                jqOpacity,
                jqMatches,
                jqCssText,
                parsed,
                afterInvalidOpacity,
                afterImp,
                afterBadPrio,
                afterInlineBang,
                afterNegZero,
                pctOpacity,
                afterNegFlex,
                afterFloatZ,
                blueImp,
                afterRemoveColor,
              };
            })()"#,
        )
        .unwrap();
    assert_eq!(got["jqOpacity"], serde_json::json!("0.55"));
    assert_eq!(got["jqMatches"], serde_json::json!(true));
    assert_eq!(
        got["jqCssText"],
        serde_json::json!("color: red; float: left; opacity: 0.55;")
    );
    assert_eq!(got["parsed"]["color"], serde_json::json!("red"));
    assert_eq!(got["parsed"]["colorPrio"], serde_json::json!("important"));
    assert_eq!(got["parsed"]["opacity"], serde_json::json!("0.5"));
    assert_eq!(got["parsed"]["opacityPrio"], serde_json::json!("important"));
    assert_eq!(got["parsed"]["zIndex"], serde_json::json!("12"));
    assert_eq!(got["parsed"]["flexGrow"], serde_json::json!("0.25"));
    assert_eq!(got["parsed"]["order"], serde_json::json!("-3"));
    assert_eq!(
        got["parsed"]["cssText"],
        serde_json::json!(
            "color: red !important; opacity: 0.5 !important; z-index: 12; flex-grow: 0.25; order: -3;"
        )
    );
    assert_eq!(got["afterInvalidOpacity"], serde_json::json!("0.5"));
    assert_eq!(got["afterImp"], serde_json::json!(["1", "important"]));
    assert_eq!(got["afterBadPrio"], serde_json::json!(["1", "important"]));
    assert_eq!(
        got["afterInlineBang"],
        serde_json::json!(["1", "important"])
    );
    assert_eq!(got["afterNegZero"], serde_json::json!(["0", ""]));
    assert_eq!(got["pctOpacity"], serde_json::json!("0.5%"));
    assert_eq!(got["afterNegFlex"], serde_json::json!("0.25"));
    assert_eq!(got["afterFloatZ"], serde_json::json!("12"));
    assert_eq!(
        got["blueImp"],
        serde_json::json!(["blue", "important", true])
    );
    assert_eq!(got["afterRemoveColor"], serde_json::json!(["", ""]));
}

/// Wave 22A: W3C CSS Cascade L4 §6.1 encapsulation context priority via JS
/// `adoptedStyleSheets`:
/// - normal outer > normal inner `:host` (even when `:host(.h)` has higher specificity)
/// - `!important` outer > normal inner `:host`
/// - `!important` inner `:host` > normal outer
/// - `!important` inner `:host` > `!important` outer
/// Plus nested shadow host (Lit `<todo-app>` `.hidden { display: none }` vs
/// `<todo-footer>` `:host { display: block }`).
#[cfg(feature = "screenshot")]
#[tokio::test(flavor = "current_thread")]
async fn test_shadow_host_vs_outer_document_cascade_priority_all_four_combos() {
    let mut rt = setup_runtime(
        "<html><head><style>\
         div { color: rgb(10, 0, 0); background-color: rgb(20, 0, 0) !important; \
               border-top-color: rgb(30, 0, 0); border-bottom-color: rgb(40, 0, 0) !important; }\
         </style></head><body>\
         <div id='h' class='h'></div>\
         <div id='app'></div>\
         </body></html>",
    );
    let got = rt
        .evaluate(
            r#"(() => {
              const h = document.getElementById('h');
              const sr = h.attachShadow({ mode: 'open' });
              const hs = new CSSStyleSheet();
              hs.replaceSync(
                ':host(.h) { color: rgb(0, 10, 0); background-color: rgb(0, 20, 0); ' +
                'border-top-color: rgb(0, 30, 0) !important; border-bottom-color: rgb(0, 40, 0) !important; }'
              );
              sr.adoptedStyleSheets = [hs];
              const cs = getComputedStyle(h);

              // Nested shadow host: outer shadow `.hidden` beats inner `:host` normal,
              // while inner `:host !important` beats outer shadow normal and `!important`.
              const app = document.getElementById('app');
              const srApp = app.attachShadow({ mode: 'open' });
              const appSheet = new CSSStyleSheet();
              appSheet.replaceSync(
                '.hidden { display: none; color: rgb(1, 2, 3); background-color: rgb(4, 5, 6) !important; }'
              );
              srApp.adoptedStyleSheets = [appSheet];
              const footer = document.createElement('div');
              footer.className = 'hidden';
              srApp.appendChild(footer);
              const srFooter = footer.attachShadow({ mode: 'open' });
              const footerSheet = new CSSStyleSheet();
              footerSheet.replaceSync(
                ':host { display: block; color: rgb(9, 9, 9) !important; background-color: rgb(8, 8, 8) !important; }'
              );
              srFooter.adoptedStyleSheets = [footerSheet];
              const fcs = getComputedStyle(footer);

              return {
                normalVsNormal: cs.color,
                outerImpVsInnerNormal: cs.backgroundColor,
                outerNormalVsInnerImp: cs.borderTopColor,
                outerImpVsInnerImp: cs.borderBottomColor,
                nestedDisp: fcs.display,
                nestedColor: fcs.color,
                nestedBg: fcs.backgroundColor,
                noAttrH: !h.hasAttribute('data-diting-css-host'),
                noAttrFooter: !footer.hasAttribute('data-diting-css-host'),
              };
            })()"#,
        )
        .unwrap();
    assert_eq!(got["normalVsNormal"], serde_json::json!("rgb(10, 0, 0)"));
    assert_eq!(
        got["outerImpVsInnerNormal"],
        serde_json::json!("rgb(20, 0, 0)")
    );
    assert_eq!(
        got["outerNormalVsInnerImp"],
        serde_json::json!("rgb(0, 30, 0)")
    );
    assert_eq!(
        got["outerImpVsInnerImp"],
        serde_json::json!("rgb(0, 40, 0)")
    );
    assert_eq!(got["nestedDisp"], serde_json::json!("none"));
    assert_eq!(got["nestedColor"], serde_json::json!("rgb(9, 9, 9)"));
    assert_eq!(got["nestedBg"], serde_json::json!("rgb(8, 8, 8)"));
    assert_eq!(got["noAttrH"], serde_json::json!(true));
    assert_eq!(got["noAttrFooter"], serde_json::json!(true));
}

/// Wave 22A: 100 ShadowRoots sharing 1 constructed `CSSStyleSheet`:
/// - zero synthetic `data-diting-css-host` attributes
/// - zero `\0adopted_shadow:*` keys in `ext_sheets` and zero `:host` bleed into `\0adopted`
/// - deduplicates to a single `ShadowStyleGroup`
/// - live `replaceSync()` updates all 100 hosts
/// - removing hosts + V8 GC / `bulk_free` prunes `dom.shadow_adopted_count()` to 0
#[cfg(feature = "screenshot")]
#[tokio::test(flavor = "current_thread")]
async fn test_shadow_adopted_100_hosts_shared_sheet_zero_attr_zero_ext_leak_and_gc_cleanup() {
    let mut rt = setup_runtime("<html><body><div id='root'></div></body></html>");
    let got = rt
        .evaluate(
            r#"(() => {
              globalThis.__shared = new CSSStyleSheet();
              __shared.replaceSync(':host { color: rgb(11, 22, 33); } .item { color: rgb(44, 55, 66); }');
              const root = document.getElementById('root');
              let anySyntheticAttr = false;
              for (let i = 0; i < 100; i++) {
                const el = document.createElement('div');
                const sr = el.attachShadow({ mode: 'open' });
                sr.innerHTML = '<span class="item">x</span>';
                sr.adoptedStyleSheets = [__shared];
                if (el.hasAttribute('data-diting-css-host')) anySyntheticAttr = true;
                root.appendChild(el);
              }
              const before0 = getComputedStyle(root.firstElementChild).color;
              const before99 = getComputedStyle(root.lastElementChild).color;
              const inner99Before = getComputedStyle(root.lastElementChild.shadowRoot.querySelector('.item')).color;

              __shared.replaceSync(':host { color: rgb(77, 88, 99); } .item { color: rgb(12, 34, 56); }');
              const after0 = getComputedStyle(root.firstElementChild).color;
              const after99 = getComputedStyle(root.lastElementChild).color;
              const inner99After = getComputedStyle(root.lastElementChild.shadowRoot.querySelector('.item')).color;
              return { anySyntheticAttr, before0, before99, inner99Before, after0, after99, inner99After };
            })()"#,
        )
        .unwrap();
    assert_eq!(got["anySyntheticAttr"], serde_json::json!(false));
    assert_eq!(got["before0"], serde_json::json!("rgb(11, 22, 33)"));
    assert_eq!(got["before99"], serde_json::json!("rgb(11, 22, 33)"));
    assert_eq!(got["inner99Before"], serde_json::json!("rgb(44, 55, 66)"));
    assert_eq!(got["after0"], serde_json::json!("rgb(77, 88, 99)"));
    assert_eq!(got["after99"], serde_json::json!("rgb(77, 88, 99)"));
    assert_eq!(got["inner99After"], serde_json::json!("rgb(12, 34, 56)"));

    {
        let st = rt.state.borrow();
        let ext = st.ext_sheets.borrow();
        assert!(
            !ext.keys().any(|k| k.starts_with("\0adopted_shadow:")),
            "must never write \\0adopted_shadow:* entries into ext_sheets: {:?}",
            ext.keys().collect::<Vec<_>>()
        );
        assert!(
            !ext.contains_key("\0adopted"),
            "shadow root adoption must not write main-doc \\0adopted"
        );
        let dom = st.dom.as_ref().unwrap();
        assert_eq!(dom.shadow_adopted_count(), 100);
        let store = st.dom_core.constructed_sheets.borrow();
        let groups = store.collect_shadow_groups(dom, dom.document(), &ext);
        assert_eq!(
            groups.len(),
            1,
            "100 ShadowRoots sharing 1 constructed sheet must deduplicate to 1 group"
        );
        assert_eq!(groups[0].roots.len(), 100);
    }

    // Detach all 100 hosts, drop JS references, force V8 GC + bulk_free -> count drops to 0.
    let _ = rt
        .call_function_on_remote(
            r#"async () => { document.getElementById('root').innerHTML = ''; return true; }"#,
            None,
            &[],
            true,
            true,
        )
        .await
        .unwrap();
    for _ in 0..3 {
        rt.runtime.with_scope(|scope| {
            scope.low_memory_notification();
            diting_webidl::drain_pending_gc(scope);
        });
    }
    let (remaining, dom_len, has_shadows) = {
        let st = rt.state.borrow();
        let dom = st.dom.as_ref().unwrap();
        (
            dom.shadow_adopted_count(),
            dom.len(),
            dom.has_shadow_roots(),
        )
    };
    assert_eq!(
        remaining, 0,
        "detached ShadowRoots with no strong retainers must be freed and pruned from shadow_adopted_sheets (dom_len={dom_len}, has_shadows={has_shadows})"
    );
    assert!(
        !has_shadows,
        "all 100 detached ShadowRoots must be reclaimed"
    );
}

/// Wave 22A: Iframe ShadowRoot `adoptedStyleSheets` must NOT pollute main-doc
/// `\0adopted` / `\0adopted_shadow:*` and must NOT wipe main-doc `layout_cache`
/// or `iframe_vp_cache` or bump `main_doc_layout_epoch`.
#[cfg(feature = "screenshot")]
#[tokio::test(flavor = "current_thread")]
async fn test_iframe_shadow_adopted_sheets_do_not_pollute_main_doc_or_wipe_iframe_vp_cache() {
    use diting_webidl::layout_host::{IframeVpLookup, LayoutStyleHost};

    let mut rt = setup_runtime(
        "<html><body><div id='main-box' style='width:200px;height:40px'>M</div></body></html>",
    );
    rt.evaluate(
        r#"(() => {
          const f = document.createElement('iframe');
          f.id = 'f';
          f.setAttribute('style', 'width:400px;height:300px;border:0');
          f.setAttribute('srcdoc', '<!doctype html><html><body><div id="root" style="width:120px;height:30px"></div></body></html>');
          document.body.appendChild(f);
        })()"#,
    )
    .unwrap();
    rt.resolve_promises_until(|_| false, 100).await;

    // Warm main-doc layout_cache AND iframe_vp_cache.
    let warmed = rt
        .evaluate(
            r#"(() => {
              const f = document.getElementById('f');
              const mr = document.getElementById('main-box').getBoundingClientRect();
              const ir = f.contentDocument.getElementById('root').getBoundingClientRect();
              return { mw: mr.width, iw: ir.width };
            })()"#,
        )
        .unwrap();
    assert_eq!(warmed["mw"], serde_json::json!(200), "warmed={warmed}");
    assert_eq!(warmed["iw"], serde_json::json!(120), "warmed={warmed}");

    let iframe_root_nid = {
        let st = rt.state.borrow();
        let dom = st.dom.as_ref().unwrap();
        (0u32..512)
            .map(diting_dom::NodeId::new)
            .find(|&id| dom.is_subdoc_root(id))
            .expect("iframe subdoc root exists")
            .raw() as i32
    };
    let host = crate::ops::JsLayoutStyleHost::new(rt.state.clone());
    assert!(
        matches!(
            host.cached_iframe_viewport(iframe_root_nid),
            Some(IframeVpLookup::CachedIframe { .. })
        ),
        "iframe_vp_cache must be warm before iframe shadow adoptions"
    );
    let (epoch_before, solves_before) = {
        let st = rt.state.borrow();
        let dom = st.dom.as_ref().unwrap();
        (dom.main_doc_layout_epoch(), st.solves.get())
    };

    // Adopt a shared constructed sheet on 50 ShadowRoots inside the iframe and mutate it live.
    rt.evaluate(
        r#"(() => {
          const f = document.getElementById('f');
          const idoc = f.contentDocument;
          const iwin = f.contentWindow;
          const shared = new iwin.CSSStyleSheet();
          shared.replaceSync(':host { display: block; color: rgb(255, 0, 0); } .item { color: rgb(0, 128, 0); }');
          const root = idoc.getElementById('root');
          for (let i = 0; i < 50; i++) {
            const el = idoc.createElement('div');
            const sr = el.attachShadow({ mode: 'open' });
            sr.innerHTML = '<span class="item">row</span>';
            sr.adoptedStyleSheets = [shared];
            root.appendChild(el);
          }
          shared.replaceSync(':host { display: block; color: rgb(0, 0, 255); } .item { color: rgb(1, 2, 3); }');
        })()"#,
    )
    .unwrap();

    // Verify iframe_vp_cache is STILL warm and main-doc layout_cache STILL hits without re-solving.
    assert!(
        matches!(
            host.cached_iframe_viewport(iframe_root_nid),
            Some(IframeVpLookup::CachedIframe { .. })
        ),
        "iframe ShadowRoot adoption + replaceSync must NOT wipe main-doc iframe_vp_cache"
    );
    let main_w_after = rt
        .evaluate("document.getElementById('main-box').getBoundingClientRect().width")
        .unwrap();
    assert_eq!(main_w_after.as_f64(), Some(200.0));

    let st = rt.state.borrow();
    let dom = st.dom.as_ref().unwrap();
    let ext = st.ext_sheets.borrow();
    assert!(
        !ext.contains_key("\0adopted"),
        "iframe ShadowRoot adoption must NOT pollute main-doc \\0adopted"
    );
    assert!(
        !ext.keys().any(|k| k.starts_with("\0adopted_shadow:")),
        "iframe ShadowRoot adoption must NOT create \\0adopted_shadow:* entries"
    );
    assert_eq!(
        dom.main_doc_layout_epoch(),
        epoch_before,
        "iframe ShadowRoot adoption + replaceSync must NOT bump main_doc_layout_epoch"
    );
    assert_eq!(
        st.solves.get(),
        solves_before,
        "iframe ShadowRoot adoption + replaceSync must NOT wipe main-doc layout_cache or trigger a full re-solve"
    );
    assert_eq!(dom.shadow_adopted_count(), 50);
}
