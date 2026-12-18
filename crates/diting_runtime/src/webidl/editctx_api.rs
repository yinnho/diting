//! Native WebIDL `EditContext` & `TextFormatUpdateEvent` (Phase C3a).
//! Replaces `platform/editcontext.impl.js`.

use super::convert::{dom_string, fail, illegal_invocation, throw_dom_exception, unsigned_long};
use super::finalize::{get_proto, obj_helpers};
use super::finalize_window::{
    alloc_patch_slot, define_accessor, make_native_fn, new_weak_map, read_patch_slot, wm_get,
    wm_set, RawCb,
};
use super::v8_util::{as_arr, as_fn, as_obj, as_str, idx_i32, idx_obj, idx_u32, istr, webidl_cb};
use super::value_families::{
    build_sub_iface, call_method, define_method_on, is_instance_of_global, parse_optional_dict,
    reflect_construct, require_args, require_new, seal_iface,
};
use v8::{Local, Name};

pub(crate) fn editctx_external_refs() -> [RawCb; 14] {
    [
        cb_editctx_ctor,
        cb_editctx_field_get,
        cb_editctx_handler_get,
        cb_editctx_handler_set,
        cb_editctx_attached,
        cb_editctx_char_bounds,
        cb_editctx_update_char_bounds,
        cb_editctx_update_bounds_rect,
        cb_editctx_update_selection,
        cb_editctx_update_text,
        cb_html_editctx_get,
        cb_html_editctx_set,
        cb_tfue_ctor,
        cb_tfue_get_formats,
    ]
}

fn wm_delete(scope: &mut v8::PinScope<'_, '_>, wm: Local<v8::Object>, key: Local<v8::Value>) {
    let _ = call_method(scope, wm, "delete", &[key]);
}

// ---------------------------------------------------------------------------
// EditContext + HTMLElement.prototype.editContext + TextFormatUpdateEvent
// ---------------------------------------------------------------------------

const EDITCTX_FIELDS: &[&str] = &[
    "text",
    "selectionStart",
    "selectionEnd",
    "characterBoundsRangeStart",
];
const EDITCTX_HANDLERS: &[&str] = &[
    "textupdate",
    "textformatupdate",
    "characterboundsupdate",
    "compositionstart",
    "compositionend",
];

fn copy_dom_rect<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    rect: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let dk = istr(scope, b"DOMRect");
    let dr = as_obj(global.get(scope, dk.into())?)?;
    call_method(scope, dr, "fromRect", &[rect])
}

webidl_cb!(fn cb_editctx_ctor(scope, args, mut rv) {
    const PRE: &str = "Failed to construct 'EditContext'";
    if !require_new(scope, &args, PRE) {
        return;
    }
    let Some(wm) = read_patch_slot(scope, args.data()).and_then(as_obj) else {
        return;
    };
    let Some(opt) = parse_optional_dict(scope, args.get(0), "EditContextInit", PRE) else {
        return;
    };

    let mut sel_end: u32 = 0;
    let mut sel_start: u32 = 0;
    let mut text = String::new();
    if let Some(o) = opt {
        let k_end = istr(scope, b"selectionEnd");
        let Some(v_end) = o.get(scope, k_end.into()) else {
            return;
        };
        if !v_end.is_undefined() {
            let p =
                format!("{PRE}: Failed to read the 'selectionEnd' property from 'EditContextInit'");
            let Some(n) = unsigned_long(scope, v_end, &p) else {
                return;
            };
            sel_end = n as u32;
        }
        let k_start = istr(scope, b"selectionStart");
        let Some(v_start) = o.get(scope, k_start.into()) else {
            return;
        };
        if !v_start.is_undefined() {
            let p = format!(
                "{PRE}: Failed to read the 'selectionStart' property from 'EditContextInit'"
            );
            let Some(n) = unsigned_long(scope, v_start, &p) else {
                return;
            };
            sel_start = n as u32;
        }
        let k_txt = istr(scope, b"text");
        let Some(v_txt) = o.get(scope, k_txt.into()) else {
            return;
        };
        if !v_txt.is_undefined() {
            let p = format!("{PRE}: Failed to read the 'text' property from 'EditContextInit'");
            let Some(s) = dom_string(scope, v_txt, &p) else {
                return;
            };
            text = s;
        }
    }

    let global = scope.get_current_context().global(scope);
    let Some(self_v) = reflect_construct(scope, global, "EventTarget", &[], args.new_target())
    else {
        return;
    };
    let text_v = v8::String::new(scope, &text).unwrap();
    let max_len = text_v.length() as u32;
    let clamped_start = sel_start.min(max_len);
    let clamped_end = sel_end.min(max_len);

    let st = v8::Object::new(scope);
    let handlers = v8::Array::new(scope, 5);
    for i in 0..5 {
        handlers.set_index(scope, i, v8::null(scope).into());
    }
    let pairs: [(&str, Local<v8::Value>); 6] = [
        ("text", text_v.into()),
        (
            "selectionStart",
            v8::Integer::new_from_unsigned(scope, clamped_start).into(),
        ),
        (
            "selectionEnd",
            v8::Integer::new_from_unsigned(scope, clamped_end).into(),
        ),
        (
            "characterBoundsRangeStart",
            v8::Integer::new(scope, 0).into(),
        ),
        ("bounds", v8::Array::new(scope, 0).into()),
        ("h", handlers.into()),
    ];
    for (k, v) in pairs {
        let ks = v8::String::new(scope, k).unwrap();
        let _ = st.set(scope, ks.into(), v);
    }
    wm_set(scope, wm, self_v, st.into());
    rv.set(self_v);
});

webidl_cb!(fn cb_editctx_field_get(scope, args, mut rv) {
    let Some(data) = read_patch_slot(scope, args.data()).and_then(as_arr) else {
        illegal_invocation(scope);
        return;
    };
    let Some(wm) = idx_obj(scope, data, 0) else {
        illegal_invocation(scope);
        return;
    };
    let idx = idx_u32(scope, data, 1).unwrap_or(0) as usize;
    let Some(&name) = EDITCTX_FIELDS.get(idx) else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = wm_get(scope, wm, args.this().into()).and_then(as_obj) else {
        illegal_invocation(scope);
        return;
    };
    let k = v8::String::new(scope, name).unwrap();
    if let Some(v) = st.get(scope, k.into()) {
        rv.set(v);
    }
});

webidl_cb!(fn cb_editctx_handler_get(scope, args, mut rv) {
    let Some(data) = read_patch_slot(scope, args.data()).and_then(as_arr) else {
        illegal_invocation(scope);
        return;
    };
    let Some(wm) = idx_obj(scope, data, 0) else {
        illegal_invocation(scope);
        return;
    };
    let idx = idx_u32(scope, data, 1).unwrap_or(0);
    let Some(st) = wm_get(scope, wm, args.this().into()).and_then(as_obj) else {
        illegal_invocation(scope);
        return;
    };
    let kh = istr(scope, b"h");
    if let Some(val) = st
        .get(scope, kh.into())
        .and_then(as_arr)
        .and_then(|a| a.get_index(scope, idx))
    {
        rv.set(val);
    }
});

webidl_cb!(fn cb_editctx_handler_set(scope, args) {
    let Some(data) = read_patch_slot(scope, args.data()).and_then(as_arr) else {
        illegal_invocation(scope);
        return;
    };
    let Some(wm) = idx_obj(scope, data, 0) else {
        illegal_invocation(scope);
        return;
    };
    let idx = idx_u32(scope, data, 1).unwrap_or(0);
    let Some(st) = wm_get(scope, wm, args.this().into()).and_then(as_obj) else {
        illegal_invocation(scope);
        return;
    };
    let kh = istr(scope, b"h");
    if let Some(arr) = st.get(scope, kh.into()).and_then(as_arr) {
        let v = args.get(0);
        let next: Local<v8::Value> = if v.is_function() {
            v
        } else {
            v8::null(scope).into()
        };
        arr.set_index(scope, idx, next);
    }
});

webidl_cb!(fn cb_editctx_attached(scope, args, mut rv) {
    let Some(data) = read_patch_slot(scope, args.data()).and_then(as_arr) else {
        illegal_invocation(scope);
        return;
    };
    let (Some(wm), Some(owner_wm)) = (idx_obj(scope, data, 0), idx_obj(scope, data, 1)) else {
        illegal_invocation(scope);
        return;
    };
    let this_v: Local<v8::Value> = args.this().into();
    if wm_get(scope, wm, this_v).and_then(as_obj).is_none() {
        illegal_invocation(scope);
        return;
    }
    let out = v8::Array::new(scope, 0);
    if let Some(el) = wm_get(scope, owner_wm, this_v) {
        if !el.is_undefined() {
            out.set_index(scope, 0, el);
        }
    }
    rv.set(out.into());
});

webidl_cb!(fn cb_editctx_char_bounds(scope, args, mut rv) {
    let Some(wm) = read_patch_slot(scope, args.data()).and_then(as_obj) else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = wm_get(scope, wm, args.this().into()).and_then(as_obj) else {
        illegal_invocation(scope);
        return;
    };
    let global = scope.get_current_context().global(scope);
    let bk = istr(scope, b"bounds");
    let out = v8::Array::new(scope, 0);
    if let Some(arr) = st.get(scope, bk.into()).and_then(as_arr) {
        for i in 0..arr.length() {
            if let Some(r) = arr.get_index(scope, i) {
                if let Some(c) = copy_dom_rect(scope, global, r) {
                    out.set_index(scope, i, c);
                }
            }
        }
    }
    rv.set(out.into());
});

webidl_cb!(fn cb_editctx_update_char_bounds(scope, args) {
    let Some(wm) = read_patch_slot(scope, args.data()).and_then(as_obj) else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = wm_get(scope, wm, args.this().into()).and_then(as_obj) else {
        illegal_invocation(scope);
        return;
    };
    const PRE: &str = "Failed to execute 'updateCharacterBounds' on 'EditContext'";
    if !require_args(scope, args.length(), 2, PRE) {
        return;
    }
    let Some(start) = unsigned_long(scope, args.get(0), PRE) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let Some(list) = super::blob_form_d1e::collect_iterable(scope, args.get(1)) else {
        return;
    };
    let copied = v8::Array::new(scope, list.len() as i32);
    for (i, r) in list.into_iter().enumerate() {
        if !is_instance_of_global(scope, global, r, "DOMRect") {
            fail(scope, "Failed to convert value to 'DOMRect'.", Some(PRE));
            return;
        }
        if let Some(c) = copy_dom_rect(scope, global, r) {
            copied.set_index(scope, i as u32, c);
        }
    }
    let rk = istr(scope, b"characterBoundsRangeStart");
    let bk = istr(scope, b"bounds");
    let _ = st.set(scope, rk.into(), v8::Number::new(scope, start).into());
    let _ = st.set(scope, bk.into(), copied.into());
});

webidl_cb!(fn cb_editctx_update_bounds_rect(scope, args) {
    let Some(data) = read_patch_slot(scope, args.data()).and_then(as_arr) else {
        illegal_invocation(scope);
        return;
    };
    let Some(wm) = idx_obj(scope, data, 0) else {
        illegal_invocation(scope);
        return;
    };
    let method = if idx_i32(scope, data, 1).unwrap_or(0) == 0 {
        "updateControlBounds"
    } else {
        "updateSelectionBounds"
    };
    if wm_get(scope, wm, args.this().into())
        .and_then(as_obj)
        .is_none()
    {
        illegal_invocation(scope);
        return;
    }
    let pre = format!("Failed to execute '{method}' on 'EditContext'");
    if !require_args(scope, args.length(), 1, &pre) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    if !is_instance_of_global(scope, global, args.get(0), "DOMRect") {
        fail(scope, "parameter 1 is not of type 'DOMRect'.", Some(&pre));
    }
});

webidl_cb!(fn cb_editctx_update_selection(scope, args) {
    let Some(wm) = read_patch_slot(scope, args.data()).and_then(as_obj) else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = wm_get(scope, wm, args.this().into()).and_then(as_obj) else {
        illegal_invocation(scope);
        return;
    };
    const PRE: &str = "Failed to execute 'updateSelection' on 'EditContext'";
    if !require_args(scope, args.length(), 2, PRE) {
        return;
    }
    let Some(a) = unsigned_long(scope, args.get(0), PRE) else {
        return;
    };
    let Some(b) = unsigned_long(scope, args.get(1), PRE) else {
        return;
    };
    let tk = istr(scope, b"text");
    let max_len = st
        .get(scope, tk.into())
        .and_then(as_str)
        .map(|s| s.length() as u32)
        .unwrap_or(0);
    let sk = istr(scope, b"selectionStart");
    let ek = istr(scope, b"selectionEnd");
    let _ = st.set(
        scope,
        sk.into(),
        v8::Integer::new_from_unsigned(scope, (a as u32).min(max_len)).into(),
    );
    let _ = st.set(
        scope,
        ek.into(),
        v8::Integer::new_from_unsigned(scope, (b as u32).min(max_len)).into(),
    );
});

webidl_cb!(fn cb_editctx_update_text(scope, args) {
    let Some(wm) = read_patch_slot(scope, args.data()).and_then(as_obj) else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = wm_get(scope, wm, args.this().into()).and_then(as_obj) else {
        illegal_invocation(scope);
        return;
    };
    const PRE: &str = "Failed to execute 'updateText' on 'EditContext'";
    if !require_args(scope, args.length(), 3, PRE) {
        return;
    }
    let Some(a) = unsigned_long(scope, args.get(0), PRE) else {
        return;
    };
    let Some(b) = unsigned_long(scope, args.get(1), PRE) else {
        return;
    };
    let Some(ins) = dom_string(scope, args.get(2), PRE) else {
        return;
    };
    let tk = istr(scope, b"text");
    let cur = st
        .get(scope, tk.into())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let mut u16_cur: Vec<u16> = cur.encode_utf16().collect();
    let n = u16_cur.len();
    let ca = (a as usize).min(n);
    let cb = (b as usize).min(n);
    let (lo, hi) = (ca.min(cb), ca.max(cb));
    let ins_u16: Vec<u16> = ins.encode_utf16().collect();
    u16_cur.splice(lo..hi, ins_u16);
    if let Some(next_v) = v8::String::new_from_two_byte(scope, &u16_cur, v8::NewStringType::Normal)
    {
        let _ = st.set(scope, tk.into(), next_v.into());
    }
});

fn is_allowed_editctx_tag(name: &str) -> bool {
    matches!(
        name,
        "article"
            | "aside"
            | "blockquote"
            | "body"
            | "canvas"
            | "div"
            | "footer"
            | "header"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "main"
            | "nav"
            | "p"
            | "section"
            | "span"
    )
}

webidl_cb!(fn cb_html_editctx_get(scope, args, mut rv) {
    let Some(edit_of) = read_patch_slot(scope, args.data()).and_then(as_obj) else {
        rv.set(v8::null(scope).into());
        return;
    };
    let val = wm_get(scope, edit_of, args.this().into())
        .filter(|v| !v.is_undefined())
        .unwrap_or_else(|| v8::null(scope).into());
    rv.set(val);
});

webidl_cb!(fn cb_html_editctx_set(scope, args) {
    let Some(data) = read_patch_slot(scope, args.data()).and_then(as_arr) else {
        return;
    };
    let (Some(wm), Some(owner_wm), Some(edit_of)) = (
        idx_obj(scope, data, 0),
        idx_obj(scope, data, 1),
        idx_obj(scope, data, 2),
    ) else {
        return;
    };
    const PRE: &str = "Failed to set the 'editContext' property on 'HTMLElement'";
    let v = args.get(0);
    let next = if v.is_null_or_undefined() {
        None
    } else if v.is_object()
        && !v.is_function()
        && wm_get(scope, wm, v).is_some_and(|x| !x.is_undefined())
    {
        Some(v)
    } else {
        fail(
            scope,
            "Failed to convert value to 'EditContext'.",
            Some(PRE),
        );
        return;
    };
    let this = args.this();
    let this_v: Local<v8::Value> = this.into();
    if let Some(ec) = next {
        let lk = istr(scope, b"localName");
        let nk = istr(scope, b"namespaceURI");
        let lname = this
            .get(scope, lk.into())
            .filter(|x| !x.is_null_or_undefined())
            .map(|x| x.to_rust_string_lossy(scope).to_ascii_lowercase())
            .unwrap_or_default();
        let ns = this
            .get(scope, nk.into())
            .map(|x| x.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let supported = (is_allowed_editctx_tag(&lname) && ns == "http://www.w3.org/1999/xhtml")
            || lname.contains('-');
        if !supported {
            throw_dom_exception(
                scope,
                &format!("{PRE}: This element does not support EditContext"),
                "NotSupportedError",
            );
            return;
        }
        if let Some(cur) = wm_get(scope, owner_wm, ec) {
            if !cur.is_undefined() && !cur.strict_equals(this_v) {
                throw_dom_exception(
                    scope,
                    &format!(
                        "{PRE}: An EditContext can be only be associated with a single element"
                    ),
                    "NotSupportedError",
                );
                return;
            }
        }
    }
    if let Some(old) = wm_get(scope, edit_of, this_v) {
        if !old.is_undefined() {
            wm_delete(scope, owner_wm, old);
        }
    }
    match next {
        None => wm_delete(scope, edit_of, this_v),
        Some(ec) => {
            wm_set(scope, edit_of, this_v, ec);
            wm_set(scope, owner_wm, ec, this_v);
        }
    }
});

webidl_cb!(fn cb_tfue_ctor(scope, args, mut rv) {
    const PRE: &str = "Failed to construct 'TextFormatUpdateEvent'";
    if !require_new(scope, &args, PRE) || !require_args(scope, args.length(), 1, PRE) {
        return;
    }
    let Some(wm) = read_patch_slot(scope, args.data()).and_then(as_obj) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let init = args.get(1);
    let Some(ev) = reflect_construct(
        scope,
        global,
        "Event",
        &[args.get(0), init],
        args.new_target(),
    ) else {
        return;
    };
    let formats = v8::Array::new(scope, 0);
    if let Some(o) = as_obj(init) {
        let tk = istr(scope, b"textFormats");
        let Some(raw) = o.get(scope, tk.into()) else {
            return;
        };
        if !raw.is_undefined() {
            let Some(list) = super::blob_form_d1e::collect_iterable(scope, raw) else {
                return;
            };
            let ik = istr(scope, b"__diting_isTextFormat");
            let is_tf = global.get(scope, ik.into()).and_then(as_fn);
            for (i, f) in list.into_iter().enumerate() {
                let ok = is_tf
                    .and_then(|fn_v| fn_v.call(scope, global.into(), &[f]))
                    .map(|r| r.boolean_value(scope))
                    .unwrap_or(false);
                if !ok {
                    fail(
                        scope,
                        "Failed to convert value to 'TextFormat'.",
                        Some(&format!(
                            "{PRE}: Failed to read the 'textFormats' property from 'TextFormatUpdateEventInit'"
                        )),
                    );
                    return;
                }
                formats.set_index(scope, i as u32, f);
            }
        }
    }
    wm_set(scope, wm, ev, formats.into());
    rv.set(ev);
});

webidl_cb!(fn cb_tfue_get_formats(scope, args, mut rv) {
    let Some(wm) = read_patch_slot(scope, args.data()).and_then(as_obj) else {
        illegal_invocation(scope);
        return;
    };
    let Some(arr) = wm_get(scope, wm, args.this().into()).and_then(as_arr) else {
        illegal_invocation(scope);
        return;
    };
    let out = v8::Array::new(scope, arr.length() as i32);
    for i in 0..arr.length() {
        if let Some(el) = arr.get_index(scope, i) {
            out.set_index(scope, i, el);
        }
    }
    rv.set(out.into());
});

pub fn install_editctx_api(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    // --- EditContext + HTMLElement.prototype.editContext + TextFormatUpdateEvent ---
    if let (Some(wm), Some(owner_wm), Some(edit_of), Some(ev_wm)) = (
        new_weak_map(scope, global),
        new_weak_map(scope, global),
        new_weak_map(scope, global),
        new_weak_map(scope, global),
    ) {
        let wm_slot = alloc_patch_slot(scope, global, wm.into());
        if let Some((ctor_obj, ep)) = build_sub_iface(
            scope,
            global,
            "EditContext",
            0,
            "EventTarget",
            cb_editctx_ctor,
            Some(wm_slot),
        ) {
            for (i, &field) in EDITCTX_FIELDS.iter().enumerate() {
                let pair = v8::Array::new(scope, 2);
                pair.set_index(scope, 0, wm.into());
                pair.set_index(scope, 1, v8::Integer::new(scope, i as i32).into());
                let slot = alloc_patch_slot(scope, global, pair.into());
                if let Some(gf) = make_native_fn(
                    scope,
                    cb_editctx_field_get,
                    &format!("get {field}"),
                    0,
                    Some(slot),
                ) {
                    let fk: Local<Name> = v8::String::new(scope, field).unwrap().into();
                    define_accessor(scope, &h, ep, fk, Some(gf), None, true, true);
                }
            }
            for (i, &ev) in EDITCTX_HANDLERS.iter().enumerate() {
                let pair = v8::Array::new(scope, 2);
                pair.set_index(scope, 0, wm.into());
                pair.set_index(scope, 1, v8::Integer::new(scope, i as i32).into());
                let slot = alloc_patch_slot(scope, global, pair.into());
                let prop = format!("on{ev}");
                let gf = make_native_fn(
                    scope,
                    cb_editctx_handler_get,
                    &format!("get {prop}"),
                    0,
                    Some(slot),
                );
                let sf = make_native_fn(
                    scope,
                    cb_editctx_handler_set,
                    &format!("set {prop}"),
                    1,
                    Some(slot),
                );
                let fk: Local<Name> = v8::String::new(scope, &prop).unwrap().into();
                define_accessor(scope, &h, ep, fk, gf, sf, true, true);
            }
            let att_pair = v8::Array::new(scope, 2);
            att_pair.set_index(scope, 0, wm.into());
            att_pair.set_index(scope, 1, owner_wm.into());
            let att_slot = alloc_patch_slot(scope, global, att_pair.into());
            define_method_on(
                scope,
                ep,
                "attachedElements",
                0,
                cb_editctx_attached,
                Some(att_slot),
            );
            define_method_on(
                scope,
                ep,
                "characterBounds",
                0,
                cb_editctx_char_bounds,
                Some(wm_slot),
            );
            define_method_on(
                scope,
                ep,
                "updateCharacterBounds",
                2,
                cb_editctx_update_char_bounds,
                Some(wm_slot),
            );
            let ctrl_pair = v8::Array::new(scope, 2);
            ctrl_pair.set_index(scope, 0, wm.into());
            ctrl_pair.set_index(scope, 1, v8::Integer::new(scope, 0).into());
            let ctrl_slot = alloc_patch_slot(scope, global, ctrl_pair.into());
            define_method_on(
                scope,
                ep,
                "updateControlBounds",
                1,
                cb_editctx_update_bounds_rect,
                Some(ctrl_slot),
            );
            define_method_on(
                scope,
                ep,
                "updateSelection",
                2,
                cb_editctx_update_selection,
                Some(wm_slot),
            );
            let sel_pair = v8::Array::new(scope, 2);
            sel_pair.set_index(scope, 0, wm.into());
            sel_pair.set_index(scope, 1, v8::Integer::new(scope, 1).into());
            let sel_slot = alloc_patch_slot(scope, global, sel_pair.into());
            define_method_on(
                scope,
                ep,
                "updateSelectionBounds",
                1,
                cb_editctx_update_bounds_rect,
                Some(sel_slot),
            );
            define_method_on(
                scope,
                ep,
                "updateText",
                3,
                cb_editctx_update_text,
                Some(wm_slot),
            );
            seal_iface(scope, ctor_obj, ep);
        }

        if let Some((_, html_proto)) = get_proto(scope, global, "HTMLElement") {
            let get_slot = alloc_patch_slot(scope, global, edit_of.into());
            let set_trip = v8::Array::new(scope, 3);
            set_trip.set_index(scope, 0, wm.into());
            set_trip.set_index(scope, 1, owner_wm.into());
            set_trip.set_index(scope, 2, edit_of.into());
            let set_slot = alloc_patch_slot(scope, global, set_trip.into());
            let gf = make_native_fn(
                scope,
                cb_html_editctx_get,
                "get editContext",
                0,
                Some(get_slot),
            );
            let sf = make_native_fn(
                scope,
                cb_html_editctx_set,
                "set editContext",
                1,
                Some(set_slot),
            );
            let fk: Local<Name> = istr(scope, b"editContext").into();
            define_accessor(scope, &h, html_proto, fk, gf, sf, true, true);
        }

        let ev_slot = alloc_patch_slot(scope, global, ev_wm.into());
        if let Some((ctor_obj, tp)) = build_sub_iface(
            scope,
            global,
            "TextFormatUpdateEvent",
            1,
            "Event",
            cb_tfue_ctor,
            Some(ev_slot),
        ) {
            define_method_on(
                scope,
                tp,
                "getTextFormats",
                0,
                cb_tfue_get_formats,
                Some(ev_slot),
            );
            seal_iface(scope, ctor_obj, tp);
        }
    }
}
