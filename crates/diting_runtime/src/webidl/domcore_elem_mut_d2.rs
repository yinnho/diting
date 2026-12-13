//! Phase D2b: Native `Element` animation (`animate`, `getAnimations`) and
//! `ParentNode` / `ChildNode` mutators (`remove`, `append`, `prepend`,
//! `replaceChildren`, `before`, `after`, `replaceWith`).
//!
//! Split partner of `domcore_elem_box_d2.rs`.

use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyDescriptor, ReturnValue,
};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::crypto_keys_d1p::set_str;
use super::domcore_node_d2::nid_val;
use super::svg_values_d1q::{set_num, svg_dmth, svg_proto};

// ---------- animate / getAnimations -----------------------------------------

pub(super) unsafe extern "C" fn cb_anim_end_timer(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(arr) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let (Some(el), Some(dur_s)) = (arr.get_index(scope, 0), arr.get_index(scope, 1)) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    if call_global(scope, global, "_nodeInDocument", &[el]).is_some_and(|v| v.boolean_value(scope))
    {
        let ev_n = v8_str(scope, "animationend");
        let emp = v8_str(scope, "");
        let _ = call_global(
            scope,
            global,
            "_dispatchAnimationEvent",
            &[el, ev_n.into(), emp.into(), dur_s],
        );
    }
}

pub(super) unsafe extern "C" fn cb_anim_timing(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let o = v8::Object::new(scope);
    set_prop(scope, o, "duration", args.data());
    rv.set(o.into());
}

pub(super) unsafe extern "C" fn cb_anim_noop(_: *const FunctionCallbackInfo) {}

pub(super) unsafe extern "C" fn cb_el_animate(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let opt = args.get(1);
    let dur_v: Local<v8::Value> = if opt.is_number() {
        opt
    } else {
        Local::<v8::Object>::try_from(opt)
            .ok()
            .and_then(|o| get_prop(scope, o, "duration"))
            .filter(|v| v.boolean_value(scope))
            .unwrap_or_else(|| v8::Integer::new(scope, 0).into())
    };
    let global = scope.get_current_context().global(scope);
    if call_global(scope, global, "_nodeInDocument", &[this.into()])
        .is_some_and(|v| v.boolean_value(scope))
    {
        let dur_ms = dur_v
            .number_value(scope)
            .filter(|n| !n.is_nan())
            .unwrap_or(0.0);
        let dur_sec = (dur_ms / 1000.0).max(0.0);
        let ev_s = v8_str(scope, "animationstart");
        let emp = v8_str(scope, "");
        let z = v8::Integer::new(scope, 0);
        let _ = call_global(
            scope,
            global,
            "_dispatchAnimationEvent",
            &[this.into(), ev_s.into(), emp.into(), z.into()],
        );
        let payload = v8::Array::new(scope, 2);
        payload.set_index(scope, 0, this.into());
        let dsv = v8::Number::new(scope, dur_sec);
        payload.set_index(scope, 1, dsv.into());
        if let Some(cb) = v8::Function::builder_raw(cb_anim_end_timer)
            .data(payload.into())
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope)
        {
            let ms_v = v8::Number::new(scope, dur_sec * 1000.0);
            let _ = call_global(scope, global, "setTimeout", &[cb.into(), ms_v.into()]);
        }
    }
    let out = v8::Object::new(scope);
    if let Some(res) = v8::PromiseResolver::new(scope) {
        let u = v8::undefined(scope);
        let _ = res.resolve(scope, u.into());
        let fin_p = res.get_promise(scope);
        set_prop(scope, out, "finished", fin_p.into());
    }
    set_num(scope, out, "currentTime", 0.0);
    set_str(scope, out, "playState", "finished");
    let eff = v8::Object::new(scope);
    if let Some(tfn) = v8::Function::builder_raw(cb_anim_timing)
        .data(dur_v)
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    {
        set_prop(scope, eff, "getComputedTiming", tfn.into());
    }
    set_prop(scope, out, "effect", eff.into());
    for m in [
        "cancel",
        "finish",
        "play",
        "pause",
        "reverse",
        "addEventListener",
        "removeEventListener",
    ] {
        if let Some(nf) = v8::Function::builder_raw(cb_anim_noop)
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope)
        {
            set_prop(scope, out, m, nf.into());
        }
    }
    let nl = v8::null(scope);
    set_prop(scope, out, "onfinish", nl.into());
    set_prop(scope, out, "oncancel", nl.into());
    rv.set(out.into());
}

pub(super) unsafe extern "C" fn cb_el_get_animations(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    rv.set(v8::Array::new(scope, 0).into());
}

// ---------- ParentNode & ChildNode mutators ---------------------------------

fn convert_nodes<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    args: &FunctionCallbackArguments<'s>,
) -> Option<Vec<Local<'s, v8::Object>>> {
    let mut out = Vec::with_capacity(args.length() as usize);
    let doc =
        get_prop(scope, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    for i in 0..args.length() {
        let n = args.get(i);
        if let Ok(no) = Local::<v8::Object>::try_from(n) {
            if get_prop(scope, no, "_nid").is_some_and(|v| v.is_number()) {
                out.push(no);
                continue;
            }
        }
        let s = n.to_string(scope)?;
        let tn = call_method(scope, doc, "createTextNode", &[s.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
        out.push(tn);
    }
    Some(out)
}

pub(super) unsafe extern "C" fn cb_el_remove(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if let Some(p) =
        get_prop(scope, this, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let _ = call_method(scope, p, "removeChild", &[this.into()]);
    }
}

pub(crate) unsafe extern "C" fn cb_el_append(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(conv) = convert_nodes(scope, global, &args) else {
        return;
    };
    if conv.is_empty() {
        return;
    };
    let this = args.this();
    if conv.len() == 1
        || !get_prop(scope, global, "__moCount").is_some_and(|v| v.boolean_value(scope))
    {
        for n in conv {
            if call_method(scope, this, "appendChild", &[n.into()]).is_none() {
                return;
            }
        }
        return;
    }
    let nl: Local<v8::Value> = v8::null(scope).into();
    let prev_nid = get_prop(scope, this, "lastChild")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .map(|o| nid_val(scope, o))
        .unwrap_or(nl);
    let bt = v8::Boolean::new(scope, true);
    let added = v8::Array::new(scope, conv.len() as i32);
    for (i, n) in conv.iter().enumerate() {
        let nv = nid_val(scope, *n);
        added.set_index(scope, i as u32, nv);
        if call_method(scope, this, "appendChild", &[(*n).into(), bt.into()]).is_none() {
            return;
        }
    }
    let last = conv[conv.len() - 1];
    let next_nid = get_prop(scope, last, "nextSibling")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .map(|o| nid_val(scope, o))
        .unwrap_or(nl);
    let cl = v8_str(scope, "childList");
    let empty = v8::Array::new(scope, 0);
    let pnid = nid_val(scope, this);
    let _ = call_global(
        scope,
        global,
        "__notifyMutation",
        &[
            cl.into(),
            pnid,
            added.into(),
            empty.into(),
            nl,
            nl,
            prev_nid,
            next_nid,
        ],
    );
}

pub(crate) unsafe extern "C" fn cb_el_prepend(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(conv) = convert_nodes(scope, global, &args) else {
        return;
    };
    if conv.is_empty() {
        return;
    }
    let this = args.this();
    let ref_v = get_prop(scope, this, "firstChild").unwrap_or_else(|| v8::null(scope).into());
    let has_ref = ref_v.boolean_value(scope);
    if conv.len() == 1
        || !get_prop(scope, global, "__moCount").is_some_and(|v| v.boolean_value(scope))
    {
        for n in conv {
            let res = if has_ref {
                call_method(scope, this, "insertBefore", &[n.into(), ref_v])
            } else {
                call_method(scope, this, "appendChild", &[n.into()])
            };
            if res.is_none() {
                return;
            }
        }
        return;
    }
    let nl: Local<v8::Value> = v8::null(scope).into();
    let next_nid = Local::<v8::Object>::try_from(ref_v)
        .ok()
        .map(|o| nid_val(scope, o))
        .unwrap_or(nl);
    let bt = v8::Boolean::new(scope, true);
    let added = v8::Array::new(scope, conv.len() as i32);
    for (i, n) in conv.iter().enumerate() {
        let nv = nid_val(scope, *n);
        added.set_index(scope, i as u32, nv);
        let res = if has_ref {
            call_method(
                scope,
                this,
                "insertBefore",
                &[(*n).into(), ref_v, bt.into()],
            )
        } else {
            call_method(scope, this, "appendChild", &[(*n).into(), bt.into()])
        };
        if res.is_none() {
            return;
        }
    }
    let prev_nid = get_prop(scope, conv[0], "previousSibling")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .map(|o| nid_val(scope, o))
        .unwrap_or(nl);
    let cl = v8_str(scope, "childList");
    let empty = v8::Array::new(scope, 0);
    let pnid = nid_val(scope, this);
    let _ = call_global(
        scope,
        global,
        "__notifyMutation",
        &[
            cl.into(),
            pnid,
            added.into(),
            empty.into(),
            nl,
            nl,
            prev_nid,
            next_nid,
        ],
    );
}

pub(crate) unsafe extern "C" fn cb_el_replace_children(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(conv) = convert_nodes(scope, global, &args) else {
        return;
    };
    let this = args.this();
    if !get_prop(scope, global, "__moCount").is_some_and(|v| v.boolean_value(scope)) {
        let mut prev: Option<Local<v8::Value>> = None;
        let mut steps = 0usize;
        while let Some(c) = get_prop(scope, this, "firstChild").filter(|v| v.boolean_value(scope)) {
            if prev.is_some_and(|p| p.strict_equals(c))
                || ((steps & 0x3ff) == 0 && scope.is_execution_terminating())
            {
                break;
            }
            prev = Some(c);
            steps += 1;
            if call_method(scope, this, "removeChild", &[c]).is_none() {
                return;
            }
        }
        for n in conv {
            if call_method(scope, this, "appendChild", &[n.into()]).is_none() {
                return;
            }
        }
        return;
    }
    let old_nids = v8::Array::new(scope, 0);
    if let Some(cn) =
        get_prop(scope, this, "childNodes").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        const MAX_REPLACE_CHILDREN_SNAP: u32 = 100_000;
        let clen = get_prop(scope, cn, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0)
            .min(MAX_REPLACE_CHILDREN_SNAP);
        for i in 0..clen {
            if (i & 0x3ff) == 0 && scope.is_execution_terminating() {
                break;
            }
            if let Some(no) = cn
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let nv = nid_val(scope, no);
                old_nids.set_index(scope, i, nv);
            }
        }
    }
    let bt = v8::Boolean::new(scope, true);
    let mut prev: Option<Local<v8::Value>> = None;
    let mut steps = 0usize;
    while let Some(c) = get_prop(scope, this, "firstChild").filter(|v| v.boolean_value(scope)) {
        if prev.is_some_and(|p| p.strict_equals(c))
            || ((steps & 0x3ff) == 0 && scope.is_execution_terminating())
        {
            break;
        }
        prev = Some(c);
        steps += 1;
        if call_method(scope, this, "removeChild", &[c, bt.into()]).is_none() {
            return;
        }
    }
    let added = v8::Array::new(scope, conv.len() as i32);
    for (i, n) in conv.iter().enumerate() {
        let nv = nid_val(scope, *n);
        added.set_index(scope, i as u32, nv);
        if call_method(scope, this, "appendChild", &[(*n).into(), bt.into()]).is_none() {
            return;
        }
    }
    let nl: Local<v8::Value> = v8::null(scope).into();
    let cl = v8_str(scope, "childList");
    let pnid = nid_val(scope, this);
    let _ = call_global(
        scope,
        global,
        "__notifyMutation",
        &[
            cl.into(),
            pnid,
            added.into(),
            old_nids.into(),
            nl,
            nl,
            nl,
            nl,
        ],
    );
}

// mode: 0 = before, 1 = after, 2 = replaceWith
pub(super) unsafe extern "C" fn cb_el_before_after_replace(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mode = args.data().int32_value(scope).unwrap_or(0);
    let this = args.this();
    let Some(parent) =
        get_prop(scope, this, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let Some(conv) = convert_nodes(scope, global, &args) else {
        return;
    };
    let in_conv = |cand: Local<'_, v8::Value>| -> bool {
        conv.iter().any(|n| {
            let nv: Local<v8::Value> = (*n).into();
            nv.strict_equals(cand)
        })
    };
    let mut cur = if mode == 0 {
        Some(this.into())
    } else {
        get_prop(scope, this, "nextSibling")
    };
    let mut steps = 0usize;
    let mut prev: Option<Local<v8::Value>> = None;
    while let Some(c) = cur.filter(|v| !v.is_null_or_undefined()) {
        if !in_conv(c) {
            break;
        }
        if prev.is_some_and(|p| p.strict_equals(c))
            || steps >= 65_536
            || ((steps & 0x3ff) == 0 && scope.is_execution_terminating())
        {
            cur = None;
            break;
        }
        prev = Some(c);
        steps += 1;
        cur = Local::<v8::Object>::try_from(c)
            .ok()
            .and_then(|co| get_prop(scope, co, "nextSibling"));
    }
    let ref_v = cur
        .filter(|v| !v.is_null_or_undefined())
        .unwrap_or_else(|| v8::null(scope).into());
    if mode == 2 && !in_conv(this.into()) {
        if conv.len() == 1 {
            let nt = get_prop(scope, conv[0], "nodeType")
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0);
            if nt != 11 {
                let _ = call_method(
                    scope,
                    parent,
                    "replaceChild",
                    &[conv[0].into(), this.into()],
                );
                return;
            }
        }
        if get_prop(scope, global, "__moCount").is_some_and(|v| v.boolean_value(scope)) {
            let nl: Local<v8::Value> = v8::null(scope).into();
            let prev_nid = get_prop(scope, this, "previousSibling")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .map(|o| nid_val(scope, o))
                .unwrap_or(nl);
            let next_nid = get_prop(scope, this, "nextSibling")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .map(|o| nid_val(scope, o))
                .unwrap_or(nl);
            let removed = v8::Array::new(scope, 1);
            let this_nid = nid_val(scope, this);
            removed.set_index(scope, 0, this_nid);
            let bt = v8::Boolean::new(scope, true);
            let _ = call_method(scope, parent, "removeChild", &[this.into(), bt.into()]);
            let added = v8::Array::new(scope, 0);
            let mut ai = 0u32;
            for n in conv {
                let nt = get_prop(scope, n, "nodeType")
                    .and_then(|v| v.int32_value(scope))
                    .unwrap_or(0);
                if nt == 11 {
                    if let Some(cn) = get_prop(scope, n, "childNodes")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let flen = get_prop(scope, cn, "length")
                            .and_then(|v| v.uint32_value(scope))
                            .unwrap_or(0);
                        for j in 0..flen {
                            if let Some(ch) = cn
                                .get_index(scope, j)
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            {
                                let nv = nid_val(scope, ch);
                                added.set_index(scope, ai, nv);
                                ai += 1;
                            }
                        }
                    }
                    if call_method(scope, parent, "insertBefore", &[n.into(), ref_v]).is_none() {
                        return;
                    }
                } else {
                    let nv = nid_val(scope, n);
                    added.set_index(scope, ai, nv);
                    ai += 1;
                    if call_method(scope, parent, "insertBefore", &[n.into(), ref_v, bt.into()])
                        .is_none()
                    {
                        return;
                    }
                }
            }
            let cl = v8_str(scope, "childList");
            let pnid = nid_val(scope, parent);
            let _ = call_global(
                scope,
                global,
                "__notifyMutation",
                &[
                    cl.into(),
                    pnid,
                    added.into(),
                    removed.into(),
                    nl,
                    nl,
                    prev_nid,
                    next_nid,
                ],
            );
            return;
        }
        let _ = call_method(scope, parent, "removeChild", &[this.into()]);
    }
    for n in conv {
        if call_method(scope, parent, "insertBefore", &[n.into(), ref_v]).is_none() {
            return;
        }
    }
}

pub(super) fn install_element_anim_and_mutators(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ep: Local<'_, v8::Object>,
) {
    let i0 = v8::Integer::new(scope, 0);
    let i1 = v8::Integer::new(scope, 1);
    let i2 = v8::Integer::new(scope, 2);
    svg_dmth(scope, ep, "animate", 1, cb_el_animate, None);
    svg_dmth(scope, ep, "getAnimations", 0, cb_el_get_animations, None);
    svg_dmth(scope, ep, "remove", 0, cb_el_remove, None);
    svg_dmth(scope, ep, "append", 0, cb_el_append, None);
    svg_dmth(scope, ep, "prepend", 0, cb_el_prepend, None);
    svg_dmth(
        scope,
        ep,
        "replaceChildren",
        0,
        cb_el_replace_children,
        None,
    );
    svg_dmth(
        scope,
        ep,
        "replaceWith",
        0,
        cb_el_before_after_replace,
        Some(i2.into()),
    );
    svg_dmth(
        scope,
        ep,
        "before",
        0,
        cb_el_before_after_replace,
        Some(i0.into()),
    );
    svg_dmth(
        scope,
        ep,
        "after",
        0,
        cb_el_before_after_replace,
        Some(i1.into()),
    );

    // ChildNode mixin on CharacterData.prototype (exact same Function objects)
    if let Some((_, cdp)) = svg_proto(scope, global, "CharacterData") {
        for m in ["before", "after", "replaceWith", "remove"] {
            if let Some(fv) = get_prop(scope, ep, m) {
                let mut d = PropertyDescriptor::new_from_value_writable(fv, true);
                d.set_enumerable(true);
                d.set_configurable(true);
                let mk: Local<Name> = v8_str(scope, m).into();
                let _ = cdp.define_property(scope, mk, &d);
            }
        }
    }
}
