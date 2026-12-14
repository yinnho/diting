//! Native shell of the WebMCP imperative API: the `ModelContext` interface and
//! the `Document.prototype.modelContext` getter. `ToolActivatedEvent` and
//! `ToolCancelEvent` come from the declarative table in `event_subclasses.rs`.
//!
//! The members are native functions (so they stringify and brand-check like
//! every other platform method) that trampoline into the realm's script
//! registry in `webmcp_js.rs`; the pure algorithms (tool-name grammar, origin
//! trustworthiness) are `crate::webmcp`.

use super::blob_form_d1e::{call_method, get_prop, v8_str};
use super::convert::{illegal_constructor, throw_type_error};
use super::domcore_node_d2::{nid_val, ops_obj};
use super::finalize::{get_proto, obj_helpers};
use super::finalize_window::{
    alloc_patch_slot, define_accessor, make_native_fn, read_patch_slot, RawCb,
};
use super::notification_api::call_event_state_trusted;
use super::value_families::{build_iface, build_sub_iface, define_method_on, seal_iface};
use super::webmcp_form_js::WEBMCP_FORMS_JS;
use super::webmcp_js::WEBMCP_HELPERS_JS;
use crate::webmcp::{normalize_secure_origin, validate_tool_name};
use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, IntegrityLevel, Local, Name,
    PropertyAttribute, ReturnValue,
};

const MAX_WEBMCP_EMIT_BYTES: usize = 2 * 1024 * 1024;

pub(crate) fn stamp_document_brand(scope: &mut v8::PinScope<'_, '_>, doc: Local<'_, v8::Object>) {
    let k = v8::String::new_from_one_byte(
        scope,
        b"diting:document_brand",
        v8::NewStringType::Internalized,
    )
    .unwrap();
    let pk = v8::Private::for_api(scope, Some(k));
    let bt = v8::Boolean::new(scope, true);
    let _ = doc.set_private(scope, pk, bt.into());
}

fn is_branded_document(scope: &mut v8::PinScope<'_, '_>, val: Local<'_, v8::Value>) -> bool {
    let Ok(obj) = Local::<v8::Object>::try_from(val) else {
        return false;
    };
    let k = v8::String::new_from_one_byte(
        scope,
        b"diting:document_brand",
        v8::NewStringType::Internalized,
    )
    .unwrap();
    let pk = v8::Private::for_api(scope, Some(k));
    if obj
        .get_private(scope, pk)
        .is_some_and(|v| v.boolean_value(scope))
    {
        return true;
    }
    let global = scope.get_current_context().global(scope);
    get_prop(scope, global, "document").is_some_and(|d| d.strict_equals(val))
}

fn install_frozen_hidden(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
    val: Local<'_, v8::Value>,
) {
    if let Ok(obj) = Local::<v8::Object>::try_from(val) {
        let _ = obj.set_integrity_level(scope, IntegrityLevel::Frozen);
    }
    let k = v8_str(scope, name);
    let attrs = PropertyAttribute::DONT_ENUM
        | PropertyAttribute::READ_ONLY
        | PropertyAttribute::DONT_DELETE;
    let _ = global.define_own_property(scope, k.into(), val, attrs);
}

pub(crate) fn webmcp_external_refs() -> [RawCb; 8] {
    [
        cb_mc_ctor,
        cb_mc_call,
        cb_doc_mc_get,
        cb_name_ok,
        cb_norm_origin,
        cb_trust,
        cb_emit,
        cb_set_tool_active,
    ]
}

unsafe extern "C" fn cb_mc_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    illegal_constructor(scope);
}

/// Calls the script function stored in the data slot with the receiver and
/// arguments of this native call; a pending exception simply propagates.
unsafe extern "C" fn cb_mc_call(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(f) = read_patch_slot(scope, args.data())
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .and_then(|a| a.get_index(scope, 0))
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let argv: Vec<Local<v8::Value>> = (0..args.length()).map(|i| args.get(i)).collect();
    if let Some(out) = f.call(scope, args.this().into(), &argv) {
        rv.set(out);
    }
}

unsafe extern "C" fn cb_doc_mc_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if !is_branded_document(scope, this.into()) {
        throw_type_error(scope, "Illegal invocation");
        return;
    }
    let Some(f) = read_patch_slot(scope, args.data())
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .and_then(|a| a.get_index(scope, 0))
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    if let Some(out) = f.call(scope, this.into(), &[]) {
        rv.set(out);
    }
}

unsafe extern "C" fn cb_name_ok(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let name = args.get(0).to_rust_string_lossy(scope);
    rv.set(v8::Boolean::new(scope, validate_tool_name(&name).is_ok()).into());
}

unsafe extern "C" fn cb_norm_origin(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let raw = args.get(0).to_rust_string_lossy(scope);
    match normalize_secure_origin(&raw) {
        Some(o) => rv.set(v8::String::new(scope, &o).unwrap().into()),
        None => rv.set(v8::null(scope).into()),
    }
}

unsafe extern "C" fn cb_trust(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    call_event_state_trusted(scope, global, args.get(0));
}

/// Ships one DevTools event (a JSON `{method, params}` string) to the bridge
/// through the console drain, the channel every page-raised CDP event rides.
unsafe extern "C" fn cb_emit(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let payload = args.get(0).to_rust_string_lossy(scope);
    if payload.len() > MAX_WEBMCP_EMIT_BYTES {
        return;
    }
    let body = format!("\0__diting_cdp_ev__:{payload}");
    let global = scope.get_current_context().global(scope);
    let Some(ops) =
        get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let level = v8_str(scope, "debug");
    let text = v8_str(scope, &body);
    let _ = call_method(scope, ops, "op_console_msg", &[level.into(), text.into()]);
}

/// `setActive(element, submit, on)`: flips the `:tool-form-active` (form) or
/// `:tool-submit-active` (submit button) state the selector engine reads.
unsafe extern "C" fn cb_set_tool_active(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(el) = Local::<v8::Object>::try_from(args.get(0)).ok() else {
        return;
    };
    let nid = nid_val(scope, el);
    if !nid.is_number() {
        return;
    }
    let global = scope.get_current_context().global(scope);
    if let Some(ops) = ops_obj(scope, global) {
        let submit = v8::Boolean::new(scope, args.get(1).boolean_value(scope));
        let on = v8::Boolean::new(scope, args.get(2).boolean_value(scope));
        let _ = call_method(
            scope,
            ops,
            "op_set_tool_active",
            &[nid, submit.into(), on.into()],
        );
    }
    super::bootstrap_d2::bump_mutation_epoch(scope, global);
}

fn helper_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<v8::Object>,
    f: Local<v8::Value>,
) -> Local<'s, v8::Value> {
    let arr = v8::Array::new(scope, 1);
    arr.set_index(scope, 0, f);
    alloc_patch_slot(scope, global, arr.into())
}

fn get_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<v8::Object>,
    key: &str,
) -> Option<Local<'s, v8::Object>> {
    let k = v8::String::new(scope, key)?;
    Local::<v8::Object>::try_from(obj.get(scope, k.into())?).ok()
}

fn build_helpers<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let src = v8::String::new(scope, WEBMCP_HELPERS_JS)?;
    let script = v8::Script::compile(scope, src, None)?;
    let factory = Local::<v8::Function>::try_from(script.run(scope)?).ok()?;
    let name_ok = make_native_fn(scope, cb_name_ok, "nameOk", 1, None)?;
    let norm = make_native_fn(scope, cb_norm_origin, "normOrigin", 1, None)?;
    let trust = make_native_fn(scope, cb_trust, "trust", 1, None)?;
    let emit = make_native_fn(scope, cb_emit, "emit", 1, None)?;
    let set_active = make_native_fn(scope, cb_set_tool_active, "setActive", 3, None)?;
    let forms_src = v8::String::new(scope, WEBMCP_FORMS_JS)?;
    let forms_script = v8::Script::compile(scope, forms_src, None)?;
    let forms_factory = forms_script.run(scope)?;
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let out = factory.call(
        scope,
        undef,
        &[
            global.into(),
            name_ok.into(),
            norm.into(),
            trust.into(),
            emit.into(),
            set_active.into(),
            forms_factory,
        ],
    )?;
    Local::<v8::Object>::try_from(out).ok()
}

/// Installs `ModelContext` and `document.modelContext`.
pub fn install_webmcp(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let Some(api) = build_helpers(scope, global) else {
        return;
    };
    let Some((ctor_obj, proto)) = build_sub_iface(
        scope,
        global,
        "ModelContext",
        0,
        "EventTarget",
        cb_mc_ctor,
        None,
    ) else {
        return;
    };
    // DevTools face of the registry, frozen and non-writable/non-configurable so page JS cannot hijack it.
    if let Some(cdp) = api.get(scope, v8::String::new(scope, "cdp").unwrap().into()) {
        install_frozen_hidden(scope, global, "__diting_webmcp", cdp);
    }
    let ck = v8::String::new(scope, "ctor").unwrap();
    api.set(scope, ck.into(), ctor_obj.into());

    for (name, len) in [
        ("registerTool", 1),
        ("waitForToolsUntil", 1),
        ("getTools", 0),
        ("executeTool", 1),
    ] {
        let k = v8::String::new(scope, name).unwrap();
        let Some(f) = api.get(scope, k.into()) else {
            continue;
        };
        let slot = helper_slot(scope, global, f);
        define_method_on(scope, proto, name, len, cb_mc_call, Some(slot));
    }
    if let Some(handlers) = get_obj(scope, api, "handlers") {
        for ty in ["toolchange", "toolactivated", "toolcancel"] {
            let Some(pair) = get_obj(scope, handlers, ty) else {
                continue;
            };
            let mut fns = [None, None];
            for (i, (member, prefix, len)) in [("get", "get", 0), ("set", "set", 1)]
                .into_iter()
                .enumerate()
            {
                let mk = v8::String::new(scope, member).unwrap();
                let Some(f) = pair.get(scope, mk.into()) else {
                    continue;
                };
                let slot = helper_slot(scope, global, f);
                let fname = format!("{prefix} on{ty}");
                fns[i] = make_native_fn(scope, cb_mc_call, &fname, len, Some(slot));
            }
            let key: Local<Name> = v8::String::new(scope, &format!("on{ty}")).unwrap().into();
            define_accessor(scope, &h, proto, key, fns[0], fns[1], true, true);
        }
    }
    seal_iface(scope, ctor_obj, proto);

    // `[Exposed=Window, SecureContext] interface Tool`.
    if let Some((tool_ctor, tool_proto)) = build_iface(scope, global, "Tool", 0, cb_mc_ctor, None) {
        let tk = v8::String::new(scope, "toolCtor").unwrap();
        api.set(scope, tk.into(), tool_ctor.into());
        if let Some(tgetters) = get_obj(scope, api, "toolGetters") {
            for attr in [
                "name",
                "title",
                "description",
                "inputSchema",
                "outputSchema",
                "source",
                "origin",
                "annotations",
            ] {
                let ak = v8::String::new(scope, attr).unwrap();
                let Some(f) = tgetters.get(scope, ak.into()) else {
                    continue;
                };
                let slot = helper_slot(scope, global, f);
                let fname = format!("get {attr}");
                let getter = make_native_fn(scope, cb_mc_call, &fname, 0, Some(slot));
                let key: Local<Name> = ak.into();
                define_accessor(scope, &h, tool_proto, key, getter, None, true, true);
            }
        }
        seal_iface(scope, tool_ctor, tool_proto);
    }

    // `SubmitEvent` is (re)defined later in the install order; its two members
    // are attached by `install_webmcp_submit_event` once it exists.
    if let Some(se) = get_obj(scope, api, "submitEvent") {
        install_frozen_hidden(scope, global, "__diting_webmcp_submit", se.into());
    }

    // `Document.prototype.modelContext`.
    let Some((_, doc_proto)) = get_proto(scope, global, "Document") else {
        return;
    };
    let dk = v8::String::new(scope, "docGetter").unwrap();
    if let Some(f) = api.get(scope, dk.into()) {
        let slot = helper_slot(scope, global, f);
        let getter = make_native_fn(scope, cb_doc_mc_get, "get modelContext", 0, Some(slot));
        let key: Local<Name> = v8::String::new(scope, "modelContext").unwrap().into();
        define_accessor(scope, &h, doc_proto, key, getter, None, true, true);
    }
}

/// Adds `SubmitEvent.prototype.agentInvoked` and `respondWith()`; runs after
/// the install step that defines `SubmitEvent`.
pub fn install_webmcp_submit_event(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let Some(se) = get_obj(scope, global, "__diting_webmcp_submit") else {
        return;
    };
    let Some((_, se_proto)) = get_proto(scope, global, "SubmitEvent") else {
        return;
    };
    let get_k = v8::String::new(scope, "agentInvoked").unwrap();
    if let Some(f) = se.get(scope, get_k.into()) {
        let slot = helper_slot(scope, global, f);
        let getter = make_native_fn(scope, cb_mc_call, "get agentInvoked", 0, Some(slot));
        let key: Local<Name> = v8::String::new(scope, "agentInvoked").unwrap().into();
        define_accessor(scope, &h, se_proto, key, getter, None, true, true);
    }
    let rk = v8::String::new(scope, "respondWith").unwrap();
    if let Some(f) = se.get(scope, rk.into()) {
        let slot = helper_slot(scope, global, f);
        define_method_on(scope, se_proto, "respondWith", 1, cb_mc_call, Some(slot));
    }
}

/// Notifies the WebMCP registry that an iframe document is being unloaded
/// (navigated away or detached) so its tools are cleared and in-flight
/// invocations are canceled/rejected.
pub(super) fn on_iframe_doc_unload(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    is_detach: bool,
) {
    v8::tc_scope!(let tc, scope);
    let Some(wm) =
        get_prop(tc, global, "__diting_webmcp").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let det = v8::Boolean::new(tc, is_detach);
    let _ = call_method(tc, wm, "onUnload", &[doc.into(), det.into()]);
    if tc.has_caught() {
        tc.reset();
    }
}
