//! WHATWG Streams §4.11 Cross-Realm Transform & Transferable Streams
//! (`ReadableStream`, `WritableStream`, `TransformStream`) over entangled
//! `MessagePort`s — shared by both in-realm (`structuredClone` / same-isolate
//! `postMessage` / `MessagePort` / `AudioWorklet` / `ServiceWorker`) and
//! cross-Isolate (`Worker.postMessage` / cross-thread `MessagePort`) transfers.

use std::sync::Arc;
use v8::Local;

use crate::webidl::core::convert::{new_dom_exception, throw_dom_exception};
use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_arr, idx_bool, idx_obj, priv_set, prop_bool, prop_fn, prop_obj,
    prop_str_lossy, set_prop_str, webidl_cb,
};
use crate::webidl::dom::dom_wrap_sel::mk_fn;
use crate::webidl::fetch::blob_form::{call_method, get_prop, set_prop, v8_str};
use crate::webidl::streams::message_port;
use crate::webidl::streams::streams_core::{
    PRIV_TS_PAIR, rs_rec_priv, streams_slot_of, ts_pair_of, ws_stream_rec,
};
use crate::webidl::streams::streams_pipe::{PipeOptions, rs_pipe_to_start};
use crate::webidl::streams::streams_qs::{def_data_prop, null_proto_obj, p_reject_native};
use crate::webidl::streams::streams_ts::{mk_resolver_box, settle_any_box_err, settle_any_box_ok};
use crate::webidl::worker::clone_helpers::sc_intrinsic_fn;
use crate::worker_bridge::CrossThreadPortEndpoint;

/// Compare two ASCII serialized origins (`http://host:port`) for same-site
/// equivalence (scheme + registrable domain / host), used for cross-agent-cluster
/// `WebAssembly.Module` deserialization rejection (`messageerror`).
pub(crate) fn origins_same_site(a: &str, b: &str) -> bool {
    if a == b && !a.is_empty() && a != "null" {
        return true;
    }
    if a.is_empty() || b.is_empty() || a == "null" || b == "null" {
        return false;
    }
    let (Ok(ua), Ok(ub)) = (url::Url::parse(a), url::Url::parse(b)) else {
        return false;
    };
    if ua.scheme() != ub.scheme() {
        return false;
    }
    let (Some(ha), Some(hb)) = (ua.host_str(), ub.host_str()) else {
        return false;
    };
    if ha.eq_ignore_ascii_case(hb) {
        return true;
    }
    if ha.parse::<std::net::IpAddr>().is_ok() || hb.parse::<std::net::IpAddr>().is_ok() {
        return false;
    }
    fn reg_domain(host: &str) -> Option<String> {
        let h = host.trim_end_matches('.');
        let parts: Vec<&str> = h.split('.').collect();
        if parts.len() < 2 {
            return None;
        }
        Some(format!(
            "{}.{}",
            parts[parts.len() - 2].to_ascii_lowercase(),
            parts[parts.len() - 1].to_ascii_lowercase()
        ))
    }
    match (reg_domain(ha), reg_domain(hb)) {
        (Some(da), Some(db)) => da == db,
        _ => false,
    }
}

fn new_data_clone_error<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    target_global: Local<'_, v8::Object>,
    msg: &str,
) -> Local<'s, v8::Value> {
    if let Some(ctor) = prop_fn(scope, target_global, "DOMException") {
        let mv = v8_str(scope, msg);
        let nv = v8_str(scope, "DataCloneError");
        if let Some(inst) = ctor.new_instance(scope, &[mv.into(), nv.into()]) {
            return inst.into();
        }
    }
    new_dom_exception(scope, msg, "DataCloneError")
}

/// WHATWG Streams §4.11.1 `PackAndPostMessage(port, type, value)`.
fn pack_and_post_message<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    port: Local<'_, v8::Object>,
    tag: &str,
    val: Option<Local<'s, v8::Value>>,
) -> Result<(), Local<'s, v8::Value>> {
    if scope.is_execution_terminating() {
        return Ok(());
    }
    let pkt = v8::Object::new(scope);
    set_prop_str(scope, pkt, "type", tag);
    let v = val.unwrap_or_else(|| v8::undefined(scope).into());
    set_prop(scope, pkt, "value", v);
    v8::tc_scope!(let tc, scope);
    let _ = call_method(tc, port, "postMessage", &[pkt.into()]);
    if tc.is_execution_terminating() || !tc.can_continue() {
        return Ok(());
    }
    if tc.has_caught() {
        let ex = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
        tc.reset();
        return Err(ex);
    }
    Ok(())
}

/// WHATWG Streams §4.11.1 `PackAndPostMessageHandlingError(port, type, value)`.
fn pack_and_post_message_handling_error<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    port: Local<'_, v8::Object>,
    tag: &str,
    val: Option<Local<'s, v8::Value>>,
) -> Result<(), Local<'s, v8::Value>> {
    if scope.is_execution_terminating() {
        return Ok(());
    }
    match pack_and_post_message(scope, port, tag, val) {
        Ok(()) => Ok(()),
        Err(ex) => {
            if scope.is_execution_terminating() {
                return Ok(());
            }
            let _ = pack_and_post_message(scope, port, "error", Some(ex));
            let _ = call_method(scope, port, "close", &[]);
            Err(ex)
        }
    }
}

fn pipe_internal(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    readable: Local<'_, v8::Object>,
    writable: Local<'_, v8::Object>,
) -> Option<()> {
    let top_global =
        crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, global)
            .unwrap_or(global);
    let rs_rec = rs_rec_priv(scope, readable)?;
    let ws_rec = ws_stream_rec(scope, writable)?;
    let slot = streams_slot_of(scope, top_global).unwrap_or(-1);
    let opts = PipeOptions {
        prevent_close: false,
        prevent_abort: false,
        prevent_cancel: false,
        signal: None,
    };
    if let Some(p) = rs_pipe_to_start(
        scope, top_global, slot, readable, rs_rec, writable, ws_rec, opts,
    ) {
        p.mark_as_handled();
    }
    Some(())
}

// ============================================================================
// SetUpCrossRealmTransformReadable (WHATWG Streams §4.11.2)
// ============================================================================
// State Array `st` (len 5):
//   0: port (MessagePort)
//   1: controller (ReadableStreamDefaultController | null)
//   2: backpressure (bool, starts true so first pull() sends "pull")
//   3: closed (bool)
//   4: target_global (Object)

webidl_cb!(fn cb_xrt_r_onmsg(scope, args) -> Option<()> {
    let st = as_arr(args.data())?;
    if idx_bool(scope, st, 3) {
        return None;
    }
    let port = idx_obj(scope, st, 0)?;
    let ctrl = idx_obj(scope, st, 1)?;
    let ev = as_obj(args.get(0))?;
    let data = prop_obj(scope, ev, "data")?;
    let tag = prop_str_lossy(scope, data, "type").unwrap_or_default();
    let val = get_prop(scope, data, "value").unwrap_or_else(|| v8::undefined(scope).into());
    match tag.as_str() {
        "chunk" => {
            st.set_index(scope, 2, v8::Boolean::new(scope, true).into());
            v8::tc_scope!(let tc, scope);
            let _ = call_method(tc, ctrl, "enqueue", &[val]);
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
        }
        "close" => {
            st.set_index(scope, 3, v8::Boolean::new(scope, true).into());
            {
                v8::tc_scope!(let tc, scope);
                let _ = call_method(tc, ctrl, "close", &[]);
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                }
            }
            let _ = call_method(scope, port, "close", &[]);
        }
        "error" => {
            st.set_index(scope, 3, v8::Boolean::new(scope, true).into());
            {
                v8::tc_scope!(let tc, scope);
                let _ = call_method(tc, ctrl, "error", &[val]);
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                }
            }
            let _ = call_method(scope, port, "close", &[]);
        }
        _ => {}
    }
});

webidl_cb!(fn cb_xrt_r_onmsgerr(scope, args) -> Option<()> {
    let st = as_arr(args.data())?;
    if idx_bool(scope, st, 3) {
        return None;
    }
    st.set_index(scope, 3, v8::Boolean::new(scope, true).into());
    let port = idx_obj(scope, st, 0)?;
    let ctrl = idx_obj(scope, st, 1)?;
    let target_global = idx_obj(scope, st, 4).unwrap_or_else(|| scope.get_current_context().global(scope));
    let err = new_data_clone_error(scope, target_global, "Failed to deserialize message.");
    let _ = pack_and_post_message(scope, port, "error", Some(err));
    let _ = call_method(scope, port, "close", &[]);
    v8::tc_scope!(let tc, scope);
    let _ = call_method(tc, ctrl, "error", &[err]);
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
});

webidl_cb!(fn cb_xrt_r_start(scope, args) -> Option<()> {
    let st = as_arr(args.data())?;
    let port = idx_obj(scope, st, 0)?;
    st.set_index(scope, 1, args.get(0));
    let onmsg = mk_fn(scope, cb_xrt_r_onmsg, "", 1, st.into());
    let onerr = mk_fn(scope, cb_xrt_r_onmsgerr, "", 1, st.into());
    set_prop(scope, port, "onmessage", onmsg.into());
    set_prop(scope, port, "onmessageerror", onerr.into());
});

webidl_cb!(fn cb_xrt_r_pull(scope, args) -> Option<()> {
    let st = as_arr(args.data())?;
    if idx_bool(scope, st, 3) {
        return None;
    }
    if idx_bool(scope, st, 2) {
        st.set_index(scope, 2, v8::Boolean::new(scope, false).into());
        let port = idx_obj(scope, st, 0)?;
        let _ = pack_and_post_message(scope, port, "pull", None);
    }
});

webidl_cb!(fn cb_xrt_r_cancel(scope, args, mut rv) -> Option<()> {
    if scope.is_execution_terminating() {
        return None;
    }
    let st = as_arr(args.data())?;
    if idx_bool(scope, st, 3) {
        return None;
    }
    st.set_index(scope, 3, v8::Boolean::new(scope, true).into());
    let port = idx_obj(scope, st, 0)?;
    let reason = if args.length() > 0 {
        args.get(0)
    } else {
        v8::undefined(scope).into()
    };
    let res = pack_and_post_message_handling_error(scope, port, "error", Some(reason));
    let _ = call_method(scope, port, "close", &[]);
    if let Err(ex) = res
        && let Some(p) = p_reject_native(scope, ex) {
            rv.set(p.into());
        }
});

pub(super) fn setup_cross_realm_transform_readable<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    target_global: Local<'_, v8::Object>,
    port: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let rs_ctor = prop_fn(scope, target_global, "ReadableStream")
        .or_else(|| sc_intrinsic_fn(scope, target_global, "ReadableStream"))?;
    let st = v8::Array::new(scope, 5);
    st.set_index(scope, 0, port.into());
    st.set_index(scope, 1, v8::null(scope).into());
    st.set_index(scope, 2, v8::Boolean::new(scope, true).into());
    st.set_index(scope, 3, v8::Boolean::new(scope, false).into());
    st.set_index(scope, 4, target_global.into());

    let source = null_proto_obj(scope);
    let start_f = mk_fn(scope, cb_xrt_r_start, "start", 1, st.into());
    let pull_f = mk_fn(scope, cb_xrt_r_pull, "pull", 1, st.into());
    let cancel_f = mk_fn(scope, cb_xrt_r_cancel, "cancel", 1, st.into());
    def_data_prop(scope, source, "start", start_f.into());
    def_data_prop(scope, source, "pull", pull_f.into());
    def_data_prop(scope, source, "cancel", cancel_f.into());

    let strat = null_proto_obj(scope);
    def_data_prop(
        scope,
        strat,
        "highWaterMark",
        v8::Number::new(scope, 0.0).into(),
    );
    rs_ctor.new_instance(scope, &[source.into(), strat.into()])
}

// ============================================================================
// SetUpCrossRealmTransformWritable (WHATWG Streams §4.11.3)
// ============================================================================
// State Array `st` (len 5):
//   0: port (MessagePort)
//   1: controller (WritableStreamDefaultController | null)
//   2: backpressureBox ([Promise, PromiseResolver] | null; starts pending!)
//   3: closed (bool)
//   4: target_global (Object)

fn xrt_writable_do_write<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    st: Local<'_, v8::Array>,
    chunk: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    if idx_bool(scope, st, 3) {
        return None;
    }
    let port = idx_obj(scope, st, 0)?;
    if let Some(next_bp) = mk_resolver_box(scope) {
        st.set_index(scope, 2, next_bp.into());
    }
    if let Err(ex) = pack_and_post_message_handling_error(scope, port, "chunk", Some(chunk)) {
        st.set_index(scope, 3, v8::Boolean::new(scope, true).into());
        return p_reject_native(scope, ex).map(Into::into);
    }
    None
}

webidl_cb!(fn cb_xrt_w_onmsg(scope, args) -> Option<()> {
    let st = as_arr(args.data())?;
    if idx_bool(scope, st, 3) {
        return None;
    }
    let port = idx_obj(scope, st, 0)?;
    let ev = as_obj(args.get(0))?;
    let data = prop_obj(scope, ev, "data")?;
    let tag = prop_str_lossy(scope, data, "type").unwrap_or_default();
    let val = get_prop(scope, data, "value").unwrap_or_else(|| v8::undefined(scope).into());
    match tag.as_str() {
        "pull" => {
            if let Some(bp_box) = idx_arr(scope, st, 2) {
                st.set_index(scope, 2, v8::null(scope).into());
                settle_any_box_ok(scope, bp_box, None);
            }
        }
        "error" => {
            st.set_index(scope, 3, v8::Boolean::new(scope, true).into());
            if let Some(ctrl) = idx_obj(scope, st, 1) {
                v8::tc_scope!(let tc, scope);
                let _ = call_method(tc, ctrl, "error", &[val]);
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                }
            }
            if let Some(bp_box) = idx_arr(scope, st, 2) {
                st.set_index(scope, 2, v8::null(scope).into());
                settle_any_box_err(scope, bp_box, val, true);
            }
            let _ = call_method(scope, port, "close", &[]);
        }
        _ => {}
    }
});

webidl_cb!(fn cb_xrt_w_onmsgerr(scope, args) -> Option<()> {
    let st = as_arr(args.data())?;
    if idx_bool(scope, st, 3) {
        return None;
    }
    st.set_index(scope, 3, v8::Boolean::new(scope, true).into());
    let port = idx_obj(scope, st, 0)?;
    let target_global = idx_obj(scope, st, 4).unwrap_or_else(|| scope.get_current_context().global(scope));
    let err = new_data_clone_error(scope, target_global, "Failed to deserialize message.");
    let _ = pack_and_post_message(scope, port, "error", Some(err));
    let _ = call_method(scope, port, "close", &[]);
    if let Some(ctrl) = idx_obj(scope, st, 1) {
        v8::tc_scope!(let tc, scope);
        let _ = call_method(tc, ctrl, "error", &[err]);
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
    }
    if let Some(bp_box) = idx_arr(scope, st, 2) {
        st.set_index(scope, 2, v8::null(scope).into());
        settle_any_box_err(scope, bp_box, err, true);
    }
});

webidl_cb!(fn cb_xrt_w_start(scope, args) -> Option<()> {
    let st = as_arr(args.data())?;
    let port = idx_obj(scope, st, 0)?;
    st.set_index(scope, 1, args.get(0));
    let onmsg = mk_fn(scope, cb_xrt_w_onmsg, "", 1, st.into());
    let onerr = mk_fn(scope, cb_xrt_w_onmsgerr, "", 1, st.into());
    set_prop(scope, port, "onmessage", onmsg.into());
    set_prop(scope, port, "onmessageerror", onerr.into());
});

webidl_cb!(fn cb_xrt_w_write_after_bp(scope, args, mut rv) -> Option<()> {
    let wctx = as_arr(args.data())?;
    let st = idx_arr(scope, wctx, 0)?;
    let chunk = wctx.get_index(scope, 1).unwrap_or_else(|| v8::undefined(scope).into());
    if let Some(p) = xrt_writable_do_write(scope, st, chunk) {
        rv.set(p);
    }
});

webidl_cb!(fn cb_xrt_w_write(scope, args, mut rv) -> Option<()> {
    let st = as_arr(args.data())?;
    let chunk = args.get(0);
    if let Some(bp_box) = idx_arr(scope, st, 2)
        && let Some(prom) = bp_box
            .get_index(scope, 0)
            .and_then(|v| Local::<v8::Promise>::try_from(v).ok())
        {
            let wctx = v8::Array::new(scope, 2);
            wctx.set_index(scope, 0, st.into());
            wctx.set_index(scope, 1, chunk);
            let on_ok = mk_fn(scope, cb_xrt_w_write_after_bp, "", 0, wctx.into());
            if let Some(chained) = prom.then(scope, on_ok) {
                rv.set(chained.into());
                return None;
            }
        }
    if let Some(p) = xrt_writable_do_write(scope, st, chunk) {
        rv.set(p);
    }
});

webidl_cb!(fn cb_xrt_w_close(scope, args) -> Option<()> {
    let st = as_arr(args.data())?;
    if idx_bool(scope, st, 3) {
        return None;
    }
    st.set_index(scope, 3, v8::Boolean::new(scope, true).into());
    let port = idx_obj(scope, st, 0)?;
    let _ = pack_and_post_message(scope, port, "close", None);
    let _ = call_method(scope, port, "close", &[]);
});

webidl_cb!(fn cb_xrt_w_abort(scope, args, mut rv) -> Option<()> {
    if scope.is_execution_terminating() {
        return None;
    }
    let st = as_arr(args.data())?;
    if idx_bool(scope, st, 3) {
        return None;
    }
    st.set_index(scope, 3, v8::Boolean::new(scope, true).into());
    let port = idx_obj(scope, st, 0)?;
    let reason = if args.length() > 0 {
        args.get(0)
    } else {
        v8::undefined(scope).into()
    };
    let res = pack_and_post_message_handling_error(scope, port, "error", Some(reason));
    let _ = call_method(scope, port, "close", &[]);
    if let Err(ex) = res
        && let Some(p) = p_reject_native(scope, ex) {
            rv.set(p.into());
        }
});

pub(super) fn setup_cross_realm_transform_writable<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    target_global: Local<'_, v8::Object>,
    port: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let ws_ctor = prop_fn(scope, target_global, "WritableStream")
        .or_else(|| sc_intrinsic_fn(scope, target_global, "WritableStream"))?;
    let bp_box = mk_resolver_box(scope)?;
    let st = v8::Array::new(scope, 5);
    st.set_index(scope, 0, port.into());
    st.set_index(scope, 1, v8::null(scope).into());
    st.set_index(scope, 2, bp_box.into());
    st.set_index(scope, 3, v8::Boolean::new(scope, false).into());
    st.set_index(scope, 4, target_global.into());

    let sink = null_proto_obj(scope);
    let start_f = mk_fn(scope, cb_xrt_w_start, "start", 1, st.into());
    let write_f = mk_fn(scope, cb_xrt_w_write, "write", 1, st.into());
    let close_f = mk_fn(scope, cb_xrt_w_close, "close", 0, st.into());
    let abort_f = mk_fn(scope, cb_xrt_w_abort, "abort", 1, st.into());
    def_data_prop(scope, sink, "start", start_f.into());
    def_data_prop(scope, sink, "write", write_f.into());
    def_data_prop(scope, sink, "close", close_f.into());
    def_data_prop(scope, sink, "abort", abort_f.into());

    let strat = null_proto_obj(scope);
    def_data_prop(
        scope,
        strat,
        "highWaterMark",
        v8::Number::new(scope, 1.0).into(),
    );
    ws_ctor.new_instance(scope, &[sink.into(), strat.into()])
}

pub(super) fn materialize_transferred_transform_stream<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    target_global: Local<'_, v8::Object>,
    r_port: Local<'_, v8::Object>,
    w_port: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let readable = setup_cross_realm_transform_readable(scope, target_global, r_port)?;
    let writable = setup_cross_realm_transform_writable(scope, target_global, w_port)?;
    let proto = prop_obj(scope, target_global, "TransformStream")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .or_else(|| {
            sc_intrinsic_fn(scope, target_global, "TransformStream")
                .and_then(|c| get_prop(scope, c.into(), "prototype"))
        })
        .unwrap_or_else(|| v8::null(scope).into());
    let ts = v8::Object::with_prototype_and_properties(scope, proto, &[], &[]);
    let ls = crate::webidl::core::runtime_shims::ensure_lift_slot(scope, ts);
    set_prop(scope, ls, "readable", readable.into());
    set_prop(scope, ls, "writable", writable.into());
    let pair = v8::Array::new(scope, 2);
    pair.set_index(scope, 0, readable.into());
    pair.set_index(scope, 1, writable.into());
    priv_set(scope, ts, PRIV_TS_PAIR, pair.into());
    Some(ts)
}

pub(super) fn target_global_for_win<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    target_win: Option<Local<'_, v8::Object>>,
) -> Local<'s, v8::Object> {
    let global_s = Local::new(scope, global);
    if let Some(tw) = target_win {
        let top_g =
            crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, global_s)
                .unwrap_or(global_s);
        if let Some(cg) =
            crate::webidl::iframe::iframe_context::existing_child_global_for_win(scope, tw)
        {
            return cg;
        }
        if let Some(ctx) =
            crate::webidl::iframe::iframe_context::ensure_child_context_for_win(scope, top_g, tw)
        {
            return ctx.global(scope);
        }
    }
    global_s
}

/// In-realm transfer of `ReadableStream` (WHATWG Streams §4.2.5).
pub(super) fn transfer_readable_stream_in_realm<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    target_win: Option<Local<'_, v8::Object>>,
    src: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if prop_bool(scope, src, "locked") {
        throw_dom_exception(
            scope,
            "Failed to execute 'structuredClone': ReadableStream in transfer list is locked.",
            "DataCloneError",
        );
        return None;
    }
    let top_g = crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, global)
        .unwrap_or_else(|| Local::new(scope, global));
    let sender_win = crate::webidl::iframe::iframe_nav::active_incumbent_window(scope, top_g);
    let (port1, port2) = message_port::create_internal_port_pair(
        scope,
        global,
        sender_win,
        target_win.or(sender_win),
    )?;
    let writable = setup_cross_realm_transform_writable(scope, global, port1)?;
    pipe_internal(scope, global, src, writable)?;
    let recv_global = target_global_for_win(scope, global, target_win);
    setup_cross_realm_transform_readable(scope, recv_global, port2)
}

/// In-realm transfer of `WritableStream` (WHATWG Streams §5.2.5).
pub(super) fn transfer_writable_stream_in_realm<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    target_win: Option<Local<'_, v8::Object>>,
    src: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if prop_bool(scope, src, "locked") {
        throw_dom_exception(
            scope,
            "Failed to execute 'structuredClone': WritableStream in transfer list is locked.",
            "DataCloneError",
        );
        return None;
    }
    let top_g = crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, global)
        .unwrap_or_else(|| Local::new(scope, global));
    let sender_win = crate::webidl::iframe::iframe_nav::active_incumbent_window(scope, top_g);
    let (port1, port2) = message_port::create_internal_port_pair(
        scope,
        global,
        sender_win,
        target_win.or(sender_win),
    )?;
    let readable = setup_cross_realm_transform_readable(scope, global, port1)?;
    pipe_internal(scope, global, readable, src)?;
    let recv_global = target_global_for_win(scope, global, target_win);
    setup_cross_realm_transform_writable(scope, recv_global, port2)
}

/// In-realm transfer of `TransformStream` (WHATWG Streams §6.2.5).
pub(super) fn transfer_transform_stream_in_realm<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    target_win: Option<Local<'_, v8::Object>>,
    src: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let (orig_r, orig_w) = ts_pair_of(scope, src)?;
    if prop_bool(scope, orig_r, "locked") || prop_bool(scope, orig_w, "locked") {
        throw_dom_exception(
            scope,
            "Failed to execute 'structuredClone': TransformStream in transfer list is locked.",
            "DataCloneError",
        );
        return None;
    }
    let top_g = crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, global)
        .unwrap_or_else(|| Local::new(scope, global));
    let sender_win = crate::webidl::iframe::iframe_nav::active_incumbent_window(scope, top_g);
    let (r_p1, r_p2) = message_port::create_internal_port_pair(
        scope,
        global,
        sender_win,
        target_win.or(sender_win),
    )?;
    let (w_p1, w_p2) = message_port::create_internal_port_pair(
        scope,
        global,
        sender_win,
        target_win.or(sender_win),
    )?;
    let rs_sink = setup_cross_realm_transform_writable(scope, global, r_p1)?;
    let ws_src = setup_cross_realm_transform_readable(scope, global, w_p1)?;
    pipe_internal(scope, global, orig_r, rs_sink)?;
    pipe_internal(scope, global, ws_src, orig_w)?;
    let recv_global = target_global_for_win(scope, global, target_win);
    materialize_transferred_transform_stream(scope, recv_global, r_p2, w_p2)
}

/// Bridge transferred `ReadableStream`s, `WritableStream`s, and `TransformStream`s
/// on the sender Isolate into entangled [`CrossThreadPortEndpoint`]s for the
/// destination Isolate. Port order matches `serialize_wire_value_impl` indices:
/// `[rs..., ws..., (ts_r, ts_w)...]`.
pub(super) fn bridge_streams_for_cross_thread_transfer<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    readable_streams: &[Local<'s, v8::Object>],
    writable_streams: &[Local<'s, v8::Object>],
    transform_streams: &[Local<'s, v8::Object>],
) -> Option<Vec<Arc<CrossThreadPortEndpoint>>> {
    let total = readable_streams.len() + writable_streams.len() + transform_streams.len() * 2;
    if total == 0 {
        return Some(Vec::new());
    }
    // Validate locks upfront before mutating any stream.
    for &rs in readable_streams {
        if prop_bool(scope, rs, "locked") {
            throw_dom_exception(
                scope,
                "Failed to execute 'postMessage': ReadableStream in transfer list was locked during serialization.",
                "DataCloneError",
            );
            return None;
        }
    }
    for &ws in writable_streams {
        if prop_bool(scope, ws, "locked") {
            throw_dom_exception(
                scope,
                "Failed to execute 'postMessage': WritableStream in transfer list was locked during serialization.",
                "DataCloneError",
            );
            return None;
        }
    }
    let mut ts_pairs = Vec::with_capacity(transform_streams.len());
    for &ts in transform_streams {
        let (r, w) = ts_pair_of(scope, ts)?;
        if prop_bool(scope, r, "locked") || prop_bool(scope, w, "locked") {
            throw_dom_exception(
                scope,
                "Failed to execute 'postMessage': TransformStream in transfer list was locked during serialization.",
                "DataCloneError",
            );
            return None;
        }
        ts_pairs.push((r, w));
    }

    let mut out = Vec::with_capacity(total);
    for &rs in readable_streams {
        let (sender_ep, receiver_ep) = CrossThreadPortEndpoint::new_entangled_pair();
        let sender_port = message_port::materialize_cross_thread_port(scope, global, sender_ep)?;
        let writable = setup_cross_realm_transform_writable(scope, global, sender_port)?;
        pipe_internal(scope, global, rs, writable)?;
        out.push(receiver_ep);
    }
    for &ws in writable_streams {
        let (sender_ep, receiver_ep) = CrossThreadPortEndpoint::new_entangled_pair();
        let sender_port = message_port::materialize_cross_thread_port(scope, global, sender_ep)?;
        let readable = setup_cross_realm_transform_readable(scope, global, sender_port)?;
        pipe_internal(scope, global, readable, ws)?;
        out.push(receiver_ep);
    }
    for (orig_r, orig_w) in ts_pairs {
        let (r_send, r_recv) = CrossThreadPortEndpoint::new_entangled_pair();
        let (w_send, w_recv) = CrossThreadPortEndpoint::new_entangled_pair();
        let r_port = message_port::materialize_cross_thread_port(scope, global, r_send)?;
        let w_port = message_port::materialize_cross_thread_port(scope, global, w_send)?;
        let rs_sink = setup_cross_realm_transform_writable(scope, global, r_port)?;
        let ws_src = setup_cross_realm_transform_readable(scope, global, w_port)?;
        pipe_internal(scope, global, orig_r, rs_sink)?;
        pipe_internal(scope, global, ws_src, orig_w)?;
        out.push(r_recv);
        out.push(w_recv);
    }
    Some(out)
}
