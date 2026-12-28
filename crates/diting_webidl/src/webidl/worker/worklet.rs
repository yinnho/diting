//! W3C HTML Worklets + CSS Houdini (`CSS.{paint,animation,layout}Worklet`) +
//! Web Audio `AudioWorklet` / `AudioWorkletNode` with CSP3 §6.1.3 module-graph
//! enforcement (initial fetch, static imports, redirect hops, JSON `connect-src`,
//! and isolated `AudioWorklet` `eval`/Trusted-Types enforcement).

use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_obj, idx_f64, idx_i32, idx_str_lossy, prop_bool, prop_fn, prop_obj,
    prop_str_lossy, set_prop_str, webidl_cb,
};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use v8::{Local, PropertyAttribute};

use diting_runtime::modules::{
    ChildEvalOutcome, ChildModuleGraph, RequestedModuleType, apply_redirect_fragment,
    decode_utf8_bom_only, eval_synthetic_default, is_valid_json_mime,
};

use super::worker_classic::extract_data_url_mime;
use super::worker_core::{
    call_method, context_partition_key, mk_step_fn, promise_reject, promise_resolve,
};
use crate::webidl::core::convert::{
    illegal_invocation, new_dom_exception, throw_dom_exception, throw_type_error,
};
use crate::webidl::crypto::crypto_keys::b64_decode_std;
use crate::webidl::dom::domcore_node::ops_obj;
use crate::webidl::fetch::blob_form::{get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_core::obj_helpers;
use crate::webidl::finalize::finalize_window::{RawCb, define_accessor, make_native_fn};
use crate::webidl::html::script_prep::decode_data_text_url_rust;
use crate::webidl::security::csp_report::flush_csp_violations;
use crate::webidl::security::trusted_types::priv_key;
use crate::webidl::window::tail_chrome157::make_ctor;
use crate::webidl::window::tail_dom_canvas::{obj_create_proto, proto_of};
use diting_runtime::modules::is_javascript_mime_essence as is_worker_js_mime;

pub(super) const PRIV_AW_ID: &str = "diting:audio_worklet_id";
const PRIV_AWN_PORT: &str = "diting:awn_port";
const PRIV_AWN_PARAMS: &str = "diting:awn_params";
const PRIV_AWN_ONERR: &str = "diting:awn_onerr";
const PRIV_AWN_BRAND: &str = "diting:awn_brand";

pub(crate) use super::worklet_audio::run_audio_worklet_processors;

crate::webidl::core::v8_util::ext_refs!(=>
    cb_worklet_add_module, cb_worklet_step, cb_audio_worklet_node_ctor,
    cb_audio_worklet_node_get, cb_audio_worklet_node_onerr_set, cb_audio_worklet_proc_or_reg,
);

struct WorkletJob {
    aw_id: Option<u64>,
    credentials: String,
    page_origin: String,
    root_url: String,
    iframe_doc: Option<v8::Global<v8::Object>>,
    iframe_win: Option<v8::Global<v8::Object>>,
    /// Non-AudioWorklet jobs (CSS Paint/Animation/Layout) validate their static
    /// module graph in a single compilation pass here without storing raw code.
    scratch_graph: ChildModuleGraph,
    in_flight: HashMap<(String, RequestedModuleType), v8::Global<v8::Promise>>,
    resolver: Option<v8::Global<v8::PromiseResolver>>,
}

pub(super) struct AudioWorkletRealm {
    pub(super) context: v8::Global<v8::Context>,
    processors: HashMap<String, v8::Global<v8::Function>>,
    pub(super) active_processors: Vec<v8::Global<v8::Object>>,
    pending_port: Option<v8::Global<v8::Object>>,
    graph: ChildModuleGraph,
}

#[derive(Default)]
pub(crate) struct WorkletRegistry {
    next_job_id: u64,
    next_aw_id: u64,
    jobs: HashMap<u64, WorkletJob>,
    pub(super) audio_worklets: HashMap<u64, AudioWorkletRealm>,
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

/// Evict and clear `v8::Context` slots for the `AudioWorklet` realm owned by
/// `audio_ctx` when `AudioContext.prototype.close()` runs.
pub(crate) fn dispose_audio_worklet_for_ctx(
    scope: &mut v8::PinScope<'_, '_>,
    audio_ctx: Local<'_, v8::Object>,
) {
    let Some(vbag) = crate::webidl::window::tail_dom_canvas::bag_sub(scope, audio_ctx.into(), "v")
    else {
        return;
    };
    let Some(aw_obj) = get_prop(scope, vbag, "audioWorklet").and_then(as_obj) else {
        return;
    };
    let pk = priv_key(scope, PRIV_AW_ID);
    let Some(aw_id) = aw_obj
        .get_private(scope, pk)
        .and_then(|v| v.number_value(scope))
        .map(|n| n as u64)
        .filter(|&n| n > 0)
    else {
        return;
    };
    let _ = aw_obj.delete_private(scope, pk);
    let Some(reg) = worklet_reg(scope) else {
        return;
    };
    let removed = reg.borrow_mut().audio_worklets.remove(&aw_id);
    if let Some(realm) = removed {
        let local_ctx = Local::new(scope, &realm.context);
        if local_ctx != scope.get_current_context() {
            local_ctx.clear_all_slots();
        }
    }
}

pub(crate) type WorkletSlot = Rc<RefCell<WorkletRegistry>>;

fn ensure_worklet_reg(scope: &mut v8::PinScope<'_, '_>) -> WorkletSlot {
    if let Some(realm) = crate::realm_state::ensure_realm_from_scope(scope) {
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

pub(super) fn worklet_reg(scope: &v8::PinScope<'_, '_>) -> Option<WorkletSlot> {
    if let Some(realm) = crate::realm_state::realm_from_scope(scope) {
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

fn is_proto_instance(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
    iface: &str,
) -> bool {
    let Some(obj) = as_obj(val) else {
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
        cur = as_obj(p).and_then(|o| o.get_prototype(scope));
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

fn compile_worklet_module_once(
    scope: &mut v8::PinScope<'_, '_>,
    reg: &WorkletSlot,
    job_id: u64,
    req_url: &str,
    final_url: &str,
    mod_type: RequestedModuleType,
    code: &str,
) -> Result<Vec<(String, RequestedModuleType, String)>, String> {
    let target_ctx = {
        let borrow = reg.borrow();
        let job = borrow
            .jobs
            .get(&job_id)
            .ok_or_else(|| "Worklet job closed".to_string())?;
        if let Some(aw_id) = job.aw_id {
            let realm = borrow
                .audio_worklets
                .get(&aw_id)
                .ok_or_else(|| "AudioWorklet realm closed".to_string())?;
            if let Some(idx) = realm
                .graph
                .get_index(final_url, mod_type)
                .or_else(|| realm.graph.get_index(req_url, mod_type))
            {
                return Ok(realm.graph.modules[idx].requests.clone());
            }
            Some((aw_id, realm.context.clone()))
        } else {
            if let Some(idx) = job
                .scratch_graph
                .get_index(final_url, mod_type)
                .or_else(|| job.scratch_graph.get_index(req_url, mod_type))
            {
                return Ok(job.scratch_graph.modules[idx].requests.clone());
            }
            None
        }
    };

    let compile_in_scope = |cscope: &mut v8::PinScope<'_, '_>,
                            graph: &mut ChildModuleGraph|
     -> Result<Vec<(String, RequestedModuleType, String)>, String> {
        if mod_type == RequestedModuleType::Json || mod_type == RequestedModuleType::Text {
            let stripped = code.strip_prefix('\u{FEFF}').unwrap_or(code);
            let export_val: Local<v8::Value> = if mod_type == RequestedModuleType::Json {
                v8::tc_scope!(let tc, cscope);
                let s = v8_str(tc, stripped);
                let parsed = v8::json::parse(tc, s);
                if tc.has_caught() || parsed.is_none() {
                    if tc.has_caught() {
                        diting_runtime::tc_reset_safe!(tc);
                    }
                    return Err("Invalid JSON module".to_string());
                }
                parsed.unwrap()
            } else {
                v8_str(cscope, stripped).into()
            };
            graph.register_synthetic_module(
                cscope,
                req_url,
                final_url,
                mod_type,
                export_val,
                aw_json_eval_cb,
            );
            return Ok(Vec::new());
        }
        if mod_type != RequestedModuleType::JavaScript {
            return Ok(Vec::new());
        }
        graph
            .compile_js_module(cscope, req_url, final_url, code, false, true)
            .map(|(_, reqs)| reqs)
            .map_err(|_| "SyntaxError compiling worklet module".to_string())
    };

    if let Some((aw_id, wctx_g)) = target_ctx {
        v8::scope!(let hs, scope);
        let wctx = Local::new(hs, wctx_g);
        let wscope = &mut v8::ContextScope::new(hs, wctx);
        let mut borrow = reg.borrow_mut();
        let realm = borrow
            .audio_worklets
            .get_mut(&aw_id)
            .ok_or_else(|| "AudioWorklet realm closed".to_string())?;
        compile_in_scope(wscope, &mut realm.graph)
    } else {
        let mut borrow = reg.borrow_mut();
        let job = borrow
            .jobs
            .get_mut(&job_id)
            .ok_or_else(|| "Worklet job closed".to_string())?;
        compile_in_scope(scope, &mut job.scratch_graph)
    }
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

fn record_doc_worklet_meta(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    resolved_url: &str,
    raw_spec: &str,
) {
    if raw_spec.is_empty() || resolved_url.is_empty() {
        return;
    }
    let Some(ops) = ops_obj(scope, global) else {
        return;
    };
    let kv = v8_str(scope, "__record_script_meta__");
    let packed = format!("{resolved_url}\0\0{raw_spec}");
    let pv = v8_str(scope, &packed);
    let _ = call_method(
        scope,
        ops,
        "op_csp_doc_report_only_check",
        &[kv.into(), pv.into()],
    );
}

fn check_worklet_csp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    iframe_ctx: Option<(Local<'_, v8::Object>, Local<'_, v8::Object>)>,
    csp_kind: &str,
    url: &str,
    raw_spec: &str,
) -> bool {
    if let Some((idoc, iwin)) = iframe_ctx {
        return crate::webidl::security::csp_report::check_iframe_worklet_csp(
            scope, global, idoc, iwin, csp_kind, url, raw_spec,
        );
    }
    if csp_kind == "worklet" {
        record_doc_worklet_meta(scope, global, url, raw_spec);
    }
    check_doc_csp_sync(scope, global, csp_kind, url)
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
    for (i, (raw_spec, mt, dep_url)) in requests.iter().enumerate() {
        let dp = ensure_worklet_module(scope, global, reg, job_id, dep_url, raw_spec, *mt)?;
        arr.set_index(scope, i as u32, dp);
    }
    let pc = prop_obj(scope, global, "Promise")?;
    call_method(scope, pc, "all", &[arr.into()])
}

fn ensure_worklet_module<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    reg: &WorkletSlot,
    job_id: u64,
    req_url: &str,
    raw_spec: &str,
    mod_type: RequestedModuleType,
) -> Option<Local<'s, v8::Value>> {
    let (loaded, in_flight, creds, page_origin, iframe_doc_g, iframe_win_g) = {
        let borrow = reg.borrow();
        let job = borrow.jobs.get(&job_id)?;
        let key = (req_url.to_string(), mod_type);
        let already = match job.aw_id {
            Some(aw_id) => borrow
                .audio_worklets
                .get(&aw_id)
                .is_some_and(|r| r.graph.contains_key(req_url, mod_type)),
            None => job.scratch_graph.contains_key(req_url, mod_type),
        };
        (
            already,
            job.in_flight.get(&key).cloned(),
            job.credentials.clone(),
            job.page_origin.clone(),
            job.iframe_doc.clone(),
            job.iframe_win.clone(),
        )
    };
    let iframe_ctx = iframe_doc_g
        .zip(iframe_win_g)
        .map(|(dg, wg)| (Local::new(scope, dg), Local::new(scope, wg)));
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
        if !check_worklet_csp(scope, global, iframe_ctx, csp_kind, req_url, raw_spec) {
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
        let reqs = match compile_worklet_module_once(
            scope, reg, job_id, req_url, req_url, mod_type, &code,
        ) {
            Ok(r) => r,
            Err(e) => return reject_abort(scope, global, &e),
        };
        return load_worklet_children(scope, global, reg, job_id, &reqs);
    }

    if lower.starts_with("blob:") {
        if !check_worklet_csp(scope, global, iframe_ctx, csp_kind, req_url, raw_spec) {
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
            prop_obj(scope, global, "__blobObjs")
                .and_then(|bo| get_prop(scope, bo, req_url))
                .and_then(as_obj)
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
                    let bo = prop_obj(scope, global, "__blobObjs")
                        .and_then(|m| get_prop(scope, m, req_url))
                        .and_then(as_obj)?;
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
        let reqs = match compile_worklet_module_once(
            scope, reg, job_id, req_url, req_url, mod_type, &code,
        ) {
            Ok(r) => r,
            Err(e) => return reject_abort(scope, global, &e),
        };
        return load_worklet_children(scope, global, reg, job_id, &reqs);
    }

    if !lower.starts_with("http:") && !lower.starts_with("https:") {
        let _ = check_worklet_csp(scope, global, iframe_ctx, csp_kind, req_url, raw_spec);
        return reject_abort(scope, global, "Unsupported worklet URL scheme.");
    }

    if iframe_ctx.is_some() {
        if !check_worklet_csp(scope, global, iframe_ctx, csp_kind, req_url, raw_spec) {
            return reject_abort(scope, global, "Worklet module blocked by CSP.");
        }
    } else if csp_kind == "worklet" {
        record_doc_worklet_meta(scope, global, req_url, raw_spec);
    }

    let Some(ops) = ops_obj(scope, global) else {
        return reject_abort(scope, global, "Worklet fetch unavailable.");
    };
    let hdrs = v8::Object::new(scope);
    match mod_type {
        RequestedModuleType::Json => {
            let av = v8_str(scope, "application/json,*/*;q=0.5");
            set_prop(scope, hdrs, "Accept", av.into());
        }
        RequestedModuleType::Text => {
            set_prop_str(scope, hdrs, "Accept", "text/plain,*/*;q=0.5");
        }
        _ => {}
    }
    let uv = v8_str(scope, req_url);
    let ck = v8_str(scope, if iframe_ctx.is_some() { "" } else { csp_kind });
    let cr = v8_str(scope, &creds);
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
            hdrs.into(),
            og.into(),
            rp.into(),
        ],
    )
    .and_then(as_obj) else {
        return reject_abort(scope, global, "Failed to initiate worklet fetch.");
    };

    let start_t = prop_obj(scope, global, "performance")
        .and_then(|p| call_method(scope, p, "now", &[]))
        .unwrap_or_else(|| v8::Number::new(scope, 0.0).into());
    let fbox = v8::Array::new(scope, 4);
    let jn = v8::Number::new(scope, job_id as f64);
    let mtv = v8::Integer::new(scope, mod_type.to_code());
    fbox.set_index(scope, 0, jn.into());
    fbox.set_index(scope, 1, uv.into());
    fbox.set_index(scope, 2, mtv.into());
    fbox.set_index(scope, 3, start_t);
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
        && reg.borrow().audio_worklets.contains_key(&id)
    {
        return Some(id);
    }
    let aw_id = {
        let mut borrow = reg.borrow_mut();
        borrow.next_aw_id += 1;
        borrow.next_aw_id
    };
    let main_ctx = scope.get_current_context();
    let ops_val = crate::webidl::core::v8_util::ops_obj(scope, global);
    let owning_time_origin = prop_obj(scope, global, "performance")
        .and_then(|p| get_prop(scope, p, "timeOrigin"))
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite())
        .unwrap_or_else(crate::webidl::perf::perf_api::clock_ms_now);
    let owning_coi = prop_bool(scope, global, "crossOriginIsolated");

    // Use the bare ECMAScript-only snapshot context so AudioWorklet never
    // inherits main-window `window`/`document`/`trustedTypes`/`localStorage`.
    let wctx = crate::webidl::core::v8_util::new_bare_child_context(scope, main_ctx);

    let wctx_g = v8::Global::new(scope, wctx);
    {
        v8::scope!(let hs, scope);
        let wctx_l = Local::new(hs, &wctx_g);
        let wscope = &mut v8::ContextScope::new(hs, wctx_l);
        let wg = wctx_l.global(wscope);
        if let Some(ops_v) = ops_val {
            crate::webidl::core::v8_util::priv_set(
                wscope,
                wg,
                crate::webidl::core::v8_util::PRIV_OPS,
                ops_v.into(),
            );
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
        super::worklet_audio::install_worklet_performance(
            wscope,
            wg,
            owning_time_origin,
            owning_coi,
        );
    }

    {
        let mut borrow = reg.borrow_mut();
        borrow.audio_worklets.insert(
            aw_id,
            AudioWorkletRealm {
                context: wctx_g,
                processors: HashMap::new(),
                active_processors: Vec::new(),
                pending_port: None,
                graph: ChildModuleGraph::default(),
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
    diting_runtime::op_reg::guard_v8_boundary(None, || {
        // SAFETY: V8 invokes synthetic-module evaluation callbacks with an active `context`.
        v8::callback_scope!(unsafe scope, context);
        let aw_id = aw_id_for_context(scope, context)?;
        let reg = worklet_reg(scope)?;
        let mod_g = v8::Global::new(scope, module);
        let val_g = {
            let borrow = reg.borrow();
            borrow
                .audio_worklets
                .get(&aw_id)?
                .graph
                .synthetic_value_for_handle(&mod_g)
        };
        eval_synthetic_default(scope, module, val_g)
    })
}

fn aw_resolve_cb<'s>(
    context: Local<'s, v8::Context>,
    specifier: Local<'s, v8::String>,
    import_attributes: Local<'s, v8::FixedArray>,
    referrer: Local<'s, v8::Module>,
) -> Option<Local<'s, v8::Module>> {
    diting_runtime::op_reg::guard_v8_boundary(None, || {
        // SAFETY: V8 invokes module-resolve callbacks on the isolate thread with an active `context`.
        v8::callback_scope!(unsafe scope, context);
        let spec_s = specifier.to_rust_string_lossy(scope);
        let aw_id = aw_id_for_context(scope, context)?;
        let reg = worklet_reg(scope)?;
        let target_g = {
            let borrow = reg.borrow();
            borrow.audio_worklets.get(&aw_id).and_then(|realm| {
                realm.graph.resolve_for_instantiate(
                    scope,
                    &spec_s,
                    import_attributes,
                    referrer,
                    false,
                )
            })
        };
        target_g.map(|g| Local::new(scope, g))
    })
}

webidl_cb!(fn cb_aw_noop(_scope, _args) {});

fn evaluate_audio_worklet_job(
    scope: &mut v8::PinScope<'_, '_>,
    reg: &WorkletSlot,
    aw_id: u64,
    root_url: &str,
) {
    let (wctx_g, root_mod_g) = {
        let borrow = reg.borrow();
        let Some(realm) = borrow.audio_worklets.get(&aw_id) else {
            return;
        };
        let Some(h) = realm
            .graph
            .get_handle(root_url, RequestedModuleType::JavaScript)
        else {
            return;
        };
        (realm.context.clone(), h)
    };
    v8::scope!(let hs, scope);
    let wctx = Local::new(hs, &wctx_g);
    let wscope = &mut v8::ContextScope::new(hs, wctx);
    let root_mod = Local::new(wscope, root_mod_g);
    // Attach a rejection handler to any pending/rejected TLA evaluation promise
    // so worklet runtime errors (e.g. `postMessage` in WPT security-features
    // `worklet-audio` fixtures) never bubble as `unhandledrejection` on the
    // owning `Window` (which shares `RealmSlots` via `inherit_realm_slots`).
    if let ChildEvalOutcome::Pending(po_g) =
        ChildModuleGraph::instantiate_and_evaluate(wscope, root_mod, aw_resolve_cb)
    {
        let po_l = Local::new(wscope, po_g);
        if let Ok(prom) = Local::<v8::Promise>::try_from(po_l)
            && let Some(noop) = make_native_fn(wscope, cb_aw_noop, "", 0, None)
        {
            let _ = prom.catch(wscope, noop);
        }
    }
}

webidl_cb!(fn cb_worklet_add_module(scope, global, args, mut rv) {
    let this = args.this();
    if !is_proto_instance(scope, global, this.into(), "Worklet") {
        let msg = v8_str(scope, "Illegal invocation");
        let err = v8::Exception::type_error(scope, msg);
        rv_opt(&mut rv, promise_reject(scope, global, err));
        return;
    }
    if args.length() < 1 {
        let msg = v8_str(
            scope,
            "Failed to execute 'addModule' on 'Worklet': 1 argument required, but only 0 present.",
        );
        let err = v8::Exception::type_error(scope, msg);
        rv_opt(&mut rv, promise_reject(scope, global, err));
        return;
    }

    let raw_url = {
        v8::tc_scope!(let tc, scope);
        let Some(s) = args.get(0).to_string(tc) else {
            let ex = tc.exception().unwrap_or_else(|| {
                let m = v8_str(tc, "Invalid moduleURL");
                v8::Exception::type_error(tc, m)
            });
            diting_runtime::tc_reset_safe!(tc);
            rv_opt(&mut rv, promise_reject(tc, global, ex));
            return;
        };
        s.to_rust_string_lossy(tc)
    };

    let mut credentials = "same-origin".to_string();
    if args.length() >= 2 {
        let opt_v = args.get(1);
        if !opt_v.is_undefined() && !opt_v.is_null() {
            let Some(opt_obj) = as_obj(opt_v) else {
                let msg = v8_str(
                    scope,
                    "Failed to execute 'addModule' on 'Worklet': parameter 2 is not of type 'WorkletOptions'.",
                );
                let err = v8::Exception::type_error(scope, msg);
                rv_opt(&mut rv, promise_reject(scope, global, err));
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
                    rv_opt(&mut rv, promise_reject(scope, global, err));
                    return;
                }
                credentials = cs;
            }
        }
    }

    let entered_global = scope.get_entered_or_microtask_context().global(scope);
    let entered_win =
        crate::webidl::iframe::iframe_context::win_for_child_global(scope, entered_global);
    let caller_win = crate::webidl::iframe::iframe_win_native::current_realm_win(scope, global)
        .or(entered_win)
        .or_else(|| crate::webidl::iframe::iframe_nav::active_incumbent_window(scope, global))
        .filter(|w| !w.strict_equals(global.into()));
    let caller_doc = caller_win.and_then(|cw| {
        get_prop(scope, cw, "document")
            .or_else(|| get_prop(scope, cw, "_iframeDoc"))
            .and_then(as_obj)
    });

    let base_url = if let Some(cdoc) = caller_doc {
        crate::webidl::iframe::iframe_scripts::iframe_doc_base_url(scope, global, cdoc)
    } else {
        prop_obj(scope, global, "document")
            .and_then(|d| get_prop(scope, d, "baseURI"))
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .filter(|s| !s.is_empty() && s != "about:blank")
            .or_else(|| {
                prop_obj(scope, global, "location")
                    .and_then(|l| get_prop(scope, l, "href"))
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(scope))
            })
            .unwrap_or_default()
    };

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
        rv_opt(&mut rv, promise_reject(scope, global, exc));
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
    // Ensure the AudioWorklet child `v8::Context` upfront so every module in
    // the graph is compiled ONCE directly inside its target context.
    let aw_id = if is_audio {
        ensure_audio_worklet_realm(scope, global, &reg, this)
    } else {
        None
    };
    let job_id = {
        let mut borrow = reg.borrow_mut();
        borrow.next_job_id += 1;
        let id = borrow.next_job_id;
        borrow.jobs.insert(
            id,
            WorkletJob {
                aw_id,
                credentials,
                page_origin,
                root_url: root_url.clone(),
                iframe_doc: caller_doc.map(|d| v8::Global::new(scope, d)),
                iframe_win: caller_win.map(|w| v8::Global::new(scope, w)),
                scratch_graph: ChildModuleGraph::default(),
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
        &raw_url,
        RequestedModuleType::JavaScript,
    );
    let Some(po) = load_p.and_then(as_obj) else {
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
});

webidl_cb!(fn cb_worklet_step(scope, global, args, mut rv) -> Option<()> {
    let data = as_arr(args.data())?;
    let op = idx_i32(scope, data, 0).unwrap_or(-1);
    let ctx = data.get_index(scope, 1)?;
    let reg = worklet_reg(scope)?;

    match op {
        // 1: `op_csp_fetch_url` resolved
        1 => {
            flush_csp_violations(scope, global);
            let fbox = as_arr(ctx)?;
            let job_id = idx_f64(scope, fbox, 0).unwrap_or(0.0) as u64;
            let req_url = idx_str_lossy(scope, fbox, 1).unwrap_or_default();
            let mod_type = RequestedModuleType::from_code(idx_i32(scope, fbox, 2).unwrap_or(0));
            {
                let mut borrow = reg.borrow_mut();
                if let Some(job) = borrow.jobs.get_mut(&job_id) {
                    job.in_flight.remove(&(req_url.clone(), mod_type));
                }
            }
            let Some(res) = as_obj(args.get(0)) else {
                rv_opt(&mut rv, reject_abort(scope, global, "Invalid worklet fetch response."));
                return None;
            };
            let ok = prop_bool(scope, res, "ok");
            let csp_blocked = prop_bool(scope, res, "cspBlocked");
            if !csp_blocked && !req_url.is_empty() && !req_url.starts_with("data:") {
                let t0 = fbox
                    .get_index(scope, 3)
                    .unwrap_or_else(|| v8::Number::new(scope, 0.0).into());
                let uv = v8_str(scope, &req_url);
                let iv = v8_str(scope, "other");
                v8::tc_scope!(let tc, scope);
                let _ = crate::webidl::fetch::blob_form::call_global(
                    tc,
                    global,
                    "__recordFetchTiming",
                    &[t0, uv.into(), iv.into(), res.into()],
                );
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                }
            }
            if !ok || csp_blocked {
                let err_msg = prop_str_lossy(scope, res, "error")
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "Worklet module fetch aborted.".to_string());
                rv_opt(&mut rv, reject_abort(scope, global, &err_msg));
                return None;
            }
            let ct = prop_str_lossy(scope, res, "contentType").unwrap_or_default();
            let mime_ok = match mod_type {
                RequestedModuleType::JavaScript => !ct.is_empty() && is_worker_js_mime(&ct),
                RequestedModuleType::Json => !ct.is_empty() && is_valid_json_mime(&ct),
                RequestedModuleType::Css => false,
                RequestedModuleType::Text => true,
            };
            if !mime_ok {
                rv_opt(&mut rv, reject_abort(scope, global, "Unsupported worklet MIME type."));
                return None;
            }
            let resp_url = prop_str_lossy(scope, res, "url").unwrap_or_default();
            let final_url = apply_redirect_fragment(&req_url, &resp_url);
            if !resp_url.is_empty() && resp_url != req_url {
                let iframe_gs = {
                    let borrow = reg.borrow();
                    borrow
                        .jobs
                        .get(&job_id)
                        .and_then(|j| j.iframe_doc.clone().zip(j.iframe_win.clone()))
                };
                if let Some((dg, wg)) = iframe_gs {
                    let idoc = Local::new(scope, dg);
                    let iwin = Local::new(scope, wg);
                    let rkind = if mod_type == RequestedModuleType::Json {
                        "connect:redirect"
                    } else {
                        "worklet:redirect"
                    };
                    if !crate::webidl::security::csp_report::check_iframe_worklet_csp(
                        scope, global, idoc, iwin, rkind, &resp_url, "",
                    ) {
                        rv_opt(
                            &mut rv,
                            reject_abort(scope, global, "Worklet redirect blocked by CSP."),
                        );
                        return None;
                    }
                }
            }
            let b64 = prop_str_lossy(scope, res, "bodyBase64").unwrap_or_default();
            let Some(bytes) = b64_decode_std(&b64) else {
                rv_opt(&mut rv, reject_abort(scope, global, "Failed to decode worklet body."));
                return None;
            };
            let code = decode_utf8_bom_only(&bytes);
            let reqs = match compile_worklet_module_once(
                scope, &reg, job_id, &req_url, &final_url, mod_type, &code,
            ) {
                Ok(r) => r,
                Err(e) => {
                    rv_opt(&mut rv, reject_abort(scope, global, &e));
                    return None;
                }
            };
            rv_opt(&mut rv, load_worklet_children(scope, global, &reg, job_id, &reqs));
        }
        // 2: `op_csp_fetch_url` rejected
        2 => {
            flush_csp_violations(scope, global);
            if let Some(fbox) = as_arr(ctx) {
                let job_id = idx_f64(scope, fbox, 0).unwrap_or(0.0) as u64;
                let req_url = idx_str_lossy(scope, fbox, 1).unwrap_or_default();
                let mod_type = RequestedModuleType::from_code(idx_i32(scope, fbox, 2).unwrap_or(0));
                let mut borrow = reg.borrow_mut();
                if let Some(job) = borrow.jobs.get_mut(&job_id) {
                    job.in_flight.remove(&(req_url, mod_type));
                }
            }
            rv_opt(&mut rv, reject_abort(scope, global, "Worklet module fetch failed."));
        }
        // 3: full module graph ready
        3 => {
            let job_id = ctx.number_value(scope).unwrap_or(0.0) as u64;
            let mut job = reg.borrow_mut().jobs.remove(&job_id)?;
            if let Some(aw_id) = job.aw_id {
                evaluate_audio_worklet_job(scope, &reg, aw_id, &job.root_url);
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
            let mut job = reg.borrow_mut().jobs.remove(&job_id)?;
            if let Some(rg) = job.resolver.take() {
                let exc = new_dom_exception(scope, "Worklet addModule aborted.", "AbortError");
                let _ = Local::new(scope, rg).reject(scope, exc);
            }
        }
        _ => {}
    }
});

webidl_cb!(fn cb_audio_worklet_proc_or_reg(scope, args) -> Option<()> {
    let kind = args.data().int32_value(scope).unwrap_or(0);
    let ctx = scope.get_current_context();
    let aw_id = aw_id_for_context(scope, ctx)?;
    let reg = worklet_reg(scope)?;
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
            return None;
        }
        let name = args.get(0).to_rust_string_lossy(scope);
        if name.is_empty() {
            throw_dom_exception(
                scope,
                "Processor name cannot be empty.",
                "NotSupportedError",
            );
            return None;
        }
        let Some(ctor) = as_fn(args.get(1)) else {
            throw_type_error(scope, "Processor constructor must be a function");
            return None;
        };
        let mut borrow = reg.borrow_mut();
        if let Some(realm) = borrow.audio_worklets.get_mut(&aw_id) {
            realm.processors.insert(name, v8::Global::new(scope, ctor));
        }
    }
});

webidl_cb!(fn cb_audio_worklet_node_ctor(scope, args, mut rv) -> Option<()> {
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Failed to construct 'AudioWorkletNode': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return None;
    }
    if args.length() < 2 {
        throw_type_error(
            scope,
            &format!(
                "Failed to construct 'AudioWorkletNode': 2 arguments required, but only {} present.",
                args.length()
            ),
        );
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let Some(ctx_obj) = as_obj(args.get(0)) else {
        throw_type_error(
            scope,
            "Failed to construct 'AudioWorkletNode': parameter 1 is not of type 'BaseAudioContext'.",
        );
        return None;
    };
    let name = args.get(1).to_rust_string_lossy(scope);
    let Some(aw_obj) = prop_obj(scope, ctx_obj, "audioWorklet") else {
        throw_type_error(
            scope,
            "Failed to construct 'AudioWorkletNode': parameter 1 is not of type 'BaseAudioContext'.",
        );
        return None;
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
        return None;
    };
    let (wctx_g, proc_ctor_g) = {
        let borrow = reg.borrow();
        let Some(realm) = borrow.audio_worklets.get(&aw_id) else {
            throw_dom_exception(
                scope,
                &format!("AudioWorkletNode cannot be created: The node name '{name}' is not defined in AudioWorkletGlobalScope."),
                "InvalidStateError",
            );
            return None;
        };
        let Some(pc) = realm.processors.get(&name).cloned() else {
            throw_dom_exception(
                scope,
                &format!("AudioWorkletNode cannot be created: The node name '{name}' is not defined in AudioWorkletGlobalScope."),
                "InvalidStateError",
            );
            return None;
        };
        (realm.context.clone(), pc)
    };

    let Some(mc_ctor) = prop_fn(scope, global, "MessageChannel") else {
        throw_dom_exception(scope, "MessageChannel unavailable.", "InvalidStateError");
        return None;
    };
    let mc = mc_ctor.new_instance(scope, &[])?;
    let port1 = prop_obj(scope, mc, "port1")?;
    let port2 = prop_obj(scope, mc, "port2")?;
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
    let proc_inst_g = {
        v8::scope!(let hs, scope);
        let wctx = Local::new(hs, &wctx_g);
        let wscope = &mut v8::ContextScope::new(hs, wctx);
        let ctor = Local::new(wscope, proc_ctor_g);
        let opt_v: Local<v8::Value> = opt_arg
            .map(|g| Local::new(wscope, g))
            .unwrap_or_else(|| v8::Object::new(wscope).into());
        v8::tc_scope!(let tc, wscope);
        let created = ctor.new_instance(tc, &[opt_v]);
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
            None
        } else {
            created.map(|obj| v8::Global::new(tc, obj))
        }
    };
    if let Some(pg) = proc_inst_g {
        let mut borrow = reg.borrow_mut();
        if let Some(realm) = borrow.audio_worklets.get_mut(&aw_id) {
            realm.active_processors.push(pg);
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
});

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

webidl_cb!(fn cb_audio_worklet_node_get(scope, args, mut rv) {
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
    rv.set(val);
});

webidl_cb!(fn cb_audio_worklet_node_onerr_set(scope, args) {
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
});

pub(crate) fn install_worklets(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    if let Some(wp) = proto_of(scope, global, "Worklet") {
        if let Some(f) = make_native_fn(scope, cb_worklet_add_module, "addModule", 1, None) {
            let k = v8_str(scope, "addModule");
            let _ = wp.define_own_property(scope, k.into(), f.into(), PropertyAttribute::NONE);
        }
        if let Some(css) = prop_obj(scope, global, "CSS") {
            for name in ["animationWorklet", "layoutWorklet"] {
                let k = v8_str(scope, name);
                if css.has_own_property(scope, k.into()) != Some(true)
                    && let Some(inst) = obj_create_proto(scope, wp)
                {
                    set_prop(scope, css, name, inst.into());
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
