//! Native WebIDL UIEvent family (`UIEvent`, `MouseEvent`, `WheelEvent`,
//! `KeyboardEvent`, `InputEvent`, `FocusEvent`, `CompositionEvent`,
//! `PointerEvent`, and `__diting_uiOffset`) (Phase C3c-2).
//! Replaces `platform/uievent.impl.js`.

use super::uievent_defs::{
    CLS_NAMES, MOD_ALT, MOD_ALT_GRAPH, MOD_CAPS_LOCK, MOD_CTRL, MOD_FN, MOD_FN_LOCK, MOD_HYPER,
    MOD_META, MOD_NUM_LOCK, MOD_SCROLL_LOCK, MOD_SHIFT, MOD_SUPER, MOD_SYMBOL, MOD_SYMBOL_LOCK,
    MOD_TAG_BASE, SLOT_COMP_DATA, SLOT_DETAIL, SLOT_INPUT_DATA, SLOT_INPUT_DATA_TRANSFER,
    SLOT_INPUT_IS_COMPOSING, SLOT_INPUT_TYPE, SLOT_KEY_CHAR_CODE, SLOT_KEY_CODE,
    SLOT_KEY_IS_COMPOSING, SLOT_KEY_KEY, SLOT_KEY_KEY_CODE, SLOT_KEY_LOCATION, SLOT_KEY_REPEAT,
    SLOT_KIND, SLOT_LAZY_OFF_NID, SLOT_MOD_BITS, SLOT_MOUSE_BUTTON, SLOT_MOUSE_BUTTONS,
    SLOT_MOUSE_CLIENT_X, SLOT_MOUSE_CLIENT_Y, SLOT_MOUSE_MOVEMENT_X, SLOT_MOUSE_MOVEMENT_Y,
    SLOT_MOUSE_SCREEN_X, SLOT_MOUSE_SCREEN_Y, SLOT_OFF_X, SLOT_OFF_Y, SLOT_PTR_ALT_ANGLE,
    SLOT_PTR_AZ_ANGLE, SLOT_PTR_HEIGHT, SLOT_PTR_ID, SLOT_PTR_IS_PRIMARY, SLOT_PTR_PERSIST_DEV_ID,
    SLOT_PTR_PRESSURE, SLOT_PTR_TANG_PRESSURE, SLOT_PTR_TILT_X, SLOT_PTR_TILT_Y, SLOT_PTR_TWIST,
    SLOT_PTR_TYPE, SLOT_PTR_WIDTH, SLOT_RELATED_TARGET, SLOT_SOURCE_CAPS, SLOT_VIEW,
    SLOT_WHEEL_DELTA_MODE, SLOT_WHEEL_DELTA_X, SLOT_WHEEL_DELTA_Y, SLOT_WHEEL_DELTA_Z,
    SLOT_WHEEL_MOMENTUM, UiDefault, UiTarget, chain_for, conv_event_target, conv_window,
    convert_ui_val, kind_for, slot_len_for, spherical_to_tilt, tilt_to_spherical, wrap_int,
};
use crate::webidl::core::convert::{dom_string, fail, illegal_invocation};
use crate::webidl::core::v8_helpers::priv_set_fn;
use crate::webidl::core::v8_util::{
    as_arr, as_obj, istr, priv_get, priv_key_bytes, priv_set, priv_set_val, webidl_cb,
};
use crate::webidl::core::value_families::{
    build_sub_iface, call_method, define_method_on, require_args, require_new, seal_iface,
};
use crate::webidl::finalize::finalize_core::obj_helpers;
use crate::webidl::finalize::finalize_window::{RawCb, define_accessor, make_native_fn};
use v8::{FunctionCallbackArguments, Local, Name, PropertyAttribute};

const PRIV_UIEVENT_SLOT: &[u8] = b"diting#uievent_slot";
const PRIV_UIEVENT_MOUSE_CTOR: &[u8] = b"diting#uievent_mouse_ctor";
const PRIV_UIEVENT_MOUSE_PROTO: &[u8] = b"diting#uievent_mouse_proto";
const PRIV_UIEVENT_FOCUS_CTOR: &[u8] = b"diting#uievent_focus_ctor";
const PRIV_UIEVENT_FOCUS_PROTO: &[u8] = b"diting#uievent_focus_proto";

crate::webidl::core::v8_util::ext_refs!(=>
    cb_uievent_ctor, cb_uievent_slot_getter, cb_uievent_derived_getter,
    cb_uievent_get_mod_state, cb_uievent_empty_array, cb_uievent_init_ui, cb_uievent_init_mouse,
    cb_uievent_init_key, cb_uievent_init_comp, cb_uievent_set_offset, cb_uievent_null_getter,
    cb_uievent_which_getter,
);

#[inline]
fn slot_priv_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    priv_key_bytes(scope, PRIV_UIEVENT_SLOT)
}

#[inline]
fn get_slot_opt<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Array>> {
    let pk = slot_priv_key(scope);
    obj.get_private(scope, pk).and_then(as_arr)
}

fn get_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Array>> {
    if let Some(o) = as_obj(this)
        && let Some(arr) = get_slot_opt(scope, o)
    {
        return Some(arr);
    }
    illegal_invocation(scope);
    None
}

const PRIV_NEG_SCROLL_X: &[u8] = b"__diting_neg_scroll_x";
const PRIV_NEG_SCROLL_Y: &[u8] = b"__diting_neg_scroll_y";

#[inline]
fn root_has_neg_scroll(scope: &mut v8::PinScope<'_, '_>, nid: i32, x: bool) -> bool {
    if nid < 0 {
        return false;
    }
    let Some(el) = crate::dom_wrapper::wrapper_get_fast(scope, nid) else {
        return false;
    };
    let key = if x {
        PRIV_NEG_SCROLL_X
    } else {
        PRIV_NEG_SCROLL_Y
    };
    priv_get(scope, el, key)
        .and_then(|v| v.number_value(scope))
        .is_some_and(|n| n.is_finite() && n != 0.0)
}

fn find_root_and_body_nids(tree: &diting_dom::DomTree, iframe_root_nid: Option<i32>) -> (i32, i32) {
    let view = tree.read_view();
    let doc_el = match iframe_root_nid {
        Some(rnid) if rnid >= 0 => Some(diting_dom::NodeId::new(rnid as u32)),
        Some(_) => None,
        None => {
            let mut cur = view.get(tree.document()).and_then(|n| n.first_child);
            let mut found = None;
            while let Some(cid) = cur {
                let Some(cn) = view.get(cid) else {
                    break;
                };
                if cn.as_element().is_some() {
                    found = Some(cid);
                    break;
                }
                cur = cn.next_sibling;
            }
            found
        }
    };
    let Some(root_id) = doc_el else {
        return (-1, -1);
    };
    let mut body_nid = -1i32;
    let mut cur = view.get(root_id).and_then(|n| n.first_child);
    while let Some(cid) = cur {
        let Some(cn) = view.get(cid) else {
            break;
        };
        if cn.as_element().is_some_and(|e| e.local.as_str() == "body") {
            body_nid = cid.raw() as i32;
            break;
        }
        cur = cn.next_sibling;
    }
    (root_id.raw() as i32, body_nid)
}

#[cold]
#[inline(never)]
fn scroll_offset_on_win(
    scope: &mut v8::PinScope<'_, '_>,
    win: Local<'_, v8::Object>,
    x: bool,
) -> f64 {
    let (k1, k2) = if x {
        (b"scrollX".as_slice(), b"pageXOffset".as_slice())
    } else {
        (b"scrollY".as_slice(), b"pageYOffset".as_slice())
    };
    for k in [k1, k2] {
        let sk = istr(scope, k);
        if let Some(v) = win.get(scope, sk.into())
            && v.is_number()
            && let Some(n) = v.number_value(scope)
            && n.is_finite()
        {
            if n != 0.0 {
                return n;
            }
            break;
        }
    }
    let dk = istr(scope, b"document");
    if let Some(doc) = win.get(scope, dk.into()).and_then(as_obj) {
        let prop = istr(scope, if x { b"scrollLeft" } else { b"scrollTop" });
        for rk in [
            b"scrollingElement".as_slice(),
            b"documentElement".as_slice(),
        ] {
            let rks = istr(scope, rk);
            if let Some(r) = doc.get(scope, rks.into()).and_then(as_obj)
                && let Some(n) = r
                    .get(scope, prop.into())
                    .and_then(|v| v.number_value(scope))
                    .filter(|n| n.is_finite() && *n != 0.0)
            {
                return n;
            }
        }
    }
    0.0
}

#[cold]
#[inline(never)]
fn scroll_offset_js(scope: &mut v8::PinScope<'_, '_>, x: bool) -> f64 {
    let global = scope.get_current_context().global(scope);
    let (k1, k2) = if x {
        (b"scrollX".as_slice(), b"pageXOffset".as_slice())
    } else {
        (b"scrollY".as_slice(), b"pageYOffset".as_slice())
    };
    for k in [k1, k2] {
        let sk = istr(scope, k);
        if let Some(v) = global.get(scope, sk.into())
            && v.is_number()
            && let Some(n) = v.number_value(scope)
            && n.is_finite()
        {
            return n;
        }
    }
    0.0
}

/// Resolve the owning iframe `_IframeWindow` for an event (even when invoked
/// through `cb_xo_proto_fn_forward` where `scope.get_current_context()` is
/// `top_global`). Returns `Some(None)` when the event's `view` explicitly names
/// `top_global`, `Some(Some(iwin))` when owned by a child iframe, and `None`
/// to fall back to the current context's global.
fn event_owning_win<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
    s: Local<'_, v8::Array>,
) -> Option<Option<Local<'s, v8::Object>>> {
    let this = Local::new(scope, this);
    let cur_global = scope.get_current_context().global(scope);
    let top_global =
        crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, cur_global)
            .unwrap_or(cur_global);
    if let Some(view_obj) = s.get_index(scope, SLOT_VIEW).and_then(as_obj) {
        let uw = crate::webidl::iframe::iframe_context::unwrap_iframe_win(scope, view_obj);
        if uw.strict_equals(top_global.into()) {
            return Some(None);
        }
        return Some(Some(uw));
    }
    if let Some(st) = crate::native::event::state_of(scope, this)
        && let Some(tgt) = st
            .get_index(scope, crate::native::event::S_TARGET)
            .and_then(as_obj)
    {
        let ntk = istr(scope, b"nodeType");
        let doc_opt = if tgt
            .get(scope, ntk.into())
            .and_then(|v| v.int32_value(scope))
            == Some(9)
        {
            Some(tgt)
        } else {
            let odk = istr(scope, b"ownerDocument");
            let od2k = istr(scope, b"_ownerDoc");
            tgt.get(scope, odk.into())
                .and_then(as_obj)
                .or_else(|| tgt.get(scope, od2k.into()).and_then(as_obj))
        };
        if let Some(doc) = doc_opt {
            if let Some(ifr) = priv_get(scope, doc, b"diting#iframeEl").and_then(as_obj)
                && let Some(iwin) = priv_get(scope, ifr, b"diting#iframeWin").and_then(as_obj)
            {
                let uw = crate::webidl::iframe::iframe_context::unwrap_iframe_win(scope, iwin);
                return Some(Some(uw));
            }
            let wk = istr(scope, b"_win");
            if let Some(w) = doc.get(scope, wk.into()).and_then(as_obj)
                && !w.strict_equals(top_global.into())
            {
                let uw = crate::webidl::iframe::iframe_context::unwrap_iframe_win(scope, w);
                return Some(Some(uw));
            }
        }
    }
    if let Some(iwin) =
        crate::webidl::iframe::iframe_context::object_iframe_win(scope, top_global, this)
    {
        return Some(Some(iwin));
    }
    let entered_diff = {
        let cur_ctx = scope.get_current_context();
        let entered = scope.get_entered_or_microtask_context();
        (entered != cur_ctx).then(|| v8::Global::new(scope, entered))
    };
    if let Some(eg) = entered_diff {
        let entered = Local::new(scope, &eg);
        let eg_global = entered.global(scope);
        if let Some(iwin) =
            crate::webidl::iframe::iframe_context::win_for_child_global(scope, eg_global)
        {
            return Some(Some(iwin));
        }
    }
    None
}

fn scroll_offset_for_event(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    s: Local<'_, v8::Array>,
    x: bool,
) -> f64 {
    if crate::dom_wrapper::has_child_iframes(scope)
        && let Some(owner) = event_owning_win(scope, this, s)
    {
        return match owner {
            Some(iwin) => scroll_offset_on_win(scope, iwin, x),
            None => {
                let cur_g = scope.get_current_context().global(scope);
                let top_g = crate::webidl::iframe::iframe_context::top_global_for_child_global(
                    scope, cur_g,
                )
                .unwrap_or(cur_g);
                if cur_g.strict_equals(top_g.into()) {
                    scroll_offset(scope, x)
                } else {
                    scroll_offset_on_win(scope, top_g, x)
                }
            }
        };
    }
    scroll_offset(scope, x)
}

fn scroll_offset(scope: &mut v8::PinScope<'_, '_>, x: bool) -> f64 {
    let global = scope.get_current_context().global(scope);
    let is_child_iframe = crate::dom_wrapper::has_child_iframes(scope)
        && crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, global)
            .is_some();
    if is_child_iframe {
        if let Some(rnid) = crate::dom_wrapper::single_iframe_root_nid(scope)
            && let Some((0, (doc_el, body_nid))) =
                crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
                    (h.0.scroll_gen(), find_root_and_body_nids(h.0, Some(rnid)))
                })
            && !root_has_neg_scroll(scope, doc_el, x)
            && !root_has_neg_scroll(scope, body_nid, x)
        {
            return 0.0;
        }
    } else if let Some((scroll_gen, (doc_el, body_nid))) =
        crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
            (h.0.scroll_gen(), find_root_and_body_nids(h.0, None))
        })
        && let Some((msx, msy)) =
            crate::layout_host::with_layout_host_ref(scope, |h| h.scroll_pos(doc_el.max(0), true))
        && (if x { msx } else { msy }) == 0.0
        && (scroll_gen == 0
            || body_nid < 0
            || crate::layout_host::with_layout_host_ref(scope, |h| h.scroll_pos(body_nid, false))
                .is_some_and(|(bsx, bsy)| (if x { bsx } else { bsy }) == 0.0))
        && !root_has_neg_scroll(scope, doc_el, x)
        && !root_has_neg_scroll(scope, body_nid, x)
    {
        return 0.0;
    }
    scroll_offset_js(scope, x)
}

fn legacy_init<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    ev: Local<'a, v8::Object>,
    args: &FunctionCallbackArguments<'_>,
) -> bool {
    if let Some(st) = crate::native::event::state_of(scope, ev) {
        if st
            .get_index(scope, crate::native::event::S_PHASE)
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0)
            != 0
        {
            return false;
        }
    } else {
        let epk = istr(scope, b"eventPhase");
        if ev
            .get(scope, epk.into())
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0)
            != 0
        {
            return false;
        }
    }
    let a0 = args.get(0);
    let t_js: Local<v8::Value> = if a0.is_string() {
        a0
    } else {
        let Some(t) = dom_string(scope, a0, "") else {
            return false;
        };
        v8::String::new(scope, &t).unwrap().into()
    };
    let b: Local<v8::Value> = v8::Boolean::new(scope, args.get(1).boolean_value(scope)).into();
    let c: Local<v8::Value> = v8::Boolean::new(scope, args.get(2).boolean_value(scope)).into();
    call_method(scope, ev, "initEvent", &[t_js, b, c]);
    true
}

// ---------------------------------------------------------------------------
// Callbacks
// ---------------------------------------------------------------------------

webidl_cb!(fn cb_uievent_ctor(scope, args, mut rv) -> Option<()> {
    let cls_id = args.data().uint32_value(scope).unwrap_or(0) as usize;
    let name = CLS_NAMES[cls_id];
    let pre = format!("Failed to construct '{name}'");

    if !require_new(scope, &args, &pre) {
        return None;
    }
    if !require_args(scope, args.length(), 1, &pre) {
        return None;
    }
    let a0 = args.get(0);
    let ty_js: Local<v8::String> = if let Ok(s) = Local::<v8::String>::try_from(a0) {
        s
    } else {
        let ev_type = dom_string(scope, a0, &pre)?;
        v8::String::new(scope, &ev_type).unwrap()
    };
    let init = args.get(1);
    let chain = chain_for(cls_id);
    let last_dict = chain[chain.len() - 1].dict_name;
    let init_obj = if init.is_undefined() || init.is_null() {
        None
    } else if init.is_object() || init.is_function() {
        as_obj(init)
    } else {
        fail(
            scope,
            &format!("The provided value is not of type '{last_dict}'."),
            Some(&pre),
        );
        return None;
    };

    let this = args.this();
    // Brand `this` directly in Rust (zero `Reflect.construct` bounce and zero
    // `ev_args` array allocation). `args.this()` already has `new.target.prototype`
    // because `build_sub_iface` installs a `FunctionTemplate` constructor.
    if !crate::native::event::init_event_from_dict_on_obj(scope, this, ty_js, init_obj) {
        return None;
    }

    let len = slot_len_for(cls_id);
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let null: Local<v8::Value> = v8::null(scope).into();
    let zero: Local<v8::Value> = v8::Integer::new(scope, 0).into();
    let f_false: Local<v8::Value> = v8::Boolean::new(scope, false).into();
    let empty: Local<v8::Value> = istr(scope, b"").into();
    let neg1: Local<v8::Value> = v8::Integer::new(scope, -1).into();
    let mut slots: [Local<v8::Value>; 32] = [undef; 32];
    slots[SLOT_KIND as usize] = v8::Integer::new(scope, kind_for(cls_id)).into();
    slots[SLOT_LAZY_OFF_NID as usize] = neg1;
    if len > SLOT_MOD_BITS as usize {
        slots[SLOT_MOD_BITS as usize] = zero;
    }
    if len > SLOT_RELATED_TARGET as usize {
        slots[SLOT_RELATED_TARGET as usize] = null;
    }

    let mut mod_bits: u32 = 0;
    if let Some(io) = init_obj {
        for dict in chain {
            for field in dict.fields {
                let fk = istr(scope, field.name.as_bytes());
                let raw = io.get(scope, fk.into())?;
                match field.target {
                    UiTarget::ModBit(bit) => {
                        if !raw.is_undefined() && raw.boolean_value(scope) {
                            mod_bits |= 1u32 << bit;
                        }
                    }
                    UiTarget::Slot(idx) => {
                        let val = if raw.is_undefined() {
                            match field.default {
                                UiDefault::Bool(false) => f_false,
                                UiDefault::Bool(true) => v8::Boolean::new(scope, true).into(),
                                UiDefault::Int(0) => zero,
                                UiDefault::Int(i) => v8::Integer::new(scope, i).into(),
                                UiDefault::Float(f) => v8::Number::new(scope, f).into(),
                                UiDefault::EmptyStr => empty,
                                UiDefault::Null => null,
                                UiDefault::Undef => undef,
                            }
                        } else {
                            let fpre = format!(
                                "{pre}: Failed to read the '{}' property from '{}'",
                                field.name, dict.dict_name
                            );
                            convert_ui_val(scope, field.conv, raw, &fpre)?
                        };
                        slots[idx as usize] = val;
                    }
                }
            }
        }
    } else {
        for dict in chain {
            for field in dict.fields {
                if let UiTarget::Slot(idx) = field.target {
                    slots[idx as usize] = match field.default {
                        UiDefault::Bool(false) => f_false,
                        UiDefault::Bool(true) => v8::Boolean::new(scope, true).into(),
                        UiDefault::Int(0) => zero,
                        UiDefault::Int(i) => v8::Integer::new(scope, i).into(),
                        UiDefault::Float(f) => v8::Number::new(scope, f).into(),
                        UiDefault::EmptyStr => empty,
                        UiDefault::Null => null,
                        UiDefault::Undef => undef,
                    };
                }
            }
        }
    }

    if len > SLOT_MOD_BITS as usize && mod_bits != 0 {
        slots[SLOT_MOD_BITS as usize] = v8::Integer::new_from_unsigned(scope, mod_bits).into();
    }

    if cls_id == 7 {
        let tx_v = slots[SLOT_PTR_TILT_X as usize];
        let ty_v = slots[SLOT_PTR_TILT_Y as usize];
        let alt_v = slots[SLOT_PTR_ALT_ANGLE as usize];
        let az_v = slots[SLOT_PTR_AZ_ANGLE as usize];
        let has_tilt = !tx_v.is_undefined() || !ty_v.is_undefined();
        let has_ang = !alt_v.is_undefined() || !az_v.is_undefined();

        let mut tx = if tx_v.is_undefined() {
            None
        } else {
            tx_v.number_value(scope)
        };
        let mut ty = if ty_v.is_undefined() {
            None
        } else {
            ty_v.number_value(scope)
        };
        let mut alt = if alt_v.is_undefined() {
            None
        } else {
            alt_v.number_value(scope)
        };
        let mut az = if az_v.is_undefined() {
            None
        } else {
            az_v.number_value(scope)
        };

        if has_ang && !has_tilt {
            let (ntx, nty) = spherical_to_tilt(
                alt.unwrap_or(std::f64::consts::FRAC_PI_2),
                az.unwrap_or(0.0),
            );
            tx = Some(ntx);
            ty = Some(nty);
        }
        let tx_f = tx.unwrap_or(0.0);
        let ty_f = ty.unwrap_or(0.0);
        slots[SLOT_PTR_TILT_X as usize] = v8::Number::new(scope, tx_f).into();
        slots[SLOT_PTR_TILT_Y as usize] = v8::Number::new(scope, ty_f).into();

        if !has_ang || alt.is_none() || az.is_none() {
            let (nalt, naz) = tilt_to_spherical(tx_f, ty_f);
            if alt.is_none() {
                alt = Some(nalt);
            }
            if az.is_none() {
                az = Some(naz);
            }
        }
        slots[SLOT_PTR_ALT_ANGLE as usize] = v8::Number::new(scope, alt.unwrap_or(0.0)).into();
        slots[SLOT_PTR_AZ_ANGLE as usize] = v8::Number::new(scope, az.unwrap_or(0.0)).into();
    }

    let arr = v8::Array::new_with_elements(scope, &slots[..len]);
    priv_set_val(scope, this.into(), PRIV_UIEVENT_SLOT, arr.into());
    rv.set(this.into());
});

webidl_cb!(fn cb_uievent_slot_getter(scope, args, mut rv) -> Option<()> {
    let tag = args.data().int32_value(scope).unwrap_or(-1);
    let s = get_slot(scope, args.this().into())?;
    if tag >= MOD_TAG_BASE {
        let bit = (tag - MOD_TAG_BASE) as u32;
        let bits = s
            .get_index(scope, SLOT_MOD_BITS)
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        rv.set_bool((bits & (1u32 << bit)) != 0);
        return None;
    }
    if tag >= 0
        && let Some(v) = s.get_index(scope, tag as u32)
    {
        let out = if tag as u32 == SLOT_RELATED_TARGET {
            super::event_hooks::retarget_value_for_event(scope, args.this(), v)
        } else {
            v
        };
        rv.set(out);
    }
});

webidl_cb!(fn cb_uievent_null_getter(scope, args, mut rv) {
    if get_slot(scope, args.this().into()).is_none() {
        return;
    }
    rv.set_null();
});

webidl_cb!(fn cb_uievent_which_getter(scope, args, mut rv) -> Option<()> {
    let s = get_slot(scope, args.this().into())?;
    let kind = s
        .get_index(scope, SLOT_KIND)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let val = match kind {
        1 => {
            s.get_index(scope, SLOT_MOUSE_BUTTON)
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0)
                + 1.0
        }
        2 => s
            .get_index(scope, SLOT_KEY_KEY_CODE)
            .and_then(|v| v.number_value(scope))
            .unwrap_or(0.0),
        _ => 0.0,
    };
    rv.set_double(val);
});

webidl_cb!(fn cb_uievent_derived_getter(scope, args, mut rv) -> Option<()> {
    let tag = args.data().int32_value(scope).unwrap_or(-1);
    let this = args.this();
    let s = get_slot(scope, this.into())?;
    let read_f = |sc: &mut v8::PinScope<'_, '_>, idx: u32| -> f64 {
        s.get_index(sc, idx)
            .and_then(|v| v.number_value(sc))
            .unwrap_or(0.0)
    };
    let out = match tag {
        0 => read_f(scope, SLOT_MOUSE_CLIENT_X) + scroll_offset_for_event(scope, this, s, true),
        1 => read_f(scope, SLOT_MOUSE_CLIENT_Y) + scroll_offset_for_event(scope, this, s, false),
        2 | 3 => {
            let want_idx = if tag == 2 { SLOT_OFF_X } else { SLOT_OFF_Y };
            if let Some(v) = s.get_index(scope, want_idx).filter(|v| !v.is_undefined()) {
                rv.set(v);
                return None;
            }
            let lazy_nid = s
                .get_index(scope, SLOT_LAZY_OFF_NID)
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(-1);
            let mut cached_scroll: Option<(f64, f64)> = None;
            if lazy_nid >= 0 {
                // Consume the lazy origin thunk once so subsequent reads never
                // re-run layout even if `event_offset` returns None.
                let neg1: Local<v8::Value> = v8::Integer::new(scope, -1).into();
                s.set_index(scope, SLOT_LAZY_OFF_NID, neg1);
                let cx = read_f(scope, SLOT_MOUSE_CLIENT_X);
                let cy = read_f(scope, SLOT_MOUSE_CLIENT_Y);
                let sx = scroll_offset_for_event(scope, this, s, true);
                let sy = scroll_offset_for_event(scope, this, s, false);
                cached_scroll = Some((sx, sy));
                if let Some([ox, oy]) = crate::layout_host::with_layout_host_ref(scope, |h| {
                    h.event_offset(lazy_nid, (cx + sx) as f32, (cy + sy) as f32)
                })
                .flatten()
                    && ox.is_finite()
                    && oy.is_finite()
                {
                    let vox: Local<v8::Value> = v8::Number::new(scope, ox).into();
                    let voy: Local<v8::Value> = v8::Number::new(scope, oy).into();
                    s.set_index(scope, SLOT_OFF_X, vox);
                    s.set_index(scope, SLOT_OFF_Y, voy);
                    rv.set(if tag == 2 { vox } else { voy });
                    return None;
                }
            }
            if tag == 2 {
                let sx = cached_scroll
                    .map_or_else(|| scroll_offset_for_event(scope, this, s, true), |(sx, _)| sx);
                read_f(scope, SLOT_MOUSE_CLIENT_X) + sx
            } else {
                let sy = cached_scroll
                    .map_or_else(|| scroll_offset_for_event(scope, this, s, false), |(_, sy)| sy);
                read_f(scope, SLOT_MOUSE_CLIENT_Y) + sy
            }
        }
        4 => {
            let t = read_f(scope, SLOT_WHEEL_DELTA_X).trunc();
            if t == 0.0 { 0.0 } else { t }
        }
        5 => {
            let t = read_f(scope, SLOT_WHEEL_DELTA_Y).trunc();
            if t == 0.0 { 0.0 } else { t }
        }
        6 => {
            let dy = read_f(scope, SLOT_WHEEL_DELTA_Y).trunc();
            let dx = read_f(scope, SLOT_WHEEL_DELTA_X).trunc();
            let r = if dy != 0.0 { dy } else { dx };
            if r == 0.0 { 0.0 } else { r }
        }
        _ => 0.0,
    };
    rv.set_double(out);
});

webidl_cb!(fn cb_uievent_get_mod_state(scope, args, mut rv) -> Option<()> {
    let tag = args.data().int32_value(scope).unwrap_or(0);
    let cls = if tag == 0 {
        "MouseEvent"
    } else {
        "KeyboardEvent"
    };
    let pre = format!("Failed to execute 'getModifierState' on '{cls}'");
    let s = get_slot(scope, args.this().into())?;
    if !require_args(scope, args.length(), 1, &pre) {
        return None;
    }
    let k = dom_string(scope, args.get(0), &pre)?;
    let bit = match k.as_str() {
        "Control" => Some(MOD_CTRL),
        "Shift" => Some(MOD_SHIFT),
        "Alt" => Some(MOD_ALT),
        "Meta" => Some(MOD_META),
        "AltGraph" => Some(MOD_ALT_GRAPH),
        "CapsLock" => Some(MOD_CAPS_LOCK),
        "Fn" => Some(MOD_FN),
        "FnLock" => Some(MOD_FN_LOCK),
        "Hyper" => Some(MOD_HYPER),
        "NumLock" => Some(MOD_NUM_LOCK),
        "ScrollLock" => Some(MOD_SCROLL_LOCK),
        "Super" => Some(MOD_SUPER),
        "Symbol" => Some(MOD_SYMBOL),
        "SymbolLock" => Some(MOD_SYMBOL_LOCK),
        _ => None,
    };
    let res = bit.is_some_and(|b| {
        let bits = s
            .get_index(scope, SLOT_MOD_BITS)
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        (bits & (1u32 << b)) != 0
    });
    rv.set_bool(res);
});

webidl_cb!(fn cb_uievent_empty_array(scope, args, mut rv) {
    if get_slot(scope, args.this().into()).is_none() {
        return;
    }
    rv.set(v8::Array::new(scope, 0).into());
});

webidl_cb!(fn cb_uievent_init_ui(scope, args) -> Option<()> {
    let pre = "Failed to execute 'initUIEvent' on 'UIEvent'";
    if !require_args(scope, args.length(), 1, pre) {
        return None;
    }
    let s = get_slot(scope, args.this().into())?;
    if !legacy_init(scope, args.this(), &args) {
        return None;
    }
    let view = conv_window(scope, args.get(3), &format!("{pre}: parameter 4"))?;
    let detail_n = args.get(4).number_value(scope).unwrap_or(f64::NAN);
    s.set_index(scope, SLOT_VIEW, view);
    let dv: Local<v8::Value> = v8::Number::new(scope, wrap_int(detail_n, 32, true)).into();
    s.set_index(scope, SLOT_DETAIL, dv);
});

webidl_cb!(fn cb_uievent_init_mouse(scope, args) -> Option<()> {
    let pre = "Failed to execute 'initMouseEvent' on 'MouseEvent'";
    if !require_args(scope, args.length(), 1, pre) {
        return None;
    }
    let s = get_slot(scope, args.this().into())?;
    if !legacy_init(scope, args.this(), &args) {
        return None;
    }
    let view = conv_window(scope, args.get(3), &format!("{pre}: parameter 4"))?;
    let detail_n = args.get(4).number_value(scope).unwrap_or(f64::NAN);
    let trunc_or_0 = |v: Local<v8::Value>, sc: &mut v8::PinScope<'_, '_>| -> f64 {
        let n = v.number_value(sc).unwrap_or(0.0);
        if n == 0.0 || n.is_nan() {
            0.0
        } else {
            let t = n.trunc();
            if t == 0.0 { 0.0 } else { t }
        }
    };
    let sx = trunc_or_0(args.get(5), scope);
    let sy = trunc_or_0(args.get(6), scope);
    let cx = trunc_or_0(args.get(7), scope);
    let cy = trunc_or_0(args.get(8), scope);
    let btn = wrap_int(
        args.get(13).number_value(scope).unwrap_or(f64::NAN),
        16,
        true,
    );
    let rt = conv_event_target(scope, args.get(14), &format!("{pre}: parameter 15"))?;
    let mut bits = s
        .get_index(scope, SLOT_MOD_BITS)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    bits &= !((1u32 << MOD_CTRL) | (1u32 << MOD_ALT) | (1u32 << MOD_SHIFT) | (1u32 << MOD_META));
    if args.get(9).boolean_value(scope) {
        bits |= 1u32 << MOD_CTRL;
    }
    if args.get(10).boolean_value(scope) {
        bits |= 1u32 << MOD_ALT;
    }
    if args.get(11).boolean_value(scope) {
        bits |= 1u32 << MOD_SHIFT;
    }
    if args.get(12).boolean_value(scope) {
        bits |= 1u32 << MOD_META;
    }
    s.set_index(scope, SLOT_VIEW, view);
    let det_v: Local<v8::Value> = v8::Number::new(scope, wrap_int(detail_n, 32, true)).into();
    let sx_v: Local<v8::Value> = v8::Number::new(scope, sx).into();
    let sy_v: Local<v8::Value> = v8::Number::new(scope, sy).into();
    let cx_v: Local<v8::Value> = v8::Number::new(scope, cx).into();
    let cy_v: Local<v8::Value> = v8::Number::new(scope, cy).into();
    let btn_v: Local<v8::Value> = v8::Number::new(scope, btn).into();
    let bits_v: Local<v8::Value> = v8::Integer::new_from_unsigned(scope, bits).into();
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let neg1: Local<v8::Value> = v8::Integer::new(scope, -1).into();
    s.set_index(scope, SLOT_DETAIL, det_v);
    s.set_index(scope, SLOT_MOUSE_SCREEN_X, sx_v);
    s.set_index(scope, SLOT_MOUSE_SCREEN_Y, sy_v);
    s.set_index(scope, SLOT_MOUSE_CLIENT_X, cx_v);
    s.set_index(scope, SLOT_MOUSE_CLIENT_Y, cy_v);
    s.set_index(scope, SLOT_MOD_BITS, bits_v);
    s.set_index(scope, SLOT_MOUSE_BUTTON, btn_v);
    s.set_index(scope, SLOT_RELATED_TARGET, rt);
    s.set_index(scope, SLOT_OFF_X, undef);
    s.set_index(scope, SLOT_OFF_Y, undef);
    s.set_index(scope, SLOT_LAZY_OFF_NID, neg1);
});

webidl_cb!(fn cb_uievent_init_key(scope, args) -> Option<()> {
    let pre = "Failed to execute 'initKeyboardEvent' on 'KeyboardEvent'";
    if !require_args(scope, args.length(), 1, pre) {
        return None;
    }
    let s = get_slot(scope, args.this().into())?;
    if !legacy_init(scope, args.this(), &args) {
        return None;
    }
    let view = conv_window(scope, args.get(3), &format!("{pre}: parameter 4"))?;
    let loc = wrap_int(
        args.get(5).number_value(scope).unwrap_or(f64::NAN),
        32,
        false,
    );
    let mut bits = s
        .get_index(scope, SLOT_MOD_BITS)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    bits &= !((1u32 << MOD_CTRL) | (1u32 << MOD_ALT) | (1u32 << MOD_SHIFT) | (1u32 << MOD_META));
    if args.get(6).boolean_value(scope) {
        bits |= 1u32 << MOD_CTRL;
    }
    if args.get(7).boolean_value(scope) {
        bits |= 1u32 << MOD_ALT;
    }
    if args.get(8).boolean_value(scope) {
        bits |= 1u32 << MOD_SHIFT;
    }
    if args.get(9).boolean_value(scope) {
        bits |= 1u32 << MOD_META;
    }
    let lv: Local<v8::Value> = v8::Number::new(scope, loc).into();
    let bits_v: Local<v8::Value> = v8::Integer::new_from_unsigned(scope, bits).into();
    s.set_index(scope, SLOT_VIEW, view);
    s.set_index(scope, SLOT_KEY_LOCATION, lv);
    s.set_index(scope, SLOT_MOD_BITS, bits_v);
});

webidl_cb!(fn cb_uievent_init_comp(scope, args) -> Option<()> {
    let pre = "Failed to execute 'initCompositionEvent' on 'CompositionEvent'";
    if !require_args(scope, args.length(), 1, pre) {
        return None;
    }
    let s = get_slot(scope, args.this().into())?;
    if !legacy_init(scope, args.this(), &args) {
        return None;
    }
    let view = conv_window(scope, args.get(3), &format!("{pre}: parameter 4"))?;
    let data = if args.get(4).is_undefined() {
        String::new()
    } else {
        dom_string(scope, args.get(4), "")?
    };
    s.set_index(scope, SLOT_VIEW, view);
    let dv: Local<v8::Value> = v8::String::new(scope, &data).unwrap().into();
    s.set_index(scope, SLOT_COMP_DATA, dv);
});

webidl_cb!(fn cb_uievent_set_offset(scope, args) {
    if let Some(o) = as_obj(args.get(0))
        && let Some(s) = get_slot_opt(scope, o)
    {
        let neg1: Local<v8::Value> = v8::Integer::new(scope, -1).into();
        s.set_index(scope, SLOT_OFF_X, args.get(1));
        s.set_index(scope, SLOT_OFF_Y, args.get(2));
        s.set_index(scope, SLOT_LAZY_OFF_NID, neg1);
    }
});

/// Record lazy `offsetX`/`offsetY` dispatch origin on a `MouseEvent` (or
/// subclass) without forcing a synchronous layout flush during `dispatchEvent`.
/// The actual `LayoutStyleHost::event_offset` query runs on demand only if user
/// JS reads `ev.offsetX` / `ev.offsetY` / `ev.layerX` / `ev.layerY`.
#[inline]
pub(crate) fn set_lazy_offset_origin(
    scope: &mut v8::PinScope<'_, '_>,
    ev_obj: Local<'_, v8::Object>,
    target_nid: i32,
) -> bool {
    let Some(s) = get_slot_opt(scope, ev_obj) else {
        return false;
    };
    if s.get_index(scope, SLOT_KIND)
        .and_then(|v| v.int32_value(scope))
        != Some(1)
    {
        return false;
    }
    if s.get_index(scope, SLOT_OFF_X)
        .is_some_and(|v| !v.is_undefined())
    {
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        s.set_index(scope, SLOT_OFF_X, undef);
        s.set_index(scope, SLOT_OFF_Y, undef);
    }
    let nv: Local<v8::Value> = v8::Integer::new(scope, target_nid).into();
    s.set_index(scope, SLOT_LAZY_OFF_NID, nv);
    true
}

/// Fast O(1) check whether `ev` is a native `MouseEvent` (or subclass `WheelEvent`,
/// `PointerEvent`, `DragEvent`) by inspecting packed `SLOT_KIND == 1`.
#[inline]
pub(crate) fn is_mouse_event_fast(
    scope: &mut v8::PinScope<'_, '_>,
    ev: Local<'_, v8::Object>,
) -> bool {
    get_slot_opt(scope, ev)
        .and_then(|s| s.get_index(scope, SLOT_KIND))
        .and_then(|v| v.int32_value(scope))
        == Some(1)
}

/// Fast direct `KeyboardEvent.key` lookup from the packed UIEvent slot array
/// (zero V8 getter crossing on hot `keydown` dispatches).
#[inline]
pub(crate) fn keyboard_event_key_fast(
    scope: &mut v8::PinScope<'_, '_>,
    ev_obj: Local<'_, v8::Object>,
) -> Option<String> {
    let s = get_slot_opt(scope, ev_obj)?;
    if s.get_index(scope, SLOT_KIND)
        .and_then(|v| v.int32_value(scope))
        != Some(2)
    {
        return None;
    }
    s.get_index(scope, SLOT_KEY_KEY)
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
}

/// Fast direct Rust constructor for `el.click()`'s `new MouseEvent("click", { bubbles: true, cancelable: true })`
/// with `diting:from_el_click` stamped, bypassing `init` allocation, `MouseEvent`
/// JS call, and the 28-field dictionary scan whenever `globalThis.MouseEvent` is
/// unpatched.
pub(crate) fn create_click_mouse_event_direct<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let mk = istr(scope, b"MouseEvent");
    let live_ctor = global.get(scope, mk.into())?;
    let stashed_ctor = priv_get(scope, global, PRIV_UIEVENT_MOUSE_CTOR)?;
    if !live_ctor.strict_equals(stashed_ctor) {
        return None;
    }
    let proto = priv_get(scope, global, PRIV_UIEVENT_MOUSE_PROTO)?;
    let ev = v8::Object::with_prototype_and_properties(scope, proto, &[], &[]);
    let ct = istr(scope, b"click");
    let null: Local<v8::Value> = v8::null(scope).into();
    crate::native::event::init_event_on_obj(scope, ev, ct, true, true, false, null, false);

    let zero: Local<v8::Value> = v8::Integer::new(scope, 0).into();
    let one: Local<v8::Value> = v8::Integer::new(scope, 1).into();
    let neg1: Local<v8::Value> = v8::Integer::new(scope, -1).into();
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let arr = v8::Array::new_with_elements(
        scope,
        &[
            one,   // SLOT_KIND = 1 (mouse)
            null,  // SLOT_VIEW
            zero,  // SLOT_DETAIL
            null,  // SLOT_SOURCE_CAPS
            zero,  // SLOT_WHICH
            undef, // SLOT_OFF_X
            undef, // SLOT_OFF_Y
            neg1,  // SLOT_LAZY_OFF_NID
            zero,  // SLOT_MOD_BITS
            null,  // SLOT_RELATED_TARGET
            zero,  // SLOT_MOUSE_BUTTON
            zero,  // SLOT_MOUSE_BUTTONS
            zero,  // SLOT_MOUSE_CLIENT_X
            zero,  // SLOT_MOUSE_CLIENT_Y
            zero,  // SLOT_MOUSE_MOVEMENT_X
            zero,  // SLOT_MOUSE_MOVEMENT_Y
            zero,  // SLOT_MOUSE_SCREEN_X
            zero,  // SLOT_MOUSE_SCREEN_Y
        ],
    );
    let pk_slot = slot_priv_key(scope);
    let _ = ev.set_private(scope, pk_slot, arr.into());
    let pk_click = priv_key_bytes(scope, b"diting:from_el_click");
    let tr: Local<v8::Value> = v8::Boolean::new(scope, true).into();
    let _ = ev.set_private(scope, pk_click, tr);
    Some(ev)
}

/// Fast direct Rust constructor for `new FocusEvent(type, { bubbles, composed, relatedTarget })`
/// whenever `globalThis.FocusEvent` is unpatched.
pub(crate) fn create_focus_event_direct<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ev_type: &[u8],
    bubbles: bool,
    composed: bool,
    related_target: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    let fk = istr(scope, b"FocusEvent");
    let live_ctor = global.get(scope, fk.into())?;
    let stashed_ctor = priv_get(scope, global, PRIV_UIEVENT_FOCUS_CTOR)?;
    if !live_ctor.strict_equals(stashed_ctor) {
        return None;
    }
    let proto = priv_get(scope, global, PRIV_UIEVENT_FOCUS_PROTO)?;
    let ev = v8::Object::with_prototype_and_properties(scope, proto, &[], &[]);
    let ty = istr(scope, ev_type);
    let null: Local<v8::Value> = v8::null(scope).into();
    crate::native::event::init_event_on_obj(scope, ev, ty, bubbles, false, composed, null, false);

    let zero: Local<v8::Value> = v8::Integer::new(scope, 0).into();
    let neg1: Local<v8::Value> = v8::Integer::new(scope, -1).into();
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let rt = if related_target.is_null_or_undefined() {
        null
    } else {
        related_target
    };
    let arr = v8::Array::new_with_elements(
        scope,
        &[
            zero,  // SLOT_KIND = 0 (ui)
            null,  // SLOT_VIEW
            zero,  // SLOT_DETAIL
            null,  // SLOT_SOURCE_CAPS
            zero,  // SLOT_WHICH
            undef, // SLOT_OFF_X
            undef, // SLOT_OFF_Y
            neg1,  // SLOT_LAZY_OFF_NID
            zero,  // SLOT_MOD_BITS
            rt,    // SLOT_RELATED_TARGET
        ],
    );
    let pk_slot = slot_priv_key(scope);
    let _ = ev.set_private(scope, pk_slot, arr.into());
    Some(ev)
}

// ---------------------------------------------------------------------------
// Installer helpers
// ---------------------------------------------------------------------------

fn def_getter_raw<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    h: &crate::webidl::finalize::finalize_core::ObjHelpers<'_>,
    proto: Local<v8::Object>,
    prop: &str,
    cb: RawCb,
    data: Option<Local<'s, v8::Value>>,
) {
    let gname = format!("get {prop}");
    if let Some(g) = make_native_fn(scope, cb, &gname, 0, data) {
        let k: Local<Name> = v8::String::new(scope, prop).unwrap().into();
        define_accessor(scope, h, proto, k, Some(g), None, true, true);
    }
}

fn def_slot_getter(
    scope: &mut v8::PinScope<'_, '_>,
    h: &crate::webidl::finalize::finalize_core::ObjHelpers<'_>,
    proto: Local<v8::Object>,
    prop: &str,
    tag: i32,
) {
    let tv: Local<v8::Value> = v8::Integer::new(scope, tag).into();
    def_getter_raw(scope, h, proto, prop, cb_uievent_slot_getter, Some(tv));
}

fn def_derived_getter(
    scope: &mut v8::PinScope<'_, '_>,
    h: &crate::webidl::finalize::finalize_core::ObjHelpers<'_>,
    proto: Local<v8::Object>,
    prop: &str,
    tag: i32,
) {
    let tv: Local<v8::Value> = v8::Integer::new(scope, tag).into();
    def_getter_raw(scope, h, proto, prop, cb_uievent_derived_getter, Some(tv));
}

fn def_const(
    scope: &mut v8::PinScope<'_, '_>,
    ctor: Local<v8::Object>,
    proto: Local<v8::Object>,
    name: &str,
    val: i32,
) {
    let k = v8::String::new(scope, name).unwrap();
    let v: Local<v8::Value> = v8::Integer::new(scope, val).into();
    let _ = ctor.define_own_property(
        scope,
        k.into(),
        v,
        PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_DELETE,
    );
    let _ = proto.define_own_property(
        scope,
        k.into(),
        v,
        PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_DELETE,
    );
}

fn build_ui_class<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    cls_id: usize,
    parent_name: &str,
) -> Option<(Local<'s, v8::Object>, Local<'s, v8::Object>)> {
    let d: Local<v8::Value> = v8::Integer::new_from_unsigned(scope, cls_id as u32).into();
    build_sub_iface(
        scope,
        global,
        CLS_NAMES[cls_id],
        1,
        parent_name,
        cb_uievent_ctor,
        Some(d),
    )
}

pub fn install_uievent_api(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let ek = istr(scope, b"Event");
    let pk = istr(scope, b"prototype");
    if global.get(scope, ek.into()).and_then(as_obj).is_none() {
        return;
    }

    // Snapshot OLD prototypes BEFORE build_sub_iface overwrites globalThis[name].
    let mut old_protos: Vec<Option<Local<v8::Object>>> = Vec::with_capacity(8);
    for &name in CLS_NAMES {
        let k = v8::String::new(scope, name).unwrap();
        let op = global
            .get(scope, k.into())
            .and_then(as_obj)
            .and_then(|c| c.get(scope, pk.into()))
            .and_then(as_obj);
        old_protos.push(op);
    }

    // 0: UIEvent
    let Some((ui_ctor, uip)) = build_ui_class(scope, global, 0, "Event") else {
        return;
    };
    for (f, tag) in [
        ("view", SLOT_VIEW as i32),
        ("detail", SLOT_DETAIL as i32),
        ("sourceCapabilities", SLOT_SOURCE_CAPS as i32),
    ] {
        def_slot_getter(scope, &h, uip, f, tag);
    }
    def_getter_raw(scope, &h, uip, "which", cb_uievent_which_getter, None);
    define_method_on(scope, uip, "initUIEvent", 1, cb_uievent_init_ui, None);
    def_getter_raw(scope, &h, uip, "pseudoTarget", cb_uievent_null_getter, None);
    seal_iface(scope, ui_ctor, uip);

    // 1: MouseEvent
    let Some((m_ctor, mp)) = build_ui_class(scope, global, 1, "UIEvent") else {
        return;
    };
    priv_set(scope, global, PRIV_UIEVENT_MOUSE_CTOR, m_ctor.into());
    priv_set(scope, global, PRIV_UIEVENT_MOUSE_PROTO, mp.into());
    for (f, tag) in [
        ("screenX", SLOT_MOUSE_SCREEN_X as i32),
        ("screenY", SLOT_MOUSE_SCREEN_Y as i32),
        ("clientX", SLOT_MOUSE_CLIENT_X as i32),
        ("clientY", SLOT_MOUSE_CLIENT_Y as i32),
        ("ctrlKey", MOD_TAG_BASE + MOD_CTRL as i32),
        ("shiftKey", MOD_TAG_BASE + MOD_SHIFT as i32),
        ("altKey", MOD_TAG_BASE + MOD_ALT as i32),
        ("metaKey", MOD_TAG_BASE + MOD_META as i32),
        ("button", SLOT_MOUSE_BUTTON as i32),
        ("buttons", SLOT_MOUSE_BUTTONS as i32),
        ("relatedTarget", SLOT_RELATED_TARGET as i32),
    ] {
        def_slot_getter(scope, &h, mp, f, tag);
    }
    def_derived_getter(scope, &h, mp, "pageX", 0);
    def_derived_getter(scope, &h, mp, "pageY", 1);
    def_slot_getter(scope, &h, mp, "x", SLOT_MOUSE_CLIENT_X as i32);
    def_slot_getter(scope, &h, mp, "y", SLOT_MOUSE_CLIENT_Y as i32);
    def_derived_getter(scope, &h, mp, "offsetX", 2);
    def_derived_getter(scope, &h, mp, "offsetY", 3);
    def_slot_getter(scope, &h, mp, "movementX", SLOT_MOUSE_MOVEMENT_X as i32);
    def_slot_getter(scope, &h, mp, "movementY", SLOT_MOUSE_MOVEMENT_Y as i32);
    def_getter_raw(scope, &h, mp, "fromElement", cb_uievent_null_getter, None);
    def_getter_raw(scope, &h, mp, "toElement", cb_uievent_null_getter, None);
    def_derived_getter(scope, &h, mp, "layerX", 2);
    def_derived_getter(scope, &h, mp, "layerY", 3);
    {
        let tag0: Local<v8::Value> = v8::Integer::new(scope, 0).into();
        define_method_on(
            scope,
            mp,
            "getModifierState",
            1,
            cb_uievent_get_mod_state,
            Some(tag0),
        );
    }
    define_method_on(scope, mp, "initMouseEvent", 1, cb_uievent_init_mouse, None);
    seal_iface(scope, m_ctor, mp);

    // 2: WheelEvent
    let Some((w_ctor, wp)) = build_ui_class(scope, global, 2, "MouseEvent") else {
        return;
    };
    for (f, tag) in [
        ("deltaX", SLOT_WHEEL_DELTA_X as i32),
        ("deltaY", SLOT_WHEEL_DELTA_Y as i32),
        ("deltaZ", SLOT_WHEEL_DELTA_Z as i32),
        ("deltaMode", SLOT_WHEEL_DELTA_MODE as i32),
    ] {
        def_slot_getter(scope, &h, wp, f, tag);
    }
    def_derived_getter(scope, &h, wp, "wheelDeltaX", 4);
    def_derived_getter(scope, &h, wp, "wheelDeltaY", 5);
    def_derived_getter(scope, &h, wp, "wheelDelta", 6);
    def_const(scope, w_ctor, wp, "DOM_DELTA_PIXEL", 0);
    def_const(scope, w_ctor, wp, "DOM_DELTA_LINE", 1);
    def_const(scope, w_ctor, wp, "DOM_DELTA_PAGE", 2);
    def_slot_getter(scope, &h, wp, "momentum", SLOT_WHEEL_MOMENTUM as i32);
    seal_iface(scope, w_ctor, wp);

    // 3: KeyboardEvent
    let Some((k_ctor, kp)) = build_ui_class(scope, global, 3, "UIEvent") else {
        return;
    };
    for (f, tag) in [
        ("key", SLOT_KEY_KEY as i32),
        ("code", SLOT_KEY_CODE as i32),
        ("location", SLOT_KEY_LOCATION as i32),
        ("ctrlKey", MOD_TAG_BASE + MOD_CTRL as i32),
        ("shiftKey", MOD_TAG_BASE + MOD_SHIFT as i32),
        ("altKey", MOD_TAG_BASE + MOD_ALT as i32),
        ("metaKey", MOD_TAG_BASE + MOD_META as i32),
        ("repeat", SLOT_KEY_REPEAT as i32),
        ("isComposing", SLOT_KEY_IS_COMPOSING as i32),
        ("charCode", SLOT_KEY_CHAR_CODE as i32),
        ("keyCode", SLOT_KEY_KEY_CODE as i32),
    ] {
        def_slot_getter(scope, &h, kp, f, tag);
    }
    def_const(scope, k_ctor, kp, "DOM_KEY_LOCATION_STANDARD", 0);
    def_const(scope, k_ctor, kp, "DOM_KEY_LOCATION_LEFT", 1);
    def_const(scope, k_ctor, kp, "DOM_KEY_LOCATION_RIGHT", 2);
    def_const(scope, k_ctor, kp, "DOM_KEY_LOCATION_NUMPAD", 3);
    {
        let tag1: Local<v8::Value> = v8::Integer::new(scope, 1).into();
        define_method_on(
            scope,
            kp,
            "getModifierState",
            1,
            cb_uievent_get_mod_state,
            Some(tag1),
        );
    }
    define_method_on(scope, kp, "initKeyboardEvent", 1, cb_uievent_init_key, None);
    seal_iface(scope, k_ctor, kp);

    // 4: InputEvent
    let Some((i_ctor, ip)) = build_ui_class(scope, global, 4, "UIEvent") else {
        return;
    };
    for (f, tag) in [
        ("data", SLOT_INPUT_DATA as i32),
        ("isComposing", SLOT_INPUT_IS_COMPOSING as i32),
        ("inputType", SLOT_INPUT_TYPE as i32),
        ("dataTransfer", SLOT_INPUT_DATA_TRANSFER as i32),
    ] {
        def_slot_getter(scope, &h, ip, f, tag);
    }
    define_method_on(
        scope,
        ip,
        "getTargetRanges",
        0,
        cb_uievent_empty_array,
        None,
    );
    seal_iface(scope, i_ctor, ip);

    // 5: FocusEvent
    let Some((f_ctor, fp)) = build_ui_class(scope, global, 5, "UIEvent") else {
        return;
    };
    priv_set(scope, global, PRIV_UIEVENT_FOCUS_CTOR, f_ctor.into());
    priv_set(scope, global, PRIV_UIEVENT_FOCUS_PROTO, fp.into());
    def_slot_getter(scope, &h, fp, "relatedTarget", SLOT_RELATED_TARGET as i32);
    seal_iface(scope, f_ctor, fp);

    // 6: CompositionEvent
    let Some((c_ctor, cp)) = build_ui_class(scope, global, 6, "UIEvent") else {
        return;
    };
    def_slot_getter(scope, &h, cp, "data", SLOT_COMP_DATA as i32);
    define_method_on(
        scope,
        cp,
        "initCompositionEvent",
        1,
        cb_uievent_init_comp,
        None,
    );
    seal_iface(scope, c_ctor, cp);

    // 7: PointerEvent (`constructor` mid-list, `getCoalescedEvents` after seal)
    let Some((p_ctor, pp)) = build_ui_class(scope, global, 7, "MouseEvent") else {
        return;
    };
    for (f, tag) in [
        ("pointerId", SLOT_PTR_ID as i32),
        ("width", SLOT_PTR_WIDTH as i32),
        ("height", SLOT_PTR_HEIGHT as i32),
        ("pressure", SLOT_PTR_PRESSURE as i32),
        ("tiltX", SLOT_PTR_TILT_X as i32),
        ("tiltY", SLOT_PTR_TILT_Y as i32),
        ("azimuthAngle", SLOT_PTR_AZ_ANGLE as i32),
        ("altitudeAngle", SLOT_PTR_ALT_ANGLE as i32),
        ("tangentialPressure", SLOT_PTR_TANG_PRESSURE as i32),
        ("twist", SLOT_PTR_TWIST as i32),
        ("pointerType", SLOT_PTR_TYPE as i32),
        ("isPrimary", SLOT_PTR_IS_PRIMARY as i32),
    ] {
        def_slot_getter(scope, &h, pp, f, tag);
    }
    define_method_on(
        scope,
        pp,
        "getPredictedEvents",
        0,
        cb_uievent_empty_array,
        None,
    );
    def_slot_getter(
        scope,
        &h,
        pp,
        "persistentDeviceId",
        SLOT_PTR_PERSIST_DEV_ID as i32,
    );
    seal_iface(scope, p_ctor, pp);
    define_method_on(
        scope,
        pp,
        "getCoalescedEvents",
        0,
        cb_uievent_empty_array,
        None,
    );

    // Re-parent existing subclasses (TouchEvent, DragEvent, ...) onto new prototypes.
    let new_ctors: [(Local<v8::Object>, Local<v8::Object>); 8] = [
        (ui_ctor, uip),
        (m_ctor, mp),
        (w_ctor, wp),
        (k_ctor, kp),
        (i_ctor, ip),
        (f_ctor, fp),
        (c_ctor, cp),
        (p_ctor, pp),
    ];
    if let Some(names) = h
        .gopn
        .call(scope, h.object.into(), &[global.into()])
        .and_then(as_arr)
    {
        for i in 0..names.length() {
            let Some(key) = names.get_index(scope, i) else {
                continue;
            };
            let tc = std::pin::pin!(v8::TryCatch::new(scope));
            let tc = tc.init();
            let Some(cv) = global.get(&tc, key) else {
                continue;
            };
            if !cv.is_function() || new_ctors.iter().any(|(nc, _)| nc.strict_equals(cv)) {
                continue;
            }
            let Some(cf) = as_obj(cv) else {
                continue;
            };
            let Some(cp_o) = cf.get(&tc, pk.into()).and_then(as_obj) else {
                continue;
            };
            let Some(proto_of_cp) = cp_o.get_prototype(&tc) else {
                continue;
            };
            for (idx, &(nc, np)) in new_ctors.iter().enumerate() {
                if let Some(op) = old_protos[idx]
                    && proto_of_cp.strict_equals(op.into())
                {
                    let _ = cp_o.set_prototype(&tc, np.into());
                    let _ = cf.set_prototype(&tc, nc.into());
                }
            }
        }
    }

    // hidden UIEvent offset hook on v8::Private
    priv_set_fn(
        scope,
        global,
        b"diting#g:uiOffset",
        "uiOffset",
        3,
        cb_uievent_set_offset,
    );
}

pub(crate) fn internal_uievent_related_target<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _global: Local<'_, v8::Object>,
    ev_obj: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let slot = get_slot_opt(scope, ev_obj)?;
    if slot.length() <= SLOT_RELATED_TARGET {
        return None;
    }
    slot.get_index(scope, SLOT_RELATED_TARGET)
        .filter(|v| !v.is_null_or_undefined())
        .and_then(as_obj)
}

pub(crate) fn set_internal_uievent_related_target(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    ev_obj: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
) {
    let Some(slot) = get_slot_opt(scope, ev_obj) else {
        return;
    };
    if slot.length() > SLOT_RELATED_TARGET {
        slot.set_index(scope, SLOT_RELATED_TARGET, val);
    }
}
