//! DOMTokenList + REFERRER_POLICIES and wrapper lifetime machinery.
//!
//! Replaces:
//! - `domtokenlist.js`
//! - `wrap_lifetime.js`

#[path = "dom_tokens_fast.rs"]
mod fast;

pub(crate) use fast::{
    DtlFastMeta, FAST_DTL_ADD, FAST_DTL_REMOVE, dtl_count_in_dom, dtl_raw_attr_contains,
    push_dtl_fast_refs, read_dtl_meta_fast, read_dtl_owner_fast, resolve_dtl_meta_and_raw,
};

use crate::webidl::core::v8_helpers::{def_hidden_fn, rv_opt};
use crate::webidl::core::v8_util::{as_obj, istr, webidl_cb};
use std::borrow::Cow;
use v8::{self, Local, Name};

use super::dom_shims_core::install_hidden_val;
use crate::arena::ArenaHandle;
pub(crate) use crate::dom_core::mutate::{with_dom_core_tree_host_fast, with_dom_tree_fast};
use crate::dom_wrapper::{
    drain_pending_gc, wrapper_demote_nids, wrapper_demote_subtree_if_iframes, wrapper_get_fast,
    wrapper_promote_nids,
};
use crate::layout_host::DomScanPayload;
use crate::realm_state::realm_from_scope;
use crate::webidl::core::convert::{throw_dom_exception, throw_type_error};
use crate::webidl::fetch::blob_form::{
    call_method, define_to_string_tag_getter, get_prop, set_prop, v8_str,
};
use crate::webidl::finalize::finalize_window::{make_native_fn, make_native_fn_fast};
use crate::webidl::window::tail_chrome157::make_ctor;
use crate::webidl::window::tail_dom_canvas::{define_accessor, define_method_on};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_dtl_ctor, cb_dtl_tokens, cb_dtl_write, cb_dtl_length_get, cb_dtl_value_get,
    cb_dtl_value_set, cb_dtl_item, cb_dtl_add, cb_dtl_remove, cb_dtl_toggle, cb_dtl_replace,
    cb_dtl_supports, cb_dtl_to_string, cb_cache_live,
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
pub(super) fn is_html_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | 0x0C | b'\r')
}

/// Native Rust backing state for non-`"class"` `DOMTokenList` instances (stored
/// in `WebidlRealmState::dom_token_lists`; zero `WeakMap`s). Plain `el.classList`
/// (`attr == "class"`, `supported == None`) is stored purely in V8 internal
/// fields with ZERO `NativeArena` entry.
#[derive(Clone, Debug)]
pub(crate) struct DomTokenListState {
    pub(crate) attr: String,
    pub(crate) supported: Option<Vec<String>>,
}

pub(crate) fn with_dtl<R>(
    scope: &v8::PinScope<'_, '_>,
    h: ArenaHandle,
    f: impl FnOnce(&DomTokenListState) -> R,
) -> Option<R> {
    if let Some(fp) = crate::dom_wrapper::fast_ptrs_from_iso(scope) {
        let ptr = fp.realm_state.get();
        if !ptr.is_null() {
            // SAFETY: `fp.alive && fp.active` guarantees `ptr` is live.
            return unsafe { &*ptr }.dom_token_lists.borrow().get(h).map(f);
        }
    }
    let realm = realm_from_scope(scope)?;
    let arena = realm.dom_token_lists.borrow();
    arena.get(h).map(f)
}

#[inline]
pub(super) fn dtl_elem_nid(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> Option<i32> {
    crate::dom_wrapper::dom_node_nid_and_brand_fast(el)
        .map(|(n, _)| n)
        .or_else(|| crate::dom_wrapper::dom_node_nid(scope, el))
        .filter(|&n| n >= 0)
}

/// Borrow the raw attribute string directly from `DomReadView` without allocating
/// a `String` whenever `owner_nid` is known; falls back to JS `getAttribute`.
fn with_dtl_raw_attr_meta<R>(
    scope: &mut v8::PinScope<'_, '_>,
    meta: DtlFastMeta,
    el: Local<'_, v8::Object>,
    attr: &str,
    f: impl FnOnce(&str) -> R,
) -> R {
    if let Some(nid) = meta.owner_nid {
        let mut f_opt = Some(f);
        let res = with_dom_tree_fast(scope, |d| {
            fast::with_dom_raw_attr(d.0, nid, attr, |raw| {
                f_opt.take().unwrap()(raw.unwrap_or(""))
            })
        });
        if let Some(r) = res {
            return r;
        }
        return f_opt.unwrap()("");
    }
    let attr_v = v8_str(scope, attr);
    let raw = call_method(scope, el, "getAttribute", &[attr_v.into()])
        .filter(|v| v.boolean_value(scope))
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    f(&raw)
}

#[inline]
pub(super) fn for_each_unique_token<'a>(raw: &'a str, mut cb: impl FnMut(&'a str) -> bool) {
    if raw.is_empty() {
        return;
    }
    let mut stack: [&'a str; 16] = [""; 16];
    let mut stack_len = 0usize;
    let mut heap: Vec<&'a str> = Vec::new();
    let bytes = raw.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && is_html_space(bytes[i]) {
            i += 1;
        }
        let start = i;
        while i < bytes.len() && !is_html_space(bytes[i]) {
            i += 1;
        }
        if start < i {
            let tok = &raw[start..i];
            let dup = if heap.is_empty() {
                stack[..stack_len].contains(&tok)
            } else {
                heap.contains(&tok)
            };
            if !dup {
                if !heap.is_empty() {
                    heap.push(tok);
                } else if stack_len < stack.len() {
                    stack[stack_len] = tok;
                    stack_len += 1;
                } else {
                    heap.reserve(24);
                    heap.extend_from_slice(&stack);
                    heap.push(tok);
                }
                if !cb(tok) {
                    return;
                }
            }
        }
    }
}

pub(super) fn dtl_read_tokens_meta(
    scope: &mut v8::PinScope<'_, '_>,
    meta: DtlFastMeta,
    el: Local<'_, v8::Object>,
    attr: &str,
) -> Vec<String> {
    with_dtl_raw_attr_meta(scope, meta, el, attr, |raw| {
        let mut out = Vec::new();
        for_each_unique_token(raw, |t| {
            out.push(t.to_owned());
            true
        });
        out
    })
}

pub(super) fn dtl_token_count_slow(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    attr: &str,
) -> u32 {
    let attr_v = v8_str(scope, attr);
    let raw = call_method(scope, el, "getAttribute", &[attr_v.into()])
        .filter(|v| v.boolean_value(scope))
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let mut n = 0u32;
    for_each_unique_token(&raw, |_| {
        n += 1;
        true
    });
    n
}

pub(super) fn dtl_token_at_slow(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    attr: &str,
    target: usize,
) -> Option<String> {
    let attr_v = v8_str(scope, attr);
    let raw = call_method(scope, el, "getAttribute", &[attr_v.into()])
        .filter(|v| v.boolean_value(scope))
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let mut idx = 0usize;
    let mut found = None;
    for_each_unique_token(&raw, |t| {
        if idx == target {
            found = Some(t.to_owned());
            return false;
        }
        idx += 1;
        true
    });
    found
}

/// Write a serialized `DOMTokenList` value directly into `DomCore` for `"class"`
/// (bypassing JS `el.setAttribute` + V8 string allocs), falling back to
/// `set_element_attr_native` / `call_method` for other attributes or JS objects.
fn dtl_write_str_meta(
    scope: &mut v8::PinScope<'_, '_>,
    meta: DtlFastMeta,
    el: Local<'_, v8::Object>,
    attr: &str,
    val: &str,
) {
    if attr == "class"
        && let Some(nid) = meta.owner_nid
        && fast::dtl_write_class_nid(scope, el, nid, val)
    {
        return;
    }
    let attr_v = v8_str(scope, attr);
    let jv = v8_str(scope, val);
    if meta.owner_nid.is_some() || dtl_elem_nid(scope, el).is_some() {
        let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
        super::domcore_elem_attr::set_element_attr_native(
            scope,
            global,
            el,
            attr_v.into(),
            jv.into(),
        );
    } else {
        let _ = call_method(scope, el, "setAttribute", &[attr_v.into(), jv.into()]);
    }
}

pub(super) fn dtl_write_tokens_meta(
    scope: &mut v8::PinScope<'_, '_>,
    meta: DtlFastMeta,
    el: Local<'_, v8::Object>,
    attr: &str,
    tokens: &[String],
) {
    let joined = tokens.join(" ");
    dtl_write_str_meta(scope, meta, el, attr, &joined);
}

/// Fast Rust-direct constructor for `el.classList` using the cached 11-field
/// native `ObjectTemplate` (ZERO JS `Proxy`, ZERO `NativeArena`, ZERO `Private`).
pub(crate) fn make_class_list_native<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let alloc_fn = fast::get_or_build_dtl_alloc_fn(scope, global)?;
    let inst = alloc_fn.new_instance(scope, &[])?;
    if !fast::stamp_dtl_fields(scope, inst, el.into(), "class", None) {
        return None;
    }
    Some(inst)
}

pub(super) fn validate_token(scope: &mut v8::PinScope<'_, '_>, tok: &str) -> bool {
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

webidl_cb!(fn cb_dtl_ctor(scope, args, mut rv) {
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Class constructor DOMTokenList cannot be invoked without 'new'",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let el_val = args.get(0);
    let attr = args
        .get(1)
        .to_string(scope)
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let sup = args.get(2);
    let supported = if sup.boolean_value(scope) {
        Local::<v8::Object>::try_from(sup).ok().map(|arr| {
            let len = get_prop(scope, arr, "length")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0)
                .min(256);
            let mut out = Vec::with_capacity(len as usize);
            for i in 0..len {
                if let Some(v) = arr.get_index(scope, i).and_then(|v| v.to_string(scope)) {
                    out.push(v.to_rust_string_lossy(scope).to_ascii_lowercase());
                }
            }
            out
        })
    } else {
        None
    };

    let Some(alloc_fn) = fast::get_or_build_dtl_alloc_fn(scope, global) else {
        return;
    };
    let Some(inst) = alloc_fn.new_instance(scope, &[]) else {
        return;
    };
    // Preserve subclass prototype when invoked via `class Sub extends DOMTokenList`.
    if let Some(this_proto) = args.this().get_prototype(scope)
        && let Some(inst_proto) = inst.get_prototype(scope)
        && !this_proto.strict_equals(inst_proto)
    {
        let _ = inst.set_prototype(scope, this_proto);
    }
    if !fast::stamp_dtl_fields(scope, inst, el_val, &attr, supported) {
        return;
    }
    rv.set(inst.into());
});

#[inline]
fn dtl_resolve_attr<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
) -> Option<(DtlFastMeta, Local<'s, v8::Object>, Cow<'static, str>)> {
    let Some((meta, raw)) = resolve_dtl_meta_and_raw(scope, this) else {
        crate::webidl::core::convert::illegal_invocation(scope);
        return None;
    };
    let Some(el) = read_dtl_owner_fast(scope, raw) else {
        crate::webidl::core::convert::illegal_invocation(scope);
        return None;
    };
    if meta.is_class_attr {
        return Some((meta, el, Cow::Borrowed("class")));
    }
    if let Some(h) = meta.handle
        && let Some(attr) = with_dtl(scope, h, |s| s.attr.clone())
    {
        return Some((meta, el, Cow::Owned(attr)));
    }
    crate::webidl::core::convert::illegal_invocation(scope);
    None
}

webidl_cb!(fn cb_dtl_tokens(scope, args, mut rv) {
    let toks = resolve_dtl_meta_and_raw(scope, args.this())
        .and_then(|(meta, raw)| {
            let el = read_dtl_owner_fast(scope, raw)?;
            let attr: Cow<'static, str> = if meta.is_class_attr {
                Cow::Borrowed("class")
            } else {
                Cow::Owned(with_dtl(scope, meta.handle?, |s| s.attr.clone())?)
            };
            Some(dtl_read_tokens_meta(scope, meta, el, &attr))
        })
        .unwrap_or_default();
    let vals: Vec<Local<'_, v8::Value>> = toks.iter().map(|t| v8_str(scope, t).into()).collect();
    rv.set(v8::Array::new_with_elements(scope, &vals).into());
});

webidl_cb!(fn cb_dtl_write(scope, args) -> Option<()> {
    let (meta, raw) = resolve_dtl_meta_and_raw(scope, args.this())?;
    let el = read_dtl_owner_fast(scope, raw)?;
    let attr: Cow<'static, str> = if meta.is_class_attr {
        Cow::Borrowed("class")
    } else {
        Cow::Owned(with_dtl(scope, meta.handle?, |s| s.attr.clone())?)
    };
    let Ok(arr) = Local::<v8::Object>::try_from(args.get(0)) else {
        return None;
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
        if let Some(v) = arr.get_index(scope, i)
            && let Some(s) = v.to_string(scope)
        {
            toks.push(s.to_rust_string_lossy(scope));
        }
    }
    dtl_write_tokens_meta(scope, meta, el, &attr, &toks);
});

webidl_cb!(fn cb_dtl_length_get(scope, args, mut rv) {
    let Some((meta, el, attr)) = dtl_resolve_attr(scope, args.this()) else {
        return;
    };
    let len = if let Some(nid) = meta.owner_nid {
        with_dom_tree_fast(scope, |d| dtl_count_in_dom(d.0, nid, &attr)).unwrap_or(0)
    } else {
        dtl_token_count_slow(scope, el, &attr)
    };
    rv.set_uint32(len);
});

webidl_cb!(fn cb_dtl_value_get(scope, args, mut rv) {
    let Some((meta, el, attr)) = dtl_resolve_attr(scope, args.this()) else {
        return;
    };
    let raw = with_dtl_raw_attr_meta(scope, meta, el, &attr, str::to_owned);
    rv.set(v8_str(scope, &raw).into());
});

webidl_cb!(fn cb_dtl_value_set(scope, args) {
    let Some((meta, el, attr)) = dtl_resolve_attr(scope, args.this()) else {
        return;
    };
    if attr == "class" {
        super::domcore_elem::el_class_name_set_impl(scope, el, args.get(0));
        return;
    }
    if let Some(vs) = args.get(0).to_string(scope) {
        let ak = v8_str(scope, &attr);
        let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
        if meta.owner_nid.is_some() || dtl_elem_nid(scope, el).is_some() {
            super::domcore_elem_attr::set_element_attr_native(
                scope,
                global,
                el,
                ak.into(),
                vs.into(),
            );
        } else {
            let _ = call_method(scope, el, "setAttribute", &[ak.into(), vs.into()]);
        }
    }
});

webidl_cb!(fn cb_dtl_item(scope, args, mut rv) {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "DOMTokenList",
        "item",
    ) {
        return;
    }
    let Some((meta, el, attr)) = dtl_resolve_attr(scope, args.this()) else {
        return;
    };
    let pre = "Failed to execute 'item' on 'DOMTokenList'";
    let Some(idx_f) = crate::webidl::core::convert::unsigned_long(scope, args.get(0), pre) else {
        return;
    };
    let tok = if let Some(nid) = meta.owner_nid {
        with_dom_tree_fast(scope, |d| {
            fast::dtl_token_at_in_dom(d.0, nid, &attr, idx_f as usize)
        })
        .flatten()
    } else {
        dtl_token_at_slow(scope, el, &attr, idx_f as usize)
    };
    if let Some(t) = tok {
        rv.set(v8_str(scope, &t).into());
        return;
    }
    rv.set_null();
});

webidl_cb!(fn cb_dtl_add(scope, args) {
    let Some((meta, el, attr)) = dtl_resolve_attr(scope, args.this()) else {
        return;
    };
    let mut toks = dtl_read_tokens_meta(scope, meta, el, &attr);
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
    if toks.is_empty() {
        let has_attr = if let Some(nid) = meta.owner_nid {
            with_dom_tree_fast(scope, |d| d.has_attribute(nid, &attr)).unwrap_or(true)
        } else {
            let ak = v8_str(scope, &attr);
            call_method(scope, el, "hasAttribute", &[ak.into()])
                .is_none_or(|v| v.boolean_value(scope))
        };
        if !has_attr {
            return;
        }
    }
    dtl_write_tokens_meta(scope, meta, el, &attr, &toks);
});

webidl_cb!(fn cb_dtl_remove(scope, args) {
    let Some((meta, el, attr)) = dtl_resolve_attr(scope, args.this()) else {
        return;
    };
    let mut toks = dtl_read_tokens_meta(scope, meta, el, &attr);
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
    // DOM §4.2.1: if the associated attribute is not present, `remove()` does
    // not create an empty attribute.
    let has_attr = if let Some(nid) = meta.owner_nid {
        with_dom_tree_fast(scope, |d| d.has_attribute(nid, &attr)).unwrap_or(true)
    } else {
        let ak = v8_str(scope, &attr);
        call_method(scope, el, "hasAttribute", &[ak.into()])
            .is_none_or(|v| v.boolean_value(scope))
    };
    if !has_attr {
        return;
    }
    dtl_write_tokens_meta(scope, meta, el, &attr, &toks);
});

webidl_cb!(fn cb_dtl_toggle(scope, args, mut rv) {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "DOMTokenList",
        "toggle",
    ) {
        return;
    }
    let Some((meta, el, attr)) = dtl_resolve_attr(scope, args.this()) else {
        return;
    };
    let Some(s) = args.get(0).to_string(scope) else {
        return;
    };
    let mut ascii_buf = [0u8; 128];
    let mut cow_buf = [std::mem::MaybeUninit::<u8>::uninit(); 128];
    let tok = if let Some(a) = crate::dom_wrapper::v8_str_ascii_fast(scope, s, &mut ascii_buf) {
        Cow::Borrowed(a)
    } else {
        s.to_rust_cow_lossy(scope, &mut cow_buf)
    };
    if !validate_token(scope, &tok) {
        return;
    }
    let force = (args.length() >= 2 && !args.get(1).is_undefined())
        .then(|| args.get(1).boolean_value(scope));
    if meta.is_class_attr
        && let Some(nid) = meta.owner_nid
        && let Some(res) = fast::dtl_class_toggle_nid(scope, el, nid, &tok, force)
    {
        rv.set_bool(res);
        return;
    }
    let mut toks = dtl_read_tokens_meta(scope, meta, el, &attr);
    let has = toks.iter().any(|x| x == tok.as_ref());
    if has {
        if force == Some(true) {
            rv.set_bool(true);
            return;
        }
        toks.retain(|x| x != tok.as_ref());
        dtl_write_tokens_meta(scope, meta, el, &attr, &toks);
        rv.set_bool(false);
        return;
    }
    if force == Some(false) {
        rv.set_bool(false);
        return;
    }
    toks.push(tok.into_owned());
    dtl_write_tokens_meta(scope, meta, el, &attr, &toks);
    rv.set_bool(true);
});

webidl_cb!(fn cb_dtl_replace(scope, args, mut rv) -> Option<()> {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(
        scope,
        args.length(),
        2,
        "DOMTokenList",
        "replace",
    ) {
        return None;
    }
    let (meta, el, attr) = dtl_resolve_attr(scope, args.this())?;
    let sa = args.get(0).to_string(scope)?;
    let sb = args.get(1).to_string(scope)?;
    let a = sa.to_rust_string_lossy(scope);
    let b = sb.to_rust_string_lossy(scope);
    // DOM §4.2.1: check empty-string (`SyntaxError`) for both arguments BEFORE
    // checking ASCII whitespace (`InvalidCharacterError`) for either argument.
    if a.is_empty() || b.is_empty() {
        let _ = validate_token(scope, "");
        return None;
    }
    if !validate_token(scope, &a) || !validate_token(scope, &b) {
        return None;
    }
    let mut toks = dtl_read_tokens_meta(scope, meta, el, &attr);
    let Some(pos_a) = toks.iter().position(|x| x == &a) else {
        rv.set_bool(false);
        return None;
    };
    if b != a {
        if let Some(pos_b) = toks.iter().position(|x| x == &b) {
            // WHATWG Infra ordered set replace: keep the earlier slot as `b`,
            // remove the later slot.
            let (keep, drop_idx) = if pos_a < pos_b {
                (pos_a, pos_b)
            } else {
                (pos_b, pos_a)
            };
            toks[keep] = b;
            toks.remove(drop_idx);
        } else {
            toks[pos_a] = b;
        }
    }
    dtl_write_tokens_meta(scope, meta, el, &attr, &toks);
    rv.set_bool(true);
});

webidl_cb!(fn cb_dtl_supports(scope, args, mut rv) {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "DOMTokenList",
        "supports",
    ) {
        return;
    }
    let Some((meta, _raw)) = resolve_dtl_meta_and_raw(scope, args.this()) else {
        crate::webidl::core::convert::illegal_invocation(scope);
        return;
    };
    let Some(ts) = args.get(0).to_string(scope) else {
        return;
    };
    if meta.is_class_attr {
        throw_type_error(scope, "DOMTokenList has no supported tokens.");
        return;
    }
    let lower = ts.to_rust_string_lossy(scope).to_ascii_lowercase();
    let res = meta
        .handle
        .and_then(|h| {
            with_dtl(scope, h, |s| {
                s.supported
                    .as_ref()
                    .map(|list| list.iter().any(|t| t == &lower))
            })
        })
        .flatten();
    let Some(ok) = res else {
        throw_type_error(scope, "DOMTokenList has no supported tokens.");
        return;
    };
    rv.set_bool(ok);
});

webidl_cb!(fn cb_dtl_to_string(scope, args, mut rv) {
    rv_opt(&mut rv, get_prop(scope, args.this(), "value"));
});

pub fn install_domtokenlist(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let rp_vals: Vec<Local<'_, v8::Value>> = REFERRER_POLICIES
        .iter()
        .map(|s| v8_str(scope, s).into())
        .collect();
    let rp_arr = v8::Array::new_with_elements(scope, &rp_vals);
    install_hidden_val(scope, global, "REFERRER_POLICIES", rp_arr.into());

    let Some(ctor) = make_ctor(scope, cb_dtl_ctor, "DOMTokenList", 3, None) else {
        return;
    };
    let proto = get_prop(scope, ctor.into(), "prototype")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap();

    define_to_string_tag_getter(scope, global, proto, "DOMTokenList");
    for (name, cb, len) in [
        (
            "_tokens",
            cb_dtl_tokens as crate::webidl::finalize::finalize_window::RawCb,
            0,
        ),
        ("_write", cb_dtl_write, 1),
        ("item", cb_dtl_item, 1),
        ("toggle", cb_dtl_toggle, 1),
        ("replace", cb_dtl_replace, 2),
        ("supports", cb_dtl_supports, 1),
        ("toString", cb_dtl_to_string, 0),
    ] {
        define_method_on(scope, proto, name, cb, len, None);
    }
    let k_len: Local<Name> = v8_str(scope, "length").into();
    let g_len = make_native_fn_fast(
        scope,
        cb_dtl_length_get,
        fast::FAST_DTL_LENGTH_GET.as_slice(),
        "get length",
        0,
        None,
    );
    define_accessor(scope, proto, k_len, g_len, None);
    let k_val: Local<Name> = v8_str(scope, "value").into();
    let g_val = make_native_fn(scope, cb_dtl_value_get, "get value", 0, None);
    let s_val = make_native_fn(scope, cb_dtl_value_set, "set value", 1, None);
    define_accessor(scope, proto, k_val, g_val, s_val);
    super::domcore_elem_fast_api::install_dtl_fast_add_remove(
        scope,
        proto,
        cb_dtl_add,
        cb_dtl_remove,
    );
    if let Some(arr_proto) = get_prop(scope, global, "Array")
        .and_then(as_obj)
        .and_then(|a| get_prop(scope, a, "prototype"))
        .and_then(as_obj)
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
    set_prop(scope, global, "DOMTokenList", ctor.into());
    // Pre-warm the native 11-field IndexedPropertyHandler allocator so snapshot
    // baking exercises every external ref and runtime avoids cold-start builds.
    let _ = fast::get_or_build_dtl_alloc_fn(scope, global);
}

// ============================================================================
// 2. Native wrapper lifetime & direct LayoutStyleHost tree-mutation scan bridge
// ============================================================================

webidl_cb!(fn cb_cache_live(scope, args, mut rv) {
    if let Some(nid) = args.get(0).int32_value(scope)
        && let Some(w) = wrapper_get_fast(scope, nid) {
            rv.set(w.into());
            return;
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
        let (tu, tc, td) = (istr(scope, b"u"), istr(scope, b"c"), istr(scope, b"d"));
        let mk_pairs = |scope: &mut v8::PinScope<'s, '_>,
                        items: &[(i32, Local<'s, v8::String>)]|
         -> Local<'s, v8::Value> {
            if items.is_empty() {
                return empty;
            }
            let arr = v8::Array::new(scope, items.len() as i32);
            for (i, &(nid, ts)) in items.iter().enumerate() {
                let pair = v8::Array::new(scope, 2);
                pair.set_index(scope, 0, v8::Integer::new(scope, nid).into());
                pair.set_index(scope, 1, ts.into());
                arr.set_index(scope, i as u32, pair.into());
            }
            arr.into()
        };
        let ce_items: Vec<_> =
            p.ce.iter()
                .map(|&(n, t)| {
                    (
                        n,
                        match t {
                            2 => tc,
                            3 => td,
                            _ => tu,
                        },
                    )
                })
                .collect();
        let dce_items: Vec<_> = p.dce.iter().map(|&n| (n, td)).collect();
        (mk_pairs(scope, &ce_items), mk_pairs(scope, &dce_items))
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
    let keys: [&[u8]; 14] = [
        b"k", b"c", b"mc", b"mo", b"s", b"l", b"y", b"f", b"e", b"a", b"ce", b"dce", b"nd", b"sc",
    ];
    let names: [Local<Name>; 14] = keys.map(|k| istr(scope, k).into());
    let vals = [
        kv, cv, mcv, mov, sv, lv, yv, fv, ev, empty, ce_v, dce_v, nd_v, sc_v,
    ];
    let null_p: Local<v8::Value> = v8::null(scope).into();
    v8::Object::with_prototype_and_properties(scope, null_p, &names, &vals).into()
}

/// Pure-Rust DOM mutation scan crossing: returns `Some(Some(payload))` on
/// success, `Some(None)` when `scan_remove` fails expected-parent validation,
/// or `None` when `LayoutStyleHost` is unavailable. Avoids allocating any V8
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
    let payload_opt = with_dom_core_tree_host_fast(scope, |c, dom, h| match kind {
        0 => Some(Some(c.scan_append(dom, h, n0, n1, batch))),
        1 => Some(Some(c.scan_insert_before(dom, h, n0, n1, batch))),
        2 => Some(c.scan_remove(dom, h, n0, n1, batch)),
        3 => Some(Some(c.scan_subtree(dom, n0))),
        _ => None,
    })??;
    let Some(payload) = payload_opt else {
        return Some(None);
    };
    match kind {
        0 | 1 => {
            let (anchor, child) = if kind == 0 { (n0, n1) } else { (n1, n0) };
            if payload.conn {
                if !payload.a.is_empty() {
                    wrapper_promote_nids(scope, &payload.a, hint_node);
                }
            } else if !crate::dom_core::mutate::promote_if_live_iframe_fast(
                scope, anchor, child, &payload, hint_node,
            ) && payload.moved_conn
                && !payload.a.is_empty()
            {
                wrapper_demote_nids(scope, &payload.a);
            }
        }
        2 => {
            if !payload.a.is_empty() {
                wrapper_demote_nids(scope, &payload.a);
            } else {
                wrapper_demote_subtree_if_iframes(scope, n0);
            }
        }
        _ => {}
    }
    if kind != 3 && !payload.sc.is_empty() {
        super::domcore_sub::enqueue_slotchange_i32s(scope, global, &payload.sc);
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
    def_hidden_fn(scope, global, "_cacheLive", 1, cb_cache_live);
}

#[inline]
fn detached_append_brands_safe(pbrand: i32, cbrand: i32) -> bool {
    use crate::dom_wrapper::{
        DOM_BRAND_COMMENT, DOM_BRAND_ELEMENT, DOM_BRAND_FRAGMENT, DOM_BRAND_SHADOW_ROOT,
        DOM_BRAND_TEXT, HTML_TAG_FORM, HTML_TAG_IFRAME, HTML_TAG_INPUT, HTML_TAG_LINK,
        HTML_TAG_SCRIPT, HTML_TAG_SELECT, HTML_TAG_STYLE, HTML_TAG_TEMPLATE, dom_brand_tag_id,
    };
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
        // Exclude form-associated / fieldset / legend / script / style / link / template / iframe.
        if ctag == 0
            || matches!(
                ctag,
                HTML_TAG_INPUT
                    | 10
                    | HTML_TAG_FORM
                    | HTML_TAG_SELECT
                    | 15
                    | HTML_TAG_SCRIPT
                    | HTML_TAG_STYLE
                    | HTML_TAG_LINK
                    | HTML_TAG_TEMPLATE
                    | HTML_TAG_IFRAME
                    | 80
                    | 81
                    | 82
                    | 83
            )
        {
            return false;
        }
    } else if (cbrand & (DOM_BRAND_TEXT | DOM_BRAND_COMMENT)) == 0 {
        return false;
    }
    true
}

/// Pre-unpacked zero-TLS fast path for `frag.appendChild(div)` and detached
/// plain appends across both main-doc (`foreign_doc_state == 0`) and live-iframe
/// realms (`foreign_doc_state == 1`), when the caller already unpacked
/// `(pnid, pbrand)` and `(cnid, cbrand)`.
#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) fn try_append_child_detached_packed(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    pnid: i32,
    pbrand: i32,
    child: Local<'_, v8::Object>,
    cnid: i32,
    cbrand: i32,
) -> bool {
    if pnid < 0 || cnid < 0 || pnid == cnid || !detached_append_brands_safe(pbrand, cbrand) {
        return false;
    }
    let Some((fstate, _)) = crate::dom_wrapper::cached_realm_doc_flags(scope) else {
        return false;
    };
    if fstate == 0 {
        let Some(has_gc) = crate::dom_wrapper::detached_append_realm_ready(scope) else {
            return false;
        };
        if with_dom_core_tree_host_fast(scope, |c, dom, h| {
            c.append_child_detached_fast(dom, h, pnid, cnid, false)
        }) == Some(true)
        {
            if has_gc {
                drain_pending_gc(scope);
            }
            return true;
        }
        let global = scope.get_current_context().global(scope);
        if !super::selection_text::has_live_ranges(scope, global)
            && with_dom_core_tree_host_fast(scope, |c, dom, h| {
                c.append_child_detached_fast(dom, h, pnid, cnid, true)
            }) == Some(true)
        {
            if has_gc {
                drain_pending_gc(scope);
            }
            return true;
        }
        return false;
    }
    if fstate != 1 {
        return false;
    }
    let Some(has_gc) = crate::dom_core::mutate::check_detached_iframe_fast(scope, pnid, cnid)
    else {
        return false;
    };
    let same_od = match (
        crate::webidl::core::v8_util::owner_doc_get(scope, this.into()),
        crate::webidl::core::v8_util::owner_doc_get(scope, child.into()),
    ) {
        (None, None) => true,
        (Some(a), Some(b)) => a.strict_equals(b),
        _ => false,
    };
    if same_od
        && with_dom_core_tree_host_fast(scope, |c, dom, h| {
            c.append_child_detached_fast(dom, h, pnid, cnid, false)
        }) == Some(true)
    {
        if has_gc {
            drain_pending_gc(scope);
        }
        return true;
    }
    false
}

/// Zero-`global` / zero-`sr_slot_arr` fast path for detached plain appends.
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
    try_append_child_detached_packed(scope, this, pnid, pbrand, child, cnid, cbrand)
}
