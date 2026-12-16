//! Phase D2b: Native `Element` interaction (`click`, `focus`, `blur`), Popover API,
//! `attachInternals`, and `dataset` `v8::Proxy`.

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::crypto_keys_d1p::{set_bool, set_str};
use super::domcore_elem_box_d2::install_element_box_and_mutators;
use super::domcore_elem_query_d2::install_element_aria_and_shadow;
use super::domcore_node_d2::{nid_val, ops_obj};
use super::finalize_window::{
    alloc_patch_slot, make_native_fn, new_weak_map, read_patch_slot, wm_get, wm_set, RawCb,
};
use super::htmlelem_core_d2::def_own_hidden;
use super::svg_lists_d1q::reflect_get;
use super::svg_values_d1q::{set_num, svg_dacc, svg_dmth, svg_throw_dom};

pub(crate) fn domcore_elem_ext_external_refs() -> [RawCb; 17] {
    [
        cb_el_click,
        cb_el_focus,
        cb_el_blur,
        cb_popover_get,
        cb_popover_set,
        cb_show_popover,
        cb_hide_popover,
        cb_toggle_popover,
        cb_popover_timer,
        cb_attach_internals,
        cb_dataset_get,
        cb_ds_px_get,
        cb_ds_px_set,
        cb_ds_px_has,
        cb_ds_px_del,
        cb_ds_px_keys,
        cb_ds_px_gopd,
    ]
}

// ---------- click / focus / blur --------------------------------------------

unsafe extern "C" fn cb_el_click(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    if call_global(scope, global, "_isFormControlDisabled", &[this.into()])
        .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let is_input = get_prop(scope, this, "tagName")
        .and_then(|v| v.to_string(scope))
        .is_some_and(|s| s.to_rust_string_lossy(scope) == "INPUT");
    if is_input {
        let tk = v8_str(scope, "type");
        let is_file = call_method(scope, this, "getAttribute", &[tk.into()])
            .filter(|v| v.boolean_value(scope))
            .and_then(|v| v.to_string(scope))
            .is_some_and(|s| s.to_rust_string_lossy(scope).eq_ignore_ascii_case("file"));
        if is_file {
            let gen = get_prop(scope, global, "__ditingFileChooser")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|o| get_prop(scope, o, "gen"))
                .and_then(|v| v.number_value(scope))
                .filter(|n| !n.is_nan())
                .map(|n| n + 1.0)
                .unwrap_or(1.0);
            let now = get_prop(scope, global, "Date")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|d| call_method(scope, d, "now", &[]))
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0);
            let rec = v8::Object::new(scope);
            set_prop(scope, rec, "el", this.into());
            set_num(scope, rec, "at", now);
            set_num(scope, rec, "gen", gen);
            set_prop(scope, global, "__ditingFileChooser", rec.into());
        }
    }
    if get_prop(scope, this, "_ditingClickInProgress").is_some_and(|v| v.boolean_value(scope)) {
        return;
    }
    let bt = v8::Boolean::new(scope, true);
    def_own_hidden(scope, this, "_ditingClickInProgress", bt.into());
    {
        v8::tc_scope!(let tc, scope);
        let flip = call_global(tc, global, "_preClickFlip", &[this.into()])
            .unwrap_or_else(|| v8::null(tc).into());
        if let Some(me_ctor) =
            get_prop(tc, global, "MouseEvent").and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let init = v8::Object::new(tc);
            set_bool(tc, init, "bubbles", true);
            set_bool(tc, init, "cancelable", true);
            let ct = v8_str(tc, "click");
            if let Some(ev) = me_ctor.new_instance(tc, &[ct.into(), init.into()]) {
                if let Some(dispatched) = call_method(tc, this, "dispatchEvent", &[ev.into()]) {
                    if !dispatched.boolean_value(tc) {
                        let _ = call_global(tc, global, "_cancelPreClickFlip", &[flip]);
                    } else {
                        let _ = call_global(tc, global, "_commitPreClickFlip", &[flip]);
                        let reverted = Local::<v8::Object>::try_from(flip)
                            .ok()
                            .filter(|_| flip.boolean_value(tc))
                            .and_then(|fo| {
                                let el_o = get_prop(tc, fo, "el")
                                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
                                let cur_c = get_prop(tc, el_o, "checked")?;
                                let old_c = get_prop(tc, fo, "oldChecked")?;
                                Some(!cur_c.strict_equals(old_c))
                            })
                            .unwrap_or(false);
                        if !reverted {
                            let _ = call_global(tc, global, "_postClickActivation", &[this.into()]);
                        }
                    }
                }
            }
        }
        set_bool(tc, this, "_ditingClickInProgress", false);
        if tc.has_caught() {
            tc.rethrow();
        }
    }
}

unsafe extern "C" fn cb_el_focus(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    if call_global(scope, global, "_isFormControlDisabled", &[this.into()])
        .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    // HTML §4.10.4: focusing a non-focusable <label> forwards focus to its labeled control.
    if get_prop(scope, this, "localName")
        .map(|v| v.to_rust_string_lossy(scope))
        .as_deref()
        == Some("label")
    {
        let tk = v8_str(scope, "tabindex");
        let has_valid_tabindex = call_method(scope, this, "getAttribute", &[tk.into()])
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .is_some_and(|s| {
                let t = s.trim_start_matches([' ', '\t', '\n', '\x0c', '\r']);
                let rest = t
                    .strip_prefix('-')
                    .or_else(|| t.strip_prefix('+'))
                    .unwrap_or(t);
                rest.chars().next().is_some_and(|c| c.is_ascii_digit())
            });
        let is_hidden = get_prop(scope, this, "style")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|st| get_prop(scope, st, "display"))
            .map(|v| v.to_rust_string_lossy(scope))
            .is_some_and(|d| d.eq_ignore_ascii_case("none"));
        if !has_valid_tabindex || is_hidden {
            if let Some(ctrl) =
                get_prop(scope, this, "control").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let _ = call_method(scope, ctrl, "focus", &[args.get(0)]);
            }
            return;
        }
    }
    let opt_arg = args.get(0);
    let explicit_fv = if opt_arg.is_object() && !opt_arg.is_null() {
        Local::<v8::Object>::try_from(opt_arg)
            .ok()
            .and_then(|o| get_prop(scope, o, "focusVisible"))
            .filter(|v| !v.is_undefined())
            .map(|v| v.boolean_value(scope))
    } else {
        None
    };
    let prev_state: (i32, bool, bool) =
        super::cssom_sheets_d1h::call_dom_state_op(scope, global, "op_get_focus_state", &[])
            .filter(|v| v.is_string())
            .map(|v| {
                let s = v.to_rust_string_lossy(scope);
                let mut it = s.split(',');
                let fid = it.next().and_then(|x| x.parse::<i32>().ok()).unwrap_or(-1);
                let vis = it.next().and_then(|x| x.parse::<i32>().ok()).unwrap_or(0) != 0;
                let kbd = it.next().and_then(|x| x.parse::<i32>().ok()).unwrap_or(1) != 0;
                (fid, vis, kbd)
            })
            .unwrap_or((-1, false, true));

    if get_prop(scope, global, "__diting_focused").is_some_and(|v| v.strict_equals(this.into())) {
        if let (Some(fv), Some(nid)) = (
            explicit_fv,
            get_prop(scope, this, "_nid").and_then(|v| v.int32_value(scope)),
        ) {
            let nv = v8::Integer::new(scope, nid);
            let tr = v8::Boolean::new(scope, true);
            let vv = v8::Boolean::new(scope, fv);
            let wk = v8::Integer::new(scope, if !fv { -2 } else { -1 });
            let _ = super::cssom_sheets_d1h::call_dom_state_op(
                scope,
                global,
                "op_set_focus_visible",
                &[nv.into(), tr.into(), vv.into(), wk.into()],
            );
        }
        return;
    }
    let prev_focused =
        get_prop(scope, global, "__diting_focused").filter(|v| v.boolean_value(scope));
    if let Some(prev) = prev_focused {
        let _ = call_global(scope, global, "_fireBlurFamily", &[prev, this.into()]);
    }
    set_prop(scope, global, "__diting_focused", this.into());
    set_prop(scope, global, "__diting_click_target", this.into());
    let cmd = v8_str(scope, "set_focused");
    let ns = nid_val(scope, this)
        .to_string(scope)
        .unwrap_or_else(|| v8_str(scope, "undefined"));
    let s1 = v8_str(scope, "1");
    let _ = call_global(
        scope,
        global,
        "_domRaw",
        &[cmd.into(), ns.into(), s1.into()],
    );
    // Set `:focus-visible` state BEFORE synchronously dispatching `focus` and
    // `focusin` so event listeners reading `getComputedStyle(el)` or
    // `el.matches(":focus-visible")` observe the updated state immediately.
    if let Some(nid) = get_prop(scope, this, "_nid").and_then(|v| v.int32_value(scope)) {
        let visible = match explicit_fv {
            Some(v) => v,
            None => {
                if prev_state.0 == nid {
                    prev_state.1 || super::adopted_sheets_d1h::is_text_entry_element(scope, this)
                } else {
                    super::adopted_sheets_d1h::is_text_entry_element(scope, this) || prev_state.2
                }
            }
        };
        let nv = v8::Integer::new(scope, nid);
        let tr = v8::Boolean::new(scope, true);
        let vv = v8::Boolean::new(scope, visible);
        let wk = v8::Integer::new(scope, if explicit_fv == Some(false) { -2 } else { -1 });
        let _ = super::cssom_sheets_d1h::call_dom_state_op(
            scope,
            global,
            "op_set_focus_visible",
            &[nv.into(), tr.into(), vv.into(), wk.into()],
        );
    }

    if call_global(scope, global, "_ns_isTextEntry", &[this.into()])
        .is_some_and(|v| v.boolean_value(scope))
    {
        let ss = get_prop(scope, global, "_ns_selectionStart")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        let se = get_prop(scope, global, "_ns_selectionEnd")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        let unset = ss
            .and_then(|m| call_method(scope, m, "get", &[this.into()]))
            .is_none_or(|v| v.is_null_or_undefined());
        if unset {
            let vlen = get_prop(scope, this, "value")
                .filter(|v| !v.is_null_or_undefined())
                .and_then(|v| v.to_string(scope))
                .map(|s| s.length() as u32)
                .unwrap_or(0);
            let lv = v8::Integer::new_from_unsigned(scope, vlen);
            if let Some(m) = ss {
                let _ = call_method(scope, m, "set", &[this.into(), lv.into()]);
            }
            if let Some(m) = se {
                let _ = call_method(scope, m, "set", &[this.into(), lv.into()]);
            }
            let _ = call_global(scope, global, "_ns_mirrorSelection", &[this.into()]);
        }
    }
    if let Some(fe_ctor) =
        get_prop(scope, global, "FocusEvent").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let rel = prev_focused.unwrap_or_else(|| v8::null(scope).into());
        let init1 = v8::Object::new(scope);
        set_bool(scope, init1, "bubbles", false);
        set_bool(scope, init1, "composed", true);
        set_prop(scope, init1, "relatedTarget", rel);
        let ft = v8_str(scope, "focus");
        if let Some(ev1) = fe_ctor.new_instance(scope, &[ft.into(), init1.into()]) {
            let _ = call_method(scope, this, "dispatchEvent", &[ev1.into()]);
        }
        let init = v8::Object::new(scope);
        set_bool(scope, init, "bubbles", true);
        set_bool(scope, init, "composed", true);
        set_prop(scope, init, "relatedTarget", rel);
        let fit = v8_str(scope, "focusin");
        if let Some(ev2) = fe_ctor.new_instance(scope, &[fit.into(), init.into()]) {
            let _ = call_method(scope, this, "dispatchEvent", &[ev2.into()]);
        }
    }
    let prevent = Local::<v8::Object>::try_from(args.get(0))
        .ok()
        .and_then(|o| get_prop(scope, o, "preventScroll"))
        .is_some_and(|v| v.boolean_value(scope));
    if !prevent {
        v8::tc_scope!(let tc, scope);
        let opts = v8::Object::new(tc);
        set_str(tc, opts, "block", "nearest");
        set_str(tc, opts, "inline", "nearest");
        let _ = call_method(tc, this, "scrollIntoView", &[opts.into()]);
    }
}

unsafe extern "C" fn cb_el_blur(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    if get_prop(scope, global, "__diting_focused").is_some_and(|v| v.strict_equals(this.into())) {
        let _ = call_global(scope, global, "_fireBlurFamily", &[this.into()]);
    }
}

// ---------- Popover API -----------------------------------------------------

fn popover_attr_value<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let pk = v8_str(scope, "popover");
    let v = call_method(scope, el, "getAttribute", &[pk.into()])?;
    if !v.is_null() {
        return Some(v);
    }
    let cmd = v8_str(scope, "attribute_names");
    let nid = nid_val(scope, el);
    if let Some(names) = call_global(scope, global, "_domParse", &[cmd.into(), nid])
        .and_then(|x| Local::<v8::Array>::try_from(x).ok())
    {
        for i in 0..names.length() {
            if let Some(nv) = names.get_index(scope, i).and_then(|x| x.to_string(scope)) {
                if nv
                    .to_rust_string_lossy(scope)
                    .eq_ignore_ascii_case("popover")
                {
                    let hit = call_method(scope, el, "getAttribute", &[nv.into()])?;
                    return if hit.is_null() { None } else { Some(hit) };
                }
            }
        }
    }
    None
}

fn popover_remove_attr(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) {
    let pk = v8_str(scope, "popover");
    if call_method(scope, el, "getAttribute", &[pk.into()]).is_some_and(|v| !v.is_null()) {
        let _ = call_method(scope, el, "removeAttribute", &[pk.into()]);
        return;
    }
    let cmd = v8_str(scope, "attribute_names");
    let nid = nid_val(scope, el);
    if let Some(names) = call_global(scope, global, "_domParse", &[cmd.into(), nid])
        .and_then(|x| Local::<v8::Array>::try_from(x).ok())
    {
        for i in 0..names.length() {
            if let Some(nv) = names.get_index(scope, i).and_then(|x| x.to_string(scope)) {
                if nv
                    .to_rust_string_lossy(scope)
                    .eq_ignore_ascii_case("popover")
                {
                    let _ = call_method(scope, el, "removeAttribute", &[nv.into()]);
                    return;
                }
            }
        }
    }
}

fn check_popover_validity(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    expected_showing: bool,
) -> Option<bool> {
    if get_prop(scope, el, "popover").is_none_or(|v| v.is_null()) {
        svg_throw_dom(
            scope,
            "Not supported on elements that don't have a valid value for the popover attribute",
            "NotSupportedError",
        );
        return None;
    }
    let showing = get_prop(scope, el, "_popoverState")
        .and_then(|v| v.to_string(scope))
        .is_some_and(|s| s.to_rust_string_lossy(scope) == "showing");
    if (expected_showing && !showing) || (!expected_showing && showing) {
        return Some(false);
    }
    if !get_prop(scope, el, "isConnected").is_some_and(|v| v.boolean_value(scope)) {
        svg_throw_dom(
            scope,
            "Invalid on popover elements which aren't connected",
            "InvalidStateError",
        );
        return None;
    }
    Some(true)
}

fn make_pop_toggle_ev<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ev_type: &str,
    old_s: &str,
    new_s: &str,
    cancelable: bool,
) -> Option<Local<'s, v8::Object>> {
    let te = get_prop(scope, global, "ToggleEvent")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    let init = v8::Object::new(scope);
    set_str(scope, init, "oldState", old_s);
    set_str(scope, init, "newState", new_s);
    if cancelable {
        set_bool(scope, init, "cancelable", true);
    }
    let tv = v8_str(scope, ev_type);
    te.new_instance(scope, &[tv.into(), init.into()])
}

fn bump_popover_toggle_gen(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> u32 {
    let cur = get_prop(scope, el, "_popoverToggleGen")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let next = cur.wrapping_add(1).max(1);
    let nv = v8::Integer::new_from_unsigned(scope, next);
    def_own_hidden(scope, el, "_popoverToggleGen", nv.into());
    next
}

fn schedule_popover_toggle(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    opening: bool,
) {
    let gen_id = bump_popover_toggle_gen(scope, el);
    let arr = v8::Array::new(scope, 3);
    arr.set_index(scope, 0, el.into());
    let bv = v8::Boolean::new(scope, opening);
    arr.set_index(scope, 1, bv.into());
    let gv = v8::Integer::new_from_unsigned(scope, gen_id);
    arr.set_index(scope, 2, gv.into());
    if let Some(cb) = v8::Function::builder_raw(cb_popover_timer)
        .data(arr.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    {
        let z = v8::Integer::new(scope, 0);
        let _ = call_global(scope, global, "setTimeout", &[cb.into(), z.into()]);
    }
}

unsafe extern "C" fn cb_popover_timer(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(arr) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(el) = arr
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let expected_gen = arr
        .get_index(scope, 2)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let cur_gen = get_prop(scope, el, "_popoverToggleGen")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    if expected_gen != 0 && cur_gen != expected_gen {
        return;
    }
    let opening = arr
        .get_index(scope, 1)
        .is_some_and(|v| v.boolean_value(scope));
    let global = scope.get_current_context().global(scope);
    v8::tc_scope!(let tc, scope);
    let (o, n) = if opening {
        ("closed", "open")
    } else {
        ("open", "closed")
    };
    if let Some(ev) = make_pop_toggle_ev(tc, global, "toggle", o, n, false) {
        let _ = call_method(tc, el, "dispatchEvent", &[ev.into()]);
    }
}

fn sync_popover_open(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    open: bool,
) {
    let nid = nid_val(scope, el);
    if nid.is_number() {
        if let Some(ops) = ops_obj(scope, global) {
            let bv = v8::Boolean::new(scope, open);
            let _ = call_method(scope, ops, "op_set_popover_open", &[nid, bv.into()]);
        }
    }
    super::bootstrap_d2::bump_mutation_epoch(scope, global);
}

pub(crate) fn popover_type_maybe_changed(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    prev_type: Local<'_, v8::Value>,
) {
    let new_type = get_prop(scope, el, "popover").unwrap_or_else(|| v8::null(scope).into());
    let showing = get_prop(scope, el, "_popoverState")
        .and_then(|v| v.to_string(scope))
        .is_some_and(|s| s.to_rust_string_lossy(scope) == "showing");
    if showing && !prev_type.strict_equals(new_type) {
        if let Some(bev) =
            make_pop_toggle_ev(scope, global, "beforetoggle", "open", "closed", false)
        {
            let _ = call_method(scope, el, "dispatchEvent", &[bev.into()]);
        }
        let hs = v8_str(scope, "hidden");
        def_own_hidden(scope, el, "_popoverState", hs.into());
        sync_popover_open(scope, global, el, false);
        schedule_popover_toggle(scope, global, el, false);
    } else if !showing && new_type.is_null() && !prev_type.is_null() {
        // Removing the `popover` attribute clears the element's PopoverData,
        // cancelling any stale queued popover toggle task.
        let _ = bump_popover_toggle_gen(scope, el);
    }
}

unsafe extern "C" fn cb_popover_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(raw) = popover_attr_value(scope, global, args.this()) else {
        rv.set_null();
        return;
    };
    let s = raw
        .to_string(scope)
        .map(|x| x.to_rust_string_lossy(scope).to_ascii_lowercase())
        .unwrap_or_default();
    let out = match s.as_str() {
        "auto" | "hint" | "manual" => s.as_str(),
        "" => "auto",
        _ => "manual",
    };
    rv.set(v8_str(scope, out).into());
}

unsafe extern "C" fn cb_popover_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let v = args.get(0);
    let global = scope.get_current_context().global(scope);
    if v.is_null_or_undefined() {
        popover_remove_attr(scope, global, this);
        return;
    }
    let Some(vs) = v.to_string(scope) else {
        return;
    };
    let pk = v8_str(scope, "popover");
    let _ = call_method(scope, this, "setAttribute", &[pk.into(), vs.into()]);
}

unsafe extern "C" fn cb_show_popover(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if check_popover_validity(scope, this, false) != Some(true) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    if let Some(bev) = make_pop_toggle_ev(scope, global, "beforetoggle", "closed", "open", true) {
        if !call_method(scope, this, "dispatchEvent", &[bev.into()])
            .is_some_and(|v| v.boolean_value(scope))
        {
            return;
        }
    }
    if check_popover_validity(scope, this, false) != Some(true) {
        return;
    }
    let sh = v8_str(scope, "showing");
    def_own_hidden(scope, this, "_popoverState", sh.into());
    sync_popover_open(scope, global, this, true);
    schedule_popover_toggle(scope, global, this, true);
}

unsafe extern "C" fn cb_hide_popover(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if check_popover_validity(scope, this, true) != Some(true) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    if let Some(bev) = make_pop_toggle_ev(scope, global, "beforetoggle", "open", "closed", false) {
        let _ = call_method(scope, this, "dispatchEvent", &[bev.into()]);
    }
    let hd = v8_str(scope, "hidden");
    def_own_hidden(scope, this, "_popoverState", hd.into());
    sync_popover_open(scope, global, this, false);
    schedule_popover_toggle(scope, global, this, false);
}

unsafe extern "C" fn cb_toggle_popover(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let mut force = args.get(0);
    if let Ok(oo) = Local::<v8::Object>::try_from(force) {
        force = get_prop(scope, oo, "force").unwrap_or_else(|| v8::undefined(scope).into());
    }
    let showing = get_prop(scope, this, "_popoverState")
        .and_then(|v| v.to_string(scope))
        .is_some_and(|s| s.to_rust_string_lossy(scope) == "showing");
    if showing && (force.is_null_or_undefined() || force.is_false()) {
        if call_method(scope, this, "hidePopover", &[]).is_none() {
            return;
        }
    } else if (force.is_null_or_undefined() || force.is_true())
        && call_method(scope, this, "showPopover", &[]).is_none()
    {
        return;
    }
    let now_showing = get_prop(scope, this, "_popoverState")
        .and_then(|v| v.to_string(scope))
        .is_some_and(|s| s.to_rust_string_lossy(scope) == "showing");
    rv.set_bool(now_showing);
}

// ---------- attachInternals & dataset Proxy ---------------------------------

unsafe extern "C" fn cb_attach_internals(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    let reg = get_prop(scope, global, "customElements")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|ce| get_prop(scope, ce, "_registry"))
        .and_then(|v| Local::<v8::Map>::try_from(v).ok());
    let ln = get_prop(scope, this, "localName").unwrap_or_else(|| v8_str(scope, "").into());
    let has_def = reg
        .and_then(|r| r.get(scope, ln))
        .is_some_and(|v| !v.is_null_or_undefined() && v.boolean_value(scope));
    if !has_def {
        svg_throw_dom(
            scope,
            "Failed to execute 'attachInternals' on 'HTMLElement': Unable to attach ElementInternals to non-custom elements.",
            "NotSupportedError",
        );
        return;
    }
    let isk = v8_str(scope, "is");
    if call_method(scope, this, "getAttribute", &[isk.into()])
        .is_some_and(|v| v.boolean_value(scope))
    {
        svg_throw_dom(
            scope,
            "Failed to execute 'attachInternals' on 'HTMLElement': Unable to attach ElementInternals to a customized built-in element.",
            "NotSupportedError",
        );
        return;
    }
    if get_prop(scope, this, "_internalsAttached").is_some_and(|v| v.boolean_value(scope)) {
        svg_throw_dom(
            scope,
            "Failed to execute 'attachInternals' on 'HTMLElement': ElementInternals for the specified element was already attached.",
            "NotSupportedError",
        );
        return;
    }
    let bt = v8::Boolean::new(scope, true);
    def_own_hidden(scope, this, "_internalsAttached", bt.into());
    if let Some(ei_ctor) = get_prop(scope, global, "ElementInternals")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        if let Some(inst) = ei_ctor.new_instance(scope, &[this.into()]) {
            rv.set(inst.into());
        }
    }
}

fn camel_to_data_attr(k: &str) -> String {
    let mut out = String::with_capacity(5 + k.len() + 4);
    out.push_str("data-");
    for c in k.chars() {
        if c.is_ascii_uppercase() {
            out.push('-');
            out.push(c.to_ascii_lowercase());
        } else {
            for lc in c.to_lowercase() {
                out.push(lc);
            }
        }
    }
    out
}

fn data_attr_to_camel(attr: &str) -> String {
    let rest = &attr[5..];
    let mut out = String::with_capacity(rest.len());
    let mut it = rest.chars().peekable();
    while let Some(c) = it.next() {
        if c == '-' {
            if let Some(&nx) = it.peek() {
                if nx.is_ascii_lowercase() {
                    out.push(nx.to_ascii_uppercase());
                    it.next();
                    continue;
                }
            }
        }
        out.push(c);
    }
    out
}

fn has_hyphen_ascii_lower(s: &str) -> bool {
    let bytes = s.as_bytes();
    (0..bytes.len().saturating_sub(1))
        .any(|i| bytes[i] == b'-' && bytes[i + 1].is_ascii_lowercase())
}

fn ds_elem<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    data: Local<'_, v8::Value>,
    target: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    let wm = read_patch_slot(scope, data).and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    wm_get(scope, wm, target)
        .filter(|v| !v.is_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

unsafe extern "C" fn cb_ds_px_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let target = args.get(0);
    let k = args.get(1);
    let receiver = args.get(2);
    if k.is_string() {
        if let (Some(el), Some(ks)) = (ds_elem(scope, args.data(), target), k.to_string(scope)) {
            let key_str = ks.to_rust_string_lossy(scope);
            if !has_hyphen_ascii_lower(&key_str) {
                let an = camel_to_data_attr(&key_str);
                let attr = v8_str(scope, &an);
                if let Some(v) =
                    call_method(scope, el, "getAttribute", &[attr.into()]).filter(|x| !x.is_null())
                {
                    rv.set(v);
                    return;
                }
            }
        }
    }
    let global = scope.get_current_context().global(scope);
    if let Ok(to) = Local::<v8::Object>::try_from(target) {
        if let Some(v) = reflect_get(scope, global, to, k, receiver) {
            rv.set(v);
        }
    }
}

unsafe extern "C" fn cb_ds_px_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let target = args.get(0);
    let k = args.get(1);
    let v = args.get(2);
    if !k.is_string() {
        let global = scope.get_current_context().global(scope);
        if let Some(refl) =
            get_prop(scope, global, "Reflect").and_then(|x| Local::<v8::Object>::try_from(x).ok())
        {
            if let Some(r) = call_method(scope, refl, "set", &[target, k, v, args.get(3)]) {
                rv.set(r);
            }
        }
        return;
    }
    if let (Some(el), Some(ks), Some(vs)) = (
        ds_elem(scope, args.data(), target),
        k.to_string(scope),
        v.to_string(scope),
    ) {
        let key_str = ks.to_rust_string_lossy(scope);
        let bytes = key_str.as_bytes();
        for i in 0..bytes.len().saturating_sub(1) {
            if bytes[i] == b'-' && bytes[i + 1].is_ascii_lowercase() {
                svg_throw_dom(
                    scope,
                    "Failed to set a named property on 'DOMStringMap': property name cannot contain a hyphen followed by a lowercase ASCII letter.",
                    "SyntaxError",
                );
                return;
            }
        }
        let an = camel_to_data_attr(&key_str);
        if an.bytes().any(|b| {
            b <= 0x20 || matches!(b, b'"' | b'\'' | b'>' | b'/' | b'=' | b'<' | b'&' | 0x7f)
        }) {
            svg_throw_dom(
                scope,
                "Failed to set a named property on 'DOMStringMap': not a valid XML Name.",
                "InvalidCharacterError",
            );
            return;
        }
        let attr = v8_str(scope, &an);
        if call_method(scope, el, "setAttribute", &[attr.into(), vs.into()]).is_none() {
            return;
        }
        rv.set_bool(true);
    }
}

unsafe extern "C" fn cb_ds_px_has(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let target = args.get(0);
    let k = args.get(1);
    if k.is_string() {
        if let (Some(el), Some(ks)) = (ds_elem(scope, args.data(), target), k.to_string(scope)) {
            let key_str = ks.to_rust_string_lossy(scope);
            if !has_hyphen_ascii_lower(&key_str) {
                let an = camel_to_data_attr(&key_str);
                let attr = v8_str(scope, &an);
                if call_method(scope, el, "getAttribute", &[attr.into()])
                    .is_some_and(|x| !x.is_null())
                {
                    rv.set_bool(true);
                    return;
                }
            }
        }
    }
    let global = scope.get_current_context().global(scope);
    let ok = get_prop(scope, global, "Reflect")
        .and_then(|x| Local::<v8::Object>::try_from(x).ok())
        .and_then(|r| call_method(scope, r, "has", &[target, k]))
        .is_some_and(|x| x.boolean_value(scope));
    rv.set_bool(ok);
}

unsafe extern "C" fn cb_ds_px_del(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let target = args.get(0);
    let k = args.get(1);
    if !k.is_string() {
        let global = scope.get_current_context().global(scope);
        if let Some(refl) =
            get_prop(scope, global, "Reflect").and_then(|x| Local::<v8::Object>::try_from(x).ok())
        {
            if let Some(r) = call_method(scope, refl, "deleteProperty", &[target, k]) {
                rv.set(r);
            }
        }
        return;
    }
    if let (Some(el), Some(ks)) = (ds_elem(scope, args.data(), target), k.to_string(scope)) {
        let key_str = ks.to_rust_string_lossy(scope);
        if has_hyphen_ascii_lower(&key_str) {
            rv.set_bool(true);
            return;
        }
        let an = camel_to_data_attr(&key_str);
        let attr = v8_str(scope, &an);
        if call_method(scope, el, "removeAttribute", &[attr.into()]).is_none() {
            return;
        }
        rv.set_bool(true);
    }
}

unsafe extern "C" fn cb_ds_px_keys(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let out = v8::Array::new(scope, 0);
    if let Some(el) = ds_elem(scope, args.data(), args.get(0)) {
        let global = scope.get_current_context().global(scope);
        let cmd = v8_str(scope, "attribute_names");
        let nid = nid_val(scope, el);
        if let Some(names) = call_global(scope, global, "_domParse", &[cmd.into(), nid])
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            let mut oi = 0u32;
            for i in 0..names.length() {
                if let Some(ns) = names.get_index(scope, i).and_then(|v| v.to_string(scope)) {
                    let s = ns.to_rust_string_lossy(scope);
                    if s.starts_with("data-") {
                        let cv = v8_str(scope, &data_attr_to_camel(&s));
                        out.set_index(scope, oi, cv.into());
                        oi += 1;
                    }
                }
            }
        }
    }
    rv.set(out.into());
}

unsafe extern "C" fn cb_ds_px_gopd(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let target = args.get(0);
    let k = args.get(1);
    if k.is_string() {
        if let (Some(el), Some(ks)) = (ds_elem(scope, args.data(), target), k.to_string(scope)) {
            let key_str = ks.to_rust_string_lossy(scope);
            if !has_hyphen_ascii_lower(&key_str) {
                let an = camel_to_data_attr(&key_str);
                let attr = v8_str(scope, &an);
                if let Some(v) =
                    call_method(scope, el, "getAttribute", &[attr.into()]).filter(|x| !x.is_null())
                {
                    let d = v8::Object::new(scope);
                    set_prop(scope, d, "value", v);
                    set_bool(scope, d, "writable", true);
                    set_bool(scope, d, "enumerable", true);
                    set_bool(scope, d, "configurable", true);
                    rv.set(d.into());
                    return;
                }
            }
        }
    }
    let global = scope.get_current_context().global(scope);
    if let Some(refl) =
        get_prop(scope, global, "Reflect").and_then(|x| Local::<v8::Object>::try_from(x).ok())
    {
        if let Some(r) = call_method(scope, refl, "getOwnPropertyDescriptor", &[target, k]) {
            rv.set(r);
        }
    }
}

// data slot: `[wm, shared_handler_obj]`
unsafe extern "C" fn cb_dataset_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if let Some(ds) = get_prop(scope, this, "_dataset").filter(|v| v.boolean_value(scope)) {
        rv.set(ds);
        return;
    }
    let Some(st) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let (Some(wm), Some(handler)) = (
        st.get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        st.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let Some(dsm_ctor) = get_prop(scope, global, "DOMStringMap")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let key =
        get_prop(scope, global, "_domStringMapKey").unwrap_or_else(|| v8::undefined(scope).into());
    let Some(target) = dsm_ctor.new_instance(scope, &[key]) else {
        return;
    };
    wm_set(scope, wm, target.into(), this.into());
    if let Some(px) = super::dispatch::new_platform_proxy(scope, target, handler) {
        def_own_hidden(scope, this, "_dataset", px.into());
        rv.set(px.into());
    }
}

pub(crate) fn install_element_ext(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ep: Local<'_, v8::Object>,
) {
    svg_dmth(scope, ep, "click", 0, cb_el_click, None);
    svg_dmth(scope, ep, "focus", 0, cb_el_focus, None);
    svg_dmth(scope, ep, "blur", 0, cb_el_blur, None);
    svg_dacc(
        scope,
        ep,
        "popover",
        cb_popover_get,
        Some(cb_popover_set),
        None,
    );
    svg_dmth(scope, ep, "showPopover", 0, cb_show_popover, None);
    svg_dmth(scope, ep, "hidePopover", 0, cb_hide_popover, None);
    svg_dmth(scope, ep, "togglePopover", 0, cb_toggle_popover, None);
    svg_dmth(scope, ep, "attachInternals", 0, cb_attach_internals, None);

    // dataset Proxy infrastructure
    if let Some(ds_wm) = new_weak_map(scope, global) {
        let wm_slot = alloc_patch_slot(scope, global, ds_wm.into());
        let h = v8::Object::new(scope);
        for (tn, arity, cb) in [
            ("get", 3, cb_ds_px_get as RawCb),
            ("set", 4, cb_ds_px_set as RawCb),
            ("has", 2, cb_ds_px_has as RawCb),
            ("deleteProperty", 2, cb_ds_px_del as RawCb),
            ("ownKeys", 1, cb_ds_px_keys as RawCb),
            ("getOwnPropertyDescriptor", 2, cb_ds_px_gopd as RawCb),
        ] {
            if let Some(f) = make_native_fn(scope, cb, tn, arity, Some(wm_slot)) {
                set_prop(scope, h, tn, f.into());
            }
        }
        let st = v8::Array::new(scope, 2);
        st.set_index(scope, 0, ds_wm.into());
        st.set_index(scope, 1, h.into());
        let st_slot = alloc_patch_slot(scope, global, st.into());
        svg_dacc(scope, ep, "dataset", cb_dataset_get, None, Some(st_slot));
    }

    install_element_box_and_mutators(scope, global, ep);
    install_element_aria_and_shadow(scope, global, ep);
}
