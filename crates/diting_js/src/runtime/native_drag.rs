//! Native V8 Drag-and-Drop synthesis (Wave L3).
//!
//! Replaces `CDP_DRAG_HELPERS` (`__diting_cdpDragV2`) in `cdp/drag_extra.rs`
//! with direct V8 C++ API calls: drag session lifecycle, `DataTransfer`
//! protected/readonly/disabled modes, operation mask negotiation, native
//! Rust base64 file/directory materialization, and drop default actions.

use std::time::Duration;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use serde_json::Value;
use v8::Local;

use super::native_interact::mark_trusted;
use super::native_mouse::{get_native_ctor, hit_target};
use super::subresource_boot::{
    call_method, el_get_attr, el_has_attr, get_bool, get_obj, get_prop, get_str_opt, s_val,
    set_prop,
};
use super::JsRuntime;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeDragKind {
    DragEnter,
    DragOver,
    Drop,
    DragCancel,
}

fn mask_to_effect_allowed(mask: u32) -> &'static str {
    let c = (mask & 1) != 0;
    let l = (mask & 2) != 0;
    let mv = (mask & 16) != 0;
    match (c, l, mv) {
        (true, true, true) => "all",
        (true, true, false) => "copyLink",
        (true, false, true) => "copyMove",
        (false, true, true) => "linkMove",
        (true, false, false) => "copy",
        (false, true, false) => "link",
        (false, false, true) => "move",
        (false, false, false) => "none",
    }
}

fn initial_drop_effect(mask: u32) -> &'static str {
    match mask_to_effect_allowed(mask) {
        "none" => "none",
        "link" => "link",
        "move" | "copyMove" | "linkMove" => "move",
        _ => "copy",
    }
}

fn is_op_allowed(mask: u32, op: &str) -> bool {
    match op {
        "copy" => (mask & 1) != 0,
        "link" => (mask & 2) != 0,
        "move" => (mask & 16) != 0,
        _ => false,
    }
}

fn normalize_mime(raw: &str) -> String {
    let l = raw.to_ascii_lowercase();
    match l.as_str() {
        "text" => "text/plain".to_string(),
        "url" => "text/uri-list".to_string(),
        _ => l,
    }
}

fn materialize_file<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    fspec: &Value,
) -> Option<Local<'s, v8::Object>> {
    let file_ctor = get_native_ctor(scope, global, "File")?;
    let part: Local<v8::Value> = if let Some(b64) = fspec.get("b64").and_then(Value::as_str) {
        let bytes = BASE64.decode(b64).unwrap_or_default();
        let len = bytes.len();
        let store = v8::ArrayBuffer::new_backing_store_from_vec(bytes).make_shared();
        let ab = v8::ArrayBuffer::with_backing_store(scope, &store);
        v8::Uint8Array::new(scope, ab, 0, len)?.into()
    } else {
        let txt = fspec
            .get("text")
            .or_else(|| fspec.get("data"))
            .and_then(Value::as_str)
            .unwrap_or("");
        s_val(scope, txt).into()
    };
    let parts = v8::Array::new(scope, 1);
    parts.set_index(scope, 0, part);
    let name = fspec.get("name").and_then(Value::as_str).unwrap_or("");
    let name_v = s_val(scope, name);
    let opts = v8::Object::new(scope);
    let mime = fspec
        .get("mimeType")
        .or_else(|| fspec.get("type"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let mv = s_val(scope, mime);
    set_prop(scope, opts, "type", mv.into());
    if let Some(lm) = fspec
        .get("lastModified")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
    {
        let lmv = v8::Number::new(scope, lm);
        set_prop(scope, opts, "lastModified", lmv.into());
    }
    file_ctor.new_instance(scope, &[parts.into(), name_v.into(), opts.into()])
}

fn convert_dir_spec<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    dspec: &Value,
    parent_path: &str,
    depth: usize,
) -> Local<'s, v8::Object> {
    let name = dspec.get("name").and_then(Value::as_str).unwrap_or("");
    let full_path = if parent_path.is_empty() {
        format!("/{name}")
    } else {
        format!("{parent_path}/{name}")
    };
    let children = v8::Array::new(scope, 0);
    let mut idx = 0u32;
    if depth < 32 && dspec.is_object() {
        let push_file = |scope: &mut v8::PinScope<'_, '_>, f: &Value, idx: &mut u32| {
            if let Some(file_obj) = materialize_file(scope, global, f) {
                let fname = get_str_opt(scope, file_obj, "name").unwrap_or_default();
                let entry = v8::Object::new(scope);
                let fv = v8::Boolean::new(scope, false);
                let nv = s_val(scope, &fname);
                let fpv = s_val(scope, &format!("{full_path}/{fname}"));
                set_prop(scope, entry, "isDirectory", fv.into());
                set_prop(scope, entry, "name", nv.into());
                set_prop(scope, entry, "fullPath", fpv.into());
                set_prop(scope, entry, "file", file_obj.into());
                children.set_index(scope, *idx, entry.into());
                *idx += 1;
            }
        };
        if let Some(files) = dspec.get("files").and_then(Value::as_array) {
            for f in files {
                push_file(scope, f, &mut idx);
            }
        }
        if let Some(dirs) = dspec.get("directories").and_then(Value::as_array) {
            for d in dirs {
                let sub = convert_dir_spec(scope, global, d, &full_path, depth + 1);
                children.set_index(scope, idx, sub.into());
                idx += 1;
            }
        }
        if let Some(raw_ch) = dspec.get("children").and_then(Value::as_array) {
            for ch in raw_ch {
                if ch.get("isDirectory").and_then(Value::as_bool) == Some(true) {
                    let sub = convert_dir_spec(scope, global, ch, &full_path, depth + 1);
                    children.set_index(scope, idx, sub.into());
                    idx += 1;
                } else {
                    push_file(scope, ch, &mut idx);
                }
            }
        }
    }
    let out = v8::Object::new(scope);
    let tv = v8::Boolean::new(scope, true);
    let nv = s_val(scope, name);
    let fpv = s_val(scope, &full_path);
    set_prop(scope, out, "isDirectory", tv.into());
    set_prop(scope, out, "name", nv.into());
    set_prop(scope, out, "fullPath", fpv.into());
    set_prop(scope, out, "children", children.into());
    out
}

fn build_data_transfer<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    payload: &Value,
    mode: &str,
    drop_effect: &str,
    effect_allowed: &str,
) -> Option<Local<'s, v8::Object>> {
    let dt_ctor = get_native_ctor(scope, global, "DataTransfer")?;
    let dt = dt_ctor.new_instance(scope, &[])?;
    let rw = s_val(scope, "readwrite");
    set_prop(scope, dt, "_dtMode", rw.into());
    if let Some(dt_items) = get_obj(scope, dt, "_dtItems") {
        let push_item = |scope: &mut v8::PinScope<'_, '_>, item: Local<'_, v8::Object>| {
            let _ = call_method(scope, dt_items, "push", &[item.into()]);
        };
        if let Some(items) = payload.get("items").and_then(Value::as_array) {
            for it in items {
                let Some(mt) = it
                    .get("mimeType")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let o = v8::Object::new(scope);
                let kv = s_val(scope, "string");
                let tv = s_val(scope, &normalize_mime(mt));
                let dv = s_val(scope, it.get("data").and_then(Value::as_str).unwrap_or(""));
                set_prop(scope, o, "kind", kv.into());
                set_prop(scope, o, "type", tv.into());
                set_prop(scope, o, "data", dv.into());
                push_item(scope, o);
            }
        }
        if let Some(files) = payload.get("files").and_then(Value::as_array) {
            for fspec in files {
                if !fspec.is_object() {
                    continue;
                }
                if fspec.get("isDirectory").and_then(Value::as_bool) == Some(true) {
                    let o = v8::Object::new(scope);
                    let kv = s_val(scope, "file");
                    let empty = s_val(scope, "");
                    let tv = v8::Boolean::new(scope, true);
                    let dir = convert_dir_spec(scope, global, fspec, "", 0);
                    set_prop(scope, o, "kind", kv.into());
                    set_prop(scope, o, "type", empty.into());
                    set_prop(scope, o, "isDirectory", tv.into());
                    set_prop(scope, o, "dirSpec", dir.into());
                    push_item(scope, o);
                } else if let Some(file_obj) = materialize_file(scope, global, fspec) {
                    let ftype = get_str_opt(scope, file_obj, "type").unwrap_or_default();
                    let o = v8::Object::new(scope);
                    let kv = s_val(scope, "file");
                    let tv = s_val(scope, &ftype);
                    set_prop(scope, o, "kind", kv.into());
                    set_prop(scope, o, "type", tv.into());
                    set_prop(scope, o, "file", file_obj.into());
                    push_item(scope, o);
                }
            }
        }
        if let Some(dirs) = payload.get("directories").and_then(Value::as_array) {
            for dspec in dirs {
                if !dspec.is_object() {
                    continue;
                }
                let o = v8::Object::new(scope);
                let kv = s_val(scope, "file");
                let empty = s_val(scope, "");
                let tv = v8::Boolean::new(scope, true);
                let dir = convert_dir_spec(scope, global, dspec, "", 0);
                set_prop(scope, o, "kind", kv.into());
                set_prop(scope, o, "type", empty.into());
                set_prop(scope, o, "isDirectory", tv.into());
                set_prop(scope, o, "dirSpec", dir.into());
                push_item(scope, o);
            }
        }
    }
    let ea_v = s_val(scope, effect_allowed);
    let de_v = s_val(scope, drop_effect);
    let mode_v = s_val(scope, mode);
    set_prop(scope, dt, "_effectAllowed", ea_v.into());
    set_prop(scope, dt, "_dropEffect", de_v.into());
    set_prop(scope, dt, "_dtMode", mode_v.into());
    Some(dt)
}

#[allow(clippy::too_many_arguments)]
fn make_drag_event<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ev_type: &str,
    x: f64,
    y: f64,
    modifiers: i64,
    dt: Local<'_, v8::Object>,
    cancelable: bool,
) -> Option<Local<'s, v8::Object>> {
    let ctor = get_native_ctor(scope, global, "DragEvent")?;
    let kv = s_val(scope, ev_type);
    let init = v8::Object::new(scope);
    let tv = v8::Boolean::new(scope, true);
    let cv = v8::Boolean::new(scope, cancelable);
    let xv = v8::Number::new(scope, x);
    let yv = v8::Number::new(scope, y);
    let alt_v = v8::Boolean::new(scope, modifiers & 1 != 0);
    let ctrl_v = v8::Boolean::new(scope, modifiers & 2 != 0);
    let meta_v = v8::Boolean::new(scope, modifiers & 4 != 0);
    let shift_v = v8::Boolean::new(scope, modifiers & 8 != 0);
    set_prop(scope, init, "bubbles", tv.into());
    set_prop(scope, init, "cancelable", cv.into());
    set_prop(scope, init, "composed", tv.into());
    set_prop(scope, init, "clientX", xv.into());
    set_prop(scope, init, "clientY", yv.into());
    set_prop(scope, init, "altKey", alt_v.into());
    set_prop(scope, init, "ctrlKey", ctrl_v.into());
    set_prop(scope, init, "metaKey", meta_v.into());
    set_prop(scope, init, "shiftKey", shift_v.into());
    set_prop(scope, init, "dataTransfer", dt.into());
    let ev = ctor.new_instance(scope, &[kv.into(), init.into()])?;
    Some(mark_trusted(scope, global, ev))
}

fn get_content_editable_host<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    el: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let mut cur = Some(Local::new(scope, el));
    let mut host = None;
    while let Some(c) = cur {
        let nt = get_prop(scope, c, "nodeType")
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);
        if nt != 1 {
            break;
        }
        if el_has_attr(scope, c, "contenteditable") {
            let val = el_get_attr(scope, c, "contenteditable")
                .unwrap_or_default()
                .to_ascii_lowercase();
            if val == "false" {
                return None;
            }
            if val.is_empty() || val == "true" || val == "plaintext-only" {
                host = Some(c);
            }
        }
        cur = get_obj(scope, c, "parentNode");
    }
    host
}

fn is_drop_text_control(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    let nt = get_prop(scope, el, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if nt != 1 || get_bool(scope, el, "disabled") || get_bool(scope, el, "readOnly") {
        return false;
    }
    let tag = get_str_opt(scope, el, "tagName")
        .unwrap_or_default()
        .to_ascii_uppercase();
    if tag == "TEXTAREA" {
        return true;
    }
    if tag == "INPUT" {
        let t = get_str_opt(scope, el, "type")
            .unwrap_or_else(|| "text".to_string())
            .to_ascii_lowercase();
        return matches!(
            t.as_str(),
            "text" | "search" | "url" | "tel" | "email" | "password"
        );
    }
    false
}

fn is_file_input(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    let nt = get_prop(scope, el, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if nt != 1 || get_bool(scope, el, "disabled") {
        return false;
    }
    get_str_opt(scope, el, "tagName")
        .unwrap_or_default()
        .eq_ignore_ascii_case("INPUT")
        && get_str_opt(scope, el, "type")
            .unwrap_or_default()
            .eq_ignore_ascii_case("file")
}

fn payload_has_string(payload: &Value) -> bool {
    payload
        .get("items")
        .and_then(Value::as_array)
        .is_some_and(|items| {
            items.iter().any(|it| {
                it.get("mimeType")
                    .and_then(Value::as_str)
                    .map(normalize_mime)
                    .is_some_and(|m| m == "text/plain" || m == "text/html")
            })
        })
}

fn payload_real_file_count(payload: &Value) -> usize {
    payload
        .get("files")
        .and_then(Value::as_array)
        .map(|files| {
            files
                .iter()
                .filter(|f| {
                    f.is_object() && f.get("isDirectory").and_then(Value::as_bool) != Some(true)
                })
                .count()
        })
        .unwrap_or(0)
}

fn ensure_drag_session<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    if let Some(s) = diting_webidl::global_priv_get(scope, global, b"diting#g:dragSession")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        return s;
    }
    let s = v8::Object::new(scope);
    let fv = v8::Boolean::new(scope, false);
    let nv = v8::null(scope);
    let arr = v8::Array::new(scope, 0);
    set_prop(scope, s, "active", fv.into());
    set_prop(scope, s, "currentTarget", nv.into());
    set_prop(scope, s, "views", arr.into());
    diting_webidl::global_priv_set(scope, global, b"diting#g:dragSession", s.into());
    s
}

fn push_drag_view(
    scope: &mut v8::PinScope<'_, '_>,
    sess: Local<'_, v8::Object>,
    dt: Local<'_, v8::Object>,
) {
    let Some(views) = get_obj(scope, sess, "views") else {
        return;
    };
    let _ = call_method(scope, views, "push", &[dt.into()]);
    loop {
        let len = get_prop(scope, views, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        if len <= 64 {
            break;
        }
        if let Some(old) = call_method(scope, views, "shift", &[])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let dis = s_val(scope, "disabled");
            set_prop(scope, old, "_dtMode", dis.into());
        } else {
            break;
        }
    }
}

fn disable_drag_session(scope: &mut v8::PinScope<'_, '_>, sess: Local<'_, v8::Object>) {
    if let Some(views) = get_obj(scope, sess, "views") {
        let len = get_prop(scope, views, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        let dis = s_val(scope, "disabled");
        for i in 0..len {
            if let Some(v) = views
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                set_prop(scope, v, "_dtMode", dis.into());
            }
        }
    }
    let fv = v8::Boolean::new(scope, false);
    let nv = v8::null(scope);
    let arr = v8::Array::new(scope, 0);
    set_prop(scope, sess, "active", fv.into());
    set_prop(scope, sess, "currentTarget", nv.into());
    set_prop(scope, sess, "views", arr.into());
}

fn make_drop_input_ev<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ev_type: &str,
    plain_text: &str,
    has_html: bool,
    cancelable: bool,
) -> Option<Local<'s, v8::Object>> {
    v8::tc_scope!(let tc, scope);
    let built = get_native_ctor(tc, global, "InputEvent").and_then(|ctor| {
        let kv = s_val(tc, ev_type);
        let init = v8::Object::new(tc);
        let tv = v8::Boolean::new(tc, true);
        let cv = v8::Boolean::new(tc, cancelable);
        let it_v = s_val(tc, "insertFromDrop");
        let data_v: Local<v8::Value> = if has_html {
            v8::null(tc).into()
        } else {
            s_val(tc, plain_text).into()
        };
        set_prop(tc, init, "bubbles", tv.into());
        set_prop(tc, init, "cancelable", cv.into());
        set_prop(tc, init, "composed", tv.into());
        set_prop(tc, init, "inputType", it_v.into());
        set_prop(tc, init, "data", data_v);
        ctor.new_instance(tc, &[kv.into(), init.into()])
    });
    if tc.has_caught() {
        tc.reset();
    }
    let ev = built.or_else(|| {
        let ctor = get_native_ctor(tc, global, "Event")?;
        let kv = s_val(tc, ev_type);
        let init = v8::Object::new(tc);
        let tv = v8::Boolean::new(tc, true);
        let cv = v8::Boolean::new(tc, cancelable);
        set_prop(tc, init, "bubbles", tv.into());
        set_prop(tc, init, "cancelable", cv.into());
        set_prop(tc, init, "composed", tv.into());
        ctor.new_instance(tc, &[kv.into(), init.into()])
    })?;
    let ev = mark_trusted(tc, global, ev);
    Some(Local::new(tc, ev))
}

fn run_content_editable_drop(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    host: Local<'_, v8::Object>,
    plain_text: &str,
    html_text: &str,
) {
    let has_html = !html_text.is_empty();
    if let Some(bi) = make_drop_input_ev(scope, global, "beforeinput", plain_text, has_html, true) {
        if !call_method(scope, host, "dispatchEvent", &[bi.into()])
            .is_none_or(|v| v.boolean_value(scope))
        {
            return;
        }
    }
    let sel = call_method(scope, global, "getSelection", &[])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let range = sel
        .filter(|s| {
            get_prop(scope, *s, "rangeCount")
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0)
                > 0
        })
        .and_then(|s| {
            let zv = v8::Integer::new(scope, 0);
            call_method(scope, s, "getRangeAt", &[zv.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        })
        .or_else(|| {
            let r = call_method(scope, doc, "createRange", &[])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
            let _ = call_method(scope, r, "selectNodeContents", &[host.into()]);
            let fv = v8::Boolean::new(scope, false);
            let _ = call_method(scope, r, "collapse", &[fv.into()]);
            Some(r)
        });
    let Some(range) = range else {
        return;
    };

    if has_html {
        let _ = call_method(scope, range, "deleteContents", &[]);
        let dv = s_val(scope, "div");
        if let Some(holder) = call_method(scope, doc, "createElement", &[dv.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let hv = s_val(scope, html_text);
            set_prop(scope, holder, "innerHTML", hv.into());
            let mut nodes = Vec::new();
            while let Some(fc) = get_obj(scope, holder, "firstChild") {
                if let Some(rem) = call_method(scope, holder, "removeChild", &[fc.into()])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    nodes.push(rem);
                } else {
                    break;
                }
            }
            let last_node = nodes.last().copied();
            if !nodes.is_empty() {
                if let Some(frag) = call_method(scope, doc, "createDocumentFragment", &[])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    for n in &nodes {
                        let _ = call_method(scope, frag, "appendChild", &[(*n).into()]);
                    }
                    let _ = call_method(scope, range, "insertNode", &[frag.into()]);
                }
            }
            if let (Some(sel), Some(ln)) = (sel, last_node) {
                if let Some(parent) = get_obj(scope, ln, "parentNode") {
                    if let Some(cn) = get_obj(scope, parent, "childNodes") {
                        let len = get_prop(scope, cn, "length")
                            .and_then(|v| v.uint32_value(scope))
                            .unwrap_or(0);
                        let mut found_idx = len;
                        for i in 0..len {
                            if cn
                                .get_index(scope, i)
                                .is_some_and(|c| c.same_value(ln.into()))
                            {
                                found_idx = i + 1;
                                break;
                            }
                        }
                        if let Some(nr) = call_method(scope, doc, "createRange", &[])
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        {
                            let iv = v8::Integer::new(scope, found_idx as i32);
                            let _ = call_method(scope, nr, "setStart", &[parent.into(), iv.into()]);
                            let tv = v8::Boolean::new(scope, true);
                            let _ = call_method(scope, nr, "collapse", &[tv.into()]);
                            let _ = call_method(scope, sel, "removeAllRanges", &[]);
                            let _ = call_method(scope, sel, "addRange", &[nr.into()]);
                        }
                    }
                }
            }
        }
    } else {
        let sc = get_obj(scope, range, "startContainer");
        let ec = get_obj(scope, range, "endContainer");
        let same_text = match (sc, ec) {
            (Some(s), Some(e)) => {
                s.same_value(e.into())
                    && get_prop(scope, s, "nodeType")
                        .and_then(|v| v.int32_value(scope))
                        .unwrap_or(0)
                        == 3
            }
            _ => false,
        };
        if same_text {
            let tn = sc.unwrap();
            let so = get_prop(scope, range, "startOffset")
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0)
                .max(0) as usize;
            let eo = get_prop(scope, range, "endOffset")
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(so as i32)
                .max(0) as usize;
            let cur_s = get_str_opt(scope, tn, "data").unwrap_or_default();
            let cur_u16: Vec<u16> = cur_s.encode_utf16().collect();
            let ins_u16: Vec<u16> = plain_text.encode_utf16().collect();
            let mut next_u16 = Vec::with_capacity(cur_u16.len() + ins_u16.len());
            next_u16.extend_from_slice(&cur_u16[..so.min(cur_u16.len())]);
            next_u16.extend_from_slice(&ins_u16);
            if eo < cur_u16.len() {
                next_u16.extend_from_slice(&cur_u16[eo..]);
            }
            let next_str = String::from_utf16_lossy(&next_u16);
            let nv = s_val(scope, &next_str);
            set_prop(scope, tn, "data", nv.into());
            let caret = so + ins_u16.len();
            if let Some(sel) = sel {
                if let Some(r1) = call_method(scope, doc, "createRange", &[])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let cv = v8::Integer::new(scope, caret as i32);
                    let _ = call_method(scope, r1, "setStart", &[tn.into(), cv.into()]);
                    let tv = v8::Boolean::new(scope, true);
                    let _ = call_method(scope, r1, "collapse", &[tv.into()]);
                    let _ = call_method(scope, sel, "removeAllRanges", &[]);
                    let _ = call_method(scope, sel, "addRange", &[r1.into()]);
                }
            }
        } else {
            let _ = call_method(scope, range, "deleteContents", &[]);
            let pv = s_val(scope, plain_text);
            if let Some(new_tn) = call_method(scope, doc, "createTextNode", &[pv.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let _ = call_method(scope, range, "insertNode", &[new_tn.into()]);
                if let Some(sel) = sel {
                    if let Some(r2) = call_method(scope, doc, "createRange", &[])
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let len = plain_text.encode_utf16().count() as i32;
                        let lv = v8::Integer::new(scope, len);
                        let _ = call_method(scope, r2, "setStart", &[new_tn.into(), lv.into()]);
                        let tv = v8::Boolean::new(scope, true);
                        let _ = call_method(scope, r2, "collapse", &[tv.into()]);
                        let _ = call_method(scope, sel, "removeAllRanges", &[]);
                        let _ = call_method(scope, sel, "addRange", &[r2.into()]);
                    }
                }
            }
        }
    }

    if let Some(inp) = make_drop_input_ev(scope, global, "input", plain_text, has_html, false) {
        let _ = call_method(scope, host, "dispatchEvent", &[inp.into()]);
    }
}

impl JsRuntime {
    pub fn dispatch_drag_event_native(
        &mut self,
        kind: NativeDragKind,
        x: f64,
        y: f64,
        modifiers: i64,
        payload: &Value,
        timeout: Duration,
    ) -> Result<(), String> {
        self.heal_before_entry();
        let token = self.arm_watchdog(timeout);
        self.runtime.with_active_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let global = tc.get_current_context().global(tc);
            let Some(doc) = get_obj(tc, global, "document") else {
                return;
            };
            let sess = ensure_drag_session(tc, global);
            let mask = payload
                .get("dragOperationsMask")
                .and_then(Value::as_u64)
                .unwrap_or(1) as u32;
            let ea = mask_to_effect_allowed(mask);
            let init_de = initial_drop_effect(mask);

            if kind == NativeDragKind::DragCancel {
                if get_bool(tc, sess, "active") {
                    if let Some(leave_t) = get_obj(tc, sess, "currentTarget") {
                        if let Some(dt) =
                            build_data_transfer(tc, global, payload, "protected", "none", ea)
                        {
                            push_drag_view(tc, sess, dt);
                            if let Some(ev) =
                                make_drag_event(tc, global, "dragleave", x, y, modifiers, dt, false)
                            {
                                let _ = call_method(tc, leave_t, "dispatchEvent", &[ev.into()]);
                            }
                        }
                    }
                    disable_drag_session(tc, sess);
                }
                return;
            }

            let hit = hit_target(tc, global, x, y);
            let target = hit
                .map(|(e, _, _)| e)
                .or_else(|| get_obj(tc, doc, "body"))
                .or_else(|| get_obj(tc, doc, "documentElement"));
            let Some(target) = target else {
                return;
            };
            let (ex, ey) = hit.map(|(_, hx, hy)| (hx, hy)).unwrap_or((x, y));

            match kind {
                NativeDragKind::DragEnter => {
                    if get_bool(tc, sess, "active") {
                        disable_drag_session(tc, sess);
                    }
                    let tv = v8::Boolean::new(tc, true);
                    let arr = v8::Array::new(tc, 0);
                    set_prop(tc, sess, "active", tv.into());
                    set_prop(tc, sess, "currentTarget", target.into());
                    set_prop(tc, sess, "views", arr.into());
                    if let Some(dt) =
                        build_data_transfer(tc, global, payload, "protected", init_de, ea)
                    {
                        push_drag_view(tc, sess, dt);
                        if let Some(ev) =
                            make_drag_event(tc, global, "dragenter", ex, ey, modifiers, dt, true)
                        {
                            let _ = call_method(tc, target, "dispatchEvent", &[ev.into()]);
                        }
                    }
                }
                NativeDragKind::DragOver => {
                    if !get_bool(tc, sess, "active") {
                        return;
                    }
                    set_prop(tc, sess, "currentTarget", target.into());
                    if let Some(dt) =
                        build_data_transfer(tc, global, payload, "protected", init_de, ea)
                    {
                        push_drag_view(tc, sess, dt);
                        if let Some(ev) =
                            make_drag_event(tc, global, "dragover", ex, ey, modifiers, dt, true)
                        {
                            let _ = call_method(tc, target, "dispatchEvent", &[ev.into()]);
                        }
                    }
                }
                NativeDragKind::Drop => {
                    if !get_bool(tc, sess, "active") {
                        return;
                    }
                    set_prop(tc, sess, "currentTarget", target.into());
                    let Some(neg_dt) =
                        build_data_transfer(tc, global, payload, "protected", init_de, ea)
                    else {
                        disable_drag_session(tc, sess);
                        return;
                    };
                    push_drag_view(tc, sess, neg_dt);
                    let Some(neg_ev) =
                        make_drag_event(tc, global, "dragover", ex, ey, modifiers, neg_dt, true)
                    else {
                        disable_drag_session(tc, sess);
                        return;
                    };
                    let _ = call_method(tc, target, "dispatchEvent", &[neg_ev.into()]);

                    let mut accepted = false;
                    let mut final_de = "none".to_string();
                    if get_bool(tc, neg_ev, "defaultPrevented") {
                        let de = get_str_opt(tc, neg_dt, "dropEffect").unwrap_or_default();
                        if is_op_allowed(mask, &de) {
                            accepted = true;
                            final_de = de;
                        }
                    } else if is_file_input(tc, target) {
                        let fc = payload_real_file_count(payload);
                        if fc > 0
                            && (fc == 1 || get_bool(tc, target, "multiple"))
                            && is_op_allowed(mask, "copy")
                        {
                            accepted = true;
                            final_de = "copy".to_string();
                        }
                    } else if is_drop_text_control(tc, target) {
                        if payload_has_string(payload) && is_op_allowed(mask, "copy") {
                            accepted = true;
                            final_de = "copy".to_string();
                        }
                    } else if get_content_editable_host(tc, target).is_some()
                        && payload_has_string(payload)
                        && is_op_allowed(mask, "copy")
                    {
                        accepted = true;
                        final_de = "copy".to_string();
                    }

                    if !accepted {
                        disable_drag_session(tc, sess);
                        return;
                    }

                    if let Some(drop_dt) =
                        build_data_transfer(tc, global, payload, "readonly", &final_de, ea)
                    {
                        push_drag_view(tc, sess, drop_dt);
                        if let Some(drop_ev) =
                            make_drag_event(tc, global, "drop", ex, ey, modifiers, drop_dt, true)
                        {
                            let _ = call_method(tc, target, "dispatchEvent", &[drop_ev.into()]);
                            if !get_bool(tc, drop_ev, "defaultPrevented") {
                                if is_file_input(tc, target) {
                                    if let Some(dropped_files) = get_obj(tc, drop_dt, "files") {
                                        let len = get_prop(tc, dropped_files, "length")
                                            .and_then(|v| v.uint32_value(tc))
                                            .unwrap_or(0);
                                        if len > 0 && (len == 1 || get_bool(tc, target, "multiple"))
                                        {
                                            set_prop(tc, target, "files", dropped_files.into());
                                            if let Some(ev_ctor) =
                                                get_native_ctor(tc, global, "Event")
                                            {
                                                for (k, comp) in
                                                    [("input", true), ("change", false)]
                                                {
                                                    let kv = s_val(tc, k);
                                                    let init = v8::Object::new(tc);
                                                    let tv = v8::Boolean::new(tc, true);
                                                    set_prop(tc, init, "bubbles", tv.into());
                                                    if comp {
                                                        set_prop(tc, init, "composed", tv.into());
                                                    }
                                                    if let Some(e) = ev_ctor
                                                        .new_instance(tc, &[kv.into(), init.into()])
                                                    {
                                                        let e = mark_trusted(tc, global, e);
                                                        let _ = call_method(
                                                            tc,
                                                            target,
                                                            "dispatchEvent",
                                                            &[e.into()],
                                                        );
                                                    }
                                                }
                                            }
                                        }
                                    }
                                } else if is_drop_text_control(tc, target) {
                                    let tp = s_val(tc, "text/plain");
                                    let txt = call_method(tc, drop_dt, "getData", &[tp.into()])
                                        .and_then(|v| v.to_string(tc))
                                        .map(|s| s.to_rust_string_lossy(tc))
                                        .unwrap_or_default();
                                    let cur_s =
                                        get_str_opt(tc, target, "value").unwrap_or_default();
                                    let cur_u16: Vec<u16> = cur_s.encode_utf16().collect();
                                    let ss = get_prop(tc, target, "selectionStart")
                                        .and_then(|v| v.int32_value(tc))
                                        .map(|n| (n.max(0) as usize).min(cur_u16.len()))
                                        .unwrap_or(cur_u16.len());
                                    let se = get_prop(tc, target, "selectionEnd")
                                        .and_then(|v| v.int32_value(tc))
                                        .map(|n| (n.max(0) as usize).min(cur_u16.len()))
                                        .unwrap_or(ss)
                                        .max(ss);
                                    let ins_u16: Vec<u16> = txt.encode_utf16().collect();
                                    let mut next_u16 =
                                        Vec::with_capacity(cur_u16.len() + ins_u16.len());
                                    next_u16.extend_from_slice(&cur_u16[..ss]);
                                    next_u16.extend_from_slice(&ins_u16);
                                    next_u16.extend_from_slice(&cur_u16[se..]);
                                    let next = String::from_utf16_lossy(&next_u16);
                                    super::native_keyboard::set_control_val_native(
                                        tc, global, target, &next,
                                    );
                                    let pos = v8::Integer::new(tc, (ss + ins_u16.len()) as i32);
                                    let _ = call_method(
                                        tc,
                                        target,
                                        "setSelectionRange",
                                        &[pos.into(), pos.into()],
                                    );
                                    if let Some(ev_ctor) = get_native_ctor(tc, global, "Event") {
                                        let kv = s_val(tc, "input");
                                        let init = v8::Object::new(tc);
                                        let tv = v8::Boolean::new(tc, true);
                                        set_prop(tc, init, "bubbles", tv.into());
                                        set_prop(tc, init, "composed", tv.into());
                                        if let Some(ie) =
                                            ev_ctor.new_instance(tc, &[kv.into(), init.into()])
                                        {
                                            let ie = mark_trusted(tc, global, ie);
                                            let _ = call_method(
                                                tc,
                                                target,
                                                "dispatchEvent",
                                                &[ie.into()],
                                            );
                                        }
                                    }
                                } else if let Some(ce_host) = get_content_editable_host(tc, target)
                                {
                                    let tp = s_val(tc, "text/plain");
                                    let th = s_val(tc, "text/html");
                                    let plain2 = call_method(tc, drop_dt, "getData", &[tp.into()])
                                        .and_then(|v| v.to_string(tc))
                                        .map(|s| s.to_rust_string_lossy(tc))
                                        .unwrap_or_default();
                                    let html2 = call_method(tc, drop_dt, "getData", &[th.into()])
                                        .and_then(|v| v.to_string(tc))
                                        .map(|s| s.to_rust_string_lossy(tc))
                                        .unwrap_or_default();
                                    run_content_editable_drop(
                                        tc, global, doc, ce_host, &plain2, &html2,
                                    );
                                }
                            }
                        }
                    }
                    disable_drag_session(tc, sess);
                }
                NativeDragKind::DragCancel => {}
            }
            if tc.has_caught() {
                tc.reset();
            }
        });
        let fired = self.disarm_watchdog(token);
        if fired {
            return Err("drag event timed out".to_string());
        }
        Ok(())
    }
}
