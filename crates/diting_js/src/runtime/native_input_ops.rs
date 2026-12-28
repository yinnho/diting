//! Unified native V8 input dispatcher covering CDP, WebDriver, and Firecrawl
//! actions (Wave L3 — 4 input stacks → 1).

use std::time::Duration;

use serde_json::{Value, json};
use v8::Local;

use super::JsRuntime;
use super::native_drag::NativeDragKind;
use super::native_interact::{dispatch_native_event, mark_trusted, set_field_value};
use super::native_keyboard::{NativeKeyEvent, set_control_val_native};
use super::native_mouse::{NativeMouseEvent, get_native_ctor, hit_target};
use super::native_touch_wheel::{
    NativeTouchKind, NativeTouchPoint, apply_scroll_chain, num_prop, remaining_room,
    user_wheel_allows_axis, wheel_computed_style_props,
};
use super::subresource_boot::{
    call_method, el_get_attr, get_bool, get_fn, get_obj, get_prop, get_str_opt, s_val, set_prop,
};

#[derive(Clone, Debug)]
pub enum NativeInputOp {
    Mouse(NativeMouseEvent),
    Wheel {
        x: f64,
        y: f64,
        dx: f64,
        dy: f64,
    },
    Touch {
        kind: NativeTouchKind,
        points: Vec<NativeTouchPoint>,
    },
    Key(NativeKeyEvent),
    InsertText {
        text: String,
    },
    Drag {
        kind: NativeDragKind,
        x: f64,
        y: f64,
        modifiers: i64,
        payload: Value,
    },
    SynthesizeScrollGesture {
        scroll_x: f64,
        scroll_y: f64,
    },
    SynthesizeTapGesture {
        x: f64,
        y: f64,
    },
    WdClick {
        eid: String,
    },
    WdClear {
        eid: String,
    },
    WdSendKeys {
        eid: String,
        text: String,
    },
    ClickSelectorNav {
        selector: String,
    },
    WriteTextSelector {
        selector: String,
        text: String,
    },
    PressKeyNav {
        key: String,
        code: String,
        key_code: u32,
        submit_get_form: bool,
    },
    Scroll {
        dx: f64,
        dy: f64,
        x: Option<f64>,
        y: Option<f64>,
        selector: Option<String>,
    },
    HitTestSelector {
        x: f64,
        y: f64,
    },
}

fn wd_resolve_el<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    eid: &str,
) -> Option<Local<'s, v8::Object>> {
    let pk = v8::String::new_from_utf8(scope, b"diting#g:wdReg", v8::NewStringType::Internalized)?;
    let pkey = v8::Private::for_api(scope, Some(pk));
    let wd = global
        .get_private(scope, pkey)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let map = get_obj(scope, wd, "map")?;
    let el = get_obj(scope, map, eid)?;
    if get_prop(scope, el, "isConnected").is_some_and(|v| v.is_false()) {
        let k = s_val(scope, eid);
        let _ = map.delete(scope, k.into());
        return None;
    }
    Some(el)
}

fn has_value_prop(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    let vk = s_val(scope, "value");
    el.has(scope, vk.into()).unwrap_or(false)
}

fn dispatch_trusted_simple(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
    kind: &str,
    bubbles: bool,
    cancelable: bool,
) -> bool {
    let Some(ctor) = get_native_ctor(scope, global, "Event") else {
        return true;
    };
    let kv = s_val(scope, kind);
    let init = v8::Object::new(scope);
    let bv = v8::Boolean::new(scope, bubbles);
    let cv = v8::Boolean::new(scope, cancelable);
    set_prop(scope, init, "bubbles", bv.into());
    set_prop(scope, init, "cancelable", cv.into());
    let Some(ev) = ctor.new_instance(scope, &[kv.into(), init.into()]) else {
        return true;
    };
    let ev = mark_trusted(scope, global, ev);
    dispatch_native_event(scope, global, target, ev)
}

#[allow(clippy::too_many_arguments)]
fn dispatch_trusted_key(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
    ev_type: &str,
    key: &str,
    code: Option<&str>,
    key_code: u32,
    cancelable: bool,
) -> bool {
    let Some(ctor) = get_native_ctor(scope, global, "KeyboardEvent") else {
        return true;
    };
    let kv = s_val(scope, ev_type);
    let init = v8::Object::new(scope);
    let key_v = s_val(scope, key);
    let kc_v = v8::Integer::new_from_unsigned(scope, key_code);
    let tv = v8::Boolean::new(scope, true);
    let cv = v8::Boolean::new(scope, cancelable);
    set_prop(scope, init, "key", key_v.into());
    if let Some(c) = code {
        let code_v = s_val(scope, c);
        set_prop(scope, init, "code", code_v.into());
    }
    set_prop(scope, init, "keyCode", kc_v.into());
    set_prop(scope, init, "which", kc_v.into());
    set_prop(scope, init, "bubbles", tv.into());
    set_prop(scope, init, "cancelable", cv.into());
    let Some(ev) = ctor.new_instance(scope, &[kv.into(), init.into()]) else {
        return true;
    };
    let ev = mark_trusted(scope, global, ev);
    dispatch_native_event(scope, global, target, ev)
}

fn serialize_get_form_url(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> String {
    let Some(form) = get_obj(scope, el, "form") else {
        return String::new();
    };
    if get_str_opt(scope, form, "method").is_some_and(|m| m.eq_ignore_ascii_case("post")) {
        return String::new();
    }
    let href = get_obj(scope, global, "location")
        .and_then(|l| get_str_opt(scope, l, "href"))
        .unwrap_or_default();
    let action = get_str_opt(scope, form, "action")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| href.clone());
    let Ok(base) = url::Url::parse(&href) else {
        return String::new();
    };
    let Ok(mut target_url) = base.join(&action) else {
        return String::new();
    };
    if let Some(elements) = get_obj(scope, form, "elements") {
        let len = get_prop(scope, elements, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        let mut pairs: Vec<(String, String)> = Vec::new();
        for i in 0..len {
            let Some(c) = elements
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                continue;
            };
            let Some(name) = get_str_opt(scope, c, "name").filter(|s| !s.is_empty()) else {
                continue;
            };
            if get_bool(scope, c, "disabled") {
                continue;
            }
            let ty = get_str_opt(scope, c, "type").unwrap_or_default();
            match ty.as_str() {
                "submit" | "button" | "image" | "file" | "reset" => continue,
                "checkbox" | "radio" => {
                    if get_bool(scope, c, "checked") {
                        let v = get_str_opt(scope, c, "value")
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| "on".to_string());
                        pairs.push((name, v));
                    }
                }
                "select-multiple" => {
                    if let Some(opts) = get_obj(scope, c, "selectedOptions") {
                        let olen = get_prop(scope, opts, "length")
                            .and_then(|v| v.uint32_value(scope))
                            .unwrap_or(0);
                        for j in 0..olen {
                            if let Some(o) = opts
                                .get_index(scope, j)
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            {
                                let ov = get_str_opt(scope, o, "value").unwrap_or_default();
                                pairs.push((name.clone(), ov));
                            }
                        }
                    }
                }
                _ => {
                    let v = get_str_opt(scope, c, "value").unwrap_or_default();
                    pairs.push((name, v));
                }
            }
        }
        if !pairs.is_empty() {
            let mut qp = target_url.query_pairs_mut();
            for (k, v) in pairs {
                qp.append_pair(&k, &v);
            }
        }
    }
    target_url.to_string()
}

impl JsRuntime {
    /// Unified single-stack native V8 input executor for CDP, WebDriver, and
    /// Firecrawl actions.
    pub fn dispatch_native_input(
        &mut self,
        op: &NativeInputOp,
        timeout: Duration,
    ) -> Result<Value, String> {
        match op {
            NativeInputOp::Mouse(ev) => {
                self.dispatch_mouse_event_native(*ev, timeout)?;
                Ok(Value::Null)
            }
            NativeInputOp::Wheel { x, y, dx, dy } => {
                self.dispatch_wheel_native(*x, *y, *dx, *dy, timeout)?;
                Ok(Value::Null)
            }
            NativeInputOp::Touch { kind, points } => {
                self.dispatch_touch_native(*kind, points, timeout)?;
                Ok(Value::Null)
            }
            NativeInputOp::Key(ev) => {
                self.dispatch_key_event_native(ev, timeout)?;
                Ok(Value::Null)
            }
            NativeInputOp::InsertText { text } => {
                self.insert_text_native(text, timeout)?;
                Ok(Value::Null)
            }
            NativeInputOp::Drag {
                kind,
                x,
                y,
                modifiers,
                payload,
            } => {
                self.dispatch_drag_event_native(*kind, *x, *y, *modifiers, payload, timeout)?;
                Ok(Value::Null)
            }
            NativeInputOp::SynthesizeScrollGesture { scroll_x, scroll_y } => {
                self.synthesize_scroll_gesture_native(*scroll_x, *scroll_y, timeout)?;
                Ok(Value::Null)
            }
            NativeInputOp::SynthesizeTapGesture { x, y } => {
                self.synthesize_tap_gesture_native(*x, *y, timeout)?;
                Ok(Value::Null)
            }
            NativeInputOp::WdClick { eid } => self.wd_click_native(eid, timeout),
            NativeInputOp::WdClear { eid } => self.wd_clear_native(eid, timeout),
            NativeInputOp::WdSendKeys { eid, text } => self.wd_send_keys_native(eid, text, timeout),
            NativeInputOp::ClickSelectorNav { selector } => {
                self.click_selector_nav_native(selector, timeout)
            }
            NativeInputOp::WriteTextSelector { selector, text } => {
                self.write_text_selector_native(selector, text, timeout)
            }
            NativeInputOp::PressKeyNav {
                key,
                code,
                key_code,
                submit_get_form,
            } => self.press_key_nav_native(key, code, *key_code, *submit_get_form, timeout),
            NativeInputOp::Scroll {
                dx,
                dy,
                x,
                y,
                selector,
            } => self.scroll_container_native(*dx, *dy, *x, *y, selector.as_deref(), timeout),
            NativeInputOp::HitTestSelector { x, y } => {
                Ok(match self.hit_test_selector_native(*x, *y, timeout)? {
                    Some(sel) => Value::String(sel),
                    None => Value::Null,
                })
            }
        }
    }

    fn wd_click_native(&mut self, eid: &str, timeout: Duration) -> Result<Value, String> {
        self.heal_before_entry();
        let token = self.arm_watchdog(timeout);
        let out = self.runtime.with_active_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let global = tc.get_current_context().global(tc);
            let Some(el) = wd_resolve_el(tc, global, eid) else {
                return json!({ "__wd_stale": true });
            };
            if get_str_opt(tc, el, "tagName").as_deref() == Some("OPTION") {
                let mut sel = get_obj(tc, el, "parentElement");
                while let Some(cur) = sel {
                    if get_str_opt(tc, cur, "tagName").as_deref() == Some("SELECT") {
                        break;
                    }
                    sel = get_obj(tc, cur, "parentElement");
                }
                if let Some(sel) = sel {
                    let tv = v8::Boolean::new(tc, true);
                    set_prop(tc, el, "selected", tv.into());
                    if let Some(v) = get_prop(tc, el, "value") {
                        set_prop(tc, sel, "value", v);
                    }
                    dispatch_trusted_simple(tc, global, sel, "input", true, false);
                    dispatch_trusted_simple(tc, global, sel, "change", true, false);
                }
            } else {
                let disabled = get_fn(tc, global, "_isFormControlDisabled")
                    .and_then(|f| f.call(tc, global.into(), &[el.into()]))
                    .is_some_and(|v| v.boolean_value(tc));
                if !disabled {
                    if !super::native_keyboard_edit::focus_and_place_caret_in_editable(
                        tc, global, el,
                    ) && get_fn(tc, el, "focus").is_some()
                    {
                        let _ = call_method(tc, el, "focus", &[]);
                    }
                    if get_fn(tc, el, "click").is_some() {
                        let _ = call_method(tc, el, "click", &[]);
                    }
                }
            }
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
            Value::Null
        });
        if self.disarm_watchdog(token) {
            return Err("WebDriver click timed out".to_string());
        }
        Ok(out)
    }

    fn wd_clear_native(&mut self, eid: &str, timeout: Duration) -> Result<Value, String> {
        self.heal_before_entry();
        let token = self.arm_watchdog(timeout);
        let out = self.runtime.with_active_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let global = tc.get_current_context().global(tc);
            let Some(el) = wd_resolve_el(tc, global, eid) else {
                return json!({ "__wd_stale": true });
            };
            if get_fn(tc, el, "focus").is_some() {
                let _ = call_method(tc, el, "focus", &[]);
            }
            if has_value_prop(tc, el) {
                let empty = s_val(tc, "");
                set_field_value(tc, global, el, "value", empty.into());
                dispatch_trusted_simple(tc, global, el, "input", true, false);
                dispatch_trusted_simple(tc, global, el, "change", true, false);
            }
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
            Value::Null
        });
        if self.disarm_watchdog(token) {
            return Err("WebDriver clear timed out".to_string());
        }
        Ok(out)
    }

    fn wd_send_keys_native(
        &mut self,
        eid: &str,
        text: &str,
        timeout: Duration,
    ) -> Result<Value, String> {
        self.heal_before_entry();
        let token = self.arm_watchdog(timeout);
        let out = self.runtime.with_active_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let global = tc.get_current_context().global(tc);
            let Some(el) = wd_resolve_el(tc, global, eid) else {
                return json!({ "__wd_stale": true });
            };
            if get_fn(tc, el, "focus").is_some() {
                let _ = call_method(tc, el, "focus", &[]);
            }
            let has_val = has_value_prop(tc, el);
            let is_input = get_str_opt(tc, el, "tagName").as_deref() == Some("INPUT");
            for ch in text.chars() {
                let code = ch as u32;
                match code {
                    0xE007 | 0xE006 => {
                        let ok = dispatch_trusted_key(
                            tc,
                            global,
                            el,
                            "keydown",
                            "Enter",
                            Some("Enter"),
                            13,
                            true,
                        );
                        dispatch_trusted_key(
                            tc,
                            global,
                            el,
                            "keypress",
                            "Enter",
                            Some("Enter"),
                            13,
                            true,
                        );
                        dispatch_trusted_key(
                            tc,
                            global,
                            el,
                            "keyup",
                            "Enter",
                            Some("Enter"),
                            13,
                            false,
                        );
                        if ok && is_input {
                            if let Some(form) = get_obj(tc, el, "form")
                                && dispatch_trusted_simple(tc, global, form, "submit", true, true)
                                && get_fn(tc, form, "submit").is_some()
                            {
                                let _ = call_method(tc, form, "submit", &[]);
                            }
                        } else if ok && super::native_keyboard_edit::is_enter_activatable(tc, el) {
                            super::native_keyboard_edit::dispatch_synthetic_activation_click(
                                tc, global, el,
                            );
                        }
                    }
                    0xE004 => {
                        dispatch_trusted_key(
                            tc,
                            global,
                            el,
                            "keydown",
                            "Tab",
                            Some("Tab"),
                            9,
                            true,
                        );
                        dispatch_trusted_key(tc, global, el, "keyup", "Tab", Some("Tab"), 9, false);
                    }
                    0xE00C => {
                        let ok = dispatch_trusted_key(
                            tc,
                            global,
                            el,
                            "keydown",
                            "Escape",
                            Some("Escape"),
                            27,
                            true,
                        );
                        if ok {
                            let _ = diting_webidl::global_priv_call(
                                tc,
                                global,
                                b"diting#g:handleCloseRequest",
                                &[],
                            );
                        }
                        dispatch_trusted_key(
                            tc,
                            global,
                            el,
                            "keyup",
                            "Escape",
                            Some("Escape"),
                            27,
                            false,
                        );
                    }
                    0xE003 | 0xE017 => {
                        let forward = code == 0xE017;
                        let (kname, vk) = if forward {
                            ("Delete", 46)
                        } else {
                            ("Backspace", 8)
                        };
                        let ok = dispatch_trusted_key(
                            tc,
                            global,
                            el,
                            "keydown",
                            kname,
                            Some(kname),
                            vk,
                            true,
                        );
                        if ok {
                            if has_val {
                                let cur = get_str_opt(tc, el, "value").unwrap_or_default();
                                let units: Vec<u16> = cur.encode_utf16().collect();
                                let len = units.len();
                                let mut s = get_prop(tc, el, "selectionStart")
                                    .and_then(|v| v.int32_value(tc))
                                    .map(|n| (n.max(0) as usize).min(len))
                                    .unwrap_or(len);
                                let mut e = get_prop(tc, el, "selectionEnd")
                                    .and_then(|v| v.int32_value(tc))
                                    .map(|n| (n.max(0) as usize).min(len))
                                    .unwrap_or(s)
                                    .max(s);
                                if !forward && s == e && s > 0 {
                                    s -= 1;
                                    if s > 0
                                        && (0xDC00..=0xDFFF).contains(&units[s])
                                        && (0xD800..=0xDBFF).contains(&units[s - 1])
                                    {
                                        s -= 1;
                                    }
                                } else if forward && s == e && e < len {
                                    e += 1;
                                    if e < len
                                        && (0xD800..=0xDBFF).contains(&units[e - 1])
                                        && (0xDC00..=0xDFFF).contains(&units[e])
                                    {
                                        e += 1;
                                    }
                                }
                                if s < e {
                                    let mut next_u16 = Vec::with_capacity(len - (e - s));
                                    next_u16.extend_from_slice(&units[..s]);
                                    next_u16.extend_from_slice(&units[e..]);
                                    let next_s = String::from_utf16_lossy(&next_u16);
                                    let nv = s_val(tc, &next_s);
                                    set_field_value(tc, global, el, "value", nv.into());
                                    let pv = v8::Integer::new(tc, s as i32);
                                    let _ = call_method(
                                        tc,
                                        el,
                                        "setSelectionRange",
                                        &[pv.into(), pv.into()],
                                    );
                                    let _ = diting_webidl::global_priv_call(
                                        tc,
                                        global,
                                        b"diting#g:queueTextSelChange",
                                        &[el.into()],
                                    );
                                    dispatch_trusted_simple(tc, global, el, "input", true, false);
                                }
                            } else if get_bool(tc, el, "isContentEditable") {
                                let win = get_obj(tc, el, "ownerDocument")
                                    .and_then(|d| get_obj(tc, d, "defaultView"))
                                    .unwrap_or(global);
                                let _ = super::native_keyboard_edit::handle_contenteditable_delete(
                                    tc, global, win, el, forward,
                                );
                            }
                        }
                        dispatch_trusted_key(
                            tc,
                            global,
                            el,
                            "keyup",
                            kname,
                            Some(kname),
                            vk,
                            false,
                        );
                    }
                    0xE010..=0xE015 => {
                        let (kname, vk) = match code {
                            0xE010 => ("End", 35),
                            0xE011 => ("Home", 36),
                            0xE012 => ("ArrowLeft", 37),
                            0xE013 => ("ArrowUp", 38),
                            0xE014 => ("ArrowRight", 39),
                            _ => ("ArrowDown", 40),
                        };
                        let ok = dispatch_trusted_key(
                            tc,
                            global,
                            el,
                            "keydown",
                            kname,
                            Some(kname),
                            vk,
                            true,
                        );
                        if ok {
                            if has_val {
                                super::native_keyboard_edit::handle_text_control_caret_key(
                                    tc, global, el, kname, 0,
                                );
                            } else if get_bool(tc, el, "isContentEditable") {
                                let win = get_obj(tc, el, "ownerDocument")
                                    .and_then(|d| get_obj(tc, d, "defaultView"))
                                    .unwrap_or(global);
                                super::native_keyboard_edit::handle_contenteditable_caret_key(
                                    tc, global, win, kname, 0,
                                );
                            }
                        }
                        dispatch_trusted_key(
                            tc,
                            global,
                            el,
                            "keyup",
                            kname,
                            Some(kname),
                            vk,
                            false,
                        );
                    }
                    0x20 => {
                        let ok = dispatch_trusted_key(
                            tc,
                            global,
                            el,
                            "keydown",
                            " ",
                            Some("Space"),
                            32,
                            true,
                        );
                        if ok && has_val {
                            let mut cur = get_str_opt(tc, el, "value").unwrap_or_default();
                            cur.push(' ');
                            let nv = s_val(tc, &cur);
                            set_field_value(tc, global, el, "value", nv.into());
                            let _ = diting_webidl::global_priv_call(
                                tc,
                                global,
                                b"diting#g:markUserEdit",
                                &[el.into(), nv.into()],
                            );
                            dispatch_trusted_simple(tc, global, el, "input", true, false);
                        }
                        let up_ok = dispatch_trusted_key(
                            tc,
                            global,
                            el,
                            "keyup",
                            " ",
                            Some("Space"),
                            32,
                            false,
                        );
                        if ok
                            && up_ok
                            && !has_val
                            && super::native_keyboard_edit::is_space_activatable(tc, el)
                        {
                            super::native_keyboard_edit::dispatch_synthetic_activation_click(
                                tc, global, el,
                            );
                        }
                    }
                    _ => {
                        let key_s = ch.to_string();
                        dispatch_trusted_key(tc, global, el, "keydown", &key_s, None, code, false);
                        if has_val {
                            let mut cur = get_str_opt(tc, el, "value").unwrap_or_default();
                            cur.push(ch);
                            let nv = s_val(tc, &cur);
                            set_field_value(tc, global, el, "value", nv.into());
                            let _ = diting_webidl::global_priv_call(
                                tc,
                                global,
                                b"diting#g:markUserEdit",
                                &[el.into(), nv.into()],
                            );
                            dispatch_trusted_simple(tc, global, el, "input", true, false);
                        }
                        dispatch_trusted_key(tc, global, el, "keyup", &key_s, None, code, false);
                    }
                }
            }
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
            Value::Null
        });
        if self.disarm_watchdog(token) {
            return Err("WebDriver sendKeys timed out".to_string());
        }
        Ok(out)
    }

    fn click_selector_nav_native(
        &mut self,
        selector: &str,
        timeout: Duration,
    ) -> Result<Value, String> {
        self.heal_before_entry();
        let token = self.arm_watchdog(timeout);
        let href_out = self.runtime.with_active_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let global = tc.get_current_context().global(tc);
            let Some(doc) = get_obj(tc, global, "document") else {
                return String::new();
            };
            let sv = s_val(tc, selector);
            let el = call_method(tc, doc, "querySelector", &[sv.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
                return String::new();
            }
            let Some(el) = el else {
                return String::new();
            };
            let _ = call_method(tc, el, "click", &[]);
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }

            if get_str_opt(tc, el, "tagName").as_deref() == Some("A") {
                let href = get_str_opt(tc, el, "href").unwrap_or_default();
                let attr = el_get_attr(tc, el, "href").unwrap_or_default();
                if href.is_empty() || href.starts_with("javascript:") || attr.starts_with('#') {
                    String::new()
                } else {
                    href
                }
            } else {
                String::new()
            }
        });
        if self.disarm_watchdog(token) {
            return Err("click selector timed out".to_string());
        }
        Ok(Value::String(href_out))
    }

    fn write_text_selector_native(
        &mut self,
        selector: &str,
        text: &str,
        timeout: Duration,
    ) -> Result<Value, String> {
        self.heal_before_entry();
        let token = self.arm_watchdog(timeout);
        let ok = self.runtime.with_active_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let global = tc.get_current_context().global(tc);
            let Some(doc) = get_obj(tc, global, "document") else {
                return false;
            };
            let sv = s_val(tc, selector);
            let el = call_method(tc, doc, "querySelector", &[sv.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
                return false;
            }
            let Some(el) = el else {
                return false;
            };
            let _ = call_method(tc, el, "focus", &[]);
            set_control_val_native(tc, global, el, text);
            dispatch_trusted_simple(tc, global, el, "input", true, false);
            dispatch_trusted_simple(tc, global, el, "change", true, false);
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
            true
        });
        if self.disarm_watchdog(token) {
            return Err("write text timed out".to_string());
        }
        Ok(Value::Bool(ok))
    }

    fn press_key_nav_native(
        &mut self,
        key: &str,
        code: &str,
        key_code: u32,
        submit_get_form: bool,
        timeout: Duration,
    ) -> Result<Value, String> {
        self.heal_before_entry();
        let token = self.arm_watchdog(timeout);
        let nav_url = self.runtime.with_active_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let global = tc.get_current_context().global(tc);
            let Some(doc) = get_obj(tc, global, "document") else {
                return String::new();
            };
            let Some(el) = get_obj(tc, doc, "activeElement") else {
                return String::new();
            };
            dispatch_trusted_key(tc, global, el, "keydown", key, Some(code), key_code, true);
            dispatch_trusted_key(tc, global, el, "keypress", key, Some(code), key_code, true);
            dispatch_trusted_key(tc, global, el, "keyup", key, Some(code), key_code, false);
            let out = if submit_get_form {
                serialize_get_form_url(tc, global, el)
            } else {
                String::new()
            };
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
            out
        });
        if self.disarm_watchdog(token) {
            return Err("press key timed out".to_string());
        }
        Ok(Value::String(nav_url))
    }

    /// Scroll a targeted selector, hit-tested `(x, y)` container, viewport
    /// center, or first visible scrollable overflow container and return
    /// truthful `{"scrolled", "scroll_left", "scroll_top"}` JSON.
    pub fn scroll_container_native(
        &mut self,
        dx: f64,
        dy: f64,
        x: Option<f64>,
        y: Option<f64>,
        selector: Option<&str>,
        timeout: Duration,
    ) -> Result<Value, String> {
        self.heal_before_entry();
        let token = self.arm_watchdog(timeout);
        let out = self.runtime.with_active_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let global = tc.get_current_context().global(tc);
            let Some(doc) = get_obj(tc, global, "document") else {
                return json!({ "scrolled": false, "scroll_left": 0.0, "scroll_top": 0.0 });
            };
            let dx = if dx.is_finite() { dx } else { 0.0 };
            let dy = if dy.is_finite() { dy } else { 0.0 };
            let mut fallback_pos: Option<(f64, f64)> = None;
            let applied = if let Some(sel) = selector.map(str::trim).filter(|s| !s.is_empty()) {
                let sv = s_val(tc, sel);
                let el = call_method(tc, doc, "querySelector", &[sv.into()])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok());
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                    None
                } else if let Some(el) = el {
                    fallback_pos = Some((
                        num_prop(tc, el, "scrollLeft"),
                        num_prop(tc, el, "scrollTop"),
                    ));
                    apply_scroll_chain(tc, global, doc, el, dx, dy, false)
                } else {
                    None
                }
            } else if let (Some(px), Some(py)) = (x, y) {
                let start = hit_target(tc, global, px, py)
                    .map(|(e, _, _)| e)
                    .or_else(|| get_obj(tc, doc, "body"))
                    .or_else(|| get_obj(tc, doc, "documentElement"));
                start.and_then(|el| apply_scroll_chain(tc, global, doc, el, dx, dy, false))
            } else {
                let vw = num_prop(tc, global, "innerWidth");
                let vh = num_prop(tc, global, "innerHeight");
                let cx = if vw > 0.0 { vw / 2.0 } else { 640.0 };
                let cy = if vh > 0.0 { vh / 2.0 } else { 360.0 };
                let hit = hit_target(tc, global, cx, cy);
                let mut res = hit
                    .as_ref()
                    .and_then(|(el, _, _)| apply_scroll_chain(tc, global, doc, *el, dx, dy, false));
                if res.is_none() {
                    let star = s_val(tc, "*");
                    if let Some(list) = call_method(tc, doc, "querySelectorAll", &[star.into()])
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let len = get_prop(tc, list, "length")
                            .and_then(|v| v.uint32_value(tc))
                            .unwrap_or(0)
                            .min(4096);
                        for i in 0..len {
                            let Some(el) = list
                                .get_index(tc, i)
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            else {
                                continue;
                            };
                            let ln = get_str_opt(tc, el, "localName").unwrap_or_default();
                            if ln == "html" || ln == "body" || !get_bool(tc, el, "isConnected") {
                                continue;
                            }
                            if let Some(vis) = wheel_computed_style_props(
                                tc,
                                global,
                                el,
                                &["display", "visibility"],
                            ) && (vis[0] == "none" || vis[1] == "hidden")
                            {
                                continue;
                            }
                            let allow_x = dx != 0.0 && user_wheel_allows_axis(tc, global, el, true);
                            let allow_y =
                                dy != 0.0 && user_wheel_allows_axis(tc, global, el, false);
                            if !allow_x && !allow_y {
                                continue;
                            }
                            let cur_x = num_prop(tc, el, "scrollLeft");
                            let cur_y = num_prop(tc, el, "scrollTop");
                            let max_x = (num_prop(tc, el, "scrollWidth")
                                - num_prop(tc, el, "clientWidth"))
                            .max(0.0);
                            let max_y = (num_prop(tc, el, "scrollHeight")
                                - num_prop(tc, el, "clientHeight"))
                            .max(0.0);
                            if fallback_pos.is_none() && (max_x > 0.5 || max_y > 0.5) {
                                fallback_pos = Some((cur_x, cur_y));
                            }
                            if (allow_x && remaining_room(cur_x, max_x, dx))
                                || (allow_y && remaining_room(cur_y, max_y, dy))
                            {
                                res = apply_scroll_chain(tc, global, doc, el, dx, dy, false);
                                if res.is_some() {
                                    break;
                                }
                            }
                        }
                    }
                }
                if res.is_none() && hit.is_none() {
                    res = apply_scroll_chain(tc, global, doc, doc, dx, dy, false);
                }
                res
            };
            let result = if let Some(a) = applied {
                json!({
                    "scrolled": true,
                    "scroll_left": a.scroll_left,
                    "scroll_top": a.scroll_top,
                })
            } else {
                let (sl, st) = fallback_pos.unwrap_or_else(|| {
                    get_obj(tc, doc, "scrollingElement")
                        .or_else(|| get_obj(tc, doc, "documentElement"))
                        .map(|r| (num_prop(tc, r, "scrollLeft"), num_prop(tc, r, "scrollTop")))
                        .unwrap_or((0.0, 0.0))
                });
                json!({
                    "scrolled": false,
                    "scroll_left": sl,
                    "scroll_top": st,
                })
            };
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
            result
        });
        if self.disarm_watchdog(token) {
            return Err("scroll container timed out".to_string());
        }
        Ok(out)
    }

    /// Hit-test `(x, y)` and return a concise CSS selector (`#<id>`, or
    /// `.<first_class>` / `<tag>` + first `data-*` attribute).
    pub fn hit_test_selector_native(
        &mut self,
        x: f64,
        y: f64,
        timeout: Duration,
    ) -> Result<Option<String>, String> {
        self.heal_before_entry();
        let token = self.arm_watchdog(timeout);
        let out = self.runtime.with_active_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let global = tc.get_current_context().global(tc);
            let (el, _, _) = hit_target(tc, global, x, y)?;
            if let Some(id) = el_get_attr(tc, el, "id")
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
            {
                return Some(format!("#{id}"));
            }
            let first_class = el_get_attr(tc, el, "class")
                .and_then(|cls| cls.split_whitespace().next().map(str::to_string));
            let mut sel = if let Some(cls) = first_class {
                format!(".{cls}")
            } else {
                get_str_opt(tc, el, "localName")
                    .or_else(|| get_str_opt(tc, el, "tagName").map(|t| t.to_ascii_lowercase()))
                    .filter(|s| !s.is_empty())?
            };
            if let Some(names) = call_method(tc, el, "getAttributeNames", &[])
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                for i in 0..names.length() {
                    let Some(nv) = names.get_index(tc, i) else {
                        continue;
                    };
                    let name = nv.to_rust_string_lossy(tc);
                    if name.starts_with("data-") {
                        let raw_val = el_get_attr(tc, el, &name).unwrap_or_default();
                        let esc = raw_val.replace('\\', "\\\\").replace('\'', "\\'");
                        sel.push_str(&format!("[{name}='{esc}']"));
                        break;
                    }
                }
            }
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
            Some(sel)
        });
        if self.disarm_watchdog(token) {
            return Err("hit test timed out".to_string());
        }
        Ok(out)
    }
}
