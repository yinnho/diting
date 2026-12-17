//! W3C HTML Worklets + CSS Houdini (`CSS.{paint,animation,layout}Worklet`) +
//! Web Audio `AudioWorklet` / `AudioWorkletNode` with CSP3 §6.1.3 module-graph
//! enforcement (initial fetch, static imports, redirect hops, JSON `connect-src`,
//! and isolated `AudioWorklet` `eval`/Trusted-Types enforcement).

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute, ReturnValue};

use crate::modules::{decode_utf8_bom_only, is_valid_json_mime, RequestedModuleType};

use super::blob_form_d1e::{get_prop, set_prop, v8_str};
use super::convert::{
    illegal_invocation, new_dom_exception, throw_dom_exception, throw_type_error,
};
use super::crypto_keys_d1p::b64_decode_std;
use super::csp_report_d2::flush_csp_violations;
use super::domcore_node_d2::ops_obj;
use super::finalize::obj_helpers;
use super::finalize_window::{define_accessor, make_native_fn, RawCb};
use super::script_prep_d1l::decode_data_text_url_rust;
use super::tail_chrome157::make_ctor;
use super::tail_dom_canvas::{obj_create_proto, proto_of};
use super::trusted_types_d2::priv_key;
use super::worker_classic_d1m::extract_data_url_mime;
use super::worker_d1m::{
    call_method, context_partition_key, mk_step_fn, promise_reject, promise_resolve,
};
use super::worker_module_d1m::is_worker_js_mime;
use super::worker_module_v8_d1m::{
    apply_redirect_fragment, mod_type_from_code, resolve_module_specifier,
};

const PRIV_AW_ID: &str = "diting:audio_worklet_id";
const PRIV_AWN_PORT: &str = "diting:awn_port";
const PRIV_AWN_PARAMS: &str = "diting:awn_params";
const PRIV_AWN_ONERR: &str = "diting:awn_onerr";
const PRIV_AWN_BRAND: &str = "diting:awn_brand";

pub(crate) fn worklet_d2_external_refs() -> [RawCb; 6] {
    [
        cb_worklet_add_module,
        cb_worklet_step,
        cb_audio_worklet_node_ctor,
        cb_audio_worklet_node_get,
        cb_audio_worklet_node_onerr_set,
        cb_audio_worklet_proc_or_reg,
    ]
}

struct WorkletModRecord {
    url: String,
    code: String,
    requests: Vec<(String, RequestedModuleType, String)>,
}

struct WorkletJob {
    worklet_obj: v8::Global<v8::Object>,
    is_audio_worklet: bool,
    credentials: String,
    page_origin: String,
    root_url: String,
    modules: HashMap<(String, RequestedModuleType), WorkletModRecord>,
    in_flight: HashMap<(String, RequestedModuleType), v8::Global<v8::Promise>>,
    resolver: Option<v8::Global<v8::PromiseResolver>>,
}

type AwModMeta = (
    Vec<(String, RequestedModuleType, String)>,
    Option<v8::Global<v8::Value>>,
);

struct AudioWorkletRealm {
    context: v8::Global<v8::Context>,
    processors: HashMap<String, v8::Global<v8::Function>>,
    pending_port: Option<v8::Global<v8::Object>>,
    compiled: HashMap<(String, RequestedModuleType), v8::Global<v8::Module>>,
    by_handle: HashMap<v8::Global<v8::Module>, AwModMeta>,
}

#[derive(Default)]
pub(crate) struct WorkletRegistry {
    next_job_id: u64,
    next_aw_id: u64,
    jobs: HashMap<u64, WorkletJob>,
    audio_worklets: HashMap<u64, AudioWorkletRealm>,
}

impl WorkletRegistry {
    pub(crate) fn clear_with_scope(&mut self, scope: &mut v8::PinScope<'_, '_, ()>) {
        for realm in self.audio_worklets.values() {
            let local_ctx = Local::new(scope, &realm.context);
            local_ctx.clear_all_slots();
        }
        self.clear();
    }

    pub(crate) fn clear(&mut self) {
        self.jobs.clear();
        self.audio_worklets.clear();
    }
}

pub(crate) type WorkletSlot = Rc<RefCell<WorkletRegistry>>;

fn ensure_worklet_reg(scope: &mut v8::PinScope<'_, '_>) -> WorkletSlot {
    if let Some(realm) = crate::vm::realm_slots_from_scope(scope) {
        let mut slot = realm.worklets.borrow_mut();
        return slot
            .get_or_insert_with(|| Rc::new(RefCell::new(WorkletRegistry::default())))
            .clone();
    }
    if let Some(slot) = scope.get_slot::<WorkletSlot>() {
        return slot.clone();
    }
    let reg = Rc::new(RefCell::new(WorkletRegistry::default()));
    scope.set_slot::<WorkletSlot>(reg.clone());
    reg
}

fn worklet_reg(scope: &v8::PinScope<'_, '_>) -> Option<WorkletSlot> {
    if let Some(realm) = crate::vm::realm_slots_from_scope(scope) {
        return realm.worklets.borrow().clone();
    }
    scope.get_slot::<WorkletSlot>().cloned()
}

fn aw_id_for_context(scope: &mut v8::PinScope<'_, '_>, ctx: Local<'_, v8::Context>) -> Option<u64> {
    let reg = worklet_reg(scope)?;
    let borrow = reg.borrow();
    for (&id, realm) in &borrow.audio_worklets {
        if Local::new(scope, &realm.context) == ctx {
            return Some(id);
        }
    }
    None
}

fn mod_type_code(mt: RequestedModuleType) -> i32 {
    match mt {
        RequestedModuleType::JavaScript => 0,
        RequestedModuleType::Json => 1,
        RequestedModuleType::Css => 2,
        RequestedModuleType::Text => 3,
    }
}

fn is_proto_instance(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
    iface: &str,
) -> bool {
    let Ok(obj) = Local::<v8::Object>::try_from(val) else {
        return false;
    };
    let Some(target_proto) = proto_of(scope, global, iface) else {
        return false;
    };
    let target_v: Local<v8::Value> = target_proto.into();
    let mut cur = obj.get_prototype(scope);
    for _ in 0..16 {
        let Some(p) = cur else {
            return false;
        };
        if p == target_v {
            return true;
        }
        cur = Local::<v8::Object>::try_from(p)
            .ok()
            .and_then(|o| o.get_prototype(scope));
    }
    false
}

fn reject_abort<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    msg: &str,
) -> Option<Local<'s, v8::Value>> {
    let exc = new_dom_exception(scope, msg, "AbortError");
    promise_reject(scope, global, exc)
}

fn parse_import_attrs(
    scope: &v8::PinScope<'_, '_>,
    attrs: Local<'_, v8::FixedArray>,
) -> Result<RequestedModuleType, String> {
    let len = attrs.length();
    let mut mod_type = RequestedModuleType::JavaScript;
    let mut i = 0;
    while i + 1 < len {
        let Some(kd) = attrs.get(scope, i) else {
            break;
        };
        let Some(vd) = attrs.get(scope, i + 1) else {
            break;
        };
        if let (Ok(ks), Ok(vs)) = (
            Local::<v8::String>::try_from(kd),
            Local::<v8::String>::try_from(vd),
        ) {
            let k = ks.to_rust_string_lossy(scope);
            let v = vs.to_rust_string_lossy(scope);
            if k != "type" {
                return Err(format!("Unsupported import attribute \"{k}\""));
            }
            mod_type = match v.as_str() {
                "json" => RequestedModuleType::Json,
                "text" => RequestedModuleType::Text,
                other => return Err(format!("Unsupported module type \"{other}\"")),
            };
        }
        i += 3;
    }
    Ok(mod_type)
}

fn extract_static_imports(
    scope: &mut v8::PinScope<'_, '_>,
    url: &str,
    code: &str,
    mod_type: RequestedModuleType,
) -> Result<Vec<(String, RequestedModuleType, String)>, String> {
    if mod_type == RequestedModuleType::Json {
        let stripped = code.strip_prefix('\u{FEFF}').unwrap_or(code);
        v8::tc_scope!(let tc, scope);
        let s = v8_str(tc, stripped);
        if v8::json::parse(tc, s).is_none() || tc.has_caught() {
            if tc.has_caught() {
                tc.reset();
            }
            return Err("Invalid JSON module".to_string());
        }
        return Ok(Vec::new());
    }
    if mod_type != RequestedModuleType::JavaScript {
        return Ok(Vec::new());
    }
    v8::tc_scope!(let tc, scope);
    let name_s = v8_str(tc, url);
    let code_s = v8_str(tc, code);
    let origin = v8::ScriptOrigin::new(
        tc,
        name_s.into(),
        0,
        0,
        false,
        0,
        None,
        false,
        false,
        true,
        None,
    );
    let mut source = v8::script_compiler::Source::new(code_s, Some(&origin));
    let Some(module) = v8::script_compiler::compile_module(tc, &mut source) else {
        if tc.has_caught() {
            tc.reset();
        }
        return Err("SyntaxError compiling worklet module".to_string());
    };
    let reqs_fixed = module.get_module_requests();
    let mut out = Vec::with_capacity(reqs_fixed.length());
    for i in 0..reqs_fixed.length() {
        let Some(item) = reqs_fixed.get(tc, i) else {
            continue;
        };
        let Ok(mr) = Local::<v8::ModuleRequest>::try_from(item) else {
            continue;
        };
        let spec = mr.get_specifier().to_rust_string_lossy(tc);
        let resolved = resolve_module_specifier(&spec, url)?;
        let req_type = parse_import_attrs(tc, mr.get_import_attributes())?;
        out.push((spec, req_type, resolved));
    }
    Ok(out)
}

fn check_doc_csp_sync(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    csp_kind: &str,
    url: &str,
) -> bool {
    let Some(ops) = ops_obj(scope, global) else {
        return true;
    };
    let kv = v8_str(scope, csp_kind);
    let uv = v8_str(scope, url);
    let nv = v8_str(scope, "");
    let allowed = call_method(
        scope,
        ops,
        "op_csp_allows_url",
        &[kv.into(), uv.into(), nv.into()],
    )
    .is_none_or(|v| v.boolean_value(scope));
    flush_csp_violations(scope, global);
    allowed
}

fn load_worklet_children<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    reg: &WorkletSlot,
    job_id: u64,
    requests: &[(String, RequestedModuleType, String)],
) -> Option<Local<'s, v8::Value>> {
    if requests.is_empty() {
        let u = v8::undefined(scope);
        return promise_resolve(scope, global, u.into());
    }
    let arr = v8::Array::new(scope, requests.len() as i32);
    for (i, (_, mt, dep_url)) in requests.iter().enumerate() {
        let dp = ensure_worklet_module(scope, global, reg, job_id, dep_url, *mt)?;
        arr.set_index(scope, i as u32, dp);
    }
    let pc =
        get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    call_method(scope, pc, "all", &[arr.into()])
}

fn ensure_worklet_module<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    reg: &WorkletSlot,
    job_id: u64,
    req_url: &str,
    mod_type: RequestedModuleType,
) -> Option<Local<'s, v8::Value>> {
    let (loaded, in_flight, creds, page_origin) = {
        let borrow = reg.borrow();
        let job = borrow.jobs.get(&job_id)?;
        let key = (req_url.to_string(), mod_type);
        (
            job.modules.contains_key(&key),
            job.in_flight.get(&key).cloned(),
            job.credentials.clone(),
            job.page_origin.clone(),
        )
    };
    if loaded {
        let u = v8::undefined(scope);
        return promise_resolve(scope, global, u.into());
    }
    if let Some(pg) = in_flight {
        return Some(Local::new(scope, pg).into());
    }

    let csp_kind = if mod_type == RequestedModuleType::Json {
        "connect"
    } else {
        "worklet"
    };
    let lower = req_url.to_ascii_lowercase();

    if lower.starts_with("data:") {
        if !check_doc_csp_sync(scope, global, csp_kind, req_url) {
            return reject_abort(scope, global, "Worklet module blocked by CSP.");
        }
        let dmime = extract_data_url_mime(req_url);
        let mime_ok = match mod_type {
            RequestedModuleType::JavaScript => !dmime.is_empty() && is_worker_js_mime(&dmime),
            RequestedModuleType::Json => !dmime.is_empty() && is_valid_json_mime(&dmime),
            RequestedModuleType::Css => false,
            RequestedModuleType::Text => true,
        };
        if !mime_ok {
            return reject_abort(scope, global, "Unsupported worklet module MIME type.");
        }
        let Ok(code) = decode_data_text_url_rust(req_url) else {
            return reject_abort(scope, global, "Failed to decode worklet data: URL.");
        };
        let reqs = match extract_static_imports(scope, req_url, &code, mod_type) {
            Ok(r) => r,
            Err(e) => return reject_abort(scope, global, &e),
        };
        {
            let mut borrow = reg.borrow_mut();
            if let Some(job) = borrow.jobs.get_mut(&job_id) {
                job.modules.insert(
                    (req_url.to_string(), mod_type),
                    WorkletModRecord {
                        url: req_url.to_string(),
                        code,
                        requests: reqs.clone(),
                    },
                );
            }
        }
        return load_worklet_children(scope, global, reg, job_id, &reqs);
    }

    if lower.starts_with("blob:") {
        if !check_doc_csp_sync(scope, global, csp_kind, req_url) {
            return reject_abort(scope, global, "Worklet module blocked by CSP.");
        }
        let (caller_origin, caller_part) = context_partition_key(scope, global);
        let entry_opt = crate::worker_bridge::blob_registry_get_for_context(
            scope,
            req_url,
            &caller_origin,
            &caller_part,
        );
        let mime_opt = entry_opt.as_ref().map(|e| e.mime.clone()).or_else(|| {
            get_prop(scope, global, "__blobObjs")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|bo| get_prop(scope, bo, req_url))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|b| get_prop(scope, b, "type"))
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
        });
        let mime_ok = match mod_type {
            RequestedModuleType::JavaScript => mime_opt
                .as_deref()
                .is_none_or(|t| t.trim().is_empty() || is_worker_js_mime(t)),
            RequestedModuleType::Json => mime_opt
                .as_deref()
                .is_some_and(|t| !t.trim().is_empty() && is_valid_json_mime(t)),
            RequestedModuleType::Css => false,
            RequestedModuleType::Text => true,
        };
        let code_opt = if mime_ok {
            entry_opt
                .map(|e| decode_utf8_bom_only(&e.bytes))
                .or_else(|| {
                    let bo = get_prop(scope, global, "__blobObjs")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        .and_then(|m| get_prop(scope, m, req_url))
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
                    let bv = get_prop(scope, bo, "_bytes")?;
                    let view = Local::<v8::ArrayBufferView>::try_from(bv).ok()?;
                    let mut raw = vec![0u8; view.byte_length()];
                    view.copy_contents(&mut raw);
                    Some(decode_utf8_bom_only(&raw))
                })
        } else {
            None
        };
        let Some(code) = code_opt else {
            return reject_abort(scope, global, "Failed to fetch worklet blob: URL.");
        };
        let reqs = match extract_static_imports(scope, req_url, &code, mod_type) {
            Ok(r) => r,
            Err(e) => return reject_abort(scope, global, &e),
        };
        {
            let mut borrow = reg.borrow_mut();
            if let Some(job) = borrow.jobs.get_mut(&job_id) {
                job.modules.insert(
                    (req_url.to_string(), mod_type),
                    WorkletModRecord {
                        url: req_url.to_string(),
                        code,
                        requests: reqs.clone(),
                    },
                );
            }
        }
        return load_worklet_children(scope, global, reg, job_id, &reqs);
    }

    if !lower.starts_with("http:") && !lower.starts_with("https:") {
        let _ = check_doc_csp_sync(scope, global, csp_kind, req_url);
        return reject_abort(scope, global, "Unsupported worklet URL scheme.");
    }

    let Some(ops) = ops_obj(scope, global) else {
        return reject_abort(scope, global, "Worklet fetch unavailable.");
    };
    let hdrs_json = match mod_type {
        RequestedModuleType::Json => r#"{"Accept":"application/json,*/*;q=0.5"}"#,
        RequestedModuleType::Text => r#"{"Accept":"text/plain,*/*;q=0.5"}"#,
        _ => "{}",
    };
    let uv = v8_str(scope, req_url);
    let ck = v8_str(scope, csp_kind);
    let cr = v8_str(scope, &creds);
    let hj = v8_str(scope, hdrs_json);
    let og = v8_str(scope, &page_origin);
    let rp = v8_str(scope, "\0about:client");
    let Some(fp) = call_method(
        scope,
        ops,
        "op_csp_fetch_url",
        &[
            uv.into(),
            ck.into(),
            cr.into(),
            hj.into(),
            og.into(),
            rp.into(),
        ],
    )
    .and_then(|v| Local::<v8::Object>::try_from(v).ok()) else {
        return reject_abort(scope, global, "Failed to initiate worklet fetch.");
    };

    let fbox = v8::Array::new(scope, 3);
    let jn = v8::Number::new(scope, job_id as f64);
    let mtv = v8::Integer::new(scope, mod_type_code(mod_type));
    fbox.set_index(scope, 0, jn.into());
    fbox.set_index(scope, 1, uv.into());
    fbox.set_index(scope, 2, mtv.into());
    let f_ok = mk_step_fn(scope, cb_worklet_step, "", 1, 1, fbox.into());
    let f_err = mk_step_fn(scope, cb_worklet_step, "", 1, 2, fbox.into());
    let p = call_method(scope, fp, "then", &[f_ok.into(), f_err.into()])?;
    if let Ok(prom) = Local::<v8::Promise>::try_from(p) {
        let mut borrow = reg.borrow_mut();
        if let Some(job) = borrow.jobs.get_mut(&job_id) {
            job.in_flight.insert(
                (req_url.to_string(), mod_type),
                v8::Global::new(scope, prom),
            );
        }
    }
    Some(p)
}

fn ensure_audio_worklet_realm(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    reg: &WorkletSlot,
    worklet_obj: Local<'_, v8::Object>,
) -> Option<u64> {
    let pk = priv_key(scope, PRIV_AW_ID);
    if let Some(id) = worklet_obj
        .get_private(scope, pk)
        .and_then(|v| v.number_value(scope))
        .map(|n| n as u64)
        .filter(|&n| n > 0)
    {
        if reg.borrow().audio_worklets.contains_key(&id) {
            return Some(id);
        }
    }
    let aw_id = {
        let mut borrow = reg.borrow_mut();
        borrow.next_aw_id += 1;
        borrow.next_aw_id
    };
    let main_ctx = scope.get_current_context();
    let tok = main_ctx.get_security_token(scope);
    let ops_val = get_prop(scope, global, "_OPS");

    let global_tmpl = v8::ObjectTemplate::new(scope);
    let mq = main_ctx
        .get_microtask_queue()
        .map(|q| (q as *const v8::MicrotaskQueue).cast_mut());
    let wctx = v8::Context::new(
        scope,
        v8::ContextOptions {
            global_template: Some(global_tmpl),
            microtask_queue: mq,
            ..Default::default()
        },
    );
    if let Some(parent_slots) = main_ctx.get_slot::<crate::vm::RealmSlots>() {
        wctx.set_slot(parent_slots);
    }
    wctx.set_security_token(tok);
    // Delegate eval/Function to `allow_code_gen_from_strings_callback`
    // (`trusted_types_d2::evaluate_codegen_from_strings`) with NO `trustedTypes`.
    wctx.set_allow_generation_from_strings(false);

    let wctx_g = v8::Global::new(scope, wctx);
    {
        v8::scope!(let hs, scope);
        let wctx_l = Local::new(hs, &wctx_g);
        let wscope = &mut v8::ContextScope::new(hs, wctx_l);
        let wg = wctx_l.global(wscope);
        if let Some(ops_v) = ops_val {
            let ok = v8_str(wscope, "_OPS");
            let _ = wg.define_own_property(wscope, ok.into(), ops_v, PropertyAttribute::DONT_ENUM);
        }
        let zero = v8::Integer::new(wscope, 0);
        if let Some(proc_ctor) = make_ctor(
            wscope,
            cb_audio_worklet_proc_or_reg,
            "AudioWorkletProcessor",
            0,
            Some(zero.into()),
        ) {
            set_prop(wscope, wg, "AudioWorkletProcessor", proc_ctor.into());
        }
        let one = v8::Integer::new(wscope, 1);
        if let Some(reg_fn) = make_native_fn(
            wscope,
            cb_audio_worklet_proc_or_reg,
            "registerProcessor",
            2,
            Some(one.into()),
        ) {
            set_prop(wscope, wg, "registerProcessor", reg_fn.into());
        }
        let sr = v8::Number::new(wscope, 44100.0);
        let z = v8::Number::new(wscope, 0.0);
        set_prop(wscope, wg, "sampleRate", sr.into());
        set_prop(wscope, wg, "currentFrame", z.into());
        set_prop(wscope, wg, "currentTime", z.into());
        set_prop(wscope, wg, "globalThis", wg.into());
        set_prop(wscope, wg, "self", wg.into());
    }

    {
        let mut borrow = reg.borrow_mut();
        borrow.audio_worklets.insert(
            aw_id,
            AudioWorkletRealm {
                context: wctx_g,
                processors: HashMap::new(),
                pending_port: None,
                compiled: HashMap::new(),
                by_handle: HashMap::new(),
            },
        );
    }
    let id_v = v8::Number::new(scope, aw_id as f64);
    let _ = worklet_obj.set_private(scope, pk, id_v.into());
    Some(aw_id)
}

fn aw_json_eval_cb<'s>(
    context: Local<'s, v8::Context>,
    module: Local<'s, v8::Module>,
) -> Option<Local<'s, v8::Value>> {
    v8::callback_scope!(unsafe scope, context);
    let aw_id = aw_id_for_context(scope, context)?;
    let reg = worklet_reg(scope)?;
    let mod_g = v8::Global::new(scope, module);
    let val_g = {
        let borrow = reg.borrow();
        let realm = borrow.audio_worklets.get(&aw_id)?;
        realm.by_handle.get(&mod_g)?.1.clone()
    };
    let val: Local<v8::Value> = val_g
        .map(|g| Local::new(scope, g))
        .unwrap_or_else(|| v8::undefined(scope).into());
    let def_k = v8_str(scope, "default");
    let _ = module.set_synthetic_module_export(scope, def_k, val);
    let resolver = v8::PromiseResolver::new(scope)?;
    let undef = v8::undefined(scope);
    let _ = resolver.resolve(scope, undef.into());
    Some(resolver.get_promise(scope).into())
}

fn aw_resolve_cb<'s>(
    context: Local<'s, v8::Context>,
    specifier: Local<'s, v8::String>,
    import_attributes: Local<'s, v8::FixedArray>,
    referrer: Local<'s, v8::Module>,
) -> Option<Local<'s, v8::Module>> {
    v8::callback_scope!(unsafe scope, context);
    let spec_s = specifier.to_rust_string_lossy(scope);
    let aw_id = aw_id_for_context(scope, context)?;
    let reg = worklet_reg(scope)?;
    let req_type =
        parse_import_attrs(scope, import_attributes).unwrap_or(RequestedModuleType::JavaScript);
    let ref_g = v8::Global::new(scope, referrer);
    let target_g = {
        let borrow = reg.borrow();
        let realm = borrow.audio_worklets.get(&aw_id)?;
        let (reqs, _) = realm.by_handle.get(&ref_g)?;
        let (_, _, resolved) = reqs
            .iter()
            .find(|(s, mt, _)| s == &spec_s && *mt == req_type)?;
        realm.compiled.get(&(resolved.clone(), req_type)).cloned()
    };
    target_g.map(|g| Local::new(scope, g))
}

fn evaluate_audio_worklet_job(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    reg: &WorkletSlot,
    job: &WorkletJob,
) {
    let worklet_obj = Local::new(scope, &job.worklet_obj);
    let Some(aw_id) = ensure_audio_worklet_realm(scope, global, reg, worklet_obj) else {
        return;
    };
    let wctx_g = {
        let borrow = reg.borrow();
        let Some(r) = borrow.audio_worklets.get(&aw_id) else {
            return;
        };
        r.context.clone()
    };
    v8::scope!(let hs, scope);
    let wctx = Local::new(hs, &wctx_g);
    let wscope = &mut v8::ContextScope::new(hs, wctx);

    for ((req_url, mod_type), rec) in &job.modules {
        let already = reg
            .borrow()
            .audio_worklets
            .get(&aw_id)
            .is_some_and(|r| r.compiled.contains_key(&(req_url.clone(), *mod_type)));
        if already {
            continue;
        }
        v8::tc_scope!(let tc, wscope);
        let (mod_opt, json_val_g) = if *mod_type == RequestedModuleType::Json {
            let stripped = rec.code.strip_prefix('\u{FEFF}').unwrap_or(&rec.code);
            let sv = v8_str(tc, stripped);
            let val = v8::json::parse(tc, sv).unwrap_or_else(|| v8::undefined(tc).into());
            if tc.has_caught() {
                tc.reset();
                continue;
            }
            let name_s = v8_str(tc, &rec.url);
            let def_s = v8_str(tc, "default");
            let m = v8::Module::create_synthetic_module(tc, name_s, &[def_s], aw_json_eval_cb);
            (Some(m), Some(v8::Global::new(tc, val)))
        } else {
            let name_s = v8_str(tc, &rec.url);
            let code_s = v8_str(tc, &rec.code);
            let origin = v8::ScriptOrigin::new(
                tc,
                name_s.into(),
                0,
                0,
                false,
                0,
                None,
                false,
                false,
                true,
                None,
            );
            let mut src = v8::script_compiler::Source::new(code_s, Some(&origin));
            let m = v8::script_compiler::compile_module(tc, &mut src);
            if tc.has_caught() {
                tc.reset();
            }
            (m, None)
        };
        let Some(m) = mod_opt else {
            continue;
        };
        let mg = v8::Global::new(tc, m);
        let mut borrow = reg.borrow_mut();
        if let Some(realm) = borrow.audio_worklets.get_mut(&aw_id) {
            realm
                .compiled
                .insert((req_url.clone(), *mod_type), mg.clone());
            realm
                .compiled
                .insert((rec.url.clone(), *mod_type), mg.clone());
            realm
                .by_handle
                .insert(mg, (rec.requests.clone(), json_val_g));
        }
    }

    let root_mod_g = {
        let borrow = reg.borrow();
        borrow
            .audio_worklets
            .get(&aw_id)
            .and_then(|r| {
                r.compiled
                    .get(&(job.root_url.clone(), RequestedModuleType::JavaScript))
            })
            .cloned()
    };
    let Some(root_mod_g) = root_mod_g else {
        return;
    };
    v8::tc_scope!(let tc, wscope);
    let root_mod = Local::new(tc, root_mod_g);
    if root_mod.get_status() == v8::ModuleStatus::Uninstantiated
        && root_mod.instantiate_module(tc, aw_resolve_cb).is_none()
    {
        if tc.has_caught() {
            tc.reset();
        }
        return;
    }
    let _ = root_mod.evaluate(tc);
    if tc.has_caught() {
        tc.reset();
    }
}

unsafe extern "C" fn cb_worklet_add_module(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if !is_proto_instance(scope, global, this.into(), "Worklet") {
        let msg = v8_str(scope, "Illegal invocation");
        let err = v8::Exception::type_error(scope, msg);
        if let Some(p) = promise_reject(scope, global, err) {
            rv.set(p);
        }
        return;
    }
    if args.length() < 1 {
        let msg = v8_str(
            scope,
            "Failed to execute 'addModule' on 'Worklet': 1 argument required, but only 0 present.",
        );
        let err = v8::Exception::type_error(scope, msg);
        if let Some(p) = promise_reject(scope, global, err) {
            rv.set(p);
        }
        return;
    }

    let raw_url = {
        v8::tc_scope!(let tc, scope);
        let Some(s) = args.get(0).to_string(tc) else {
            let ex = tc.exception().unwrap_or_else(|| {
                let m = v8_str(tc, "Invalid moduleURL");
                v8::Exception::type_error(tc, m)
            });
            tc.reset();
            if let Some(p) = promise_reject(tc, global, ex) {
                rv.set(p);
            }
            return;
        };
        s.to_rust_string_lossy(tc)
    };

    let mut credentials = "same-origin".to_string();
    if args.length() >= 2 {
        let opt_v = args.get(1);
        if !opt_v.is_undefined() && !opt_v.is_null() {
            let Ok(opt_obj) = Local::<v8::Object>::try_from(opt_v) else {
                let msg = v8_str(
                    scope,
                    "Failed to execute 'addModule' on 'Worklet': parameter 2 is not of type 'WorkletOptions'.",
                );
                let err = v8::Exception::type_error(scope, msg);
                if let Some(p) = promise_reject(scope, global, err) {
                    rv.set(p);
                }
                return;
            };
            if let Some(cv) = get_prop(scope, opt_obj, "credentials").filter(|v| !v.is_undefined())
            {
                let cs = cv.to_rust_string_lossy(scope);
                if !matches!(cs.as_str(), "omit" | "same-origin" | "include") {
                    let msg = v8_str(
                        scope,
                        &format!(
                            "Failed to execute 'addModule' on 'Worklet': The provided value '{cs}' is not a valid enum value of type RequestCredentials."
                        ),
                    );
                    let err = v8::Exception::type_error(scope, msg);
                    if let Some(p) = promise_reject(scope, global, err) {
                        rv.set(p);
                    }
                    return;
                }
                credentials = cs;
            }
        }
    }

    let base_url = get_prop(scope, global, "document")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| get_prop(scope, d, "baseURI"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty() && s != "about:blank")
        .or_else(|| {
            get_prop(scope, global, "location")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|l| get_prop(scope, l, "href"))
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
        })
        .unwrap_or_default();

    let resolved = url::Url::parse(&raw_url)
        .or_else(|_| {
            url::Url::parse(&base_url)
                .map_err(|_| url::ParseError::RelativeUrlWithoutBase)
                .and_then(|b| b.join(&raw_url))
        })
        .map(|u| u.to_string());
    let Ok(root_url) = resolved else {
        let exc = new_dom_exception(
            scope,
            "Failed to execute 'addModule' on 'Worklet': Invalid URL.",
            "SyntaxError",
        );
        if let Some(p) = promise_reject(scope, global, exc) {
            rv.set(p);
        }
        return;
    };

    let page_origin = url::Url::parse(&base_url)
        .ok()
        .filter(|u| matches!(u.scheme(), "http" | "https"))
        .map(|u| u.origin().ascii_serialization())
        .unwrap_or_else(|| "null".to_string());

    let Some(resolver) = v8::PromiseResolver::new(scope) else {
        return;
    };
    let out_prom = resolver.get_promise(scope);
    let is_audio = is_proto_instance(scope, global, this.into(), "AudioWorklet");
    let reg = ensure_worklet_reg(scope);
    let job_id = {
        let mut borrow = reg.borrow_mut();
        borrow.next_job_id += 1;
        let id = borrow.next_job_id;
        borrow.jobs.insert(
            id,
            WorkletJob {
                worklet_obj: v8::Global::new(scope, this),
                is_audio_worklet: is_audio,
                credentials,
                page_origin,
                root_url: root_url.clone(),
                modules: HashMap::new(),
                in_flight: HashMap::new(),
                resolver: Some(v8::Global::new(scope, resolver)),
            },
        );
        id
    };

    let load_p = ensure_worklet_module(
        scope,
        global,
        &reg,
        job_id,
        &root_url,
        RequestedModuleType::JavaScript,
    );
    let Some(po) = load_p.and_then(|v| Local::<v8::Object>::try_from(v).ok()) else {
        let res_g = reg
            .borrow_mut()
            .jobs
            .remove(&job_id)
            .and_then(|j| j.resolver);
        if let Some(rg) = res_g {
            let exc = new_dom_exception(scope, "Worklet addModule failed.", "AbortError");
            let _ = Local::new(scope, rg).reject(scope, exc);
        }
        rv.set(out_prom.into());
        return;
    };
    let jn = v8::Number::new(scope, job_id as f64);
    let f_done = mk_step_fn(scope, cb_worklet_step, "", 1, 3, jn.into());
    let f_fail = mk_step_fn(scope, cb_worklet_step, "", 1, 4, jn.into());
    let _ = call_method(scope, po, "then", &[f_done.into(), f_fail.into()]);
    rv.set(out_prom.into());
}

unsafe extern "C" fn cb_worklet_step(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(data) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let op = data
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let Some(ctx) = data.get_index(scope, 1) else {
        return;
    };
    let Some(reg) = worklet_reg(scope) else {
        return;
    };

    match op {
        // 1: `op_csp_fetch_url` resolved
        1 => {
            flush_csp_violations(scope, global);
            let Ok(fbox) = Local::<v8::Array>::try_from(ctx) else {
                return;
            };
            let job_id = fbox
                .get_index(scope, 0)
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0) as u64;
            let req_url = fbox
                .get_index(scope, 1)
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let mod_type = mod_type_from_code(
                fbox.get_index(scope, 2)
                    .and_then(|v| v.int32_value(scope))
                    .unwrap_or(0),
            );
            {
                let mut borrow = reg.borrow_mut();
                if let Some(job) = borrow.jobs.get_mut(&job_id) {
                    job.in_flight.remove(&(req_url.clone(), mod_type));
                }
            }
            let raw_s = args.get(0).to_rust_string_lossy(scope);
            let parsed_obj = {
                v8::tc_scope!(let tc, scope);
                let sv = v8_str(tc, &raw_s);
                let p = v8::json::parse(tc, sv).and_then(|v| Local::<v8::Object>::try_from(v).ok());
                if tc.has_caught() {
                    tc.reset();
                }
                p
            };
            let Some(res) = parsed_obj else {
                if let Some(p) = reject_abort(scope, global, "Invalid worklet fetch response.") {
                    rv.set(p);
                }
                return;
            };
            let ok = get_prop(scope, res, "ok").is_some_and(|v| v.boolean_value(scope));
            let csp_blocked =
                get_prop(scope, res, "cspBlocked").is_some_and(|v| v.boolean_value(scope));
            if !ok || csp_blocked {
                let err_msg = get_prop(scope, res, "error")
                    .map(|v| v.to_rust_string_lossy(scope))
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "Worklet module fetch aborted.".to_string());
                if let Some(p) = reject_abort(scope, global, &err_msg) {
                    rv.set(p);
                }
                return;
            }
            let ct = get_prop(scope, res, "contentType")
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let mime_ok = match mod_type {
                RequestedModuleType::JavaScript => !ct.is_empty() && is_worker_js_mime(&ct),
                RequestedModuleType::Json => !ct.is_empty() && is_valid_json_mime(&ct),
                RequestedModuleType::Css => false,
                RequestedModuleType::Text => true,
            };
            if !mime_ok {
                if let Some(p) = reject_abort(scope, global, "Unsupported worklet MIME type.") {
                    rv.set(p);
                }
                return;
            }
            let resp_url = get_prop(scope, res, "url")
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let final_url = apply_redirect_fragment(&req_url, &resp_url);
            let b64 = get_prop(scope, res, "bodyBase64")
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let Some(bytes) = b64_decode_std(&b64) else {
                if let Some(p) = reject_abort(scope, global, "Failed to decode worklet body.") {
                    rv.set(p);
                }
                return;
            };
            let code = decode_utf8_bom_only(&bytes);
            let reqs = match extract_static_imports(scope, &final_url, &code, mod_type) {
                Ok(r) => r,
                Err(e) => {
                    if let Some(p) = reject_abort(scope, global, &e) {
                        rv.set(p);
                    }
                    return;
                }
            };
            {
                let mut borrow = reg.borrow_mut();
                if let Some(job) = borrow.jobs.get_mut(&job_id) {
                    job.modules.insert(
                        (req_url.clone(), mod_type),
                        WorkletModRecord {
                            url: final_url.clone(),
                            code: code.clone(),
                            requests: reqs.clone(),
                        },
                    );
                    if final_url != req_url {
                        job.modules.insert(
                            (final_url.clone(), mod_type),
                            WorkletModRecord {
                                url: final_url,
                                code,
                                requests: reqs.clone(),
                            },
                        );
                    }
                }
            }
            if let Some(p) = load_worklet_children(scope, global, &reg, job_id, &reqs) {
                rv.set(p);
            }
        }
        // 2: `op_csp_fetch_url` rejected
        2 => {
            flush_csp_violations(scope, global);
            if let Ok(fbox) = Local::<v8::Array>::try_from(ctx) {
                let job_id = fbox
                    .get_index(scope, 0)
                    .and_then(|v| v.number_value(scope))
                    .unwrap_or(0.0) as u64;
                let req_url = fbox
                    .get_index(scope, 1)
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                let mod_type = mod_type_from_code(
                    fbox.get_index(scope, 2)
                        .and_then(|v| v.int32_value(scope))
                        .unwrap_or(0),
                );
                let mut borrow = reg.borrow_mut();
                if let Some(job) = borrow.jobs.get_mut(&job_id) {
                    job.in_flight.remove(&(req_url, mod_type));
                }
            }
            if let Some(p) = reject_abort(scope, global, "Worklet module fetch failed.") {
                rv.set(p);
            }
        }
        // 3: full module graph ready
        3 => {
            let job_id = ctx.number_value(scope).unwrap_or(0.0) as u64;
            let Some(mut job) = reg.borrow_mut().jobs.remove(&job_id) else {
                return;
            };
            if job.is_audio_worklet {
                evaluate_audio_worklet_job(scope, global, &reg, &job);
            }
            if let Some(rg) = job.resolver.take() {
                let undef = v8::undefined(scope);
                let _ = Local::new(scope, rg).resolve(scope, undef.into());
            }
        }
        // 4: full module graph failed
        4 => {
            flush_csp_violations(scope, global);
            let job_id = ctx.number_value(scope).unwrap_or(0.0) as u64;
            let Some(mut job) = reg.borrow_mut().jobs.remove(&job_id) else {
                return;
            };
            if let Some(rg) = job.resolver.take() {
                let exc = new_dom_exception(scope, "Worklet addModule aborted.", "AbortError");
                let _ = Local::new(scope, rg).reject(scope, exc);
            }
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_audio_worklet_proc_or_reg(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let kind = args.data().int32_value(scope).unwrap_or(0);
    let ctx = scope.get_current_context();
    let Some(aw_id) = aw_id_for_context(scope, ctx) else {
        return;
    };
    let Some(reg) = worklet_reg(scope) else {
        return;
    };
    if kind == 0 {
        // `AudioWorkletProcessor` constructor
        let port_g = reg
            .borrow_mut()
            .audio_worklets
            .get_mut(&aw_id)
            .and_then(|r| r.pending_port.take());
        if let Some(pg) = port_g {
            let port = Local::new(scope, pg);
            set_prop(scope, args.this(), "port", port.into());
        }
    } else {
        // `registerProcessor(name, processorCtor)`
        if args.length() < 2 {
            throw_type_error(scope, "registerProcessor requires 2 arguments");
            return;
        }
        let name = args.get(0).to_rust_string_lossy(scope);
        if name.is_empty() {
            throw_dom_exception(
                scope,
                "Processor name cannot be empty.",
                "NotSupportedError",
            );
            return;
        }
        let Ok(ctor) = Local::<v8::Function>::try_from(args.get(1)) else {
            throw_type_error(scope, "Processor constructor must be a function");
            return;
        };
        let mut borrow = reg.borrow_mut();
        if let Some(realm) = borrow.audio_worklets.get_mut(&aw_id) {
            realm.processors.insert(name, v8::Global::new(scope, ctor));
        }
    }
}

unsafe extern "C" fn cb_audio_worklet_node_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Failed to construct 'AudioWorkletNode': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    if args.length() < 2 {
        throw_type_error(
            scope,
            &format!(
                "Failed to construct 'AudioWorkletNode': 2 arguments required, but only {} present.",
                args.length()
            ),
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Ok(ctx_obj) = Local::<v8::Object>::try_from(args.get(0)) else {
        throw_type_error(
            scope,
            "Failed to construct 'AudioWorkletNode': parameter 1 is not of type 'BaseAudioContext'.",
        );
        return;
    };
    let name = args.get(1).to_rust_string_lossy(scope);
    let Some(aw_obj) = get_prop(scope, ctx_obj, "audioWorklet")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        throw_type_error(
            scope,
            "Failed to construct 'AudioWorkletNode': parameter 1 is not of type 'BaseAudioContext'.",
        );
        return;
    };
    let pk_id = priv_key(scope, PRIV_AW_ID);
    let aw_id = aw_obj
        .get_private(scope, pk_id)
        .and_then(|v| v.number_value(scope))
        .map(|n| n as u64)
        .unwrap_or(0);
    let Some(reg) = worklet_reg(scope) else {
        throw_dom_exception(
            scope,
            &format!("AudioWorkletNode cannot be created: The node name '{name}' is not defined in AudioWorkletGlobalScope."),
            "InvalidStateError",
        );
        return;
    };
    let (wctx_g, proc_ctor_g) = {
        let borrow = reg.borrow();
        let Some(realm) = borrow.audio_worklets.get(&aw_id) else {
            throw_dom_exception(
                scope,
                &format!("AudioWorkletNode cannot be created: The node name '{name}' is not defined in AudioWorkletGlobalScope."),
                "InvalidStateError",
            );
            return;
        };
        let Some(pc) = realm.processors.get(&name).cloned() else {
            throw_dom_exception(
                scope,
                &format!("AudioWorkletNode cannot be created: The node name '{name}' is not defined in AudioWorkletGlobalScope."),
                "InvalidStateError",
            );
            return;
        };
        (realm.context.clone(), pc)
    };

    let Some(mc_ctor) = get_prop(scope, global, "MessageChannel")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        throw_dom_exception(scope, "MessageChannel unavailable.", "InvalidStateError");
        return;
    };
    let Some(mc) = mc_ctor.new_instance(scope, &[]) else {
        return;
    };
    let Some(port1) =
        get_prop(scope, mc, "port1").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(port2) =
        get_prop(scope, mc, "port2").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let port2_g = v8::Global::new(scope, port2);
    {
        let mut borrow = reg.borrow_mut();
        if let Some(realm) = borrow.audio_worklets.get_mut(&aw_id) {
            realm.pending_port = Some(port2_g);
        }
    }
    let opt_arg = if args.length() >= 3 && args.get(2).is_object() {
        Some(v8::Global::new(scope, args.get(2)))
    } else {
        None
    };
    {
        v8::scope!(let hs, scope);
        let wctx = Local::new(hs, &wctx_g);
        let wscope = &mut v8::ContextScope::new(hs, wctx);
        let ctor = Local::new(wscope, proc_ctor_g);
        let opt_v: Local<v8::Value> = opt_arg
            .map(|g| Local::new(wscope, g))
            .unwrap_or_else(|| v8::Object::new(wscope).into());
        v8::tc_scope!(let tc, wscope);
        let _ = ctor.new_instance(tc, &[opt_v]);
        if tc.has_caught() {
            tc.reset();
        }
    }

    let inst = proto_of(scope, global, "AudioWorkletNode")
        .and_then(|p| obj_create_proto(scope, p))
        .unwrap_or_else(|| v8::Object::new(scope));
    let pk_b = priv_key(scope, PRIV_AWN_BRAND);
    let pk_p = priv_key(scope, PRIV_AWN_PORT);
    let pk_pm = priv_key(scope, PRIV_AWN_PARAMS);
    let pk_oe = priv_key(scope, PRIV_AWN_ONERR);
    let tv = v8::Boolean::new(scope, true);
    let nv = v8::null(scope);
    let params = v8::Map::new(scope);
    let _ = inst.set_private(scope, pk_b, tv.into());
    let _ = inst.set_private(scope, pk_p, port1.into());
    let _ = inst.set_private(scope, pk_pm, params.into());
    let _ = inst.set_private(scope, pk_oe, nv.into());
    rv.set(inst.into());
}

fn check_awn_brand(scope: &mut v8::PinScope<'_, '_>, this: Local<'_, v8::Object>) -> bool {
    let pk = priv_key(scope, PRIV_AWN_BRAND);
    if this
        .get_private(scope, pk)
        .is_some_and(|v| v.boolean_value(scope))
    {
        return true;
    }
    illegal_invocation(scope);
    false
}

unsafe extern "C" fn cb_audio_worklet_node_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if !check_awn_brand(scope, this) {
        return;
    }
    let key = match args.data().int32_value(scope).unwrap_or(0) {
        0 => PRIV_AWN_PORT,
        1 => PRIV_AWN_PARAMS,
        _ => PRIV_AWN_ONERR,
    };
    let pk = priv_key(scope, key);
    let val = this
        .get_private(scope, pk)
        .unwrap_or_else(|| v8::null(scope).into());
    ReturnValue::from_function_callback_info(info).set(val);
}

unsafe extern "C" fn cb_audio_worklet_node_onerr_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if !check_awn_brand(scope, this) {
        return;
    }
    let val = args.get(0);
    let stored: Local<v8::Value> = if val.is_function() {
        val
    } else {
        v8::null(scope).into()
    };
    let pk = priv_key(scope, PRIV_AWN_ONERR);
    let _ = this.set_private(scope, pk, stored);
}

pub(crate) fn install_worklets(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    if let Some(wp) = proto_of(scope, global, "Worklet") {
        if let Some(f) = make_native_fn(scope, cb_worklet_add_module, "addModule", 1, None) {
            let k = v8_str(scope, "addModule");
            let _ = wp.define_own_property(scope, k.into(), f.into(), PropertyAttribute::NONE);
        }
        if let Some(css) =
            get_prop(scope, global, "CSS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            for name in ["animationWorklet", "layoutWorklet"] {
                let k = v8_str(scope, name);
                if css.has_own_property(scope, k.into()) != Some(true) {
                    if let Some(inst) = obj_create_proto(scope, wp) {
                        set_prop(scope, css, name, inst.into());
                    }
                }
            }
        }
    }

    if let Some(awn_proto) = proto_of(scope, global, "AudioWorkletNode") {
        if let Some(new_ctor) = make_ctor(
            scope,
            cb_audio_worklet_node_ctor,
            "AudioWorkletNode",
            2,
            None,
        ) {
            let ctor_obj: Local<v8::Object> = new_ctor.into();
            if let Some(audio_node) = get_prop(scope, global, "AudioNode") {
                let _ = ctor_obj.set_prototype(scope, audio_node);
            }
            let pk = v8_str(scope, "prototype");
            let _ = ctor_obj.define_own_property(
                scope,
                pk.into(),
                awn_proto.into(),
                PropertyAttribute::READ_ONLY
                    | PropertyAttribute::DONT_ENUM
                    | PropertyAttribute::DONT_DELETE,
            );
            let ck = v8_str(scope, "constructor");
            let _ = awn_proto.define_own_property(
                scope,
                ck.into(),
                ctor_obj.into(),
                PropertyAttribute::DONT_ENUM,
            );
            let gk = v8_str(scope, "AudioWorkletNode");
            let _ = global.define_own_property(
                scope,
                gk.into(),
                ctor_obj.into(),
                PropertyAttribute::DONT_ENUM,
            );
        }
        if let Some(h) = obj_helpers(scope, global) {
            let d_params: Local<v8::Value> = v8::Integer::new(scope, 1).into();
            let d_port: Local<v8::Value> = v8::Integer::new(scope, 0).into();
            let d_onerr: Local<v8::Value> = v8::Integer::new(scope, 2).into();
            for (name, data, set_cb) in [
                ("parameters", d_params, None),
                ("port", d_port, None),
                (
                    "onprocessorerror",
                    d_onerr,
                    Some(cb_audio_worklet_node_onerr_set as RawCb),
                ),
            ] {
                let g_name = format!("get {name}");
                let g_fn = make_native_fn(scope, cb_audio_worklet_node_get, &g_name, 0, Some(data));
                let s_fn = set_cb.and_then(|scb| {
                    let s_name = format!("set {name}");
                    make_native_fn(scope, scb, &s_name, 1, None)
                });
                let k = v8_str(scope, name);
                define_accessor(scope, &h, awn_proto, k.into(), g_fn, s_fn, true, true);
            }
        }
    }
}
