//! Phase D1g: DOMTokenList + REFERRER_POLICIES and wrapper lifetime machinery.
//!
//! Replaces:
//! - `domtokenlist.js`
//! - `wrap_lifetime.js`

use super::v8_util::{istr, webidl_cb};
use std::collections::HashSet;
use v8::{self, Local, Name};

use super::blob_form_d1e::{call_method, define_to_string_tag_getter, get_prop, set_prop, v8_str};
use super::convert::{throw_dom_exception, throw_type_error};
use super::dom_shims_d1c::install_hidden_val;
use super::finalize_window::{make_native_fn, wm_get, wm_set};
use super::tail_chrome157::make_ctor;
use super::tail_dom_canvas::{
    alloc_patch_slot, define_accessor, define_method_on, new_wm, read_patch_slot,
};
use crate::dom_host::DomScanPayload;
use crate::dom_wrapper::{
    drain_pending_gc, wrapper_demote_nids, wrapper_get_fast, wrapper_promote_nids,
};

crate::webidl::v8_util::ext_refs!(=>
    cb_dtl_ctor, cb_dtl_proxy_get, cb_dtl_proxy_has, cb_dtl_tokens, cb_dtl_write,
    cb_dtl_length_get, cb_dtl_value_get, cb_dtl_value_set, cb_dtl_item, cb_dtl_contains,
    cb_dtl_add, cb_dtl_remove, cb_dtl_toggle, cb_dtl_replace, cb_dtl_supports, cb_dtl_to_string,
    cb_cache_live,
);

// ============================================================================
// 1. domtokenlist.js
// ============================================================================

const REFERRER_POLICIES: &[&str] = &[
    "",
    "no-referrer",
    "no-referrer-when-downgrade",
    "origin",
    "origin-when-cross-origin",
    "strict-origin",
    "strict-origin-when-cross-origin",
    "unsafe-url",
];

#[inline]
fn is_html_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | 0x0C | b'\r')
}

fn dtl_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    wm_slot: i32,
    this: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let raw = super::dispatch::unwrap_platform_proxy(scope, this)?;
    let wm = read_patch_slot(scope, global, wm_slot)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let v = wm_get(scope, wm, raw.into())?;
    Local::<v8::Object>::try_from(v).ok()
}

fn dtl_read_tokens(scope: &mut v8::PinScope<'_, '_>, st: Local<'_, v8::Object>) -> Vec<String> {
    let Some(el) = get_prop(scope, st, "el").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return Vec::new();
    };
    let Some(attr) = get_prop(scope, st, "attr") else {
        return Vec::new();
    };
    let raw = call_method(scope, el, "getAttribute", &[attr])
        .filter(|v| v.boolean_value(scope))
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if raw.is_empty() {
        return Vec::new();
    }
    let mut seen: HashSet<String> = HashSet::new();
    let mut out: Vec<String> = Vec::new();
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && is_html_space(bytes[i]) {
            i += 1;
        }
        let start = i;
        while i < bytes.len() && !is_html_space(bytes[i]) {
            i += 1;
        }
        if start < i {
            let tok = raw[start..i].to_string();
            if seen.insert(tok.clone()) {
                out.push(tok);
            }
        }
    }
    out
}

fn dtl_write_tokens(
    scope: &mut v8::PinScope<'_, '_>,
    st: Local<'_, v8::Object>,
    tokens: &[String],
) {
    if let (Some(el), Some(attr)) = (
        get_prop(scope, st, "el").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        get_prop(scope, st, "attr"),
    ) {
        let joined = tokens.join(" ");
        let jv = v8_str(scope, &joined);
        let _ = call_method(scope, el, "setAttribute", &[attr, jv.into()]);
    }
}

fn validate_token(scope: &mut v8::PinScope<'_, '_>, tok: &str) -> bool {
    if tok.is_empty() {
        throw_dom_exception(
            scope,
            "The token provided must not be empty.",
            "SyntaxError",
        );
        return false;
    }
    if tok.bytes().any(is_html_space) {
        throw_dom_exception(
            scope,
            "The token provided contains HTML space characters, which are not valid in tokens.",
            "InvalidCharacterError",
        );
        return false;
    }
    true
}

webidl_cb!(fn cb_dtl_proxy_get(scope, args, mut rv) {
    let Ok(target) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let key = args.get(1);
    let receiver = args.get(2);
    if let Ok(ks_v) = Local::<v8::String>::try_from(key) {
        let ks = ks_v.to_rust_string_lossy(scope);
        if let Some(idx) = super::v8_util::parse_array_index(&ks) {
            let iv = v8::Integer::new_from_unsigned(scope, idx);
            if let Some(res) = call_method(scope, target, "item", &[iv.into()]) {
                if res.is_null() {
                    rv.set_undefined();
                } else {
                    rv.set(res);
                }
            }
            return;
        }
    }
    let global = scope.get_current_context().global(scope);
    if let Some(refl) =
        get_prop(scope, global, "Reflect").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(res) = call_method(scope, refl, "get", &[target.into(), key, receiver]) {
            rv.set(res);
        }
    }
});

webidl_cb!(fn cb_dtl_proxy_has(scope, args, mut rv) {
    let Ok(target) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let key = args.get(1);
    if let Ok(ks_v) = Local::<v8::String>::try_from(key) {
        let ks = ks_v.to_rust_string_lossy(scope);
        if let Some(idx) = super::v8_util::parse_array_index(&ks) {
            let len = get_prop(scope, target, "length")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            rv.set_bool(idx < len);
            return;
        }
    }
    let global = scope.get_current_context().global(scope);
    if let Some(refl) =
        get_prop(scope, global, "Reflect").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(res) = call_method(scope, refl, "has", &[target.into(), key]) {
            rv.set(res);
        }
    }
});

// data = (wm_slot << 12) | handler_slot
webidl_cb!(fn cb_dtl_ctor(scope, args, mut rv) {
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Class constructor DOMTokenList cannot be invoked without 'new'",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let handler_slot = packed & 0xFFF;
    let wm_slot = packed >> 12;

    let st = v8::Object::new(scope);
    set_prop(scope, st, "el", args.get(0));
    set_prop(scope, st, "attr", args.get(1));
    let sup = args.get(2);
    let sup_val: Local<'_, v8::Value> = if sup.boolean_value(scope) {
        sup
    } else {
        v8::null(scope).into()
    };
    set_prop(scope, st, "supported", sup_val);
    if let Some(wm) =
        read_patch_slot(scope, global, wm_slot).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        wm_set(scope, wm, this.into(), st.into());
    }
    if let Some(handler) = read_patch_slot(scope, global, handler_slot)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(proxy) = super::dispatch::new_platform_proxy(scope, this, handler) {
            rv.set(proxy.into());
            return;
        }
    }
    rv.set(this.into());
});

webidl_cb!(fn cb_dtl_tokens(scope, global, args, mut rv) {
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let toks = dtl_state(scope, global, wm_slot, args.this())
        .map(|st| dtl_read_tokens(scope, st))
        .unwrap_or_default();
    let vals: Vec<Local<'_, v8::Value>> = toks.iter().map(|t| v8_str(scope, t).into()).collect();
    rv.set(v8::Array::new_with_elements(scope, &vals).into());
});

webidl_cb!(fn cb_dtl_write(scope, global, args) {
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(st) = dtl_state(scope, global, wm_slot, args.this()) else {
        return;
    };
    let Ok(arr) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let len = get_prop(scope, arr, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0)
        .min(65_536);
    let mut toks = Vec::with_capacity((len as usize).min(1_024));
    for i in 0..len {
        if (i & 0x3ff) == 0 && scope.is_execution_terminating() {
            break;
        }
        if let Some(v) = arr.get_index(scope, i) {
            if let Some(s) = v.to_string(scope) {
                toks.push(s.to_rust_string_lossy(scope));
            }
        }
    }
    dtl_write_tokens(scope, st, &toks);
});

webidl_cb!(fn cb_dtl_length_get(scope, global, args, mut rv) {
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(st) = dtl_state(scope, global, wm_slot, args.this()) else {
        super::convert::illegal_invocation(scope);
        return;
    };
    let n = dtl_read_tokens(scope, st).len() as u32;
    rv.set_uint32(n);
});

webidl_cb!(fn cb_dtl_value_get(scope, global, args, mut rv) {
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(st) = dtl_state(scope, global, wm_slot, args.this()) else {
        super::convert::illegal_invocation(scope);
        return;
    };
    if let (Some(el), Some(attr)) = (
        get_prop(scope, st, "el").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        get_prop(scope, st, "attr"),
    ) {
        let v = call_method(scope, el, "getAttribute", &[attr])
            .filter(|x| x.boolean_value(scope))
            .unwrap_or_else(|| v8_str(scope, "").into());
        rv.set(v);
        return;
    }
    rv.set(v8_str(scope, "").into());
});

webidl_cb!(fn cb_dtl_value_set(scope, global, args) {
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(st) = dtl_state(scope, global, wm_slot, args.this()) else {
        super::convert::illegal_invocation(scope);
        return;
    };
    if let (Some(el), Some(attr)) = (
        get_prop(scope, st, "el").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        get_prop(scope, st, "attr"),
    ) {
        if let Some(vs) = args.get(0).to_string(scope) {
            let _ = call_method(scope, el, "setAttribute", &[attr, vs.into()]);
        }
    }
});

webidl_cb!(fn cb_dtl_item(scope, args, mut rv) {
    if !super::finalize_ladders::check_min_args(scope, args.length(), 1, "DOMTokenList", "item") {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(st) = dtl_state(scope, global, wm_slot, args.this()) else {
        super::convert::illegal_invocation(scope);
        return;
    };
    let pre = "Failed to execute 'item' on 'DOMTokenList'";
    let Some(idx_f) = super::convert::unsigned_long(scope, args.get(0), pre) else {
        return;
    };
    let i = idx_f as usize;
    let toks = dtl_read_tokens(scope, st);
    if let Some(t) = toks.get(i) {
        rv.set(v8_str(scope, t).into());
        return;
    }
    rv.set_null();
});

webidl_cb!(fn cb_dtl_contains(scope, args, mut rv) {
    if !super::finalize_ladders::check_min_args(scope, args.length(), 1, "DOMTokenList", "contains")
    {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(st) = dtl_state(scope, global, wm_slot, args.this()) else {
        super::convert::illegal_invocation(scope);
        return;
    };
    let Some(ts) = args.get(0).to_string(scope) else {
        return;
    };
    let tok = ts.to_rust_string_lossy(scope);
    let has = dtl_read_tokens(scope, st).iter().any(|t| t == &tok);
    rv.set_bool(has);
});

webidl_cb!(fn cb_dtl_add(scope, global, args) {
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(st) = dtl_state(scope, global, wm_slot, args.this()) else {
        super::convert::illegal_invocation(scope);
        return;
    };
    let mut toks = dtl_read_tokens(scope, st);
    for i in 0..args.length() {
        let Some(s) = args.get(i).to_string(scope) else {
            return;
        };
        let tok = s.to_rust_string_lossy(scope);
        if !validate_token(scope, &tok) {
            return;
        }
        if !toks.contains(&tok) {
            toks.push(tok);
        }
    }
    dtl_write_tokens(scope, st, &toks);
});

webidl_cb!(fn cb_dtl_remove(scope, global, args) {
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(st) = dtl_state(scope, global, wm_slot, args.this()) else {
        super::convert::illegal_invocation(scope);
        return;
    };
    let mut toks = dtl_read_tokens(scope, st);
    for i in 0..args.length() {
        let Some(s) = args.get(i).to_string(scope) else {
            return;
        };
        let tok = s.to_rust_string_lossy(scope);
        if !validate_token(scope, &tok) {
            return;
        }
        toks.retain(|x| x != &tok);
    }
    dtl_write_tokens(scope, st, &toks);
});

webidl_cb!(fn cb_dtl_toggle(scope, args, mut rv) {
    if !super::finalize_ladders::check_min_args(scope, args.length(), 1, "DOMTokenList", "toggle") {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(st) = dtl_state(scope, global, wm_slot, args.this()) else {
        super::convert::illegal_invocation(scope);
        return;
    };
    let Some(s) = args.get(0).to_string(scope) else {
        return;
    };
    let tok = s.to_rust_string_lossy(scope);
    if !validate_token(scope, &tok) {
        return;
    }
    let mut toks = dtl_read_tokens(scope, st);
    let force_arg = args.get(1);
    let has = toks.contains(&tok);
    if has {
        if force_arg.is_boolean() && force_arg.boolean_value(scope) {
            rv.set_bool(true);
            return;
        }
        toks.retain(|x| x != &tok);
        dtl_write_tokens(scope, st, &toks);
        rv.set_bool(false);
        return;
    }
    if force_arg.is_boolean() && !force_arg.boolean_value(scope) {
        rv.set_bool(false);
        return;
    }
    toks.push(tok);
    dtl_write_tokens(scope, st, &toks);
    rv.set_bool(true);
});

webidl_cb!(fn cb_dtl_replace(scope, args, mut rv) {
    if !super::finalize_ladders::check_min_args(scope, args.length(), 2, "DOMTokenList", "replace")
    {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(st) = dtl_state(scope, global, wm_slot, args.this()) else {
        super::convert::illegal_invocation(scope);
        return;
    };
    let Some(sa) = args.get(0).to_string(scope) else {
        return;
    };
    let Some(sb) = args.get(1).to_string(scope) else {
        return;
    };
    let a = sa.to_rust_string_lossy(scope);
    let b = sb.to_rust_string_lossy(scope);
    if !validate_token(scope, &a) || !validate_token(scope, &b) {
        return;
    }
    let mut toks = dtl_read_tokens(scope, st);
    let Some(pos) = toks.iter().position(|x| x == &a) else {
        rv.set_bool(false);
        return;
    };
    if toks.contains(&b) && b != a {
        toks.remove(pos);
    } else {
        toks[pos] = b;
    }
    dtl_write_tokens(scope, st, &toks);
    rv.set_bool(true);
});

webidl_cb!(fn cb_dtl_supports(scope, args, mut rv) {
    if !super::finalize_ladders::check_min_args(scope, args.length(), 1, "DOMTokenList", "supports")
    {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let sup = dtl_state(scope, global, wm_slot, args.this())
        .and_then(|st| get_prop(scope, st, "supported"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let Some(sup_obj) = sup else {
        throw_type_error(scope, "DOMTokenList has no supported tokens.");
        return;
    };
    let Some(ts) = args.get(0).to_string(scope) else {
        return;
    };
    let lower = ts.to_rust_string_lossy(scope).to_ascii_lowercase();
    let lv = v8_str(scope, &lower);
    let ok = call_method(scope, sup_obj, "includes", &[lv.into()])
        .is_some_and(|v| v.boolean_value(scope));
    rv.set_bool(ok);
});

webidl_cb!(fn cb_dtl_to_string(scope, args, mut rv) {
    if let Some(v) = get_prop(scope, args.this(), "value") {
        rv.set(v);
    }
});

pub fn install_domtokenlist(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let rp_vals: Vec<Local<'_, v8::Value>> = REFERRER_POLICIES
        .iter()
        .map(|s| v8_str(scope, s).into())
        .collect();
    let rp_arr = v8::Array::new_with_elements(scope, &rp_vals);
    install_hidden_val(scope, global, "REFERRER_POLICIES", rp_arr.into());

    let Some(wm) = new_wm(scope, global) else {
        return;
    };
    let wm_slot = alloc_patch_slot(scope, global, wm.into());
    let wm_smi = v8::Integer::new(scope, wm_slot);

    let handler = v8::Object::new(scope);
    if let Some(f) = make_native_fn(scope, cb_dtl_proxy_get, "get", 3, None) {
        set_prop(scope, handler, "get", f.into());
    }
    if let Some(f) = make_native_fn(scope, cb_dtl_proxy_has, "has", 2, None) {
        set_prop(scope, handler, "has", f.into());
    }
    let handler_slot = alloc_patch_slot(scope, global, handler.into());
    let packed = (wm_slot << 12) | (handler_slot & 0xFFF);
    let packed_smi = v8::Integer::new(scope, packed);

    let Some(ctor) = make_ctor(
        scope,
        cb_dtl_ctor,
        "DOMTokenList",
        3,
        Some(packed_smi.into()),
    ) else {
        return;
    };
    let proto = get_prop(scope, ctor.into(), "prototype")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap();

    define_to_string_tag_getter(scope, global, proto, "DOMTokenList");
    define_method_on(
        scope,
        proto,
        "_tokens",
        cb_dtl_tokens,
        0,
        Some(wm_smi.into()),
    );
    define_method_on(scope, proto, "_write", cb_dtl_write, 1, Some(wm_smi.into()));
    {
        let g = make_native_fn(
            scope,
            cb_dtl_length_get,
            "get length",
            0,
            Some(wm_smi.into()),
        );
        let k: Local<Name> = v8_str(scope, "length").into();
        define_accessor(scope, proto, k, g, None);
    }
    {
        let g = make_native_fn(scope, cb_dtl_value_get, "get value", 0, Some(wm_smi.into()));
        let s = make_native_fn(scope, cb_dtl_value_set, "set value", 1, Some(wm_smi.into()));
        let k: Local<Name> = v8_str(scope, "value").into();
        define_accessor(scope, proto, k, g, s);
    }
    define_method_on(scope, proto, "item", cb_dtl_item, 1, Some(wm_smi.into()));
    define_method_on(
        scope,
        proto,
        "contains",
        cb_dtl_contains,
        1,
        Some(wm_smi.into()),
    );
    define_method_on(scope, proto, "add", cb_dtl_add, 0, Some(wm_smi.into()));
    define_method_on(
        scope,
        proto,
        "remove",
        cb_dtl_remove,
        0,
        Some(wm_smi.into()),
    );
    define_method_on(
        scope,
        proto,
        "toggle",
        cb_dtl_toggle,
        1,
        Some(wm_smi.into()),
    );
    define_method_on(
        scope,
        proto,
        "replace",
        cb_dtl_replace,
        2,
        Some(wm_smi.into()),
    );
    define_method_on(
        scope,
        proto,
        "supports",
        cb_dtl_supports,
        1,
        Some(wm_smi.into()),
    );
    if let Some(arr_proto) = get_prop(scope, global, "Array")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|a| get_prop(scope, a, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        for mname in ["forEach", "values", "keys", "entries"] {
            if let Some(mfn) = get_prop(scope, arr_proto, mname) {
                let k = v8_str(scope, mname);
                let mut desc = v8::PropertyDescriptor::new_from_value_writable(mfn, true);
                desc.set_enumerable(true);
                desc.set_configurable(true);
                let _ = proto.define_property(scope, k.into(), &desc);
            }
        }
        if let Some(arr_values) = get_prop(scope, arr_proto, "values") {
            let sym = v8::Symbol::get_iterator(scope);
            let mut desc = v8::PropertyDescriptor::new_from_value_writable(arr_values, true);
            desc.set_enumerable(false);
            desc.set_configurable(true);
            let _ = proto.define_property(scope, sym.into(), &desc);
        }
    }
    define_method_on(scope, proto, "toString", cb_dtl_to_string, 0, None);
    set_prop(scope, global, "DOMTokenList", ctor.into());
}

// ============================================================================
// 2. Native wrapper lifetime & direct DomHost tree-mutation scan bridge
// ============================================================================

webidl_cb!(fn cb_cache_live(scope, args, mut rv) {
    if let Some(nid) = args.get(0).int32_value(scope) {
        if let Some(w) = wrapper_get_fast(scope, nid) {
            rv.set(w.into());
            return;
        }
    }
    rv.set_null();
});

#[inline]
fn scan_nid_array<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    list: &[i32],
    empty: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    if list.is_empty() {
        return empty;
    }
    let arr = v8::Array::new(scope, list.len() as i32);
    for (i, &nid) in list.iter().enumerate() {
        let v: Local<v8::Value> = v8::Integer::new(scope, nid).into();
        arr.set_index(scope, i as u32, v);
    }
    arr.into()
}

pub(crate) fn encode_dom_scan_payload<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    p: &DomScanPayload,
    kind: i32,
) -> Local<'s, v8::Value> {
    let bits = p.bits();

    if kind != 3 {
        if bits == 0 && p.e.is_empty() {
            return v8::Integer::new(scope, 0).into();
        }
        if bits == 1 && p.e.is_empty() {
            let kv: Local<v8::Value> = v8::Integer::new(scope, 1).into();
            let names: [Local<Name>; 1] = [istr(scope, b"k").into()];
            let vals = [kv];
            let null_p: Local<v8::Value> = v8::null(scope).into();
            return v8::Object::with_prototype_and_properties(scope, null_p, &names, &vals).into();
        }
    }

    let empty: Local<v8::Value> = v8::Array::new(scope, 0).into();
    let kv: Local<v8::Value> = v8::Integer::new(scope, bits).into();
    let cv: Local<v8::Value> = v8::Boolean::new(scope, p.conn).into();
    let mcv: Local<v8::Value> = v8::Boolean::new(scope, p.moved_conn).into();
    let mov: Local<v8::Value> = v8::Boolean::new(scope, p.mo).into();
    let sv = scan_nid_array(scope, &p.s, empty);
    let lv = scan_nid_array(scope, &p.l, empty);
    let yv = scan_nid_array(scope, &p.y, empty);
    let fv = scan_nid_array(scope, &p.f, empty);
    let ev = scan_nid_array(scope, &p.e, empty);
    let (ce_v, dce_v) = if p.ce.is_empty() && p.dce.is_empty() {
        (empty, empty)
    } else {
        let tag_u = istr(scope, b"u");
        let tag_c = istr(scope, b"c");
        let tag_d = istr(scope, b"d");
        let ce_v = if p.ce.is_empty() {
            empty
        } else {
            let ce_arr = v8::Array::new(scope, p.ce.len() as i32);
            for (i, &(nid, tag)) in p.ce.iter().enumerate() {
                let pair = v8::Array::new(scope, 2);
                pair.set_index(scope, 0, v8::Integer::new(scope, nid).into());
                let ts = match tag {
                    2 => tag_c,
                    3 => tag_d,
                    _ => tag_u,
                };
                pair.set_index(scope, 1, ts.into());
                ce_arr.set_index(scope, i as u32, pair.into());
            }
            ce_arr.into()
        };
        let dce_v = if p.dce.is_empty() {
            empty
        } else {
            let dce_arr = v8::Array::new(scope, p.dce.len() as i32);
            for (i, &nid) in p.dce.iter().enumerate() {
                let pair = v8::Array::new(scope, 2);
                pair.set_index(scope, 0, v8::Integer::new(scope, nid).into());
                pair.set_index(scope, 1, tag_d.into());
                dce_arr.set_index(scope, i as u32, pair.into());
            }
            dce_arr.into()
        };
        (ce_v, dce_v)
    };
    let nd_v = if p.nd.is_empty() {
        empty
    } else {
        let nd_arr = v8::Array::new(scope, p.nd.len() as i32);
        for (i, name) in p.nd.iter().enumerate() {
            let s = v8_str(scope, name);
            nd_arr.set_index(scope, i as u32, s.into());
        }
        nd_arr.into()
    };
    let sc_v = scan_nid_array(scope, &p.sc, empty);
    let names: [Local<Name>; 14] = [
        istr(scope, b"k").into(),
        istr(scope, b"c").into(),
        istr(scope, b"mc").into(),
        istr(scope, b"mo").into(),
        istr(scope, b"s").into(),
        istr(scope, b"l").into(),
        istr(scope, b"y").into(),
        istr(scope, b"f").into(),
        istr(scope, b"e").into(),
        istr(scope, b"a").into(),
        istr(scope, b"ce").into(),
        istr(scope, b"dce").into(),
        istr(scope, b"nd").into(),
        istr(scope, b"sc").into(),
    ];
    let vals = [
        kv, cv, mcv, mov, sv, lv, yv, fv, ev, empty, ce_v, dce_v, nd_v, sc_v,
    ];
    let null_p: Local<v8::Value> = v8::null(scope).into();
    v8::Object::with_prototype_and_properties(scope, null_p, &names, &vals).into()
}

/// Pure-Rust DOM mutation scan crossing: returns `Some(Some(payload))` on
/// success, `Some(None)` when `scan_remove` fails expected-parent validation,
/// or `None` when `DomHost` is unavailable. Avoids allocating any V8
/// `DomScanPayload` object unless the caller actually needs JS reactions.
#[inline]
pub(crate) fn run_scan_op_native(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    kind: i32,
    n0: i32,
    n1: i32,
    batch: bool,
    hint_node: Option<(i32, Local<'_, v8::Object>)>,
) -> Option<Option<DomScanPayload>> {
    let payload_opt = crate::dom_core::with_dom_core_tree_host(scope, |c, dom, h| match kind {
        0 => Some(Some(c.scan_append(dom, h, n0, n1, batch))),
        1 => Some(Some(c.scan_insert_before(dom, h, n0, n1, batch))),
        2 => Some(c.scan_remove(dom, h, n0, n1, batch)),
        3 => Some(Some(c.scan_subtree(dom, n0))),
        _ => None,
    })??;
    let Some(payload) = payload_opt else {
        return Some(None);
    };
    if !payload.a.is_empty() {
        match kind {
            0 | 1 => wrapper_promote_nids(scope, &payload.a, hint_node),
            2 => wrapper_demote_nids(scope, &payload.a),
            _ => {}
        }
    }
    if kind != 3 && !payload.sc.is_empty() {
        super::domcore_sub_d2::enqueue_slotchange_i32s(scope, global, &payload.sc);
    }
    drain_pending_gc(scope);
    Some(Some(payload))
}

pub(crate) fn run_scan_op<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    kind: i32,
    a0: Local<'_, v8::Value>,
    a1: Local<'_, v8::Value>,
    batch: bool,
    hint_node: Option<(i32, Local<'_, v8::Object>)>,
) -> Option<Local<'s, v8::Value>> {
    if !a0.is_number() {
        return None;
    }
    let n0 = a0.int32_value(scope)?;
    let n1 = if a1.is_number() {
        a1.int32_value(scope).unwrap_or(-1)
    } else {
        -1
    };
    let payload_opt = run_scan_op_native(scope, global, kind, n0, n1, batch, hint_node)?;
    let Some(payload) = payload_opt else {
        return Some(v8::Integer::new(scope, -1).into());
    };
    Some(encode_dom_scan_payload(scope, &payload, kind))
}

pub fn install_wrap_lifetime(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    if let Some(f) = make_native_fn(scope, cb_cache_live, "_cacheLive", 1, None) {
        install_hidden_val(scope, global, "_cacheLive", f.into());
    }
}

/// Pre-unpacked fast path for `frag.appendChild(div)` and detached plain
/// appends when the caller already unpacked `(pnid, pbrand)` and `(cnid, cbrand)`.
#[inline]
pub(crate) fn try_append_child_detached_packed(
    scope: &mut v8::PinScope<'_, '_>,
    pnid: i32,
    pbrand: i32,
    cnid: i32,
    cbrand: i32,
) -> bool {
    use crate::dom_wrapper::{
        detached_append_realm_ready, dom_brand_tag_id, DOM_BRAND_COMMENT, DOM_BRAND_ELEMENT,
        DOM_BRAND_FRAGMENT, DOM_BRAND_SHADOW_ROOT, DOM_BRAND_TEXT, HTML_TAG_FORM, HTML_TAG_INPUT,
        HTML_TAG_SCRIPT, HTML_TAG_SELECT, HTML_TAG_STYLE, HTML_TAG_TEMPLATE,
    };
    if pnid < 0 || cnid < 0 || pnid == cnid {
        return false;
    }
    if (pbrand & (DOM_BRAND_ELEMENT | DOM_BRAND_FRAGMENT)) == 0
        || (pbrand & DOM_BRAND_SHADOW_ROOT) != 0
    {
        return false;
    }
    if (pbrand & DOM_BRAND_ELEMENT) != 0 {
        let ptag = dom_brand_tag_id(pbrand);
        if ptag == 0
            || matches!(
                ptag,
                HTML_TAG_SCRIPT | HTML_TAG_STYLE | HTML_TAG_SELECT | HTML_TAG_TEMPLATE
            )
        {
            return false;
        }
    }
    if (cbrand & DOM_BRAND_ELEMENT) != 0 {
        let ctag = dom_brand_tag_id(cbrand);
        // Exclude form-associated / fieldset / legend / script / style / template
        // elements so FACE sync and special-element hooks are guaranteed no-ops.
        if ctag == 0
            || matches!(
                ctag,
                HTML_TAG_INPUT
                    | 10 /* button */
                    | HTML_TAG_FORM
                    | HTML_TAG_SELECT
                    | 15 /* textarea */
                    | HTML_TAG_SCRIPT
                    | HTML_TAG_STYLE
                    | HTML_TAG_TEMPLATE
                    | 80 /* fieldset */
                    | 81 /* legend */
                    | 82 /* output */
                    | 83 /* object */
            )
        {
            return false;
        }
    } else if (cbrand & (DOM_BRAND_TEXT | DOM_BRAND_COMMENT)) == 0 {
        return false;
    }
    let Some(has_gc) = detached_append_realm_ready(scope) else {
        return false;
    };
    if crate::dom_core::with_dom_core_tree_host(scope, |c, dom, h| {
        c.append_child_detached_fast(dom, h, pnid, cnid, false)
    }) == Some(true)
    {
        if has_gc {
            drain_pending_gc(scope);
        }
        return true;
    }
    // If `child` was already in another detached fragment/element, allow the
    // fast detached reparent when no live Range exists in this realm.
    let global = scope.get_current_context().global(scope);
    if !super::selection_text_d1n::has_live_ranges(scope, global)
        && crate::dom_core::with_dom_core_tree_host(scope, |c, dom, h| {
            c.append_child_detached_fast(dom, h, pnid, cnid, true)
        }) == Some(true)
    {
        if has_gc {
            drain_pending_gc(scope);
        }
        return true;
    }
    false
}

/// Zero-`global` / zero-`sr_slot_arr` fast path for `frag.appendChild(div)`
/// (and appending plain leaf/text-only nodes into any detached plain Element
/// or DocumentFragment). Falls back (`false`) before mutating on any complex
/// case (connected tree, MO, shadow roots, foreign docs, special elements,
/// non-leaf subtrees, or live ranges when reparenting).
#[inline]
pub(crate) fn try_append_child_detached_fast(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    child: Local<'_, v8::Object>,
) -> bool {
    let Some((pnid, pbrand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(this)
        .or_else(|| crate::dom_wrapper::dom_node_nid_and_brand(scope, this))
    else {
        return false;
    };
    let Some((cnid, cbrand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(child)
        .or_else(|| crate::dom_wrapper::dom_node_nid_and_brand(scope, child))
    else {
        return false;
    };
    try_append_child_detached_packed(scope, pnid, pbrand, cnid, cbrand)
}
