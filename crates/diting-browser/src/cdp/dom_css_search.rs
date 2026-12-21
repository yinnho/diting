//! `DOM.setFileInputFiles`, `DOM.{performSearch,getSearchResults,discardSearchResults}`,
//! `CSS.*` style inspection, and `DOMSnapshot.captureSnapshot`.
//!
//! Split out of `cdp/dom.rs::handle` so the DOM dispatcher stays concise and
//! each command group owns its own helper logic.

use serde_json::{json, Value};

use super::dom::{emit_pub_events, eval_dom, finish_dom_val, DomCmdCtx};
use super::params::{integer, kinds, optional_boolean, string, texts, Kind};
use super::runtime::{dom_call, side_value, value_of, words, EITHER, VERDICT};
use super::{Failure, Out};

pub(super) async fn handle_file_input(
    ctx: &DomCmdCtx<'_>,
    params: &Value,
) -> Result<(Value, Option<Value>), Failure> {
    use base64::Engine as _;
    use std::io::Read as _;
    let paths = texts(params, "files")?.ok_or_else(super::params::invalid_params)?;
    const MAX_FILE_INPUT_COUNT: usize = 256;
    const MAX_FILE_INPUT_BYTES: u64 = 128 * 1024 * 1024;
    if paths.len() > MAX_FILE_INPUT_COUNT {
        return Err(Failure::from(format!(
            "Too many files ({} > max {MAX_FILE_INPUT_COUNT})",
            paths.len()
        )));
    }
    let owned_paths: Vec<String> = paths.into_iter().map(str::to_string).collect();
    let specs = tokio::task::spawn_blocking(move || -> Result<Vec<Value>, Failure> {
        let mut total_bytes: u64 = 0;
        let mut specs = Vec::with_capacity(owned_paths.len());
        for raw_path in &owned_paths {
            let path = std::path::Path::new(raw_path);
            let canon = super::drag_extra::check_host_file_read_allowed(path, false)
                .map_err(Failure::from)?;
            let file = std::fs::File::open(&canon)
                .map_err(|e| Failure::from(format!("Failed to read file {raw_path}: {e}")))?;
            let meta = file
                .metadata()
                .map_err(|e| Failure::from(format!("Failed to stat file {raw_path}: {e}")))?;
            if !meta.is_file() {
                return Err(Failure::from(format!(
                    "Path is not a regular file: {raw_path}"
                )));
            }
            let remaining = MAX_FILE_INPUT_BYTES.saturating_sub(total_bytes);
            if meta.len() > remaining {
                return Err(Failure::from(format!(
                    "Selected files exceed {MAX_FILE_INPUT_BYTES} byte limit"
                )));
            }
            let mut bytes = Vec::new();
            file.take(remaining.saturating_add(1))
                .read_to_end(&mut bytes)
                .map_err(|e| Failure::from(format!("Failed to read file {raw_path}: {e}")))?;
            total_bytes = total_bytes.saturating_add(bytes.len() as u64);
            if total_bytes > MAX_FILE_INPUT_BYTES {
                return Err(Failure::from(format!(
                    "Selected files exceed {MAX_FILE_INPUT_BYTES} byte limit"
                )));
            }
            let last_modified = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64);
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("file")
                .to_string();
            let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
            specs.push(json!({
                "name": name,
                "content_base64": b64,
                "last_modified": last_modified,
            }));
        }
        Ok(specs)
    })
    .await
    .map_err(|e| Failure::from(format!("File read worker failed: {e}")))??;
    let specs_lit = serde_json::to_string(&specs).unwrap_or_else(|_| "[]".into());
    let body = format!(
        "\
        if (node.tagName !== 'INPUT' || (node.getAttribute('type') || '').toLowerCase() !== 'file') {{\
            return {{ __err: 'Node is not a file input element' }};\
        }}\
        var specs = {specs_lit};\
        var extMime = {{\
            jpg:'image/jpeg', jpeg:'image/jpeg', png:'image/png', gif:'image/gif',\
            webp:'image/webp', bmp:'image/bmp', svg:'image/svg+xml', ico:'image/x-icon', avif:'image/avif',\
            pdf:'application/pdf', json:'application/json', txt:'text/plain', md:'text/markdown',\
            csv:'text/csv', html:'text/html', xml:'application/xml', zip:'application/zip',\
            js:'text/javascript', css:'text/css', wasm:'application/wasm',\
            mp4:'video/mp4', webm:'video/webm', mp3:'audio/mpeg', wav:'audio/wav'\
        }};\
        var out = [];\
        for (var i = 0; i < specs.length; i++) {{\
            var s = specs[i];\
            var bin = atob(s.content_base64 || '');\
            var bytes = new Uint8Array(bin.length);\
            for (var j = 0; j < bin.length; j++) bytes[j] = bin.charCodeAt(j);\
            var name = String(s.name || 'file');\
            var dot = name.lastIndexOf('.');\
            var ext = dot >= 0 ? name.slice(dot + 1).toLowerCase() : '';\
            var opts = {{ type: extMime[ext] || '' }};\
            if (s.last_modified != null) opts.lastModified = Number(s.last_modified);\
            out.push(new File([bytes], name, opts));\
        }}\
        node.files = out;\
        var mk = (globalThis.__diting_cdp && globalThis.__diting_cdp.markTrusted) || function(e) {{ return e; }};\
        node.dispatchEvent(mk(new Event('input', {{ bubbles: true }})));\
        node.dispatchEvent(mk(new Event('change', {{ bubbles: true }})));\
        return {{ __next: dom.reg.backendNext }};"
    );
    let mut enriched = params.clone();
    if let Some(obj) = enriched.as_object_mut() {
        obj.insert("__ditingNodeId".into(), json!(ctx.dom_next));
    }
    let dom_out = dom_call(&ctx.engine, &enriched, 0, true, false, &body, EITHER)
        .await
        .map_err(words)?;
    let val = value_of(&dom_out.outcome).map_err(words)?;
    let _ = finish_dom_val(ctx.hub, ctx.session, val).await?;
    Ok((
        json!({}),
        side_value(dom_out.calls, dom_out.write_nav, params),
    ))
}

pub(super) async fn handle_search(
    ctx: &DomCmdCtx<'_>,
    method: &str,
    params: &Value,
    out: &mut Out,
) -> Result<(Value, Option<Value>), Failure> {
    let dom_init = &ctx.dom_init;
    let sid_lit = &ctx.sid_lit;
    let frame_lit = &ctx.frame_lit;
    let include_ws = ctx.include_ws;
    let doc_published = ctx.doc_published;
    match method {
        "DOM.performSearch" => {
            let query = string(params, "query")?;
            let include_ua =
                optional_boolean(params, "includeUserAgentShadowDOM")?.unwrap_or(false);
            let q_lit = serde_json::to_string(query).map_err(|e| Failure::from(e.to_string()))?;
            let script = format!(
                "(function(){{\
                    {dom_init}\
                    var q = {q_lit};\
                    var incUa = {include_ua};\
                    var matches = [];\
                    var seen = new Set();\
                    function add(n) {{ if (n && !seen.has(n)) {{ seen.add(n); matches.push(n); }} }}\
                    function synthAttr(sn, k) {{\
                        var a = sn && sn.attributes;\
                        if (!a) return null;\
                        for (var i = 0; i + 1 < a.length; i += 2) {{ if (a[i] === k) return a[i + 1]; }}\
                        return null;\
                    }}\
                    function matchSynthCss(sn, sel) {{\
                        if (!sn || sn.nodeType !== 1) return false;\
                        if (sel[0] === '#') return synthAttr(sn, 'id') === sel.slice(1);\
                        if (sel[0] === '.') {{ var cl = synthAttr(sn, 'class') || ''; return cl.split(/\\s+/).indexOf(sel.slice(1)) !== -1; }}\
                        if (/^[a-zA-Z][a-zA-Z0-9_-]*$/.test(sel)) return String(sn.localName || '').toLowerCase() === sel.toLowerCase();\
                        return false;\
                    }}\
                    function walkSynth(sn, fn) {{\
                        if (!sn) return;\
                        fn(sn);\
                        var kids = sn.children;\
                        if (kids) {{ for (var i = 0; i < kids.length; i++) walkSynth(kids[i], fn); }}\
                    }}\
                    var roots = [];\
                    var seenRoots = new Set();\
                    function collectRoots(r) {{\
                        if (!r || seenRoots.has(r)) return;\
                        seenRoots.add(r);\
                        roots.push(r);\
                        var st = [r];\
                        while (st.length) {{\
                            var c = st.pop();\
                            if (c.nodeType === 1) {{\
                                var sr = c.shadowRoot || c._shadowRoot;\
                                if (sr) collectRoots(sr);\
                                if (c.tagName === 'IFRAME' || c.tagName === 'FRAME') {{\
                                    try {{ var __h = globalThis.__diting_cdp && globalThis.__diting_cdp.iframeHandles ? globalThis.__diting_cdp.iframeHandles(c) : null; var fd = c.contentDocument || (__h && __h.doc); if (fd) collectRoots(fd); }} catch (e) {{}}\
                                }}\
                            }}\
                            if (c.childNodes) {{ for (var i = c.childNodes.length - 1; i >= 0; i--) st.push(c.childNodes[i]); }}\
                        }}\
                    }}\
                    collectRoots(document);\
                    function walkUa(fn) {{\
                        if (!incUa) return;\
                        for (var ri = 0; ri < roots.length; ri++) {{\
                            var all = roots[ri].querySelectorAll ? roots[ri].querySelectorAll('input,textarea,select,option,optgroup,details,meter,progress') : [];\
                            for (var i = 0; i < all.length; i++) {{\
                                var ua = dom.uaShadow(all[i]);\
                                if (ua) walkSynth(ua, fn);\
                            }}\
                        }}\
                    }}\
                    var isXpath = q && (q[0] === '/' || q.indexOf('//') === 0 || q.indexOf('./') === 0);\
                    if (q) {{\
                        if (!isXpath) {{\
                            for (var ri = 0; ri < roots.length; ri++) {{\
                                try {{\
                                    var css = roots[ri].querySelectorAll(q);\
                                    for (var i = 0; i < css.length; i++) add(css[i]);\
                                }} catch (e) {{}}\
                            }}\
                            if (incUa) {{\
                                walkUa(function(sn) {{ if (matchSynthCss(sn, q)) add(sn); }});\
                            }}\
                        }}\
                        if (matches.length === 0 && isXpath && typeof document.evaluate === 'function') {{\
                            try {{\
                                var xr = document.evaluate(q, document, null, 7, null);\
                                for (var j = 0; j < xr.snapshotLength; j++) add(xr.snapshotItem(j));\
                            }} catch (e) {{}}\
                        }}\
                        if (matches.length === 0 && !isXpath) {{\
                            var low = q.toLowerCase();\
                            for (var ri = 0; ri < roots.length; ri++) {{\
                                var stack = [roots[ri]];\
                                while (stack.length) {{\
                                    var cur = stack.pop();\
                                    if (cur.nodeType === 1) {{\
                                        if (cur.localName && cur.localName.indexOf(low) !== -1) add(cur);\
                                        else if (cur.attributes) {{\
                                            for (var a = 0; a < cur.attributes.length; a++) {{\
                                                if (cur.attributes[a].name.toLowerCase().indexOf(low) !== -1 ||\
                                                    String(cur.attributes[a].value).toLowerCase().indexOf(low) !== -1) {{\
                                                    add(cur); break;\
                                                }}\
                                            }}\
                                        }}\
                                    }} else if (cur.nodeType === 3) {{\
                                        if (String(cur.nodeValue || '').toLowerCase().indexOf(low) !== -1) add(cur);\
                                    }}\
                                    if (cur.childNodes) {{\
                                        for (var k = cur.childNodes.length - 1; k >= 0; k--) stack.push(cur.childNodes[k]);\
                                    }}\
                                }}\
                            }}\
                            if (incUa) {{\
                                walkUa(function(sn) {{\
                                    if (sn.nodeType === 3 && String(sn.nodeValue || '').toLowerCase().indexOf(low) !== -1) add(sn);\
                                    else if (sn.nodeType === 1 && sn.localName && String(sn.localName).toLowerCase().indexOf(low) !== -1) add(sn);\
                                }});\
                            }}\
                        }}\
                    }}\
                    var sid = 'search_' + (dom.reg.searchNext++);\
                    dom.reg.searches[sid] = matches;\
                    return {{ searchId: sid, resultCount: matches.length, __next: dom.reg.backendNext }};\
                }})()"
            );
            let (val, side) = eval_dom(&ctx.engine, script, params).await?;
            let val = finish_dom_val(ctx.hub, ctx.session, val).await?;
            Ok((val, side))
        }
        "DOM.getSearchResults" => {
            let search_id = string(params, "searchId")?;
            let from_idx = integer(params, "fromIndex")?;
            let to_idx = integer(params, "toIndex")?;
            let sid_lit_search =
                serde_json::to_string(search_id).map_err(|e| Failure::from(e.to_string()))?;
            let script = format!(
                "(function(){{\
                    {dom_init}\
                    var list = dom.reg.searches[{sid_lit_search}];\
                    if (!list) return {{ __err: 'No search session with given id found' }};\
                    var from = {from_idx}, to = {to_idx};\
                    if (from < 0 || to > list.length || from > to) return {{ __err: 'Invalid search result range' }};\
                    var ids = [];\
                    var evs = [];\
                    for (var i = from; i < to; i++) {{\
                        var node = list[i];\
                        if (!{doc_published}) {{ ids.push(0); continue; }}\
                        var isSynth = !!(node && node.__ditingSynth);\
                        var isReal = typeof Node !== 'undefined' && node instanceof Node;\
                        if (!isReal && !isSynth) {{ ids.push(0); continue; }}\
                        if (isReal) dom.id(node);\
                        if (isReal && !{include_ws} && dom.isWhitespaceText(node)) {{\
                            ids.push(0);\
                        }} else {{\
                            var p = dom.publishPath({sid_lit}, node, {frame_lit}, {include_ws});\
                            ids.push(p.nodeId);\
                            for (var e = 0; e < p.events.length; e++) evs.push(p.events[e]);\
                        }}\
                    }}\
                    return {{ nodeIds: ids, __events: evs, __next: dom.reg.backendNext }};\
                }})()"
            );
            let (val, side) = eval_dom(&ctx.engine, script, params).await?;
            let mut val = finish_dom_val(ctx.hub, ctx.session, val).await?;
            emit_pub_events(&mut val, ctx.session, out);
            Ok((val, side))
        }
        "DOM.discardSearchResults" => {
            let search_id = string(params, "searchId")?;
            let sid_lit =
                serde_json::to_string(search_id).map_err(|e| Failure::from(e.to_string()))?;
            let script = format!(
                "(function(){{\
                    {dom_init}\
                    delete dom.reg.searches[{sid_lit}];\
                    return {{}};\
                }})()"
            );
            let (_, side) = eval_dom(&ctx.engine, script, params).await?;
            Ok((json!({}), side))
        }
        _ => Err(Failure::NotFound(method.to_string())),
    }
}

pub(super) async fn handle_css_and_snapshot(
    ctx: &DomCmdCtx<'_>,
    method: &str,
    params: &Value,
    out: &mut Out,
) -> Result<(Value, Option<Value>), Failure> {
    let dom_init = &ctx.dom_init;
    let sid_lit = &ctx.sid_lit;
    let frame_lit = &ctx.frame_lit;
    match method {
        "CSS.getComputedStyleForNode" => {
            let node_id = integer(params, "nodeId")?;
            let script = format!(
                "(function(){{\
                    {dom_init}\
                    var node = dom.byFrontId({node_id}, {sid_lit});\
                    if (!node) return {{ {VERDICT}: 'noFront' }};\
                    if (node.nodeType !== 1) return {{ __err: 'Node is not an Element' }};\
                    var cs = getComputedStyle(node);\
                    var seen = Object.create(null);\
                    var out = [];\
                    function add(name) {{\
                        if (!name || seen[name]) return;\
                        var v = cs.getPropertyValue(name);\
                        if (v !== undefined && v !== null && v !== '') {{\
                            seen[name] = 1;\
                            out.push({{ name: name, value: String(v) }});\
                        }}\
                    }}\
                    for (var i = 0; i < cs.length; i++) add(cs[i]);\
                    var extra = [\
                        'display','position','visibility','opacity','z-index','overflow','overflow-x','overflow-y',\
                        'box-sizing','width','height','min-width','min-height','max-width','max-height',\
                        'margin-top','margin-right','margin-bottom','margin-left',\
                        'padding-top','padding-right','padding-bottom','padding-left',\
                        'border-top-width','border-right-width','border-bottom-width','border-left-width',\
                        'border-top-style','border-right-style','border-bottom-style','border-left-style',\
                        'border-top-color','border-right-color','border-bottom-color','border-left-color',\
                        'border-top-left-radius','border-top-right-radius','border-bottom-right-radius','border-bottom-left-radius',\
                        'color','background-color','background-image','font-family','font-size','font-weight',\
                        'font-style','line-height','text-align','text-decoration-line','text-transform',\
                        'letter-spacing','white-space','word-break','vertical-align',\
                        'flex-direction','flex-wrap','justify-content','align-items','align-self','flex-grow','flex-shrink','flex-basis','gap',\
                        'grid-template-columns','grid-template-rows',\
                        'top','right','bottom','left','float','clear','cursor','pointer-events','transform','transition-duration'\
                    ];\
                    for (var j = 0; j < extra.length; j++) add(extra[j]);\
                    return {{ computedStyle: out, extraFields: {{ isAppearanceBase: false }}, __next: dom.reg.backendNext }};\
                }})()"
            );
            let (val, side) = eval_dom(&ctx.engine, script, params).await?;
            let val = finish_dom_val(ctx.hub, ctx.session, val).await?;
            Ok((val, side))
        }
        "CSS.enable" => {
            let (frame_id, page_url) = {
                let guard = ctx.hub.lock().await;
                let p = super::page_of(&guard, ctx.session)?;
                (p.target_id.clone(), p.url.clone())
            };
            let fid_lit = serde_json::to_string(&frame_id).unwrap_or_else(|_| "\"\"".into());
            let url_lit = serde_json::to_string(&page_url).unwrap_or_else(|_| "\"\"".into());
            let script = format!(
                "(function(){{\
                    var out = [];\
                    var nodes = document.querySelectorAll ? document.querySelectorAll('style,link[rel=\"stylesheet\"]') : [];\
                    for (var i = 0; i < nodes.length; i++) {{\
                        var el = nodes[i];\
                        var isInline = el.tagName === 'STYLE';\
                        var txt = isInline ? (el.textContent || '') : '';\
                        var src = isInline ? {url_lit} : (el.href || el.getAttribute('href') || '');\
                        out.push({{\
                            styleSheetId: 'sheet-' + (i + 1),\
                            frameId: {fid_lit},\
                            sourceURL: src,\
                            origin: 'regular',\
                            title: el.getAttribute('title') || '',\
                            disabled: !!el.disabled,\
                            isInline: isInline,\
                            isMutable: false,\
                            isConstructed: false,\
                            startLine: 0,\
                            startColumn: 0,\
                            length: txt.length,\
                            endLine: 0,\
                            endColumn: txt.length\
                        }});\
                    }}\
                    return {{ sheets: out }};\
                }})()"
            );
            let (val, side) = eval_dom(&ctx.engine, script, params).await?;
            if let Some(sheets) = val.get("sheets").and_then(Value::as_array) {
                let guard = ctx.hub.lock().await;
                let level = guard.level(Some(ctx.session));
                for header in sheets {
                    super::deliver(
                        &guard,
                        out,
                        ctx.local,
                        (ctx.local, level.clone()),
                        "CSS.styleSheetAdded",
                        json!({ "header": header }),
                    );
                }
            }
            Ok((json!({}), side))
        }
        "CSS.setStyleSheetText" => {
            let sheet_id = string(params, "styleSheetId")?;
            let text = string(params, "text")?;
            let idx: usize = sheet_id
                .strip_prefix("sheet-")
                .and_then(|s| s.parse::<usize>().ok())
                .filter(|&n| n >= 1)
                .ok_or_else(|| Failure::from("No stylesheet with given id found"))?;
            let text_lit = serde_json::to_string(text).map_err(|e| Failure::from(e.to_string()))?;
            let script = format!(
                "(function(){{\
                    var nodes = document.querySelectorAll ? document.querySelectorAll('style,link[rel=\"stylesheet\"]') : [];\
                    var el = nodes[{}];\
                    if (!el || el.tagName !== 'STYLE') return {{ err: 'No stylesheet with given id found' }};\
                    el.textContent = {text_lit};\
                    return {{ ok: true }};\
                }})()",
                idx - 1
            );
            let (val, side) = eval_dom(&ctx.engine, script, params).await?;
            if let Some(err) = val.get("err").and_then(Value::as_str) {
                return Err(Failure::from(err));
            }
            Ok((json!({ "sourceMapURL": "" }), side))
        }
        "CSS.getMatchedStylesForNode" | "CSS.getInlineStylesForNode" => {
            let node_id = integer(params, "nodeId")?;
            let extra_matched = if method == "CSS.getMatchedStylesForNode" {
                "matchedCSSRules: [], pseudoElements: [], inherited: [],"
            } else {
                ""
            };
            let script = format!(
                "(function(){{\
                    {dom_init}\
                    var node = dom.byFrontId({node_id}, {sid_lit});\
                    if (!node) return {{ {VERDICT}: 'noFront' }};\
                    if (node.nodeType !== 1) return {{ __err: 'Node is not an Element' }};\
                    var st = node.style;\
                    var props = [];\
                    for (var i = 0; st && i < st.length; i++) {{\
                        var n = st[i];\
                        props.push({{\
                            name: n,\
                            value: st.getPropertyValue(n),\
                            important: st.getPropertyPriority(n) === 'important'\
                        }});\
                    }}\
                    return {{\
                        inlineStyle: {{\
                            cssProperties: props,\
                            shorthandEntries: [],\
                            cssText: node.getAttribute('style') || ''\
                        }},\
                        {extra_matched}\
                        __next: dom.reg.backendNext\
                    }};\
                }})()"
            );
            let (val, side) = eval_dom(&ctx.engine, script, params).await?;
            let val = finish_dom_val(ctx.hub, ctx.session, val).await?;
            Ok((val, side))
        }
        "DOMSnapshot.captureSnapshot" => {
            let style_props = texts(params, "computedStyles")?.unwrap_or_default();
            if style_props.len() > 256 {
                return Err(Failure::Invalid(
                    "Too many computedStyles properties (max 256)".to_string(),
                ));
            }
            let include_rects = optional_boolean(params, "includeDOMRects")?.unwrap_or(false);
            kinds(
                params,
                &[
                    ("includePaintOrder", Kind::Bool),
                    ("includeBlendedBackgroundColors", Kind::Bool),
                    ("includeTextColorOpacities", Kind::Bool),
                ],
            )?;
            let styles_lit =
                serde_json::to_string(&style_props).unwrap_or_else(|_| "[]".to_string());
            let script = format!(
                "(function(){{\
                    {dom_init}\
                    var styleNames = {styles_lit};\
                    var includeRects = {include_rects};\
                    var strings = [];\
                    var strMap = Object.create(null);\
                    function intern(s) {{\
                        if (s === null || s === undefined) return -1;\
                        s = String(s);\
                        var idx = strMap[s];\
                        if (idx === undefined) {{ idx = strings.length; strings.push(s); strMap[s] = idx; }}\
                        return idx;\
                    }}\
                    var parentIndex = [], nodeType = [], nodeName = [], nodeValue = [], backendNodeId = [], attributes = [];\
                    var layoutNodeIndex = [], layoutStyles = [], layoutBounds = [], layoutText = [], offsetRects = [], scrollRects = [], clientRects = [];\
                    var seenNodes = new Set();\
                    var MAX_SNAPSHOT_NODES = 16384;\
                    var MAX_SNAPSHOT_DEPTH = 256;\
                    function walk(node, parentIdx, depth) {{\
                        if (!node || depth > MAX_SNAPSHOT_DEPTH || nodeType.length >= MAX_SNAPSHOT_NODES) return;\
                        if (typeof node === 'object') {{\
                            if (seenNodes.has(node)) return;\
                            seenNodes.add(node);\
                        }}\
                        var idx = nodeType.length;\
                        parentIndex.push(parentIdx);\
                        nodeType.push(node.nodeType);\
                        nodeName.push(intern(node.nodeName || ''));\
                        nodeValue.push(node.nodeValue == null ? -1 : intern(node.nodeValue));\
                        backendNodeId.push(dom.id(node));\
                        var attrs = [];\
                        if (node.nodeType === 1 && node.attributes) {{\
                            for (var a = 0; a < node.attributes.length; a++) {{\
                                attrs.push(intern(node.attributes[a].name), intern(node.attributes[a].value));\
                            }}\
                        }}\
                        attributes.push(attrs);\
                        if (node.nodeType === 1) {{\
                            var r = node.getBoundingClientRect();\
                            var cs = styleNames.length ? getComputedStyle(node) : null;\
                            var st = [];\
                            for (var s = 0; s < styleNames.length; s++) {{\
                                st.push(intern(cs ? cs.getPropertyValue(styleNames[s]) : ''));\
                            }}\
                            layoutNodeIndex.push(idx);\
                            layoutStyles.push(st);\
                            layoutBounds.push([r.left, r.top, r.width, r.height]);\
                            layoutText.push(-1);\
                            if (includeRects) {{\
                                offsetRects.push([r.left, r.top, r.width, r.height]);\
                                scrollRects.push([node.scrollLeft || 0, node.scrollTop || 0, node.scrollWidth || r.width, node.scrollHeight || r.height]);\
                                clientRects.push([node.clientLeft || 0, node.clientTop || 0, node.clientWidth || r.width, node.clientHeight || r.height]);\
                            }}\
                        }} else if (node.nodeType === 3 && node.nodeValue && node.nodeValue.trim()) {{\
                            var pr = node.parentElement ? node.parentElement.getBoundingClientRect() : {{ left:0, top:0, width:0, height:0 }};\
                            layoutNodeIndex.push(idx);\
                            layoutStyles.push([]);\
                            layoutBounds.push([pr.left, pr.top, pr.width, pr.height]);\
                            layoutText.push(intern(node.nodeValue));\
                            if (includeRects) {{\
                                offsetRects.push([pr.left, pr.top, pr.width, pr.height]);\
                                scrollRects.push([0, 0, pr.width, pr.height]);\
                                clientRects.push([0, 0, pr.width, pr.height]);\
                            }}\
                        }}\
                        if (node.childNodes && depth < MAX_SNAPSHOT_DEPTH) {{\
                            for (var c = 0; c < node.childNodes.length; c++) {{\
                                if (nodeType.length >= MAX_SNAPSHOT_NODES) break;\
                                walk(node.childNodes[c], idx, depth + 1);\
                            }}\
                        }}\
                    }}\
                    walk(document, -1, 0);\
                    var layout = {{\
                        nodeIndex: layoutNodeIndex,\
                        styles: layoutStyles,\
                        bounds: layoutBounds,\
                        text: layoutText,\
                        stackingContexts: {{ index: [] }}\
                    }};\
                    if (includeRects) {{\
                        layout.offsetRects = offsetRects;\
                        layout.scrollRects = scrollRects;\
                        layout.clientRects = clientRects;\
                    }}\
                    var docObj = {{\
                        documentURL: intern(document.URL || ''),\
                        title: intern(document.title || ''),\
                        baseURL: intern(document.baseURI || ''),\
                        contentLanguage: intern(document.documentElement && document.documentElement.lang || ''),\
                        encodingName: intern(document.characterSet || 'UTF-8'),\
                        publicId: intern(document.doctype ? (document.doctype.publicId || '') : ''),\
                        systemId: intern(document.doctype ? (document.doctype.systemId || '') : ''),\
                        frameId: intern({frame_lit}),\
                        nodes: {{\
                            parentIndex: parentIndex,\
                            nodeType: nodeType,\
                            nodeName: nodeName,\
                            nodeValue: nodeValue,\
                            backendNodeId: backendNodeId,\
                            attributes: attributes\
                        }},\
                        layout: layout,\
                        textBoxes: {{ layoutIndex: [], bounds: [], start: [], length: [] }},\
                        scrollOffsetX: window.scrollX || 0,\
                        scrollOffsetY: window.scrollY || 0,\
                        contentWidth: document.documentElement ? (document.documentElement.scrollWidth || window.innerWidth || 0) : 0,\
                        contentHeight: document.documentElement ? (document.documentElement.scrollHeight || window.innerHeight || 0) : 0\
                    }};\
                    return {{ documents: [docObj], strings: strings, __next: dom.reg.backendNext }};\
                }})()"
            );
            let (val, side) = eval_dom(&ctx.engine, script, params).await?;
            let val = finish_dom_val(ctx.hub, ctx.session, val).await?;
            Ok((val, side))
        }
        _ => Err(Failure::NotFound(method.to_string())),
    }
}
