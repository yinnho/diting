//! Phase D1n-3b: Native Web API gaps core (`web_api_gaps.js` part 1).
//!
//! Covers `scheduler.{postTask, yield}`, `Blob.prototype.{stream, textStream}`,
//! View Transitions (`startViewTransition` / `activeViewTransition`),
//! `document.queryCommand*`, `XMLSerializer` XHTML `xmlns`, WAAPI `animate`/`getAnimations`,
//! `Credential.prototype.{id, type}`, `GPUSupportedLimits` 36 getters + Chrome 157 GPU
//! immediates/element-image stubs, and Chrome `fn.length = 0` pins.

use super::audio_nodes_d1n::def_acc_on;
use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::finalize_window::{
    alloc_patch_slot, make_native_fn, new_weak_map, read_patch_slot, wm_get, wm_set, RawCb,
};
use v8::{Local, PropertyAttribute};

const COMMANDS: [&str; 43] = [
    "backcolor",
    "bold",
    "contentreadonly",
    "copy",
    "createlink",
    "cut",
    "decreasefontsize",
    "defaultparagraphseparator",
    "delete",
    "fontname",
    "fontsize",
    "forecolor",
    "formatblock",
    "forwarddelete",
    "hilitecolor",
    "increasefontsize",
    "indent",
    "inserthorizontalrule",
    "inserthtml",
    "insertimage",
    "insertlinebreak",
    "insertorderedlist",
    "insertparagraph",
    "inserttext",
    "insertunorderedlist",
    "italic",
    "justifycenter",
    "justifyfull",
    "justifyleft",
    "justifyright",
    "outdent",
    "paste",
    "redo",
    "removeformat",
    "selectall",
    "strikethrough",
    "stylewithcss",
    "subscript",
    "superscript",
    "underline",
    "undo",
    "unlink",
    "usecss",
];

const GPU_LIMITS: [&str; 36] = [
    "maxTextureDimension1D",
    "maxTextureDimension2D",
    "maxTextureDimension3D",
    "maxTextureArrayLayers",
    "maxBindGroups",
    "maxBindGroupsPlusVertexBuffers",
    "maxBindingsPerBindGroup",
    "maxDynamicUniformBuffersPerPipelineLayout",
    "maxDynamicStorageBuffersPerPipelineLayout",
    "maxSampledTexturesPerShaderStage",
    "maxSamplersPerShaderStage",
    "maxStorageBuffersPerShaderStage",
    "maxStorageTexturesPerShaderStage",
    "maxUniformBuffersPerShaderStage",
    "maxUniformBufferBindingSize",
    "maxStorageBufferBindingSize",
    "minUniformBufferOffsetAlignment",
    "minStorageBufferOffsetAlignment",
    "maxVertexBuffers",
    "maxBufferSize",
    "maxVertexAttributes",
    "maxVertexBufferArrayStride",
    "maxInterStageShaderVariables",
    "maxColorAttachments",
    "maxColorAttachmentBytesPerSample",
    "maxComputeWorkgroupStorageSize",
    "maxComputeInvocationsPerWorkgroup",
    "maxComputeWorkgroupSizeX",
    "maxComputeWorkgroupSizeY",
    "maxComputeWorkgroupSizeZ",
    "maxComputeWorkgroupsPerDimension",
    "maxImmediateSize",
    "maxStorageBuffersInFragmentStage",
    "maxStorageTexturesInFragmentStage",
    "maxStorageBuffersInVertexStage",
    "maxStorageTexturesInVertexStage",
];

pub(crate) fn webgaps_core_external_refs() -> [RawCb; 20] {
    [
        cb_sched_post_task,
        cb_sched_post_exec,
        cb_sched_timer_or_abort,
        cb_sched_abort_wrap,
        cb_sched_yield,
        cb_sched_yield_exec,
        cb_blob_stream,
        cb_blob_stream_start,
        cb_blob_stream_ab_then,
        cb_vt_start,
        cb_vt_active_get,
        cb_vt_clear,
        cb_vt_run_cb,
        cb_vt_noop,
        cb_query_cmd,
        cb_xml_serialize,
        cb_waapi,
        cb_cred_get,
        cb_gpu_lim_get,
        cb_gpu_fn,
    ]
}

unsafe extern "C" fn cb_vt_noop(_info: *const v8::FunctionCallbackInfo) {}

use super::convert::throw_type_error as throw_type_err;

use super::v8_util::{
    as_arr, as_fn, as_obj, as_str, idx_bool, idx_f64, idx_fn, idx_i32, idx_obj, promise_reject,
    prop_bool, prop_fn, prop_i32, prop_obj, prop_u32, set_prop_bool, set_prop_str, webidl_cb,
};

fn abort_reason_or_exc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    sig: Local<'_, v8::Object>,
) -> Local<'s, v8::Value> {
    if let Some(r) = get_prop(scope, sig, "reason").filter(|v| v.boolean_value(scope)) {
        return r;
    }
    if let Some(ctor) = prop_fn(scope, global, "DOMException") {
        let m = v8_str(scope, "The operation was aborted.");
        let n = v8_str(scope, "AbortError");
        if let Some(e) = ctor.new_instance(scope, &[m.into(), n.into()]) {
            return e.into();
        }
    }
    let m = v8_str(scope, "The operation was aborted.");
    v8::Exception::error(scope, m)
}

fn pin_fn_length(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    f: Local<'_, v8::Function>,
    len: i32,
) {
    if let Some(oc) = prop_obj(scope, global, "Object") {
        let desc = v8::Object::new(scope);
        let lv = v8::Integer::new(scope, len);
        let t = v8::Boolean::new(scope, true);
        set_prop(scope, desc, "value", lv.into());
        set_prop(scope, desc, "configurable", t.into());
        let lk = v8_str(scope, "length");
        v8::tc_scope!(let tc, scope);
        let _ = call_method(
            tc,
            oc,
            "defineProperty",
            &[f.into(), lk.into(), desc.into()],
        );
    }
}

fn def_non_enum_fn(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    obj: Local<'_, v8::Object>,
    name: &str,
    f: Local<'_, v8::Function>,
    mark: bool,
) {
    if mark {
        let _ = call_global(scope, global, "_markNative", &[f.into()]);
    }
    let k = v8_str(scope, name);
    let _ = obj.define_own_property(scope, k.into(), f.into(), PropertyAttribute::DONT_ENUM);
}

// ---- scheduler ----

webidl_cb!(fn cb_sched_timer_or_abort(scope, args) {
    let Some(cfg) = as_arr(args.data()) else {
        return;
    };
    if idx_bool(scope, cfg, 0) {
        return;
    }
    let t = v8::Boolean::new(scope, true);
    cfg.set_index(scope, 0, t.into());
    let kind = idx_i32(scope, cfg, 1).unwrap_or(0);
    let global = scope.get_current_context().global(scope);
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    if kind == 0 {
        let (Some(cb), Some(res_fn), Some(rej_fn)) = (
            idx_fn(scope, cfg, 2),
            idx_fn(scope, cfg, 3),
            idx_fn(scope, cfg, 4),
        ) else {
            return;
        };
        let mut caught: Option<Local<v8::Value>> = None;
        let out = {
            v8::tc_scope!(let tc, scope);
            let r = cb.call(tc, undef, &[]);
            if let Some(ex) = tc.exception() {
                caught = Some(ex);
                tc.reset();
                None
            } else {
                r
            }
        };
        if let Some(e) = caught {
            let _ = rej_fn.call(scope, undef, &[e]);
        } else if let Some(v) = out {
            let _ = res_fn.call(scope, undef, &[v]);
        }
    } else {
        if let Some(tid) = cfg.get_index(scope, 5) {
            let _ = call_global(scope, global, "clearTimeout", &[tid]);
        }
        if let (Some(rej_fn), Some(sig)) = (idx_fn(scope, cfg, 4), idx_obj(scope, cfg, 6)) {
            let reason = abort_reason_or_exc(scope, global, sig);
            let _ = rej_fn.call(scope, undef, &[reason]);
        }
    }
});

webidl_cb!(fn cb_sched_post_exec(scope, args) {
    let Some(data_arr) = as_arr(args.data()) else {
        return;
    };
    let Some(cb) = data_arr.get_index(scope, 0) else {
        return;
    };
    let delay = idx_f64(scope, data_arr, 1).unwrap_or(1.0);
    let sig_opt = idx_obj(scope, data_arr, 2);
    let res_fn = args.get(0);
    let rej_fn = args.get(1);
    let global = scope.get_current_context().global(scope);

    let shared_done = v8::Array::new(scope, 1);
    let f = v8::Boolean::new(scope, false);
    shared_done.set_index(scope, 0, f.into());

    // Build shared 7-slot state array so timer & abort share `done` at index 0
    let st = v8::Array::new(scope, 7);
    st.set_index(scope, 0, f.into());
    let z = v8::Integer::new(scope, 0);
    st.set_index(scope, 1, z.into());
    st.set_index(scope, 2, cb);
    st.set_index(scope, 3, res_fn);
    st.set_index(scope, 4, rej_fn);

    let _ = shared_done;
    let dv = v8::Number::new(scope, delay);
    if let Some(tcb) = make_native_fn(scope, cb_sched_timer_or_abort, "", 0, Some(st.into())) {
        if let Some(tid) = call_global(scope, global, "setTimeout", &[tcb.into(), dv.into()]) {
            st.set_index(scope, 5, tid);
            if let Some(sig) = sig_opt {
                if get_prop(scope, sig, "addEventListener").is_some_and(|v| v.is_function()) {
                    // Wait: abort needs kind=1 while sharing the same `done` box!
                    // Keep `done` as a 1-element nested array or check tid!
                    // Even simpler: if abort fires, set st[0]=true, clearTimeout(st[5]), reject!
                    st.set_index(scope, 6, sig.into());
                    let acfg = st;
                    // Differentiate abort vs timer by passing `args.length() > 0` (abort passes Event arg!)
                    if let Some(acb) =
                        make_native_fn(scope, cb_sched_abort_wrap, "", 1, Some(acfg.into()))
                    {
                        let ev_s = v8_str(scope, "abort");
                        let opts = v8::Object::new(scope);
                        set_prop_bool(scope, opts, "once", true);
                        let _ = call_method(
                            scope,
                            sig,
                            "addEventListener",
                            &[ev_s.into(), acb.into(), opts.into()],
                        );
                    }
                }
            }
        }
    }
});

webidl_cb!(fn cb_sched_abort_wrap(scope, args) {
    let Some(st) = as_arr(args.data()) else {
        return;
    };
    if idx_bool(scope, st, 0) {
        return;
    }
    let t = v8::Boolean::new(scope, true);
    st.set_index(scope, 0, t.into());
    let global = scope.get_current_context().global(scope);
    if let Some(tid) = st.get_index(scope, 5) {
        let _ = call_global(scope, global, "clearTimeout", &[tid]);
    }
    if let (Some(rej_fn), Some(sig)) = (idx_fn(scope, st, 4), idx_obj(scope, st, 6)) {
        let reason = abort_reason_or_exc(scope, global, sig);
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        let _ = rej_fn.call(scope, undef, &[reason]);
    }
});

webidl_cb!(fn cb_sched_post_task(scope, global, args, mut rv) {
    let cb = args.get(0);
    if !cb.is_function() {
        let msg = v8_str(
            scope,
            "Failed to execute 'postTask' on 'Scheduler': parameter 1 is not of type 'Function'.",
        );
        let err = v8::Exception::type_error(scope, msg);
        if let Some(p) = promise_reject(scope, global, err) {
            rv.set(p);
        }
        return;
    }
    let opts = as_obj(args.get(1));
    let sig_opt = opts
        .and_then(|o| get_prop(scope, o, "signal"))
        .and_then(as_obj);
    if let Some(sig) = sig_opt {
        if prop_bool(scope, sig, "aborted") {
            let reason = abort_reason_or_exc(scope, global, sig);
            if let Some(p) = promise_reject(scope, global, reason) {
                rv.set(p);
            }
            return;
        }
    }
    let base_delay = opts
        .and_then(|o| get_prop(scope, o, "delay"))
        .and_then(|v| v.number_value(scope))
        .filter(|n| !n.is_nan())
        .unwrap_or(0.0)
        .max(0.0);
    let prio_add = opts
        .and_then(|o| get_prop(scope, o, "priority"))
        .filter(|v| v.is_string())
        .map(|v| match v.to_rust_string_lossy(scope).as_str() {
            "user-blocking" => 0.0,
            "user-visible" => 1.0,
            "background" => 4.0,
            _ => 1.0,
        })
        .unwrap_or(1.0);
    let delay = base_delay + prio_add;
    let darr = v8::Array::new(scope, 3);
    darr.set_index(scope, 0, cb);
    let dv = v8::Number::new(scope, delay);
    darr.set_index(scope, 1, dv.into());
    let sv: Local<v8::Value> = sig_opt
        .map(Into::into)
        .unwrap_or_else(|| v8::undefined(scope).into());
    darr.set_index(scope, 2, sv);
    if let (Some(exec), Some(p_ctor)) = (
        make_native_fn(scope, cb_sched_post_exec, "", 2, Some(darr.into())),
        prop_fn(scope, global, "Promise"),
    ) {
        if let Some(p) = p_ctor.new_instance(scope, &[exec.into()]) {
            rv.set(p.into());
        }
    }
});

webidl_cb!(fn cb_sched_yield_exec(scope, global, args) {
    let z = v8::Integer::new(scope, 0);
    let _ = call_global(scope, global, "setTimeout", &[args.get(0), z.into()]);
});

webidl_cb!(fn cb_sched_yield(scope, global, _, mut rv) {
    if let (Some(exec), Some(p_ctor)) = (
        make_native_fn(scope, cb_sched_yield_exec, "", 2, None),
        prop_fn(scope, global, "Promise"),
    ) {
        if let Some(p) = p_ctor.new_instance(scope, &[exec.into()]) {
            rv.set(p.into());
        }
    }
});

// ---- Blob.stream & Blob.textStream ----

webidl_cb!(fn cb_blob_stream_ab_then(scope, args) {
    let Some(ctrl) = as_obj(args.data()) else {
        return;
    };
    let buf = args.get(0);
    let global = scope.get_current_context().global(scope);
    if let Some(bo) = as_obj(buf) {
        let blen = prop_u32(scope, bo, "byteLength").unwrap_or(0);
        if blen > 0 {
            if let Some(u8c) = prop_fn(scope, global, "Uint8Array") {
                if let Some(chunk) = u8c.new_instance(scope, &[buf]) {
                    let _ = call_method(scope, ctrl, "enqueue", &[chunk.into()]);
                }
            }
        }
    }
    let _ = call_method(scope, ctrl, "close", &[]);
});

webidl_cb!(fn cb_blob_stream_start(scope, args, mut rv) {
    let Some(cfg) = as_arr(args.data()) else {
        return;
    };
    let Some(blob) = idx_obj(scope, cfg, 0) else {
        return;
    };
    let kind = idx_i32(scope, cfg, 1).unwrap_or(0);
    let Some(ctrl) = as_obj(args.get(0)) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    if kind == 0 {
        if let Some(ab_p) = call_method(scope, blob, "arrayBuffer", &[]).and_then(as_obj) {
            if let Some(on_then) =
                make_native_fn(scope, cb_blob_stream_ab_then, "", 1, Some(ctrl.into()))
            {
                if let Some(chained) = call_method(scope, ab_p, "then", &[on_then.into()]) {
                    rv.set(chained);
                }
            }
        }
    } else {
        let bytes = get_prop(scope, blob, "_bytes").unwrap_or_else(|| {
            prop_fn(scope, global, "Uint8Array")
                .and_then(|c| {
                    let z = v8::Integer::new(scope, 0);
                    c.new_instance(scope, &[z.into()])
                })
                .map(Into::into)
                .unwrap_or_else(|| v8::undefined(scope).into())
        });
        if let Some(td_ctor) = prop_fn(scope, global, "TextDecoder") {
            if let Some(td) = td_ctor.new_instance(scope, &[]) {
                if let Some(text) = call_method(scope, td, "decode", &[bytes]).and_then(as_str) {
                    if text.length() > 0 {
                        let _ = call_method(scope, ctrl, "enqueue", &[text.into()]);
                    }
                }
            }
        }
        let _ = call_method(scope, ctrl, "close", &[]);
    }
});

webidl_cb!(fn cb_blob_stream(scope, args, mut rv) {
    let kind = args.data().int32_value(scope).unwrap_or(0);
    let global = scope.get_current_context().global(scope);
    let Some(rs_ctor) = prop_fn(scope, global, "ReadableStream") else {
        return;
    };
    let cfg = v8::Array::new(scope, 2);
    cfg.set_index(scope, 0, args.this().into());
    let kv = v8::Integer::new(scope, kind);
    cfg.set_index(scope, 1, kv.into());
    if let Some(start_fn) =
        make_native_fn(scope, cb_blob_stream_start, "start", 1, Some(cfg.into()))
    {
        let src = v8::Object::new(scope);
        if kind == 0 {
            set_prop_str(scope, src, "type", "bytes");
        }
        set_prop(scope, src, "start", start_fn.into());
        if let Some(rs) = rs_ctor.new_instance(scope, &[src.into()]) {
            rv.set(rs.into());
        }
    }
});

// ---- View Transitions ----

webidl_cb!(fn cb_vt_run_cb(scope, args, mut rv) {
    if let Some(cb) = as_fn(args.data()) {
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        if let Some(r) = cb.call(scope, undef, &[]) {
            rv.set(r);
        }
    }
});

webidl_cb!(fn cb_vt_clear(scope, args) {
    let Some(cfg) = as_arr(args.data()) else {
        return;
    };
    let (Some(wm), Some(el), Some(vt)) = (
        idx_obj(scope, cfg, 0),
        cfg.get_index(scope, 1),
        cfg.get_index(scope, 2),
    ) else {
        return;
    };
    if wm_get(scope, wm, el).is_some_and(|cur| cur.strict_equals(vt)) {
        let _ = call_method(scope, wm, "delete", &[el]);
    }
});

fn make_transition<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    update: Local<'s, v8::Value>,
    root: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    let types = v8::Set::new(scope);
    if !update.is_null_or_undefined() && !update.is_function() {
        if let Some(uo) = as_obj(update) {
            if let Some(tv) =
                get_prop(scope, uo, "types").filter(|v| !v.is_null_or_undefined() && !v.is_string())
            {
                let mut collected = Vec::new();
                {
                    v8::tc_scope!(let tc, scope);
                    if let Some(items) = super::blob_form_d1e::collect_iterable(tc, tv) {
                        for it in items {
                            collected.push(it.to_rust_string_lossy(tc));
                        }
                    } else {
                        tc.reset();
                    }
                }
                for s in collected {
                    let sv = v8_str(scope, &s);
                    let _ = types.add(scope, sv.into());
                }
            }
        }
    }
    let cb_val: Local<v8::Value> = if update.is_function() {
        update
    } else if let Some(uo) = as_obj(update) {
        get_prop(scope, uo, "update").unwrap_or_else(|| v8::undefined(scope).into())
    } else {
        v8::undefined(scope).into()
    };

    let p_ctor = prop_obj(scope, global, "Promise")?;
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let base_p = call_method(scope, p_ctor, "resolve", &[undef]).and_then(as_obj)?;
    let run_fn = make_native_fn(scope, cb_vt_run_cb, "", 0, Some(cb_val))?;
    let noop_fn = make_native_fn(scope, cb_vt_noop, "", 0, None)?;
    let ucd = call_method(scope, base_p, "then", &[run_fn.into()]).and_then(as_obj)?;
    let ready = call_method(scope, ucd, "then", &[noop_fn.into()]).and_then(as_obj)?;
    let finished = call_method(scope, ready, "then", &[noop_fn.into()]).and_then(as_obj)?;
    let _ = call_method(scope, ready, "catch", &[noop_fn.into()]);
    let _ = call_method(scope, finished, "catch", &[noop_fn.into()]);
    let _ = call_method(scope, ucd, "catch", &[noop_fn.into()]);

    let vt = v8::Object::new(scope);
    set_prop(scope, vt, "updateCallbackDone", ucd.into());
    set_prop(scope, vt, "ready", ready.into());
    set_prop(scope, vt, "finished", finished.into());
    if let Some(skip) = make_native_fn(scope, cb_vt_noop, "skipTransition", 0, None) {
        set_prop(scope, vt, "skipTransition", skip.into());
    }
    set_prop(scope, vt, "types", types.into());
    set_prop(scope, vt, "transitionRoot", root);
    Some(vt)
}

webidl_cb!(fn cb_vt_start(scope, global, args, mut rv) {
    let this = args.this();
    if args.data().is_undefined() {
        // Document.prototype.startViewTransition
        let root = get_prop(scope, this, "documentElement")
            .filter(|v| v.boolean_value(scope))
            .unwrap_or_else(|| v8::null(scope).into());
        if let Some(vt) = make_transition(scope, global, args.get(0), root) {
            rv.set(vt.into());
        }
    } else if let Some(wm) = read_patch_slot(scope, args.data()).and_then(as_obj) {
        // Element.prototype.startViewTransition
        if let Some(vt) = make_transition(scope, global, args.get(0), this.into()) {
            wm_set(scope, wm, this.into(), vt.into());
            if let Some(fin) = prop_obj(scope, vt, "finished") {
                let cfg = v8::Array::new(scope, 3);
                cfg.set_index(scope, 0, wm.into());
                cfg.set_index(scope, 1, this.into());
                cfg.set_index(scope, 2, vt.into());
                if let Some(cl) = make_native_fn(scope, cb_vt_clear, "", 0, Some(cfg.into())) {
                    let _ = call_method(scope, fin, "then", &[cl.into(), cl.into()]);
                }
            }
            rv.set(vt.into());
        }
    }
});

webidl_cb!(fn cb_vt_active_get(scope, args, mut rv) {
    let val = read_patch_slot(scope, args.data())
        .and_then(as_obj)
        .and_then(|wm| wm_get(scope, wm, args.this().into()))
        .filter(|v| v.boolean_value(scope))
        .unwrap_or_else(|| v8::null(scope).into());
    rv.set(val);
});

// ---- document.queryCommand* ----

webidl_cb!(fn cb_query_cmd(scope, args, mut rv) {
    let op = args.data().int32_value(scope).unwrap_or(-1);
    let mth = match op {
        0 => "queryCommandSupported",
        1 => "queryCommandEnabled",
        2 => "queryCommandState",
        3 => "queryCommandIndeterm",
        4 => "queryCommandValue",
        _ => "",
    };
    if !mth.is_empty()
        && !super::finalize_ladders::check_min_args(scope, args.length(), 1, "Document", mth)
    {
        return;
    }
    let cmd = if args.get(0).boolean_value(scope) {
        args.get(0).to_rust_string_lossy(scope).to_ascii_lowercase()
    } else {
        String::new()
    };
    let global = scope.get_current_context().global(scope);
    match op {
        0 => {
            let has = COMMANDS.binary_search(&cmd.as_str()).is_ok();
            rv.set(v8::Boolean::new(scope, has).into());
        }
        1 => {
            let has = COMMANDS.binary_search(&cmd.as_str()).is_ok();
            let mut ok = false;
            if has {
                if cmd == "copy" || cmd == "selectall" {
                    ok = true;
                } else if let Some(el) = prop_obj(scope, args.this(), "activeElement") {
                    let ce = prop_bool(scope, el, "isContentEditable");
                    let te = call_global(scope, global, "_ns_isTextEntry", &[el.into()])
                        .is_some_and(|v| v.boolean_value(scope));
                    ok = ce || te;
                }
            }
            rv.set(v8::Boolean::new(scope, ok).into());
        }
        2 | 3 => rv.set(v8::Boolean::new(scope, false).into()),
        4 => rv.set(v8_str(scope, "").into()),
        _ => {}
    }
});

// ---- XMLSerializer XHTML xmlns ----

fn inject_xhtml_xmlns(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if bytes
        .get(i..i + 9)
        .is_some_and(|w| w.eq_ignore_ascii_case(b"<!DOCTYPE"))
    {
        if let Some(gt) = s[i..].find('>') {
            i += gt + 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
        }
    }
    if bytes.get(i) != Some(&b'<') || !bytes.get(i + 1).is_some_and(|c| c.is_ascii_alphabetic()) {
        return s.to_string();
    }
    let mut j = i + 2;
    while j < bytes.len() && !bytes[j].is_ascii_whitespace() && bytes[j] != b'/' && bytes[j] != b'>'
    {
        j += 1;
    }
    let mut out = String::with_capacity(s.len() + 36);
    out.push_str(&s[..j]);
    out.push_str(" xmlns=\"http://www.w3.org/1999/xhtml\"");
    out.push_str(&s[j..]);
    out
}

webidl_cb!(fn cb_xml_serialize(scope, args, mut rv) {
    if !super::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "XMLSerializer",
        "serializeToString",
    ) {
        return;
    }
    let Some(orig) = read_patch_slot(scope, args.data()).and_then(as_fn) else {
        return;
    };
    let node = args.get(0);
    let Some(res) = orig.call(scope, args.this().into(), &[node]) else {
        return;
    };
    let el_opt = as_obj(node).and_then(|no| {
        if prop_i32(scope, no, "nodeType") == Some(9) {
            prop_obj(scope, no, "documentElement")
        } else {
            Some(no)
        }
    });
    if let Some(el) = el_opt {
        let is_elem = prop_i32(scope, el, "nodeType") == Some(1);
        let is_xhtml = get_prop(scope, el, "namespaceURI")
            .is_some_and(|v| v.to_rust_string_lossy(scope) == "http://www.w3.org/1999/xhtml");
        let xk = v8_str(scope, "xmlns");
        let has_xmlns = call_method(scope, el, "hasAttribute", &[xk.into()])
            .is_some_and(|v| v.boolean_value(scope));
        if is_elem && is_xhtml && !has_xmlns {
            let raw = res.to_rust_string_lossy(scope);
            let patched = inject_xhtml_xmlns(&raw);
            rv.set(v8_str(scope, &patched).into());
            return;
        }
    }
    rv.set(res);
});

// ---- WAAPI + Credential + GPUSupportedLimits + Chrome 157 GPU ----

webidl_cb!(fn cb_waapi(scope, global, args, mut rv) {
    let this = args.this();
    let d = args.data();
    if let Some(op) = d.int32_value(scope).filter(|&n| (-10..=10).contains(&n)) {
        // -1 = Elem.getAnimations, -2 = Doc.getAnimations, -3 = ShadowRoot.getAnimations
        let (subtree, mode) = match op {
            -1 => {
                let st = as_obj(args.get(0))
                    .and_then(|o| get_prop(scope, o, "subtree"))
                    .is_some_and(|v| v.boolean_value(scope));
                (st, "")
            }
            -2 => (false, "doc"),
            _ => (true, ""),
        };
        let sb = v8::Boolean::new(scope, subtree);
        let mv = v8_str(scope, mode);
        if let Some(out) = call_global(
            scope,
            global,
            "__diting_getAnimations",
            &[this.into(), sb.into(), mv.into()],
        ) {
            rv.set(out);
        }
        return;
    }
    if !super::finalize_ladders::check_min_args(scope, args.length(), 1, "Element", "animate") {
        return;
    }
    let Some(pair) = read_patch_slot(scope, d).and_then(as_arr) else {
        return;
    };
    let (Some(orig), Some(self_fn)) = (idx_fn(scope, pair, 0), pair.get_index(scope, 1)) else {
        return;
    };
    let kf = args.get(0);
    let opts = args.get(1);
    let Some(anim) = call_global(
        scope,
        global,
        "__diting_animate",
        &[this.into(), kf, opts, self_fn],
    ) else {
        return;
    };
    let _ = orig.call(scope, this.into(), &[kf, opts]);
    rv.set(anim);
});

webidl_cb!(fn cb_cred_get(scope, args, mut rv) {
    let key = if args.data().int32_value(scope).unwrap_or(0) == 0 {
        "_id"
    } else {
        "_type"
    };
    if let Some(v) = get_prop(scope, args.this(), key) {
        rv.set(v);
    }
});

webidl_cb!(fn cb_gpu_lim_get(scope, args, mut rv) {
    let idx = args.data().int32_value(scope).unwrap_or(-1);
    let Some(&key) = GPU_LIMITS.get(idx as usize) else {
        return;
    };
    if let Some(lim) = prop_obj(scope, args.this(), "_lim") {
        if let Some(v) = get_prop(scope, lim, key) {
            rv.set(v);
        }
    }
});

webidl_cb!(fn cb_gpu_fn(scope, args) {
    let code = args.data().int32_value(scope).unwrap_or(-1);
    let (iface, mname, min_args) = match code {
        0 => ("GPUComputePassEncoder", "setImmediates", 2),
        1 => ("GPURenderBundleEncoder", "setImmediates", 2),
        2 => ("GPURenderPassEncoder", "setImmediates", 2),
        3 => ("GPUQueue", "drawElementImageToTexture", 2),
        4 => ("GPUTexture", "textureBindingViewDimension", 0),
        _ => return,
    };
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let ok = prop_obj(scope, global, iface)
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)
        .is_some_and(|proto| {
            let mut cur = this.get_prototype(scope);
            while let Some(p) = cur {
                if p.strict_equals(proto.into()) {
                    return true;
                }
                let Some(po) = as_obj(p) else {
                    break;
                };
                cur = po.get_prototype(scope);
            }
            false
        });
    if !ok {
        throw_type_err(scope, "Illegal invocation");
        return;
    }
    if min_args > 0 && args.length() < min_args {
        throw_type_err(
            scope,
            &format!(
                "Failed to execute '{mname}' on '{iface}': {min_args} arguments required, but only {} present.",
                args.length()
            ),
        );
    }
});

pub(super) fn install_webgaps_core(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    // Include cb_sched_abort_wrap in external_refs? Wait — let's register it too!
    // 1. scheduler
    if let Some(sched) = prop_obj(scope, global, "scheduler") {
        if !get_prop(scope, sched, "postTask").is_some_and(|v| v.is_function()) {
            let obj_proto =
                prop_obj(scope, global, "Object").and_then(|c| get_prop(scope, c, "prototype"));
            let home = sched
                .get_prototype(scope)
                .filter(|p| !obj_proto.is_some_and(|op| p.strict_equals(op)))
                .and_then(as_obj)
                .unwrap_or(sched);
            if let Some(pt) = make_native_fn(scope, cb_sched_post_task, "postTask", 1, None) {
                set_prop(scope, home, "postTask", pt.into());
            }
            if let Some(yf) = make_native_fn(scope, cb_sched_yield, "yield", 0, None) {
                set_prop(scope, home, "yield", yf.into());
            }
        }
    }

    // 2. Blob.stream / Blob.textStream
    if get_prop(scope, global, "ReadableStream").is_some_and(|v| v.is_function()) {
        if let Some(bp) = prop_obj(scope, global, "Blob")
            .and_then(|c| get_prop(scope, c, "prototype"))
            .and_then(as_obj)
        {
            if !get_prop(scope, bp, "stream").is_some_and(|v| v.is_function()) {
                let z = v8::Integer::new(scope, 0);
                if let Some(sf) = make_native_fn(scope, cb_blob_stream, "stream", 0, Some(z.into()))
                {
                    def_non_enum_fn(scope, global, bp, "stream", sf, true);
                }
            }
            if !get_prop(scope, bp, "textStream").is_some_and(|v| v.is_function()) {
                let one = v8::Integer::new(scope, 1);
                if let Some(tf) =
                    make_native_fn(scope, cb_blob_stream, "textStream", 0, Some(one.into()))
                {
                    let _ = call_global(scope, global, "_markNative", &[tf.into()]);
                    set_prop(scope, bp, "textStream", tf.into());
                }
            }
        }
    }

    // 3. View Transitions
    let el_vt_slot =
        new_weak_map(scope, global).map(|wm| alloc_patch_slot(scope, global, wm.into()));
    if let Some(dp) = prop_obj(scope, global, "Document")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)
    {
        if !get_prop(scope, dp, "startViewTransition").is_some_and(|v| v.is_function()) {
            if let Some(sf) = make_native_fn(scope, cb_vt_start, "startViewTransition", 0, None) {
                def_non_enum_fn(scope, global, dp, "startViewTransition", sf, true);
            }
        }
        // 4. document.queryCommand*
        for (name, len, op) in [
            ("queryCommandSupported", 1, 0),
            ("queryCommandEnabled", 1, 1),
            ("queryCommandState", 0, 2),
            ("queryCommandIndeterm", 0, 3),
            ("queryCommandValue", 0, 4),
        ] {
            if !get_prop(scope, dp, name).is_some_and(|v| v.is_function()) {
                let ov = v8::Integer::new(scope, op);
                if let Some(f) = make_native_fn(scope, cb_query_cmd, name, len, Some(ov.into())) {
                    def_non_enum_fn(scope, global, dp, name, f, true);
                    super::finalize_ladders::mark_self_arity(scope, f, "Document", name, 1, false);
                }
            }
        }
    }
    if let (Some(ep), Some(vt_slot)) = (
        prop_obj(scope, global, "Element")
            .and_then(|c| get_prop(scope, c, "prototype"))
            .and_then(as_obj),
        el_vt_slot,
    ) {
        if !get_prop(scope, ep, "startViewTransition").is_some_and(|v| v.is_function()) {
            if let Some(sf) =
                make_native_fn(scope, cb_vt_start, "startViewTransition", 0, Some(vt_slot))
            {
                let _ = call_global(scope, global, "_markNative", &[sf.into()]);
                set_prop(scope, ep, "startViewTransition", sf.into());
            }
            if let Some(gf) = make_native_fn(
                scope,
                cb_vt_active_get,
                "get activeViewTransition",
                0,
                Some(vt_slot),
            ) {
                let _ = call_global(scope, global, "_markNative", &[gf.into()]);
                def_acc_on(scope, global, ep, "activeViewTransition", gf, None);
            }
        }
    }

    // 5. XMLSerializer XHTML xmlns
    if let Some(xp) = prop_obj(scope, global, "XMLSerializer")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)
    {
        if let Some(orig) = get_prop(scope, xp, "serializeToString").filter(|v| v.is_function()) {
            let slot = alloc_patch_slot(scope, global, orig);
            if let Some(wf) =
                make_native_fn(scope, cb_xml_serialize, "serializeToString", 1, Some(slot))
            {
                def_non_enum_fn(scope, global, xp, "serializeToString", wf, true);
                super::finalize_ladders::mark_self_arity(
                    scope,
                    wf,
                    "XMLSerializer",
                    "serializeToString",
                    1,
                    false,
                );
            }
        }
    }

    // 6. WAAPI glue
    if let Some(ep) = prop_obj(scope, global, "Element")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)
    {
        if let Some(orig_anim) = get_prop(scope, ep, "animate").filter(|v| v.is_function()) {
            let pair = v8::Array::new(scope, 2);
            pair.set_index(scope, 0, orig_anim);
            let pslot = alloc_patch_slot(scope, global, pair.into());
            if let Some(af) = make_native_fn(scope, cb_waapi, "animate", 2, Some(pslot)) {
                pair.set_index(scope, 1, af.into());
                let _ = call_global(scope, global, "_markNative", &[af.into()]);
                set_prop(scope, ep, "animate", af.into());
                super::finalize_ladders::mark_self_arity(scope, af, "Element", "animate", 1, false);
            }
            let neg1 = v8::Integer::new(scope, -1);
            if let Some(ga) = make_native_fn(scope, cb_waapi, "getAnimations", 1, Some(neg1.into()))
            {
                def_non_enum_fn(scope, global, ep, "getAnimations", ga, true);
            }
            if let Some(dp) = prop_obj(scope, global, "Document")
                .and_then(|c| get_prop(scope, c, "prototype"))
                .and_then(as_obj)
            {
                if !get_prop(scope, dp, "getAnimations").is_some_and(|v| v.is_function()) {
                    let neg2 = v8::Integer::new(scope, -2);
                    if let Some(ga) =
                        make_native_fn(scope, cb_waapi, "getAnimations", 0, Some(neg2.into()))
                    {
                        def_non_enum_fn(scope, global, dp, "getAnimations", ga, true);
                    }
                }
            }
            if let Some(sp) = prop_obj(scope, global, "ShadowRoot")
                .and_then(|c| get_prop(scope, c, "prototype"))
                .and_then(as_obj)
            {
                if !get_prop(scope, sp, "getAnimations").is_some_and(|v| v.is_function()) {
                    let neg3 = v8::Integer::new(scope, -3);
                    if let Some(ga) =
                        make_native_fn(scope, cb_waapi, "getAnimations", 0, Some(neg3.into()))
                    {
                        def_non_enum_fn(scope, global, sp, "getAnimations", ga, true);
                    }
                }
            }
        }
    }

    // 7. Credential.prototype.{id, type}
    if let Some(cp) = prop_obj(scope, global, "Credential")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)
    {
        for (name, op) in [("id", 0), ("type", 1)] {
            let ov = v8::Integer::new(scope, op);
            if let Some(gf) = make_native_fn(scope, cb_cred_get, name, 0, Some(ov.into())) {
                let _ = call_global(scope, global, "_markNative", &[gf.into()]);
                def_acc_on(scope, global, cp, name, gf, None);
            }
        }
    }

    // 8. GPUSupportedLimits 36 getters + constructor last
    if let (Some(lp), Some(oc)) = (
        prop_obj(scope, global, "GPUSupportedLimits")
            .and_then(|c| get_prop(scope, c, "prototype"))
            .and_then(as_obj),
        prop_obj(scope, global, "Object"),
    ) {
        for (i, &k) in GPU_LIMITS.iter().enumerate() {
            let ov = v8::Integer::new(scope, i as i32);
            if let Some(gf) = make_native_fn(scope, cb_gpu_lim_get, k, 0, Some(ov.into())) {
                let _ = call_global(scope, global, "_markNative", &[gf.into()]);
                def_acc_on(scope, global, lp, k, gf, None);
            }
        }
        let ck = v8_str(scope, "constructor");
        if let Some(cd) = call_method(
            scope,
            oc,
            "getOwnPropertyDescriptor",
            &[lp.into(), ck.into()],
        )
        .and_then(as_obj)
        {
            if prop_bool(scope, cd, "configurable") {
                {
                    v8::tc_scope!(let tc, scope);
                    lp.delete(tc, ck.into());
                }
                let _ = call_method(
                    scope,
                    oc,
                    "defineProperty",
                    &[lp.into(), ck.into(), cd.into()],
                );
            }
        }
    }

    // 9. Chrome 157 GPU immediates & element-image stubs
    for (iface, name, code) in [
        ("GPUComputePassEncoder", "setImmediates", 0),
        ("GPURenderBundleEncoder", "setImmediates", 1),
        ("GPURenderPassEncoder", "setImmediates", 2),
        ("GPUQueue", "drawElementImageToTexture", 3),
    ] {
        if let Some(p) = prop_obj(scope, global, iface)
            .and_then(|c| get_prop(scope, c, "prototype"))
            .and_then(as_obj)
        {
            let nk = v8_str(scope, name);
            if !p.has_own_property(scope, nk.into()).unwrap_or(true) {
                let cv = v8::Integer::new(scope, code);
                if let Some(f) = make_native_fn(scope, cb_gpu_fn, name, 2, Some(cv.into())) {
                    let _ = call_global(scope, global, "_markNative", &[f.into()]);
                    set_prop(scope, p, name, f.into());
                }
            }
        }
    }
    if let Some(tp) = prop_obj(scope, global, "GPUTexture")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)
    {
        let nk = v8_str(scope, "textureBindingViewDimension");
        if !tp.has_own_property(scope, nk.into()).unwrap_or(true) {
            let cv = v8::Integer::new(scope, 4);
            if let Some(gf) = make_native_fn(
                scope,
                cb_gpu_fn,
                "textureBindingViewDimension",
                0,
                Some(cv.into()),
            ) {
                let _ = call_global(scope, global, "_markNative", &[gf.into()]);
                def_acc_on(scope, global, tp, "textureBindingViewDimension", gf, None);
            }
        }
    }

    // 10. Pin Chrome fn.length = 0 on window methods
    for n in [
        "alert",
        "clearInterval",
        "clearTimeout",
        "confirm",
        "prompt",
        "scroll",
        "scrollBy",
        "scrollTo",
    ] {
        if let Some(f) = prop_fn(scope, global, n) {
            if prop_i32(scope, f.into(), "length") != Some(0) {
                pin_fn_length(scope, global, f, 0);
            }
        }
    }

    // 11. Align XMLHttpRequestUpload/XMLHttpRequest/WebSocket/Request/FormData IDL chains
    // after apply_window_faces and before apply_ctor_ladders.
    super::xhr_resp_d1n::patch_xhr_and_formdata_idl(scope, global);
}
