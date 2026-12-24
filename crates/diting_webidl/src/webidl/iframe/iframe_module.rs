//! Native V8 ES Module & WHATWG `ImportMap` engine for `<iframe>` child realms.
//!
//! Executes inline/external `<script type="module">`, `<script type="importmap">`,
//! static `import`/`export` (including `with { type: "json" | "css" | "text" }`),
//! `import.meta`, and dynamic `import()` natively inside each iframe's real
//! child `v8::Context` via `diting_runtime::modules::ChildModuleGraph`.

use std::collections::HashMap;

use v8::{FunctionCallbackArguments, Local, ReturnValue};

use diting_runtime::modules::{
    apply_redirect_fragment, decode_utf8_bom_only, eval_synthetic_default,
    is_javascript_mime_essence, is_valid_json_mime, parse_import_attributes, ChildCompileError,
    ChildEvalOutcome, ChildModuleGraph, ChildModuleRequest, RequestedModuleType,
};

use super::iframe_context::{
    ctx_id_for_context, ctx_id_of_win, ensure_child_context_for_win, ensure_iframe_ctx_reg,
    iframe_ctx_reg, IframeContextSlot,
};
use super::iframe_registry::ir_state;
use super::iframe_runner::{iframe_promise_reject, is_seq_live};
use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_f64, idx_i32, idx_str_lossy, prop_i32, prop_obj, prop_str, set_prop_bool,
    webidl_cb,
};
use crate::webidl::fetch::blob_form::{call_method, get_prop, set_prop, v8_str};
use crate::webidl::worker::worker_core::{mk_step_fn, promise_resolve, unpack_step_data};

pub(crate) struct IframeModuleRealm {
    pub(crate) context: v8::Global<v8::Context>,
    pub(crate) main_context: v8::Global<v8::Context>,
    pub(crate) main_global: v8::Global<v8::Object>,
    pub(crate) el: v8::Global<v8::Object>,
    pub(crate) doc: v8::Global<v8::Object>,
    pub(crate) win: v8::Global<v8::Object>,
    pub(crate) slot: i32,
    pub(crate) base_url: String,
    pub(crate) graph: ChildModuleGraph,
    pub(crate) in_flight: HashMap<(String, RequestedModuleType), v8::Global<v8::Promise>>,
    pub(crate) pending_resolvers: HashMap<u64, v8::Global<v8::PromiseResolver>>,
    pub(crate) next_resolver_id: u64,
}

pub(crate) fn extract_response_content_type(
    scope: &mut v8::PinScope<'_, '_>,
    parsed_resp: Local<'_, v8::Object>,
) -> String {
    let Some(hdrs) = prop_obj(scope, parsed_resp, "headers") else {
        return String::new();
    };
    if let Some(v) = get_prop(scope, hdrs, "content-type").filter(|v| v.is_string()) {
        return v.to_rust_string_lossy(scope);
    }
    if let Some(keys) = hdrs.get_own_property_names(scope, Default::default()) {
        for i in 0..keys.length() {
            if let Some(kv) = keys.get_index(scope, i) {
                let k = kv.to_rust_string_lossy(scope);
                if k.eq_ignore_ascii_case("content-type") {
                    if let Some(v) = get_prop(scope, hdrs, &k).filter(|v| v.is_string()) {
                        return v.to_rust_string_lossy(scope);
                    }
                }
            }
        }
    }
    String::new()
}

pub(crate) fn is_iframe_js_mime(raw: &str) -> bool {
    let ess = raw.split(';').next().unwrap_or("").trim();
    ess.is_empty() || is_javascript_mime_essence(ess)
}

fn is_css_mime(raw: &str) -> bool {
    raw.split(';')
        .next()
        .unwrap_or("")
        .trim()
        .eq_ignore_ascii_case("text/css")
}

fn mark_module_fetch_error(scope: &mut v8::PinScope<'_, '_>, err: Local<'_, v8::Value>) {
    if let Some(o) = as_obj(err) {
        set_prop_bool(scope, o, "_ditingModuleFetchError", true);
    }
}

fn reject_fetch_err<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    msg: &str,
) -> Option<Local<'s, v8::Value>> {
    let mv = v8_str(scope, msg);
    let err = v8::Exception::type_error(scope, mv);
    mark_module_fetch_error(scope, err);
    iframe_promise_reject(scope, global, err)
}

#[allow(clippy::too_many_arguments)]
fn ensure_iframe_mod_realm(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    slot: i32,
    base_url: &str,
) -> Option<(IframeContextSlot, u32)> {
    let child_ctx = ensure_child_context_for_win(scope, global, win)?;
    let ctx_id = ctx_id_of_win(scope, win)?;
    let reg = ensure_iframe_ctx_reg(scope);
    let main_ctx = scope.get_current_context();
    let mut borrow = reg.borrow_mut();
    if let Some(realm) = borrow.modules.get_mut(&ctx_id) {
        realm.slot = slot;
        if !base_url.is_empty() {
            realm.base_url = base_url.to_string();
        }
    } else {
        borrow.modules.insert(
            ctx_id,
            IframeModuleRealm {
                context: v8::Global::new(scope, child_ctx),
                main_context: v8::Global::new(scope, main_ctx),
                main_global: v8::Global::new(scope, global),
                el: v8::Global::new(scope, el),
                doc: v8::Global::new(scope, doc),
                win: v8::Global::new(scope, win),
                slot,
                base_url: base_url.to_string(),
                graph: ChildModuleGraph::with_import_map(),
                in_flight: HashMap::new(),
                pending_resolvers: HashMap::new(),
                next_resolver_id: 0,
            },
        );
    }
    drop(borrow);
    Some((reg, ctx_id))
}

/// Parse `<script type="importmap">` JSON using the canonical WHATWG
/// `diting_runtime::modules::ImportMap` and merge it into the iframe realm's
/// module graph.
pub(crate) fn register_iframe_import_map(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    base_url: &str,
    json_text: &str,
) {
    let Some(el) = prop_obj(scope, doc, "_iframeEl") else {
        return;
    };
    let Some(win) = prop_obj(scope, el, "_iframeWin") else {
        return;
    };
    let Some((reg, ctx_id)) = ensure_iframe_mod_realm(scope, global, el, doc, win, -1, base_url)
    else {
        return;
    };
    let mut borrow = reg.borrow_mut();
    if let Some(realm) = borrow.modules.get_mut(&ctx_id) {
        let _ = realm.graph.merge_import_map(json_text, base_url);
    }
}

fn iframe_synthetic_eval_cb<'s>(
    context: Local<'s, v8::Context>,
    module: Local<'s, v8::Module>,
) -> Option<Local<'s, v8::Value>> {
    diting_runtime::op_reg::guard_v8_boundary(None, || {
        // SAFETY: V8 invokes synthetic-module evaluation callbacks with an active `context`.
        v8::callback_scope!(unsafe scope, context);
        let ctx_id = ctx_id_for_context(scope, context)?;
        let reg = iframe_ctx_reg(scope)?;
        let mod_g = v8::Global::new(scope, module);
        let val_g = {
            let borrow = reg.borrow();
            borrow
                .modules
                .get(&ctx_id)?
                .graph
                .synthetic_value_for_handle(&mod_g)
        };
        eval_synthetic_default(scope, module, val_g)
    })
}

fn iframe_module_resolve_cb<'s>(
    context: Local<'s, v8::Context>,
    specifier: Local<'s, v8::String>,
    import_attributes: Local<'s, v8::FixedArray>,
    referrer: Local<'s, v8::Module>,
) -> Option<Local<'s, v8::Module>> {
    diting_runtime::op_reg::guard_v8_boundary(None, || {
        // SAFETY: V8 invokes module-resolve callbacks on the isolate thread with an active `context`.
        v8::callback_scope!(unsafe scope, context);
        let spec_s = specifier.to_rust_string_lossy(scope);
        let Some(ctx_id) = ctx_id_for_context(scope, context) else {
            let msg = v8_str(
                scope,
                &format!("Cannot resolve module \"{spec_s}\": unknown iframe realm"),
            );
            scope.throw_exception(v8::Exception::type_error(scope, msg));
            return None;
        };
        let reg = iframe_ctx_reg(scope)?;
        let target_g = {
            let borrow = reg.borrow();
            borrow.modules.get(&ctx_id).and_then(|realm| {
                realm.graph.resolve_for_instantiate(
                    scope,
                    &spec_s,
                    import_attributes,
                    referrer,
                    true,
                )
            })
        };
        match target_g {
            Some(h) => Some(Local::new(scope, h)),
            None => {
                let msg = v8_str(scope, &format!("Cannot resolve module \"{spec_s}\""));
                scope.throw_exception(v8::Exception::type_error(scope, msg));
                None
            }
        }
    })
}

fn iframe_import_meta_resolve_cb(
    scope: &mut v8::PinScope<'_, '_>,
    args: FunctionCallbackArguments<'_>,
    rv: ReturnValue,
) {
    diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |scope, args, mut rv| {
        if args.length() < 1 {
            let msg = v8_str(
                scope,
                "Failed to execute 'resolve' on 'ImportMeta': 1 argument required, but only 0 present.",
            );
            scope.throw_exception(v8::Exception::type_error(scope, msg));
            return;
        }
        let Some(spec_js) = args.get(0).to_string(scope) else {
            return;
        };
        let spec = spec_js.to_rust_string_lossy(scope);
        let Some(pair) = as_arr(args.data()) else {
            return;
        };
        let ctx_id = idx_f64(scope, pair, 0).unwrap_or(0.0) as u32;
        let base = idx_str_lossy(scope, pair, 1).unwrap_or_default();
        let resolved = iframe_ctx_reg(scope)
            .and_then(|reg| {
                let borrow = reg.borrow();
                borrow
                    .modules
                    .get(&ctx_id)
                    .map(|r| r.graph.resolve_specifier_readonly(&spec, &base))
            })
            .unwrap_or_else(|| diting_runtime::modules::resolve_module_specifier_str(&spec, &base));
        match resolved {
            Ok(u) => rv.set(v8_str(scope, &u).into()),
            Err(e) => {
                let msg = v8_str(scope, &e);
                scope.throw_exception(v8::Exception::type_error(scope, msg));
            }
        }
    });
}

/// Hook called from `diting_runtime::modules::map::initialize_import_meta_object_callback`.
pub(crate) fn try_init_iframe_import_meta(
    scope: &mut v8::PinCallbackScope<'_, '_>,
    context: Local<'_, v8::Context>,
    module: Local<'_, v8::Module>,
    meta: Local<'_, v8::Object>,
) -> bool {
    let Some(ctx_id) = ctx_id_for_context(scope, context) else {
        return false;
    };
    let Some(reg) = iframe_ctx_reg(scope) else {
        return false;
    };
    let mod_g = v8::Global::new(scope, module);
    let url_opt = {
        let borrow = reg.borrow();
        borrow
            .modules
            .get(&ctx_id)
            .and_then(|r| r.graph.url_for_handle(&mod_g).map(str::to_string))
    };
    let Some(url) = url_opt else {
        return false;
    };
    let url_k = v8_str(scope, "url");
    let url_v = v8_str(scope, &url);
    let _ = meta.create_data_property(scope, url_k.into(), url_v.into());
    let data = v8::Array::new(scope, 2);
    let id_n = v8::Number::new(scope, ctx_id as f64);
    data.set_index(scope, 0, id_n.into());
    data.set_index(scope, 1, url_v.into());
    if let Some(res_fn) = v8::Function::builder(iframe_import_meta_resolve_cb)
        .data(data.into())
        .length(1)
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    {
        let rk = v8_str(scope, "resolve");
        res_fn.set_name(rk);
        let _ = meta.create_data_property(scope, rk.into(), res_fn.into());
    }
    true
}

/// Hook called from `diting_runtime::modules::dynamic::import_module_dynamically`.
pub(crate) fn try_iframe_dynamic_import<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    host_defined_options: Local<'s, v8::Data>,
    resource_name: Local<'s, v8::Value>,
    specifier: Local<'s, v8::String>,
    import_attributes: Local<'s, v8::FixedArray>,
) -> Option<Local<'s, v8::Promise>> {
    let cur_ctx = scope.get_current_context();
    let ctx_id = ctx_id_for_context(scope, cur_ctx)?;
    let reg = iframe_ctx_reg(scope)?;
    let resolver = v8::PromiseResolver::new(scope)?;
    let promise = resolver.get_promise(scope);

    let spec_s = specifier.to_rust_string_lossy(scope);
    let raw_res_name = if resource_name.is_string() {
        resource_name.to_rust_string_lossy(scope)
    } else {
        String::new()
    };
    let is_inline_handler = raw_res_name == "<inline-handler>";
    let res_name_s =
        (!raw_res_name.is_empty() && !raw_res_name.starts_with('<') && raw_res_name != "undefined")
            .then_some(raw_res_name);
    let host_opts = if is_inline_handler {
        None
    } else {
        diting_runtime::modules::ScriptHostOptions::from_v8(scope, host_defined_options).or_else(
            || {
                if res_name_s.is_none() {
                    crate::document::capture_active_script_options(scope)
                } else {
                    None
                }
            },
        )
    };
    let cred_inc = host_opts
        .as_ref()
        .is_some_and(|o| o.credentials.eq_ignore_ascii_case("include"));

    // Lazily initialize the iframe's module realm if a classic iframe script
    // calls dynamic `import()` before any `<script type="module">` has run.
    let needs_init = !reg.borrow().modules.contains_key(&ctx_id);
    if needs_init {
        let child_global = cur_ctx.global(scope);
        if let (Some(win), Some(top_global)) = (
            super::iframe_context::win_for_child_global(scope, child_global),
            super::iframe_context::top_global_for_child_global(scope, child_global),
        ) {
            if let Some(el) = super::iframe_nav::frame_el_of_win(scope, win) {
                let doc = prop_obj(scope, el, "_iframeDoc")
                    .or_else(|| prop_obj(scope, win, "document"))
                    .unwrap_or(el);
                let base_url = prop_str(scope, doc, "baseURI")
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        prop_obj(scope, win, "location")
                            .and_then(|l| prop_str(scope, l, "href"))
                            .filter(|s| !s.is_empty())
                    })
                    .unwrap_or_else(|| "about:blank".to_string());
                let main_ctx = top_global.get_creation_context(scope).unwrap_or(cur_ctx);
                let mut borrow = reg.borrow_mut();
                borrow
                    .modules
                    .entry(ctx_id)
                    .or_insert_with(|| IframeModuleRealm {
                        context: v8::Global::new(scope, cur_ctx),
                        main_context: v8::Global::new(scope, main_ctx),
                        main_global: v8::Global::new(scope, top_global),
                        el: v8::Global::new(scope, el),
                        doc: v8::Global::new(scope, doc),
                        win: v8::Global::new(scope, win),
                        slot: -1,
                        base_url,
                        graph: ChildModuleGraph::with_import_map(),
                        in_flight: HashMap::new(),
                        pending_resolvers: HashMap::new(),
                        next_resolver_id: 0,
                    });
            }
        }
    }

    let (resolved_res, main_ctx_g, main_global_g) = {
        let mut borrow = reg.borrow_mut();
        let Some(realm) = borrow.modules.get_mut(&ctx_id) else {
            let msg = v8_str(scope, "Iframe module realm no longer exists");
            let _ = resolver.reject(scope, v8::Exception::type_error(scope, msg));
            return Some(promise);
        };
        let resolved_res = if host_opts.as_ref().is_some_and(|o| o.opaque_base) {
            url::Url::parse(&spec_s)
                .map(|u| u.to_string())
                .map_err(|_| {
                    format!("Failed to resolve relative module specifier \"{spec_s}\" against null base URL.")
                })
        } else {
            let referrer = host_opts
                .as_ref()
                .filter(|o| !o.base_url.is_empty())
                .map(|o| o.base_url.clone())
                .or(res_name_s)
                .unwrap_or_else(|| realm.base_url.clone());
            realm.graph.resolve_specifier(&spec_s, &referrer)
        };
        (
            resolved_res,
            realm.main_context.clone(),
            realm.main_global.clone(),
        )
    };

    let resolved_url = match resolved_res {
        Ok(u) => u,
        Err(e) => {
            let msg = v8_str(scope, &e);
            let _ = resolver.reject(scope, v8::Exception::type_error(scope, msg));
            return Some(promise);
        }
    };

    let mod_type = match parse_import_attributes(scope, import_attributes, false, true) {
        Ok(t) => t,
        Err(e) => {
            let msg = v8_str(scope, e.message());
            let _ = resolver.reject(scope, v8::Exception::type_error(scope, msg));
            return Some(promise);
        }
    };

    let cached_mod = {
        let borrow = reg.borrow();
        borrow
            .modules
            .get(&ctx_id)
            .and_then(|r| r.graph.get_handle(&resolved_url, mod_type))
    };
    if let Some(mod_g) = cached_mod {
        let m = Local::new(scope, mod_g);
        match m.get_status() {
            v8::ModuleStatus::Evaluated => {
                let ns = m.get_module_namespace();
                let _ = resolver.resolve(scope, ns);
                return Some(promise);
            }
            v8::ModuleStatus::Errored => {
                let ex = m.get_exception();
                let _ = resolver.reject(scope, ex);
                return Some(promise);
            }
            _ => {}
        }
    }

    let resolver_id = {
        let mut borrow = reg.borrow_mut();
        let Some(realm) = borrow.modules.get_mut(&ctx_id) else {
            return Some(promise);
        };
        realm.next_resolver_id += 1;
        let rid = realm.next_resolver_id;
        realm
            .pending_resolvers
            .insert(rid, v8::Global::new(scope, resolver));
        rid
    };

    {
        v8::scope!(let hs, scope);
        let main_ctx = Local::new(hs, main_ctx_g);
        let mscope = &mut v8::ContextScope::new(hs, main_ctx);
        let main_global = Local::new(mscope, main_global_g);
        let graph_p = ensure_iframe_module_graph(
            mscope,
            main_global,
            &reg,
            ctx_id,
            &resolved_url,
            mod_type,
            cred_inc,
        );
        if let Some(po) = graph_p.and_then(as_obj) {
            let dctx = v8::Array::new(mscope, 4);
            let id_n = v8::Number::new(mscope, ctx_id as f64);
            let rid_n = v8::Number::new(mscope, resolver_id as f64);
            let url_v = v8_str(mscope, &resolved_url);
            let mt_v = v8::Integer::new(mscope, mod_type.to_code());
            dctx.set_index(mscope, 0, id_n.into());
            dctx.set_index(mscope, 1, rid_n.into());
            dctx.set_index(mscope, 2, url_v.into());
            dctx.set_index(mscope, 3, mt_v.into());
            let f_ok = mk_step_fn(mscope, cb_iframe_mod_step, "", 1, 20, dctx.into());
            let f_er = mk_step_fn(mscope, cb_iframe_mod_step, "", 1, 21, dctx.into());
            let _ = call_method(mscope, po, "then", &[f_ok.into(), f_er.into()]);
        }
    }
    Some(promise)
}

#[allow(clippy::too_many_arguments)]
fn compile_and_register_iframe_module(
    scope: &mut v8::PinScope<'_, '_>,
    reg: &IframeContextSlot,
    ctx_id: u32,
    req_url: &str,
    final_url: &str,
    mod_type: RequestedModuleType,
    code: &str,
    cache_by_url: bool,
    cred_inc: bool,
) -> Result<(usize, Vec<ChildModuleRequest>), v8::Global<v8::Value>> {
    let (child_ctx_g, main_global_g) = {
        let borrow = reg.borrow();
        let Some(realm) = borrow.modules.get(&ctx_id) else {
            let m = v8_str(scope, "Iframe realm closed");
            return Err(v8::Global::new(scope, v8::Exception::type_error(scope, m)));
        };
        if cache_by_url {
            if let Some(idx) = realm
                .graph
                .get_index(final_url, mod_type)
                .or_else(|| realm.graph.get_index(req_url, mod_type))
            {
                let reqs = realm.graph.modules[idx].requests.clone();
                return Ok((idx, reqs));
            }
        }
        (realm.context.clone(), realm.main_global.clone())
    };

    v8::scope!(let hs, scope);
    let cctx = Local::new(hs, child_ctx_g);
    let cscope = &mut v8::ContextScope::new(hs, cctx);

    if mod_type != RequestedModuleType::JavaScript {
        let stripped = code.strip_prefix('\u{FEFF}').unwrap_or(code);
        let export_val: Local<v8::Value> = match mod_type {
            RequestedModuleType::Json => {
                v8::tc_scope!(let tc, cscope);
                let src_s = v8_str(tc, stripped);
                let parsed = v8::json::parse(tc, src_s);
                if tc.has_caught() || parsed.is_none() {
                    let ex = tc.exception().unwrap_or_else(|| {
                        let m = v8_str(tc, "Failed to parse JSON module");
                        v8::Exception::syntax_error(tc, m)
                    });
                    tc.reset();
                    return Err(v8::Global::new(tc, ex));
                }
                parsed.unwrap()
            }
            RequestedModuleType::Css => {
                let main_global = Local::new(cscope, main_global_g);
                let Some(sheet_ctor) =
                    crate::webidl::core::v8_util::prop_fn(cscope, main_global, "CSSStyleSheet")
                else {
                    let m = v8_str(cscope, "CSSStyleSheet constructor unavailable");
                    return Err(v8::Global::new(
                        cscope,
                        v8::Exception::type_error(cscope, m),
                    ));
                };
                let Some(sheet) = sheet_ctor.new_instance(cscope, &[]) else {
                    let m = v8_str(cscope, "Failed to construct CSSStyleSheet");
                    return Err(v8::Global::new(
                        cscope,
                        v8::Exception::type_error(cscope, m),
                    ));
                };
                let bs = v8_str(cscope, code);
                let _ = call_method(cscope, sheet, "replaceSync", &[bs.into()]);
                sheet.into()
            }
            RequestedModuleType::Text => v8_str(cscope, stripped).into(),
            RequestedModuleType::JavaScript => unreachable!(),
        };
        let mut borrow = reg.borrow_mut();
        let Some(realm) = borrow.modules.get_mut(&ctx_id) else {
            let m = v8_str(cscope, "Iframe realm closed");
            return Err(v8::Global::new(
                cscope,
                v8::Exception::type_error(cscope, m),
            ));
        };
        let idx = realm.graph.register_synthetic_module(
            cscope,
            req_url,
            final_url,
            mod_type,
            export_val,
            iframe_synthetic_eval_cb,
        );
        return Ok((idx, Vec::new()));
    }

    let mod_host_opts = diting_runtime::modules::ScriptHostOptions {
        base_url: final_url.to_string(),
        credentials: if cred_inc {
            "include".to_string()
        } else {
            "same-origin".to_string()
        },
        ..Default::default()
    };
    let compile_res = {
        let mut borrow = reg.borrow_mut();
        let Some(realm) = borrow.modules.get_mut(&ctx_id) else {
            let m = v8_str(cscope, "Iframe realm closed");
            return Err(v8::Global::new(
                cscope,
                v8::Exception::type_error(cscope, m),
            ));
        };
        realm.graph.compile_js_module_with_options(
            cscope,
            req_url,
            final_url,
            code,
            true,
            cache_by_url,
            Some(&mod_host_opts),
        )
    };
    match compile_res {
        Ok((idx, reqs)) => {
            let sid = reg
                .borrow()
                .modules
                .get(&ctx_id)
                .and_then(|r| r.graph.modules.get(idx))
                .and_then(|e| e.script_id);
            if let Some(sid) = sid {
                crate::document::register_script_id_options(cscope, sid, mod_host_opts);
            }
            Ok((idx, reqs))
        }
        Err(ChildCompileError::Syntax { exception, .. })
        | Err(ChildCompileError::ResolveOrAttr { exception }) => Err(exception),
    }
}

fn load_iframe_children_promise<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    reg: &IframeContextSlot,
    ctx_id: u32,
    requests: &[(String, RequestedModuleType, String)],
    cred_inc: bool,
) -> Option<Local<'s, v8::Value>> {
    if requests.is_empty() {
        let u = v8::undefined(scope);
        let g = Local::new(scope, global);
        return promise_resolve(scope, g, u.into());
    }
    let arr = v8::Array::new(scope, requests.len() as i32);
    for (i, (_, dep_type, dep_url)) in requests.iter().enumerate() {
        let dp =
            ensure_iframe_module_graph(scope, global, reg, ctx_id, dep_url, *dep_type, cred_inc)?;
        arr.set_index(scope, i as u32, dp);
    }
    let pc = prop_obj(scope, global, "Promise")?;
    call_method(scope, pc, "all", &[arr.into()])
}

fn check_iframe_mime(mod_type: RequestedModuleType, content_type: &str) -> bool {
    match mod_type {
        RequestedModuleType::JavaScript => is_iframe_js_mime(content_type),
        RequestedModuleType::Json => is_valid_json_mime(content_type),
        RequestedModuleType::Css => is_css_mime(content_type),
        RequestedModuleType::Text => true,
    }
}

fn ensure_iframe_module_graph<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    reg: &IframeContextSlot,
    ctx_id: u32,
    req_url: &str,
    mod_type: RequestedModuleType,
    cred_inc: bool,
) -> Option<Local<'s, v8::Value>> {
    let (loaded, in_flight, slot, base_url) = {
        let borrow = reg.borrow();
        let realm = borrow.modules.get(&ctx_id)?;
        (
            realm.graph.contains_key(req_url, mod_type),
            realm
                .in_flight
                .get(&(req_url.to_string(), mod_type))
                .cloned(),
            realm.slot,
            realm.base_url.clone(),
        )
    };
    if loaded {
        let u = v8::undefined(scope);
        let g = Local::new(scope, global);
        return promise_resolve(scope, g, u.into());
    }
    if let Some(pg) = in_flight {
        return Some(Local::new(scope, pg).into());
    }

    let lower = req_url.to_ascii_lowercase();
    if lower.starts_with("data:") {
        let Ok(parsed) =
            diting_dom::data_url::decode_data_url_bounded(req_url, Some(16 * 1024 * 1024))
        else {
            return reject_fetch_err(
                scope,
                global,
                &format!("Failed to load iframe module: {req_url}"),
            );
        };
        let mime_for_check = if mod_type == RequestedModuleType::JavaScript {
            parsed.meta.raw_essence.as_str()
        } else {
            parsed.meta.mime.as_str()
        };
        let mime_ok = match mod_type {
            RequestedModuleType::JavaScript => {
                !mime_for_check.is_empty() && is_javascript_mime_essence(mime_for_check)
            }
            _ => check_iframe_mime(mod_type, mime_for_check),
        };
        if !mime_ok {
            return reject_fetch_err(
                scope,
                global,
                &format!(
                    "Failed to load iframe module {req_url}: unsupported MIME type ({})",
                    parsed.meta.mime
                ),
            );
        }
        let code = decode_utf8_bom_only(&parsed.bytes);
        return match compile_and_register_iframe_module(
            scope, reg, ctx_id, req_url, req_url, mod_type, &code, true, cred_inc,
        ) {
            Ok((_, reqs)) => {
                load_iframe_children_promise(scope, global, reg, ctx_id, &reqs, cred_inc)
            }
            Err(ex_g) => {
                let ex = Local::new(scope, ex_g);
                iframe_promise_reject(scope, global, ex)
            }
        };
    }

    if lower.starts_with("blob:") {
        let (caller_origin, caller_part) =
            crate::webidl::worker::worker_core::context_partition_key(scope, global);
        let blob_opt = crate::worker_bridge::blob_registry_get_for_context(
            scope,
            req_url,
            &caller_origin,
            &caller_part,
        )
        .map(|e| (decode_utf8_bom_only(&e.bytes), e.mime))
        .or_else(|| {
            let bo = prop_obj(scope, global, "__blobObjs")
                .and_then(|m| get_prop(scope, m, req_url))
                .and_then(as_obj)?;
            let bv = get_prop(scope, bo, "_bytes")?;
            let view = Local::<v8::ArrayBufferView>::try_from(bv).ok()?;
            let mut raw = vec![0u8; view.byte_length()];
            view.copy_contents(&mut raw);
            let mime = prop_str(scope, bo, "type").unwrap_or_default();
            Some((decode_utf8_bom_only(&raw), mime))
        });
        let Some((code, mime)) = blob_opt else {
            return reject_fetch_err(
                scope,
                global,
                &format!("Failed to load iframe module: {req_url}"),
            );
        };
        if !check_iframe_mime(mod_type, &mime) {
            return reject_fetch_err(
                scope,
                global,
                &format!("Failed to load iframe module {req_url}: unsupported MIME type ({mime})"),
            );
        }
        return match compile_and_register_iframe_module(
            scope, reg, ctx_id, req_url, req_url, mod_type, &code, true, cred_inc,
        ) {
            Ok((_, reqs)) => {
                load_iframe_children_promise(scope, global, reg, ctx_id, &reqs, cred_inc)
            }
            Err(ex_g) => {
                let ex = Local::new(scope, ex_g);
                iframe_promise_reject(scope, global, ex)
            }
        };
    }

    let Some(ops) = ir_state(scope, global, slot)
        .and_then(|s| s.get_index(scope, 3))
        .and_then(as_obj)
        .or_else(|| prop_obj(scope, global, "_OPS"))
    else {
        return reject_fetch_err(
            scope,
            global,
            &format!("Failed to load iframe module: {req_url}"),
        );
    };
    let orig_s = url::Url::parse(&base_url)
        .ok()
        .map(|u| u.origin().ascii_serialization())
        .unwrap_or_default();
    let abs_v = v8_str(scope, req_url);
    let m = v8_str(scope, "GET");
    let h = v8_str(scope, "{}");
    let b = v8_str(scope, "");
    let orig_v = v8_str(scope, &orig_s);
    let mode = v8_str(scope, "cors");
    let cred = v8_str(scope, if cred_inc { "include" } else { "same-origin" });
    let refp = v8_str(scope, "\0about:client");
    let Some(fetch_p) = call_method(
        scope,
        ops,
        "op_fetch_url",
        &[
            abs_v.into(),
            m.into(),
            h.into(),
            b.into(),
            orig_v.into(),
            mode.into(),
            cred.into(),
            refp.into(),
        ],
    )
    .and_then(as_obj) else {
        return reject_fetch_err(
            scope,
            global,
            &format!("Failed to fetch iframe module: {req_url}"),
        );
    };

    let fbox = v8::Array::new(scope, 4);
    let id_n = v8::Number::new(scope, ctx_id as f64);
    let mt_v = v8::Integer::new(scope, mod_type.to_code());
    let ci_v = v8::Boolean::new(scope, cred_inc);
    fbox.set_index(scope, 0, id_n.into());
    fbox.set_index(scope, 1, abs_v.into());
    fbox.set_index(scope, 2, mt_v.into());
    fbox.set_index(scope, 3, ci_v.into());
    let f_ok = mk_step_fn(scope, cb_iframe_mod_step, "", 1, 1, fbox.into());
    let f_er = mk_step_fn(scope, cb_iframe_mod_step, "", 1, 2, fbox.into());
    let p = call_method(scope, fetch_p, "then", &[f_ok.into(), f_er.into()])?;
    if let Ok(prom) = Local::<v8::Promise>::try_from(p) {
        let mut borrow = reg.borrow_mut();
        if let Some(realm) = borrow.modules.get_mut(&ctx_id) {
            realm.in_flight.insert(
                (req_url.to_string(), mod_type),
                v8::Global::new(scope, prom),
            );
        }
    }
    Some(p)
}

/// Evaluate an inline or external `<script type="module">` natively inside the
/// iframe's real child `v8::Context`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn eval_module_in_frame<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    el: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    seq: Local<'_, v8::Value>,
    module_url: &str,
    code: &str,
    cache_key: Option<&str>,
    cred_inc: bool,
) -> Option<Local<'s, v8::Value>> {
    if !is_seq_live(scope, el, seq) || super::iframe_nav::is_sandboxed_no_scripts(scope, el) {
        return None;
    }
    let (reg, ctx_id) = ensure_iframe_mod_realm(scope, global, el, doc, win, slot, module_url)?;

    if let Some(ck) = cache_key {
        let existing = {
            let borrow = reg.borrow();
            borrow
                .modules
                .get(&ctx_id)
                .and_then(|r| r.graph.get_handle(ck, RequestedModuleType::JavaScript))
        };
        if let Some(mod_g) = existing {
            let m = Local::new(scope, mod_g);
            match m.get_status() {
                v8::ModuleStatus::Evaluated => {
                    let u = v8::undefined(scope);
                    let g = Local::new(scope, global);
                    return promise_resolve(scope, g, u.into());
                }
                v8::ModuleStatus::Errored => {
                    let ex = m.get_exception();
                    return iframe_promise_reject(scope, global, ex);
                }
                _ => {}
            }
        }
    }

    let (root_idx, root_reqs) = match compile_and_register_iframe_module(
        scope,
        &reg,
        ctx_id,
        cache_key.unwrap_or(module_url),
        module_url,
        RequestedModuleType::JavaScript,
        code,
        cache_key.is_some(),
        cred_inc,
    ) {
        Ok(res) => res,
        Err(ex_g) => {
            let ex = Local::new(scope, ex_g);
            return iframe_promise_reject(scope, global, ex);
        }
    };

    let deps_p = load_iframe_children_promise(scope, global, &reg, ctx_id, &root_reqs, cred_inc)
        .and_then(as_obj)?;

    let ectx = v8::Array::new(scope, 3);
    let id_n = v8::Number::new(scope, ctx_id as f64);
    let idx_n = v8::Number::new(scope, root_idx as f64);
    ectx.set_index(scope, 0, id_n.into());
    ectx.set_index(scope, 1, idx_n.into());
    ectx.set_index(scope, 2, seq);
    let f_eval = mk_step_fn(scope, cb_iframe_mod_step, "", 0, 10, ectx.into());
    call_method(scope, deps_p, "then", &[f_eval.into()])
}

fn settle_iframe_dyn_resolver(
    scope: &mut v8::PinScope<'_, '_>,
    reg: &IframeContextSlot,
    ctx_id: u32,
    resolver_id: u64,
    ok: bool,
    val: Local<'_, v8::Value>,
) {
    let entry = {
        let mut borrow = reg.borrow_mut();
        borrow.modules.get_mut(&ctx_id).and_then(|r| {
            let cctx = r.context.clone();
            r.pending_resolvers
                .remove(&resolver_id)
                .map(|res| (cctx, res))
        })
    };
    let Some((cctx_g, res_g)) = entry else {
        return;
    };
    v8::scope!(let hs, scope);
    let cctx = Local::new(hs, cctx_g);
    let cscope = &mut v8::ContextScope::new(hs, cctx);
    let res = Local::new(cscope, res_g);
    if ok {
        let _ = res.resolve(cscope, val);
    } else {
        let mut rej_val = val;
        if let Some(err_obj) = as_obj(val) {
            let cglobal = cctx.global(cscope);
            let is_child_err = prop_obj(cscope, cglobal, "Error")
                .and_then(|e| err_obj.instance_of(cscope, e))
                .unwrap_or(false);
            if !is_child_err {
                let ename = prop_str(cscope, err_obj, "name").unwrap_or_default();
                let emsg = prop_str(cscope, err_obj, "message").unwrap_or_default();
                if ename == "SyntaxError" {
                    let ms = v8_str(cscope, &emsg);
                    rej_val = v8::Exception::syntax_error(cscope, ms);
                } else if ename == "TypeError" {
                    let ms = v8_str(cscope, &emsg);
                    rej_val = v8::Exception::type_error(cscope, ms);
                }
            }
        }
        let _ = res.reject(cscope, rej_val);
    }
}

webidl_cb!(
    /// Async continuation callback for native V8 iframe ES module loading & evaluation.
    /// Ops:
    ///  1: fetched dependency `op_fetch_url` response -> MIME check -> compile & load children
    ///  2: fetched dependency rejection -> clear in_flight & rethrow fetch error
    /// 10: root module deps ready -> instantiate & evaluate in child context
    /// 20: dynamic import deps ready -> instantiate & evaluate -> settle resolver
    /// 21/23: dynamic import rejected -> settle resolver with error
    /// 22: dynamic import async eval fulfilled -> resolve with module namespace
    pub(crate) fn cb_iframe_mod_step(scope, global, args, mut rv) {
        let Some((op, payload)) = unpack_step_data(scope, args.data()) else {
            return;
        };
        let Some(reg) = iframe_ctx_reg(scope) else {
            return;
        };
        match op {
            1 => {
                let Some(fbox) = as_arr(payload) else {
                    return;
                };
                let ctx_id = idx_f64(scope, fbox, 0).unwrap_or(0.0) as u32;
                let req_url = idx_str_lossy(scope, fbox, 1).unwrap_or_default();
                let mod_type = idx_i32(scope, fbox, 2)
                    .map(RequestedModuleType::from_code)
                    .unwrap_or(RequestedModuleType::JavaScript);
                let cred_inc = fbox
                    .get_index(scope, 3)
                    .is_some_and(|v| v.boolean_value(scope));
                if let Some(realm) = reg.borrow_mut().modules.get_mut(&ctx_id) {
                    realm.in_flight.remove(&(req_url.clone(), mod_type));
                }
                let fetched = {
                    v8::tc_scope!(let tc, scope);
                    crate::webidl::core::v8_util::as_obj_or_parse_json(tc, args.get(0)).and_then(
                        |p| {
                            let st = prop_i32(tc, p, "status").unwrap_or(0);
                            if (200..=299).contains(&st) {
                                let body = prop_str(tc, p, "body")?;
                                let resp_u = prop_str(tc, p, "url").unwrap_or_default();
                                let eff_u = apply_redirect_fragment(&req_url, &resp_u);
                                let ct = extract_response_content_type(tc, p);
                                Some((body, eff_u, ct))
                            } else {
                                None
                            }
                        },
                    )
                };
                let Some((body, eff_u, ct)) = fetched else {
                    let msg = v8_str(scope, &format!("Failed to load iframe module: {req_url}"));
                    let err = v8::Exception::type_error(scope, msg);
                    mark_module_fetch_error(scope, err);
                    scope.throw_exception(err);
                    return;
                };
                if !check_iframe_mime(mod_type, &ct) {
                    let msg = v8_str(
                        scope,
                        &format!(
                            "Failed to load iframe module {req_url}: unsupported MIME type ({ct})"
                        ),
                    );
                    let err = v8::Exception::type_error(scope, msg);
                    mark_module_fetch_error(scope, err);
                    scope.throw_exception(err);
                    return;
                }
                match compile_and_register_iframe_module(
                    scope, &reg, ctx_id, &req_url, &eff_u, mod_type, &body, true, cred_inc,
                ) {
                    Ok((_, reqs)) => {
                        rv_opt(
                            &mut rv,
                            load_iframe_children_promise(
                                scope, global, &reg, ctx_id, &reqs, cred_inc,
                            ),
                        );
                    }
                    Err(ex_g) => {
                        let ex = Local::new(scope, ex_g);
                        scope.throw_exception(ex);
                    }
                }
            }
            2 => {
                if let Some(fbox) = as_arr(payload) {
                    let ctx_id = idx_f64(scope, fbox, 0).unwrap_or(0.0) as u32;
                    let req_url = idx_str_lossy(scope, fbox, 1).unwrap_or_default();
                    let mod_type = idx_i32(scope, fbox, 2)
                        .map(RequestedModuleType::from_code)
                        .unwrap_or(RequestedModuleType::JavaScript);
                    if let Some(realm) = reg.borrow_mut().modules.get_mut(&ctx_id) {
                        realm.in_flight.remove(&(req_url, mod_type));
                    }
                }
                let err = args.get(0);
                mark_module_fetch_error(scope, err);
                scope.throw_exception(err);
            }
            10 => {
                let Some(ectx) = as_arr(payload) else {
                    return;
                };
                let ctx_id = idx_f64(scope, ectx, 0).unwrap_or(0.0) as u32;
                let root_idx = idx_f64(scope, ectx, 1).unwrap_or(0.0) as usize;
                let seq = ectx
                    .get_index(scope, 2)
                    .unwrap_or_else(|| v8::undefined(scope).into());

                let info = {
                    let borrow = reg.borrow();
                    borrow.modules.get(&ctx_id).and_then(|r| {
                        let mod_g = r.graph.modules.get(root_idx)?.handle.clone();
                        Some((
                            r.context.clone(),
                            r.el.clone(),
                            r.doc.clone(),
                            r.win.clone(),
                            mod_g,
                        ))
                    })
                };
                let Some((cctx_g, el_g, doc_g, win_g, mod_g)) = info else {
                    return;
                };
                let el = Local::new(scope, el_g);
                let doc = Local::new(scope, doc_g);
                let win = Local::new(scope, win_g);
                if !is_seq_live(scope, el, seq)
                    || super::iframe_nav::is_sandboxed_no_scripts(scope, el)
                {
                    return;
                }

                let prev_cs = get_prop(scope, doc, "_currentScript")
                    .unwrap_or_else(|| v8::null(scope).into());
                let saved_inc = super::iframe_nav::swap_incumbent_window(scope, global, win.into());
                let nl: Local<v8::Value> = v8::null(scope).into();
                set_prop(scope, doc, "_currentScript", nl);
                if super::iframe_nav::is_same_origin_with_host(scope, global, el) {
                    set_prop(scope, win, "frameElement", el.into());
                }

                let outcome = {
                    v8::scope!(let hs, scope);
                    let cctx = Local::new(hs, cctx_g);
                    let cscope = &mut v8::ContextScope::new(hs, cctx);
                    let root_m = Local::new(cscope, mod_g);
                    ChildModuleGraph::instantiate_and_evaluate(
                        cscope,
                        root_m,
                        iframe_module_resolve_cb,
                    )
                };

                set_prop(scope, doc, "_currentScript", prev_cs);
                super::iframe_nav::restore_incumbent_window(scope, global, saved_inc);

                match outcome {
                    ChildEvalOutcome::Evaluated => {}
                    ChildEvalOutcome::Pending(po_g) => {
                        rv.set(Local::new(scope, po_g).into());
                    }
                    ChildEvalOutcome::LinkError(ex_g)
                    | ChildEvalOutcome::EvalError { exception: ex_g, .. } => {
                        let ex: Local<v8::Value> = ex_g
                            .map(|eg| Local::new(scope, eg))
                            .unwrap_or_else(|| {
                                let ms = v8_str(scope, "Iframe module evaluation failed");
                                v8::Exception::error(scope, ms)
                            });
                        scope.throw_exception(ex);
                    }
                }
            }
            20 => {
                let Some(dctx) = as_arr(payload) else {
                    return;
                };
                let ctx_id = idx_f64(scope, dctx, 0).unwrap_or(0.0) as u32;
                let resolver_id = idx_f64(scope, dctx, 1).unwrap_or(0.0) as u64;
                let url = idx_str_lossy(scope, dctx, 2).unwrap_or_default();
                let mod_type = idx_i32(scope, dctx, 3)
                    .map(RequestedModuleType::from_code)
                    .unwrap_or(RequestedModuleType::JavaScript);
                let entry_opt = {
                    let borrow = reg.borrow();
                    borrow.modules.get(&ctx_id).and_then(|r| {
                        let h = r.graph.get_handle(&url, mod_type)?;
                        Some((r.context.clone(), h))
                    })
                };
                let Some((cctx_g, mod_g)) = entry_opt else {
                    let m = v8_str(scope, &format!("Failed to load module: {url}"));
                    let err = v8::Exception::type_error(scope, m);
                    settle_iframe_dyn_resolver(scope, &reg, ctx_id, resolver_id, false, err);
                    return;
                };

                enum DynStep {
                    Done(v8::Global<v8::Value>),
                    Err(v8::Global<v8::Value>),
                    Pending(v8::Global<v8::Object>),
                }

                let step = {
                    v8::scope!(let hs, scope);
                    let cctx = Local::new(hs, cctx_g);
                    let cscope = &mut v8::ContextScope::new(hs, cctx);
                    let m = Local::new(cscope, mod_g);
                    match ChildModuleGraph::instantiate_and_evaluate(
                        cscope,
                        m,
                        iframe_module_resolve_cb,
                    ) {
                        ChildEvalOutcome::Evaluated => {
                            DynStep::Done(v8::Global::new(cscope, m.get_module_namespace()))
                        }
                        ChildEvalOutcome::Pending(po_g) => DynStep::Pending(po_g),
                        ChildEvalOutcome::LinkError(ex_g)
                        | ChildEvalOutcome::EvalError { exception: ex_g, .. } => {
                            let eg = ex_g.unwrap_or_else(|| {
                                let ms = v8_str(cscope, "Module evaluation failed");
                                v8::Global::new(cscope, v8::Exception::error(cscope, ms))
                            });
                            DynStep::Err(eg)
                        }
                    }
                };
                match step {
                    DynStep::Done(ns_g) => {
                        let ns = Local::new(scope, ns_g);
                        settle_iframe_dyn_resolver(scope, &reg, ctx_id, resolver_id, true, ns);
                    }
                    DynStep::Err(ex_g) => {
                        let ex = Local::new(scope, ex_g);
                        settle_iframe_dyn_resolver(scope, &reg, ctx_id, resolver_id, false, ex);
                    }
                    DynStep::Pending(po_g) => {
                        let po = Local::new(scope, po_g);
                        let f_ok = mk_step_fn(scope, cb_iframe_mod_step, "", 1, 22, dctx.into());
                        let f_er = mk_step_fn(scope, cb_iframe_mod_step, "", 1, 23, dctx.into());
                        let _ = call_method(scope, po, "then", &[f_ok.into(), f_er.into()]);
                    }
                }
            }
            21 | 23 => {
                let Some(dctx) = as_arr(payload) else {
                    return;
                };
                let ctx_id = idx_f64(scope, dctx, 0).unwrap_or(0.0) as u32;
                let resolver_id = idx_f64(scope, dctx, 1).unwrap_or(0.0) as u64;
                settle_iframe_dyn_resolver(scope, &reg, ctx_id, resolver_id, false, args.get(0));
            }
            22 => {
                let Some(dctx) = as_arr(payload) else {
                    return;
                };
                let ctx_id = idx_f64(scope, dctx, 0).unwrap_or(0.0) as u32;
                let resolver_id = idx_f64(scope, dctx, 1).unwrap_or(0.0) as u64;
                let url = idx_str_lossy(scope, dctx, 2).unwrap_or_default();
                let mod_type = idx_i32(scope, dctx, 3)
                    .map(RequestedModuleType::from_code)
                    .unwrap_or(RequestedModuleType::JavaScript);
                let ns_opt = {
                    let borrow = reg.borrow();
                    borrow.modules.get(&ctx_id).and_then(|r| {
                        let h = r.graph.get_handle(&url, mod_type)?;
                        Some((r.context.clone(), h))
                    })
                };
                if let Some((cctx_g, mod_g)) = ns_opt {
                    let ns_g = {
                        v8::scope!(let hs, scope);
                        let cctx = Local::new(hs, cctx_g);
                        let cscope = &mut v8::ContextScope::new(hs, cctx);
                        let m = Local::new(cscope, mod_g);
                        v8::Global::new(cscope, m.get_module_namespace())
                    };
                    let ns = Local::new(scope, ns_g);
                    settle_iframe_dyn_resolver(scope, &reg, ctx_id, resolver_id, true, ns);
                }
            }
            _ => {}
        }
    }
);
