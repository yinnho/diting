//! Iframe import maps, defer script ordering, `document.write` script splicing,
//! `document.close()` script execution, and dynamic `<script>` execution inside
//! `_IframeDocument` subdocuments (Phase D1l).

use v8::{self, Local};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::dom_wrap_sel_d1h::mk_fn;
use super::iframe_runner_d1l::{
    attach_iframe_module_error_handler, cb_run_srcdoc_cb, dispatch_script_event, eval_in_frame,
    eval_module_in_frame,
};

/// Return the owning document of a DOM node (`ownerDocument`, or the node itself
/// when `nodeType === 9`, falling back to `global.document`).
pub(crate) fn node_owning_doc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    node: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if get_prop(scope, node, "nodeType").and_then(|v| v.int32_value(scope)) == Some(9) {
        return Some(Local::new(scope, node));
    }
    get_prop(scope, node, "ownerDocument")
        .filter(|v| v.is_object() && !v.is_null())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .or_else(|| {
            get_prop(scope, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        })
}

/// Stamp `_ditingPrepDoc` on a `<script>` element at prepare/parse time
/// (HTML `#prepare-a-script` preparation-time document).
pub(crate) fn stamp_script_prep_doc(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    script: Local<'_, v8::Object>,
    doc_opt: Option<Local<'_, v8::Object>>,
) {
    if get_prop(scope, script, "_ditingPrepDoc").is_some_and(|v| v.is_object() && !v.is_null()) {
        return;
    }
    let doc = doc_opt
        .map(|d| Local::new(scope, d))
        .or_else(|| node_owning_doc(scope, global, script));
    if let Some(d) = doc {
        set_prop(scope, script, "_ditingPrepDoc", d.into());
    }
}

/// Return `true` if `script` was moved to another document after preparation
/// (or its current owning document differs from its preparation-time document),
/// in which case HTML `#execute-the-script-block` step 2 aborts silently.
pub(crate) fn is_script_moved_from_prep_doc(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    script: Local<'_, v8::Object>,
    expected_doc_opt: Option<Local<'_, v8::Object>>,
) -> bool {
    if get_prop(scope, script, "_ditingMovedDoc").is_some_and(|v| v.boolean_value(scope)) {
        return true;
    }
    let prep_doc = get_prop(scope, script, "_ditingPrepDoc")
        .filter(|v| v.is_object() && !v.is_null())
        .or_else(|| expected_doc_opt.map(Local::<v8::Value>::from));
    if let Some(pd) = prep_doc {
        if let Some(cur) = node_owning_doc(scope, global, script) {
            if !cur.strict_equals(pd) {
                return true;
            }
        }
    }
    false
}

/// Adopt a subtree across documents (updating `__diting_ownerDocs` so
/// `ownerDocument` reflects `new_doc`) and stamp `_ditingMovedDoc = true` on
/// any `<script>` element in the subtree that was already prepared or
/// parser-owned, so moving it back later still aborts execution.
pub(crate) fn mark_subtree_moved_between_docs(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    subtree_root: Local<'_, v8::Object>,
    old_doc: Local<'_, v8::Object>,
    new_doc: Local<'_, v8::Object>,
) {
    if old_doc.strict_equals(new_doc.into()) {
        return;
    }
    super::domcore_node_tree_d2::mark_foreign_doc_active(scope, global);
    let od_map = get_prop(scope, global, "__diting_ownerDocs")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .or_else(|| {
            let wm = get_prop(scope, global, "WeakMap")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                .and_then(|c| c.new_instance(scope, &[]))?;
            set_prop(scope, global, "__diting_ownerDocs", wm.into());
            Some(wm)
        });
    let tr = v8::Boolean::new(scope, true);
    let mut stack = vec![Local::new(scope, subtree_root)];
    let mut visited = 0usize;
    while let Some(cur) = stack.pop() {
        if visited >= 65_536 {
            break;
        }
        visited += 1;
        if let Some(m) = od_map {
            let _ = call_method(scope, m, "set", &[cur.into(), new_doc.into()]);
        }
        let nt = get_prop(scope, cur, "nodeType")
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);
        if nt == 1 {
            let ln = get_prop(scope, cur, "localName")
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if ln.eq_ignore_ascii_case("script") {
                let already_bound = get_prop(scope, cur, "_ditingPrepDoc")
                    .is_some_and(|v| v.is_object() && !v.is_null())
                    || get_prop(scope, cur, "_ditingIframeScriptStarted")
                        .is_some_and(|v| v.boolean_value(scope));
                if already_bound {
                    set_prop(scope, cur, "_ditingMovedDoc", tr.into());
                }
            } else if ln.eq_ignore_ascii_case("template") {
                if let Some(content) = get_prop(scope, cur, "content")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let nd_loc = Local::new(scope, new_doc);
                    let new_tpl_doc = super::htmlelem_sub_d2::appropriate_template_owner_doc(
                        scope, global, nd_loc,
                    );
                    let cur_tpl_doc = node_owning_doc(scope, global, content).unwrap_or(old_doc);
                    if !cur_tpl_doc.strict_equals(new_tpl_doc.into()) {
                        mark_subtree_moved_between_docs(
                            scope,
                            global,
                            content,
                            cur_tpl_doc,
                            new_tpl_doc,
                        );
                    }
                }
            }
        }
        if let Some(cn) =
            get_prop(scope, cur, "childNodes").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let len = get_prop(scope, cn, "length")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            for i in 0..len {
                if let Some(ch) = cn
                    .get_index(scope, i)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    stack.push(ch);
                }
            }
        }
    }
}

/// Report an uncaught exception originating inside an iframe's realm:
/// invoke `win.onerror(message, filename, 0, 0, err)` and dispatch an
/// `ErrorEvent('error', ...)` on `event_target_for_iframe_win(win)`.
/// NEVER forwards to top-level `global.__diting_reportUncaughtError`.
pub(super) fn report_iframe_uncaught_error(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    err: Local<'_, v8::Value>,
) {
    if get_prop(scope, win, "_ditingIframeReportingError").is_some_and(|v| v.boolean_value(scope)) {
        return;
    }
    let tr = v8::Boolean::new(scope, true);
    let fl = v8::Boolean::new(scope, false);
    set_prop(scope, win, "_ditingIframeReportingError", tr.into());
    {
        v8::tc_scope!(let tc, scope);
        let msg_str = if let Ok(eo) = Local::<v8::Object>::try_from(err) {
            let name = get_prop(tc, eo, "name")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(tc))
                .unwrap_or_default();
            let msg = get_prop(tc, eo, "message")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(tc))
                .unwrap_or_default();
            if !name.is_empty() && !msg.is_empty() {
                format!("Uncaught {name}: {msg}")
            } else if !msg.is_empty() {
                format!("Uncaught {msg}")
            } else {
                err.to_string(tc)
                    .map(|s| s.to_rust_string_lossy(tc))
                    .unwrap_or_else(|| "Script error.".to_string())
            }
        } else {
            err.to_string(tc)
                .map(|s| s.to_rust_string_lossy(tc))
                .unwrap_or_else(|| "Script error.".to_string())
        };
        let filename = get_prop(tc, win, "_url")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(tc))
            .unwrap_or_default();
        let win_et = super::iframe_proxy_d1n::event_target_for_iframe_win(tc, global, win);
        let onerr_fn = get_prop(tc, win, "onerror")
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            .or_else(|| {
                get_prop(tc, win_et, "onerror")
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            });
        let msg_v = v8_str(tc, &msg_str);
        let file_v = v8_str(tc, &filename);
        let z = v8::Integer::new(tc, 0);
        let mut handled = false;
        if let Some(f) = onerr_fn {
            v8::tc_scope!(let tc2, tc);
            if let Some(ret) = f.call(
                tc2,
                win_et.into(),
                &[msg_v.into(), file_v.into(), z.into(), z.into(), err],
            ) {
                if ret.is_true() {
                    handled = true;
                }
            }
            if tc2.has_caught() {
                tc2.reset();
            }
        }
        if let Some(ee_ctor) =
            get_prop(tc, global, "ErrorEvent").and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            v8::tc_scope!(let tc2, tc);
            let ev_name = v8_str(tc2, "error");
            let init = v8::Object::new(tc2);
            set_prop(tc2, init, "message", msg_v.into());
            set_prop(tc2, init, "filename", file_v.into());
            set_prop(tc2, init, "lineno", z.into());
            set_prop(tc2, init, "colno", z.into());
            set_prop(tc2, init, "error", err);
            let can = v8::Boolean::new(tc2, true);
            set_prop(tc2, init, "cancelable", can.into());
            if let Some(ev) = ee_ctor.new_instance(tc2, &[ev_name.into(), init.into()]) {
                if handled {
                    let _ = call_method(tc2, ev, "preventDefault", &[]);
                }
                let _ = call_method(tc2, win_et, "dispatchEvent", &[ev.into()]);
            }
            if tc2.has_caught() {
                tc2.reset();
            }
        }
        if tc.has_caught() {
            tc.reset();
        }
    }
    set_prop(scope, win, "_ditingIframeReportingError", fl.into());
}

fn resolve_url_against(spec: &str, base_url: &str) -> String {
    if spec.starts_with("http://")
        || spec.starts_with("https://")
        || spec.starts_with("data:")
        || spec.starts_with("blob:")
    {
        return spec.to_string();
    }
    url::Url::parse(base_url)
        .ok()
        .and_then(|b| b.join(spec).ok())
        .map(|u| u.to_string())
        .unwrap_or_else(|| spec.to_string())
}

/// Parse `<script type="importmap">` JSON and merge into `doc._iframeImportMap`.
pub(super) fn register_iframe_import_map(
    scope: &mut v8::PinScope<'_, '_>,
    doc: Local<'_, v8::Object>,
    base_url: &str,
    json_text: &str,
) {
    let parsed_obj = {
        v8::tc_scope!(let tc, scope);
        let jv = v8_str(tc, json_text);
        let res = v8::json::parse(tc, jv).and_then(|v| Local::<v8::Object>::try_from(v).ok());
        if tc.has_caught() {
            tc.reset();
            None
        } else {
            res
        }
    };
    let Some(obj) = parsed_obj else {
        return;
    };
    let map_obj = match get_prop(scope, doc, "_iframeImportMap")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        Some(m) => m,
        None => {
            let m = v8::Object::new(scope);
            let imp = v8::Object::new(scope);
            let scp = v8::Object::new(scope);
            set_prop(scope, m, "imports", imp.into());
            set_prop(scope, m, "scopes", scp.into());
            set_prop(scope, doc, "_iframeImportMap", m.into());
            m
        }
    };
    if let (Some(imports_obj), Some(dest)) = (
        get_prop(scope, obj, "imports").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        get_prop(scope, map_obj, "imports").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) {
        if let Some(keys) =
            imports_obj.get_own_property_names(scope, v8::GetPropertyNamesArgs::default())
        {
            for i in 0..keys.length() {
                if let Some(kv) = keys.get_index(scope, i) {
                    let k = kv.to_rust_string_lossy(scope);
                    if let Some(tv) = get_prop(scope, imports_obj, &k).filter(|v| v.is_string()) {
                        let target = tv.to_rust_string_lossy(scope);
                        let resolved = resolve_url_against(&target, base_url);
                        let rv = v8_str(scope, &resolved);
                        set_prop(scope, dest, &k, rv.into());
                    }
                }
            }
        }
    }
    if let (Some(scopes_obj), Some(dest_scopes)) = (
        get_prop(scope, obj, "scopes").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        get_prop(scope, map_obj, "scopes").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) {
        if let Some(skeys) =
            scopes_obj.get_own_property_names(scope, v8::GetPropertyNamesArgs::default())
        {
            for i in 0..skeys.length() {
                let Some(skv) = skeys.get_index(scope, i) else {
                    continue;
                };
                let scope_prefix = skv.to_rust_string_lossy(scope);
                let Some(map_entries) = get_prop(scope, scopes_obj, &scope_prefix)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                else {
                    continue;
                };
                let resolved_prefix = resolve_url_against(&scope_prefix, base_url);
                let bucket = match get_prop(scope, dest_scopes, &resolved_prefix)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    Some(b) => b,
                    None => {
                        let b = v8::Object::new(scope);
                        set_prop(scope, dest_scopes, &resolved_prefix, b.into());
                        b
                    }
                };
                if let Some(mkeys) =
                    map_entries.get_own_property_names(scope, v8::GetPropertyNamesArgs::default())
                {
                    for j in 0..mkeys.length() {
                        if let Some(mkv) = mkeys.get_index(scope, j) {
                            let k = mkv.to_rust_string_lossy(scope);
                            if let Some(tv) =
                                get_prop(scope, map_entries, &k).filter(|v| v.is_string())
                            {
                                let target = tv.to_rust_string_lossy(scope);
                                let resolved = resolve_url_against(&target, base_url);
                                let rv = v8_str(scope, &resolved);
                                set_prop(scope, bucket, &k, rv.into());
                            }
                        }
                    }
                }
            }
        }
    }
}

fn match_specifier_in_map(
    scope: &mut v8::PinScope<'_, '_>,
    map_obj: Local<'_, v8::Object>,
    raw_spec: &str,
) -> Option<String> {
    if let Some(exact) = get_prop(scope, map_obj, raw_spec).filter(|v| v.is_string()) {
        return Some(exact.to_rust_string_lossy(scope));
    }
    let keys = map_obj.get_own_property_names(scope, v8::GetPropertyNamesArgs::default())?;
    let mut best_prefix_len = 0usize;
    let mut best_resolved: Option<String> = None;
    for i in 0..keys.length() {
        let Some(kv) = keys.get_index(scope, i) else {
            continue;
        };
        let key = kv.to_rust_string_lossy(scope);
        if key.ends_with('/') && raw_spec.starts_with(&key) && key.len() > best_prefix_len {
            if let Some(target) = get_prop(scope, map_obj, &key).filter(|v| v.is_string()) {
                let target_s = target.to_rust_string_lossy(scope);
                if target_s.ends_with('/') {
                    best_prefix_len = key.len();
                    best_resolved = Some(format!("{}{}", target_s, &raw_spec[key.len()..]));
                }
            }
        }
    }
    best_resolved
}

/// Resolve a module specifier through `doc._iframeImportMap` (scopes longest
/// prefix first, then top-level `imports`), returning `None` if unmapped.
pub(super) fn resolve_iframe_import_map_spec(
    scope: &mut v8::PinScope<'_, '_>,
    doc: Local<'_, v8::Object>,
    raw_spec: &str,
    base_url: &str,
) -> Option<String> {
    let map_obj = get_prop(scope, doc, "_iframeImportMap")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    if let Some(scopes) =
        get_prop(scope, map_obj, "scopes").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(skeys) =
            scopes.get_own_property_names(scope, v8::GetPropertyNamesArgs::default())
        {
            let mut candidates: Vec<(usize, String)> = Vec::new();
            for i in 0..skeys.length() {
                if let Some(sk) = skeys.get_index(scope, i) {
                    let s = sk.to_rust_string_lossy(scope);
                    if base_url == s || (s.ends_with('/') && base_url.starts_with(&s)) {
                        candidates.push((s.len(), s));
                    }
                }
            }
            candidates.sort_by_key(|a| std::cmp::Reverse(a.0));
            for (_, prefix) in candidates {
                if let Some(bucket) = get_prop(scope, scopes, &prefix)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    if let Some(hit) = match_specifier_in_map(scope, bucket, raw_spec) {
                        return Some(hit);
                    }
                }
            }
        }
    }
    let imports =
        get_prop(scope, map_obj, "imports").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    match_specifier_in_map(scope, imports, raw_spec)
}

/// Partition parser-discovered `<script>` elements into parser-blocking
/// immediate scripts (`importmap`, inline classic, non-defer external classic)
/// followed by deferred scripts (`<script defer src>`, `<script type="module">`)
/// per HTML §4.12.1.1 so `defer` scripts execute after later inline scripts and
/// before `DOMContentLoaded`.
pub(super) fn order_iframe_scripts<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    raw_scripts: Local<'_, v8::Value>,
) -> Local<'s, v8::Array> {
    let Ok(arr) = Local::<v8::Object>::try_from(raw_scripts) else {
        return v8::Array::new(scope, 0);
    };
    let len = get_prop(scope, arr, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let k_type = v8_str(scope, "type");
    let k_defer = v8_str(scope, "defer");
    let k_src = v8_str(scope, "src");
    let mut immediate: Vec<Local<v8::Value>> = Vec::with_capacity(len as usize);
    let mut deferred: Vec<Local<v8::Value>> = Vec::new();
    for i in 0..len {
        let Some(v) = arr.get_index(scope, i) else {
            continue;
        };
        let Ok(el) = Local::<v8::Object>::try_from(v) else {
            continue;
        };
        let raw_ty = call_method(scope, el, "getAttribute", &[k_type.into()])
            .filter(|x| x.is_string())
            .map(|x| x.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let is_mod = raw_ty.eq_ignore_ascii_case("module");
        let is_im = raw_ty.eq_ignore_ascii_case("importmap");
        let has_defer = call_method(scope, el, "hasAttribute", &[k_defer.into()])
            .is_some_and(|x| x.boolean_value(scope));
        let has_src = call_method(scope, el, "hasAttribute", &[k_src.into()])
            .is_some_and(|x| x.boolean_value(scope));
        if is_mod || (has_defer && has_src && !is_im) {
            deferred.push(v);
        } else {
            immediate.push(v);
        }
    }
    let out = v8::Array::new(scope, (immediate.len() + deferred.len()) as i32);
    for (pos, v) in immediate.into_iter().chain(deferred).enumerate() {
        out.set_index(scope, pos as u32, v);
    }
    out
}

/// Splice any `<script src="...">` elements emitted by nested `document.write()`
/// into `scripts` right at `idx`, so they run immediately next before any later
/// scripts or `DOMContentLoaded`.
pub(super) fn splice_pending_written_scripts(
    scope: &mut v8::PinScope<'_, '_>,
    doc: Local<'_, v8::Object>,
    scripts: Local<'_, v8::Object>,
    idx: u32,
) -> bool {
    let Some(pending) = get_prop(scope, doc, "_pendingWrittenScripts")
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .filter(|a| a.length() > 0)
    else {
        return false;
    };
    let empty = v8::Array::new(scope, 0);
    set_prop(scope, doc, "_pendingWrittenScripts", empty.into());
    let plen = pending.length();
    let mut splice_args: Vec<Local<v8::Value>> = Vec::with_capacity(plen as usize + 2);
    splice_args.push(v8::Integer::new_from_unsigned(scope, idx).into());
    splice_args.push(v8::Integer::new(scope, 0).into());
    for i in 0..plen {
        if let Some(s) = pending.get_index(scope, i) {
            splice_args.push(s);
        }
    }
    let _ = call_method(scope, scripts, "splice", &splice_args);
    true
}

/// Find the owning `(_IframeDocument, HTMLIFrameElement, _IframeWindow)` if
/// `node` is currently inside an iframe subdocument tree.
pub(super) fn find_enclosing_iframe_context<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    node: Local<'_, v8::Object>,
) -> Option<(
    Local<'s, v8::Object>,
    Local<'s, v8::Object>,
    Local<'s, v8::Object>,
)> {
    let mut cur: Option<Local<v8::Value>> = Some(node.into());
    for _ in 0..512 {
        let cv = cur.filter(|v| !v.is_null_or_undefined())?;
        let co = Local::<v8::Object>::try_from(cv).ok()?;
        if get_prop(scope, co, "_isIframeDocRoot").is_some_and(|v| v.boolean_value(scope)) {
            let doc = get_prop(scope, co, "_ownerDoc")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
            let el = get_prop(scope, doc, "_iframeEl")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
            let win = get_prop(scope, el, "_iframeWin")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
            return Some((doc, el, win));
        }
        cur = get_prop(scope, co, "parentNode");
    }
    None
}

/// Execute a dynamically inserted `<script>` element inside an `_IframeDocument`
/// (e.g. `frameDocument.body.append(script)`), marking it as already-started so
/// later cross-document adoption never re-executes it.
pub(crate) fn prepare_iframe_dynamic_script(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    script: Local<'_, v8::Object>,
) {
    if get_prop(scope, script, "_ditingIframeScriptStarted").is_some_and(|v| v.boolean_value(scope))
        || get_prop(scope, script, "_ditingMovedDoc").is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let Some((doc, el, win)) = find_enclosing_iframe_context(scope, script) else {
        return;
    };
    if is_script_moved_from_prep_doc(scope, global, script, None) {
        return;
    }
    if get_prop(scope, doc, "_inDocumentWrite").is_some_and(|v| v.boolean_value(scope)) {
        return;
    }
    let k_type = v8_str(scope, "type");
    let k_nomod = v8_str(scope, "nomodule");
    let k_src = v8_str(scope, "src");
    let ty = call_method(scope, script, "getAttribute", &[k_type.into()])
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope).trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "text/javascript".to_string());
    if ty == "importmap" {
        let tr = v8::Boolean::new(scope, true);
        set_prop(scope, script, "_ditingIframeScriptStarted", tr.into());
        let base = iframe_doc_base_url(scope, global, doc);
        let tc = get_prop(scope, script, "textContent")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        register_iframe_import_map(scope, doc, &base, &tc);
        return;
    }
    if !matches!(
        ty.as_str(),
        "text/javascript" | "module" | "application/javascript" | "application/ecmascript"
    ) {
        return;
    }
    let is_mod = ty == "module";
    if !is_mod
        && call_method(scope, script, "hasAttribute", &[k_nomod.into()])
            .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let tr = v8::Boolean::new(scope, true);
    set_prop(scope, script, "_ditingIframeScriptStarted", tr.into());
    stamp_script_prep_doc(scope, global, script, Some(doc));
    let seq = get_prop(scope, el, "_iframeLoadSeq").unwrap_or_else(|| v8::undefined(scope).into());
    let base = iframe_doc_base_url(scope, global, doc);
    let src_attr = call_method(scope, script, "getAttribute", &[k_src.into()])
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope));
    let Some(raw_src) = src_attr else {
        let tc = get_prop(scope, script, "textContent")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        if is_mod {
            let co_k = v8_str(scope, "crossorigin");
            let cred_inc = call_method(scope, script, "getAttribute", &[co_k.into()])
                .filter(|v| v.is_string())
                .is_some_and(|v| {
                    v.to_rust_string_lossy(scope)
                        .trim()
                        .eq_ignore_ascii_case("use-credentials")
                });
            if let Some(mod_p) = eval_module_in_frame(
                scope, global, -1, el, doc, win, seq, &base, &tc, None, cred_inc,
            ) {
                let _ =
                    attach_iframe_module_error_handler(scope, mod_p, win, doc, Some(script), false);
            }
        } else {
            eval_in_frame(scope, global, el, doc, win, seq, script.into(), &tc);
        }
        return;
    };
    let abs_s = resolve_url_against(&raw_src, &base);
    let orig_s = url::Url::parse(&base)
        .ok()
        .map(|u| u.origin().ascii_serialization())
        .unwrap_or_default();
    let Some(ops) =
        get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        dispatch_script_event(scope, global, script, "error");
        return;
    };
    let av = v8_str(scope, &abs_s);
    let m = v8_str(scope, "GET");
    let h = v8_str(scope, "{}");
    let b = v8_str(scope, "");
    let ov = v8_str(scope, &orig_s);
    let co_k = v8_str(scope, "crossorigin");
    let cred_inc = call_method(scope, script, "getAttribute", &[co_k.into()])
        .filter(|v| v.is_string())
        .is_some_and(|v| {
            v.to_rust_string_lossy(scope)
                .trim()
                .eq_ignore_ascii_case("use-credentials")
        });
    let mode = v8_str(scope, if is_mod { "cors" } else { "no-cors" });
    let cred = v8_str(
        scope,
        if is_mod && !cred_inc {
            "same-origin"
        } else {
            "include"
        },
    );
    let refp = v8_str(scope, "\0about:client");
    let Some(fetch_p) = call_method(
        scope,
        ops,
        "op_fetch_url",
        &[
            av.into(),
            m.into(),
            h.into(),
            b.into(),
            ov.into(),
            mode.into(),
            cred.into(),
            refp.into(),
        ],
    )
    .and_then(|v| Local::<v8::Object>::try_from(v).ok()) else {
        dispatch_script_event(scope, global, script, "error");
        return;
    };
    let ok_ctx = v8::Array::new(scope, 8);
    let k10 = v8::Integer::new(scope, 10);
    let mv = v8::Boolean::new(scope, is_mod);
    ok_ctx.set_index(scope, 0, k10.into());
    ok_ctx.set_index(scope, 1, el.into());
    ok_ctx.set_index(scope, 2, seq);
    ok_ctx.set_index(scope, 3, doc.into());
    ok_ctx.set_index(scope, 4, win.into());
    ok_ctx.set_index(scope, 5, script.into());
    ok_ctx.set_index(scope, 6, mv.into());
    ok_ctx.set_index(scope, 7, av.into());
    let on_ok = mk_fn(scope, cb_run_srcdoc_cb, "", 1, ok_ctx.into());

    let err_ctx = v8::Array::new(scope, 4);
    let k11 = v8::Integer::new(scope, 11);
    err_ctx.set_index(scope, 0, k11.into());
    err_ctx.set_index(scope, 1, el.into());
    err_ctx.set_index(scope, 2, seq);
    err_ctx.set_index(scope, 3, script.into());
    let on_err = mk_fn(scope, cb_run_srcdoc_cb, "", 0, err_ctx.into());

    let _ = call_method(scope, fetch_p, "then", &[on_ok.into(), on_err.into()]);
}

/// Handle dynamic iframe `<script src>` fetch completion (kind=10) or error (kind=11).
pub(super) fn handle_dyn_iframe_script_fetch(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
    arg0: Local<'_, v8::Value>,
    is_err: bool,
) {
    let is_live =
        |scope: &mut v8::PinScope<'_, '_>, el: Local<v8::Object>, seq: Local<v8::Value>| {
            seq.is_undefined()
                || get_prop(scope, el, "_iframeLoadSeq").is_some_and(|v| v.strict_equals(seq))
        };
    if is_err {
        if let (Some(el), Some(seq), Some(s_el)) = (
            ctx.get_index(scope, 1)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
            ctx.get_index(scope, 2),
            ctx.get_index(scope, 3)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ) {
            if is_live(scope, el, seq) && !is_script_moved_from_prep_doc(scope, global, s_el, None)
            {
                dispatch_script_event(scope, global, s_el, "error");
            }
        }
        return;
    }
    let (Some(el), Some(seq), Some(doc), Some(win), Some(s_el)) = (
        ctx.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ctx.get_index(scope, 2),
        ctx.get_index(scope, 3)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ctx.get_index(scope, 4)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ctx.get_index(scope, 5)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    if !is_live(scope, el, seq) || is_script_moved_from_prep_doc(scope, global, s_el, Some(doc)) {
        return;
    }
    let is_mod = ctx
        .get_index(scope, 6)
        .is_some_and(|v| v.boolean_value(scope));
    let abs_url = ctx
        .get_index(scope, 7)
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let fetched = {
        v8::tc_scope!(let tc, scope);
        arg0.to_string(tc)
            .and_then(|s| v8::json::parse(tc, s))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|p| {
                let st = get_prop(tc, p, "status")
                    .and_then(|v| v.int32_value(tc))
                    .unwrap_or(0);
                if (200..=299).contains(&st) {
                    let body = get_prop(tc, p, "body")
                        .filter(|v| v.is_string())
                        .map(|v| v.to_rust_string_lossy(tc))?;
                    let final_u = get_prop(tc, p, "url")
                        .filter(|v| v.is_string())
                        .map(|v| v.to_rust_string_lossy(tc))
                        .filter(|u| !u.is_empty())
                        .unwrap_or_else(|| abs_url.clone());
                    let ct = super::iframe_mod_attrs_d1l::extract_response_content_type(tc, p);
                    if is_mod && !super::iframe_mod_attrs_d1l::is_iframe_js_mime(&ct) {
                        None
                    } else {
                        Some((body, final_u))
                    }
                } else {
                    None
                }
            })
    };
    if let Some((body, final_u)) = fetched {
        if is_mod {
            let co_k = v8_str(scope, "crossorigin");
            let cred_inc = call_method(scope, s_el, "getAttribute", &[co_k.into()])
                .filter(|v| v.is_string())
                .is_some_and(|v| {
                    v.to_rust_string_lossy(scope)
                        .trim()
                        .eq_ignore_ascii_case("use-credentials")
                });
            if let Some(mod_p) = eval_module_in_frame(
                scope,
                global,
                -1,
                el,
                doc,
                win,
                seq,
                &final_u,
                &body,
                Some(&final_u),
                cred_inc,
            ) {
                let _ =
                    attach_iframe_module_error_handler(scope, mod_p, win, doc, Some(s_el), true);
            } else {
                dispatch_script_event(scope, global, s_el, "load");
            }
        } else {
            eval_in_frame(scope, global, el, doc, win, seq, s_el.into(), &body);
            dispatch_script_event(scope, global, s_el, "load");
        }
    } else {
        dispatch_script_event(scope, global, s_el, "error");
    }
}

pub(super) fn iframe_doc_base_url(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
) -> String {
    get_prop(scope, doc, "baseURI")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty() && s.contains("://"))
        .unwrap_or_else(|| {
            let doc_url = get_prop(scope, doc, "_url")
                .filter(|v| v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if doc_url == "about:srcdoc" || doc_url == "about:blank" || !doc_url.contains("://") {
                call_global(scope, global, "_docBase", &[])
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default()
            } else {
                doc_url
            }
        })
}

/// Synchronously execute inline `<script>` elements produced by `doc.close()`
/// (including nested `document.write()` calls) and delegate any remaining
/// external/module scripts via `_runSrcdocScripts`.
pub(super) fn run_iframe_close_scripts(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
) {
    let Some(el) =
        get_prop(scope, doc, "_iframeEl").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(win) =
        get_prop(scope, el, "_iframeWin").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let seq = get_prop(scope, el, "_iframeLoadSeq").unwrap_or_else(|| v8::undefined(scope).into());
    let base = iframe_doc_base_url(scope, global, doc);
    let raw_scripts = get_prop(scope, doc, "_root")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|r| {
            let sel = v8_str(scope, "script");
            call_method(scope, r, "querySelectorAll", &[sel.into()])
        })
        .unwrap_or_else(|| v8::Array::new(scope, 0).into());
    let ordered = order_iframe_scripts(scope, raw_scripts);
    let k_type = v8_str(scope, "type");
    let k_nomod = v8_str(scope, "nomodule");
    let k_src = v8_str(scope, "src");
    let mut has_async_scripts = false;
    for i in 0..ordered.length() {
        let Some(s) = ordered
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        if get_prop(scope, s, "_ditingIframeScriptStarted").is_some_and(|v| v.boolean_value(scope))
        {
            continue;
        }
        let ty = call_method(scope, s, "getAttribute", &[k_type.into()])
            .filter(|v| v.boolean_value(scope))
            .map(|v| v.to_rust_string_lossy(scope).trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "text/javascript".to_string());
        if ty == "importmap" {
            let tr = v8::Boolean::new(scope, true);
            set_prop(scope, s, "_ditingIframeScriptStarted", tr.into());
            let tc = get_prop(scope, s, "textContent")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            register_iframe_import_map(scope, doc, &base, &tc);
            continue;
        }
        if !matches!(
            ty.as_str(),
            "text/javascript" | "module" | "application/javascript" | "application/ecmascript"
        ) {
            continue;
        }
        if ty != "module"
            && call_method(scope, s, "hasAttribute", &[k_nomod.into()])
                .is_some_and(|v| v.boolean_value(scope))
        {
            continue;
        }
        let has_src = call_method(scope, s, "hasAttribute", &[k_src.into()])
            .is_some_and(|v| v.boolean_value(scope));
        if has_src || ty == "module" {
            has_async_scripts = true;
            continue;
        }
        let tr = v8::Boolean::new(scope, true);
        set_prop(scope, s, "_ditingIframeScriptStarted", tr.into());
        stamp_script_prep_doc(scope, global, s, Some(doc));
        if is_script_moved_from_prep_doc(scope, global, s, Some(doc)) {
            continue;
        }
        let tc = get_prop(scope, s, "textContent")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        eval_in_frame(scope, global, el, doc, win, seq, s.into(), &tc);
    }
    if has_async_scripts
        || get_prop(scope, doc, "_pendingWrittenScripts")
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            .is_some_and(|a| a.length() > 0)
    {
        let _ = call_global(scope, global, "_runSrcdocScripts", &[el.into(), seq]);
    }
}

pub fn decode_data_url_bytes_rust(url: &str) -> Result<(String, Vec<u8>), &'static str> {
    let Some(comma) = url.find(',') else {
        return Err("Invalid dynamic script data URL");
    };
    let has_data_prefix = url
        .as_bytes()
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"data:"));
    if !has_data_prefix || comma < 5 {
        return Err("Invalid dynamic script data URL");
    }
    let meta = &url[5..comma];
    let after = &url[comma + 1..];
    let payload = match after.find('#') {
        Some(f) => &after[..f],
        None => after,
    };
    if meta.split(';').any(|p| p.eq_ignore_ascii_case("base64")) {
        let mut encoded: String = payload
            .chars()
            .filter(|&c| !matches!(c, '\r' | '\n' | '\t' | '\x0C' | ' '))
            .collect();
        let rem = encoded.len() % 4;
        if rem == 1 {
            return Err("Invalid dynamic script data URL base64");
        }
        let valid_chars = encoded
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/' || b == b'=');
        let pad_count = encoded.bytes().rev().take_while(|&b| b == b'=').count();
        let prefix = &encoded[..encoded.len().saturating_sub(pad_count)];
        if !valid_chars || pad_count > 2 || prefix.contains('=') {
            return Err("Invalid dynamic script data URL base64");
        }
        if rem > 0 {
            for _ in 0..(4 - rem) {
                encoded.push('=');
            }
        }
        let bytes_enc = encoded.as_bytes();
        if !bytes_enc.len().is_multiple_of(4) {
            return Err("Invalid dynamic script data URL base64");
        }
        let eq_pos = bytes_enc.iter().position(|&b| b == b'=');
        if let Some(pos) = eq_pos {
            let tail = &bytes_enc[pos..];
            if !(tail == b"=" || tail == b"==") || pos + tail.len() != bytes_enc.len() {
                return Err("Invalid dynamic script data URL base64");
            }
        }
        let decoded = super::fetch_helpers_d1j::decode_base64_clean(&encoded);
        return Ok((meta.to_string(), decoded));
    }

    let decoded = super::fetch_helpers_d1j::percent_decode_to_bytes(payload);
    Ok((meta.to_string(), decoded))
}

pub fn decode_data_text_url_rust(url: &str) -> Result<String, &'static str> {
    let (_, bytes) = decode_data_url_bytes_rust(url)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// HTML §4.12.1.1 child text content: concatenation of `data` of all direct
/// child `Text` (nodeType 3) / `CDATASection` (nodeType 4) nodes.
pub(super) fn script_child_text_content(
    scope: &mut v8::PinScope<'_, '_>,
    script: Local<'_, v8::Object>,
) -> String {
    let mut out = String::new();
    if let Some(cn) =
        get_prop(scope, script, "childNodes").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let len = get_prop(scope, cn, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        for i in 0..len {
            if let Some(ch) = cn
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let nt = get_prop(scope, ch, "nodeType")
                    .and_then(|v| v.int32_value(scope))
                    .unwrap_or(0);
                if nt == 3 || nt == 4 {
                    if let Some(d) = get_prop(scope, ch, "data").filter(|v| v.is_string()) {
                        out.push_str(&d.to_rust_string_lossy(scope));
                    }
                }
            }
        }
    }
    out
}

/// Returns `(is_svg_script, Option<raw_src_or_href>)` where `Some("")` means
/// the `src` (HTML) or `href`/`xlink:href` (SVG) attribute is present & empty.
pub(super) fn script_src_or_svg_href(
    scope: &mut v8::PinScope<'_, '_>,
    script: Local<'_, v8::Object>,
) -> (bool, Option<String>) {
    let is_svg = get_prop(scope, script, "namespaceURI")
        .filter(|v| v.is_string())
        .is_some_and(|v| v.to_rust_string_lossy(scope) == "http://www.w3.org/2000/svg");
    if is_svg {
        let hk = v8_str(scope, "href");
        if call_method(scope, script, "hasAttribute", &[hk.into()])
            .is_some_and(|v| v.boolean_value(scope))
        {
            let v = call_method(scope, script, "getAttribute", &[hk.into()])
                .filter(|x| x.is_string())
                .map(|x| x.to_rust_string_lossy(scope))
                .unwrap_or_default();
            return (true, Some(v));
        }
        let xns = v8_str(scope, "http://www.w3.org/1999/xlink");
        if call_method(scope, script, "hasAttributeNS", &[xns.into(), hk.into()])
            .is_some_and(|v| v.boolean_value(scope))
        {
            let v = call_method(scope, script, "getAttributeNS", &[xns.into(), hk.into()])
                .filter(|x| x.is_string())
                .map(|x| x.to_rust_string_lossy(scope))
                .unwrap_or_default();
            return (true, Some(v));
        }
        let xhk = v8_str(scope, "xlink:href");
        if call_method(scope, script, "hasAttribute", &[xhk.into()])
            .is_some_and(|v| v.boolean_value(scope))
        {
            let v = call_method(scope, script, "getAttribute", &[xhk.into()])
                .filter(|x| x.is_string())
                .map(|x| x.to_rust_string_lossy(scope))
                .unwrap_or_default();
            return (true, Some(v));
        }
        return (true, None);
    }
    let sk = v8_str(scope, "src");
    if call_method(scope, script, "hasAttribute", &[sk.into()])
        .is_some_and(|v| v.boolean_value(scope))
    {
        let v = call_method(scope, script, "getAttribute", &[sk.into()])
            .filter(|x| x.is_string())
            .map(|x| x.to_rust_string_lossy(scope))
            .unwrap_or_default();
        return (false, Some(v));
    }
    (false, None)
}

pub(super) fn is_script_type_executable(
    scope: &mut v8::PinScope<'_, '_>,
    script: Local<'_, v8::Object>,
) -> bool {
    let tk = v8_str(scope, "type");
    let raw_ty = call_method(scope, script, "getAttribute", &[tk.into()])
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if raw_ty.eq_ignore_ascii_case("module") {
        return true;
    }
    let ty_lo = raw_ty.trim().to_ascii_lowercase();
    if ty_lo == "module" {
        return false;
    }
    let nm = v8_str(scope, "nomodule");
    if call_method(scope, script, "hasAttribute", &[nm.into()])
        .is_some_and(|v| v.boolean_value(scope))
    {
        return false;
    }
    raw_ty.is_empty()
        || matches!(
            ty_lo.as_str(),
            "text/javascript"
                | "application/javascript"
                | "application/ecmascript"
                | "application/x-ecmascript"
                | "application/x-javascript"
                | "text/ecmascript"
                | "text/javascript1.0"
                | "text/javascript1.1"
                | "text/javascript1.2"
                | "text/javascript1.3"
                | "text/javascript1.4"
                | "text/javascript1.5"
                | "text/jscript"
                | "text/livescript"
                | "text/x-ecmascript"
                | "text/x-javascript"
        )
}

pub(super) fn script_resolve_url_safe(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    base_href: &str,
    src_s: &str,
) -> Option<String> {
    let uct =
        get_prop(scope, global, "URL").and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    let sv = v8_str(scope, src_s);
    let bv = v8_str(scope, base_href);
    v8::tc_scope!(let tc, scope);
    let u = uct.new_instance(tc, &[sv.into(), bv.into()]);
    if tc.has_caught() {
        tc.reset();
        return None;
    }
    u.and_then(|o| get_prop(tc, o, "href"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(tc))
}

pub(super) fn ct_has_charset(ct: &str) -> bool {
    ct.split(';').skip(1).any(|p| {
        let mut kv = p.splitn(2, '=');
        let k = kv.next().unwrap_or("").trim();
        let v = kv.next().unwrap_or("").trim().trim_matches('"');
        k.eq_ignore_ascii_case("charset") && !v.is_empty()
    })
}

pub(super) fn decode_script_body_with_fallback_charset<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    parsed: Local<'_, v8::Object>,
    fallback_cs: &str,
) -> Local<'s, v8::Value> {
    let resp_ct = get_prop(scope, parsed, "headers")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|hdrs| {
            get_prop(scope, hdrs, "content-type").or_else(|| get_prop(scope, hdrs, "Content-Type"))
        })
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if !fallback_cs.is_empty()
        && !fallback_cs.eq_ignore_ascii_case("utf-8")
        && !fallback_cs.eq_ignore_ascii_case("utf8")
        && !ct_has_charset(&resp_ct)
    {
        if let Some(b64) = get_prop(scope, parsed, "bodyBase64")
            .filter(|v| v.is_string() && v.boolean_value(scope))
        {
            let bytes =
                super::fetch_helpers_d1j::decode_base64_clean(&b64.to_rust_string_lossy(scope));
            let eff_enc = if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
                "utf-8"
            } else if bytes.starts_with(&[0xFE, 0xFF]) {
                "utf-16be"
            } else if bytes.starts_with(&[0xFF, 0xFE]) {
                "utf-16le"
            } else {
                fallback_cs
            };
            if let Some(td_ctor) = get_prop(scope, global, "TextDecoder")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                v8::tc_scope!(let tc, scope);
                let label = v8_str(tc, eff_enc);
                if let Some(td) = td_ctor.new_instance(tc, &[label.into()]) {
                    let ab = v8::ArrayBuffer::new_backing_store_from_vec(bytes).make_shared();
                    let ab_v = v8::ArrayBuffer::with_backing_store(tc, &ab);
                    let len = ab_v.byte_length();
                    if let Some(u8a) = v8::Uint8Array::new(tc, ab_v, 0, len) {
                        if let Some(out) = call_method(tc, td, "decode", &[u8a.into()]) {
                            if !tc.has_caught() {
                                return out;
                            }
                            tc.reset();
                        }
                    }
                }
            }
        }
    }
    get_prop(scope, parsed, "body")
        .filter(|v| v.boolean_value(scope))
        .or_else(|| {
            let b64 = get_prop(scope, parsed, "bodyBase64")
                .filter(|v| v.is_string() && v.boolean_value(scope))?;
            let decoded =
                super::fetch_helpers_d1j::decode_base64_clean(&b64.to_rust_string_lossy(scope));
            let text = String::from_utf8_lossy(&decoded);
            Some(v8_str(scope, &text).into())
        })
        .unwrap_or_else(|| v8::undefined(scope).into())
}

pub(super) fn is_dynamic_module_fetch_error(
    scope: &mut v8::PinScope<'_, '_>,
    err: Local<'_, v8::Value>,
) -> bool {
    Local::<v8::Object>::try_from(err).ok().is_some_and(|o| {
        let nm = get_prop(scope, o, "name")
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let msg = get_prop(scope, o, "message")
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        nm == "TypeError"
            && (msg.contains("Failed to fetch")
                || msg.contains("returned HTTP")
                || msg.contains("Refused to ")
                || msg.contains("Blocked ")
                || msg.contains("Failed to resolve")
                || msg.contains("Invalid module"))
    })
}

pub(super) fn capture_script_fallback_charset(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    script: Local<'_, v8::Object>,
) -> String {
    let cs_k = v8_str(scope, "charset");
    call_method(scope, script, "getAttribute", &[cs_k.into()])
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope).trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            get_prop(scope, global, "document")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|d| get_prop(scope, d, "characterSet"))
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope).trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_default()
}

pub(super) fn resolve_relative_urls_in_css(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    css: &str,
    base_url: &str,
) -> String {
    if !css.contains("url(") && !css.contains("URL(") {
        return css.to_string();
    }
    let mut out = String::with_capacity(css.len() + 32);
    let mut rest = css;
    while let Some(pos) = rest.to_ascii_lowercase().find("url(") {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + 4..];
        let Some(close) = after.find(')') else {
            out.push_str(&rest[pos..]);
            return out;
        };
        let raw_inner = after[..close].trim();
        let unquoted = raw_inner
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .or_else(|| {
                raw_inner
                    .strip_prefix('\'')
                    .and_then(|s| s.strip_suffix('\''))
            })
            .unwrap_or(raw_inner);
        if let Some(resolved) = script_resolve_url_safe(scope, global, base_url, unquoted) {
            out.push_str("url(\"");
            out.push_str(&resolved.replace('"', "\\\""));
            out.push_str("\")");
        } else {
            out.push_str(&rest[pos..pos + 4 + close + 1]);
        }
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    out
}
