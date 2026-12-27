//! Native Chrome 157 sync & streaming HTML insertion (`setHTML`,
//! `appendHTML`, `prependHTML`, `beforeHTML`, `afterHTML`, `replaceWithHTML`,
//! `*Unsafe`, `stream*HTML*`, `Document.parseHTML`) + `TrustedTypePolicy`
//! `createHTML`/`createScript`/`createScriptURL`.
//!
//! Replaces: `html_insert.js`

use crate::webidl::core::v8_helpers::rv_opt;
use v8::{self, Local};

use crate::webidl::core::convert::throw_type_error;
use crate::webidl::core::v8_util::{
    as_fn, as_obj, as_str, idx_obj, prop_bool, prop_fn, prop_i32, prop_obj, prop_str_lossy,
    prop_u32, webidl_cb,
};
use crate::webidl::dom::dom_wrap_sel::mk_fn;
use crate::webidl::dom::event_hooks::is_instance_of_ctor;
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::RawCb;

use super::html_insert_ext::{
    cb_html_stream_close_or_abort, cb_html_stream_write_ex, context_elem_for_target,
    doc_is_active_for_scripts, is_html_elem, is_html_or_svg_script, is_valid_positional_parent,
    owner_doc_of, parse_html_nodes_in_ctx_ex, read_san_cfg, resolve_unsafe_html_options,
    sanitize_children_norm, template_host_of,
};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_html_sync_insert, cb_html_stream_open, cb_html_stream_write_ex,
    cb_html_stream_close_or_abort, cb_doc_parse_html, cb_tt_create, cb_tt_to_string,
);

#[rustfmt::skip]
const SYNC_ENTRIES: &[(&str, &str, bool)] = &[
    ("setHTML", "replace", true), ("setHTMLUnsafe", "replace", false),
    ("appendHTML", "append", true),
    ("prependHTML", "prepend", true), ("beforeHTML", "before", true),
    ("afterHTML", "after", true), ("replaceWithHTML", "replaceWith", true),
    ("appendHTMLUnsafe", "append", false), ("prependHTMLUnsafe", "prepend", false),
    ("beforeHTMLUnsafe", "before", false), ("afterHTMLUnsafe", "after", false),
    ("replaceWithHTMLUnsafe", "replaceWith", false),
];

#[rustfmt::skip]
const STREAM_ENTRIES: &[(&str, &str, bool)] = &[
    ("streamHTML", "replace", true), ("streamHTMLUnsafe", "replace", false),
    ("streamAppendHTML", "append", true), ("streamAppendHTMLUnsafe", "append", false),
    ("streamPrependHTML", "prepend", true), ("streamPrependHTMLUnsafe", "prepend", false),
    ("streamBeforeHTML", "before", true), ("streamBeforeHTMLUnsafe", "before", false),
    ("streamAfterHTML", "after", true), ("streamAfterHTMLUnsafe", "after", false),
    ("streamReplaceWithHTML", "replaceWith", true),
    ("streamReplaceWithHTMLUnsafe", "replaceWith", false),
];

#[rustfmt::skip]
const CHARDATA_ORDER: &[&str] = &[
    "data", "length", "previousElementSibling", "nextElementSibling", "after", "appendData",
    "before", "deleteData", "insertData", "remove", "replaceData", "replaceWith",
    "substringData", "afterHTML", "afterHTMLUnsafe", "beforeHTML", "beforeHTMLUnsafe",
    "replaceWithHTML", "replaceWithHTMLUnsafe", "streamAfterHTML", "streamAfterHTMLUnsafe",
    "streamBeforeHTML", "streamBeforeHTMLUnsafe", "streamReplaceWithHTML",
    "streamReplaceWithHTMLUnsafe", "constructor",
];

fn check_sync_html_hierarchy(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    how: &str,
) -> Option<bool> {
    // Returns Some(true) to proceed, Some(false) for silent no-op (detached positional),
    // or None after throwing HierarchyRequestError.
    match how {
        "append" | "prepend" => {
            if is_html_elem(scope, this, "html") {
                crate::webidl::dom::domcore_node::throw_dom_in_node_realm(
                    scope,
                    this,
                    "HTML insertion method cannot modify children of <html> directly.",
                    "HierarchyRequestError",
                );
                return None;
            }
            Some(true)
        }
        "before" | "after" | "replaceWith" => {
            let Some(p) = prop_obj(scope, this, "parentNode") else {
                return Some(false);
            };
            if !is_valid_positional_parent(scope, global, p) {
                crate::webidl::dom::domcore_node::throw_dom_in_node_realm(
                    scope,
                    this,
                    "HTML insertion method cannot modify children of this parent node.",
                    "HierarchyRequestError",
                );
                return None;
            }
            Some(true)
        }
        _ => Some(true),
    }
}

pub(crate) fn run_inserted_scripts_async(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    nodes: &[Local<'_, v8::Object>],
) {
    let q = v8_str(scope, "script");
    let tr = v8::Boolean::new(scope, true);
    let mut scripts: Vec<Local<v8::Object>> = Vec::new();
    for &n in nodes {
        let nt = prop_i32(scope, n, "nodeType").unwrap_or(0);
        if nt != 1 && nt != 11 {
            continue;
        }
        if prop_str_lossy(scope, n, "localName").as_deref() == Some("script") {
            scripts.push(n);
        } else if let Some(list) =
            call_method(scope, n, "querySelectorAll", &[q.into()]).and_then(as_obj)
        {
            let len = prop_u32(scope, list, "length").unwrap_or(0);
            for i in 0..len {
                if let Some(s) = idx_obj(scope, list, i) {
                    scripts.push(s);
                }
            }
        }
    }
    for s in scripts {
        if let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, s) {
            let eof_unclosed = crate::dom_core::with_dom_core_and_tree(scope, |_, dom| {
                dom.is_eof_unclosed_script(diting_dom::NodeId::new(nid as u32))
            })
            .unwrap_or(false);
            if eof_unclosed {
                continue;
            }
            let _ = crate::dom_core::with_dom_core_ref(scope, |c| {
                c.already_started_scripts
                    .borrow_mut()
                    .remove(&diting_dom::NodeId::new(nid as u32));
            });
        }
        set_prop(scope, s, "async", tr.into());
        set_prop(
            scope,
            s,
            "_ditingScriptStarted",
            v8::Boolean::new(scope, false).into(),
        );
        if prop_bool(scope, s, "isConnected") {
            let _ = call_global(scope, global, "__prepareInsertedScript", &[s.into()]);
        }
    }
}

fn iface_of(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
) -> &'static str {
    let is_sr = prop_obj(scope, global, "ShadowRoot")
        .is_some_and(|c| c.is_function() && is_instance_of_ctor(scope, this.into(), c));
    if is_sr {
        return "ShadowRoot";
    }
    if prop_i32(scope, this, "nodeType") == Some(1) {
        "Element"
    } else {
        "CharacterData"
    }
}

fn check_node_this(scope: &mut v8::PinScope<'_, '_>, this: Local<'_, v8::Object>) -> bool {
    if get_prop(scope, this, "nodeType").is_none_or(|v| !v.is_number()) {
        throw_type_error(scope, "Illegal invocation");
        return false;
    }
    true
}

webidl_cb!(fn cb_html_sync_insert(scope, args) -> Option<()> {
    let raw_data = args.data().int32_value(scope).unwrap_or(0);
    let idx = (raw_data & 0xff) as usize;
    let iface_tag = (raw_data >> 8) & 0xff;
    let &(name, how, safe) = SYNC_ENTRIES.get(idx)?;
    let installed_iface = match iface_tag {
        1 => "CharacterData",
        2 => "ShadowRoot",
        _ => "Element",
    };
    if args.length() < 1 {
        throw_type_error(
            scope,
            &format!(
                "Failed to execute '{name}' on '{installed_iface}': 1 argument required, but only 0 present."
            ),
        );
        return None;
    }
    let this = args.this();
    if !check_node_this(scope, this) {
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let iface = iface_of(scope, global, this);
    let is_positional = matches!(how, "before" | "after" | "replaceWith");
    let sink_name = if is_positional || iface == "CharacterData" {
        format!("Node {name}")
    } else {
        format!("{iface} {name}")
    };
    let raw_opt = if args.length() > 1 {
        args.get(1)
    } else {
        v8::undefined(scope).into()
    };
    let (eff_opt, vetted_by_parser_opts) = if !safe {
        let r = resolve_unsafe_html_options(scope, global, raw_opt, &sink_name, false)?;
        (r.eff_opt, r.vetted_by_parser_opts)
    } else {
        (raw_opt, false)
    };
    let html_s = if !safe && !vetted_by_parser_opts {
        let (ts, _) = crate::webidl::security::trusted_types::get_trusted_type_compliant_string(
            scope,
            global,
            0,
            args.get(0),
            &sink_name,
        )?;
        ts
    } else {
        args.get(0).to_string(scope)?
    };
    if !check_sync_html_hierarchy(scope, global, this, how)? {
        return None;
    }
    // Safe HTML insertion targeting or relative to an HTML/SVG <script> is a silent no-op.
    let ctx_target = if is_positional {
        prop_obj(scope, this, "parentNode")?
    } else {
        this
    };
    if safe && is_html_or_svg_script(scope, ctx_target) {
        return None;
    }
    let run_scripts = !safe
        && as_obj(eff_opt)
            .and_then(|o| get_prop(scope, o, "runScripts"))
            .is_some_and(|v| v.boolean_value(scope));
    let cfg = read_san_cfg(scope, global, eff_opt, safe, name, iface).ok()?;
    if name == "setHTMLUnsafe" && cfg.is_none() {
        let is_tpl = is_html_elem(scope, this, "template");
        if iface == "ShadowRoot" {
            crate::webidl::dom::domcore_sub::set_sr_html_and_notify(
                scope,
                "set_html_unsafe",
                this,
                html_s.into(),
            );
            if run_scripts {
                let active_doc = owner_doc_of(scope, global, ctx_target)
                    .is_some_and(|d| doc_is_active_for_scripts(scope, global, d));
                if active_doc {
                    run_inserted_scripts_async(scope, global, &[this]);
                }
            }
            return None;
        } else if !is_tpl {
            crate::webidl::dom::domcore_elem::set_element_html_native_with_cmd(
                scope,
                global,
                this,
                html_s,
                "set_html_unsafe",
            );
            if run_scripts {
                let active_doc = owner_doc_of(scope, global, this)
                    .is_some_and(|d| doc_is_active_for_scripts(scope, global, d));
                if active_doc {
                    run_inserted_scripts_async(scope, global, &[this]);
                }
            }
            return None;
        }
    }
    let html = html_s.to_rust_string_lossy(scope);
    let ctx_el = context_elem_for_target(scope, global, ctx_target);
    let list = parse_html_nodes_in_ctx_ex(scope, global, ctx_el, &html, safe, cfg);
    if is_positional
        && get_prop(scope, this, "parentNode").is_none_or(|v| !v.boolean_value(scope))
    {
        return None;
    }
    let vals: Vec<Local<v8::Value>> = list.iter().copied().map(Into::into).collect();
    let mname = if how == "replace" {
        "replaceChildren"
    } else {
        how
    };
    let insert_target = if !is_positional && is_html_elem(scope, this, "template") {
        prop_obj(scope, this, "content").unwrap_or(this)
    } else {
        this
    };
    let _ = call_method(scope, insert_target, mname, &vals);
    if run_scripts {
        let in_template = (!is_positional && is_html_elem(scope, this, "template"))
            || (is_positional && template_host_of(scope, ctx_target).is_some());
        let active_doc =
            owner_doc_of(scope, global, ctx_el).is_some_and(|d| doc_is_active_for_scripts(scope, global, d));
        if !in_template && active_doc {
            run_inserted_scripts_async(scope, global, &list);
        }
    }
});

webidl_cb!(fn cb_html_stream_open(scope, args, mut rv) {
    let idx = args.data().int32_value(scope).unwrap_or(0) as usize;
    let Some(&(name, mode, safe)) = STREAM_ENTRIES.get(idx) else {
        return;
    };
    let anchor = args.this();
    if !check_node_this(scope, anchor) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let iface = iface_of(scope, global, anchor);
    let is_positional = matches!(mode, "before" | "after" | "replaceWith");
    let sink_name = if is_positional || iface == "CharacterData" {
        format!("Node {name}")
    } else {
        format!("{iface} {name}")
    };
    let raw_opt = if args.length() > 0 {
        args.get(0)
    } else {
        v8::undefined(scope).into()
    };
    // 1. Trusted Types createParserOptions runs BEFORE hierarchy checks, NotSupportedError, and DOM mutation.
    let eff_opt = if !safe {
        let Some(r) = resolve_unsafe_html_options(scope, global, raw_opt, &sink_name, true) else {
            return;
        };
        r.eff_opt
    } else {
        raw_opt
    };

    // 2. Hierarchy validation (BEFORE sanitizer validation and DOM mutation).
    let ctx_target = if is_positional {
        let Some(p) = prop_obj(scope, anchor, "parentNode") else {
            crate::webidl::dom::domcore_node::throw_dom_in_node_realm(
                scope,
                anchor,
                "Streaming positional HTML method requires a parent node.",
                "HierarchyRequestError",
            );
            return;
        };
        if !is_valid_positional_parent(scope, global, p) {
            crate::webidl::dom::domcore_node::throw_dom_in_node_realm(
                scope,
                anchor,
                "Streaming positional HTML method cannot modify children of this parent node.",
                "HierarchyRequestError",
            );
            return;
        }
        p
    } else {
        if matches!(mode, "append" | "prepend") && is_html_elem(scope, anchor, "html") {
            crate::webidl::dom::domcore_node::throw_dom_in_node_realm(
                scope,
                anchor,
                "HTML insertion method cannot modify children of <html> directly.",
                "HierarchyRequestError",
            );
            return;
        }
        anchor
    };

    // 3. Streaming into an HTML or SVG <script> throws NotSupportedError (BEFORE sanitizer validation).
    if is_html_or_svg_script(scope, ctx_target) {
        crate::webidl::dom::domcore_node::throw_dom_in_node_realm(
            scope,
            anchor,
            "Streaming HTML into a <script> element is not supported.",
            "NotSupportedError",
        );
        return;
    }

    // 4. Validate and snapshot sanitizer config BEFORE mutating DOM.
    let Ok(cfg) = read_san_cfg(scope, global, eff_opt, safe, name, iface) else {
        return;
    };
    let run_scripts = !safe
        && as_obj(eff_opt)
            .and_then(|o| get_prop(scope, o, "runScripts"))
            .is_some_and(|v| v.boolean_value(scope));

    // 5. Build stream state and perform initial DOM mutation (replace/replaceWith).
    let st = v8::Array::new(scope, 12);
    let empty_s = v8_str(scope, "");
    let empty_a = v8::Array::new(scope, 0);
    let mode_s = v8_str(scope, mode);
    let nv: Local<v8::Value> = v8::null(scope).into();
    let sb = v8::Boolean::new(scope, safe);
    let rsb = v8::Boolean::new(scope, run_scripts);
    let ctx_el = context_elem_for_target(scope, global, ctx_target);
    let init_doc = owner_doc_of(scope, global, ctx_el);
    st.set_index(scope, 0, empty_s.into());
    st.set_index(scope, 1, empty_a.into());
    st.set_index(scope, 2, mode_s.into());
    st.set_index(scope, 3, nv);
    st.set_index(scope, 4, nv);
    st.set_index(scope, 5, sb.into());
    st.set_index(scope, 6, cfg.map(Into::into).unwrap_or(nv));
    st.set_index(scope, 7, rsb.into());
    st.set_index(scope, 8, ctx_el.into());
    st.set_index(scope, 9, init_doc.map(Into::into).unwrap_or(nv));
    st.set_index(scope, 10, nv);
    st.set_index(scope, 11, nv);

    let target = if !is_positional && is_html_elem(scope, anchor, "template") {
        prop_obj(scope, anchor, "content").unwrap_or(anchor)
    } else {
        anchor
    };
    match mode {
        "replace" => {
            let _ = call_method(scope, target, "replaceChildren", &[]);
            st.set_index(scope, 3, target.into());
        }
        "append" => {
            st.set_index(scope, 3, target.into());
        }
        "prepend" => {
            st.set_index(scope, 3, target.into());
            let fc = get_prop(scope, target, "firstChild").unwrap_or(nv);
            st.set_index(scope, 4, fc);
        }
        _ => {
            st.set_index(scope, 3, ctx_target.into());
            let marker = if mode == "before" {
                anchor.into()
            } else {
                get_prop(scope, anchor, "nextSibling").unwrap_or(nv)
            };
            st.set_index(scope, 4, marker);
            if mode == "replaceWith" {
                let _ = call_method(scope, anchor, "remove", &[]);
            }
        }
    }
    let sink = v8::Object::new(scope);
    let wf = mk_fn(scope, cb_html_stream_write_ex, "write", 1, st.into());
    // Construct `WritableStream` with only `write` on `sink` so `streams_wt`'s
    // native synchronous write fast path stays active, then attach `close` and
    // `abort` onto `sink` (which `streams_wt` looks up via `prop_fn(sink, ...)`
    // when no cached handler was recorded at construction) for <style> finalization.
    set_prop(scope, sink, "write", wf.into());
    if let Some(ws_ctor) = prop_fn(scope, global, "WritableStream")
        && let Some(ws_obj) = ws_ctor.new_instance(scope, &[sink.into()])
    {
        let cf = mk_fn(scope, cb_html_stream_close_or_abort, "close", 0, st.into());
        set_prop(scope, sink, "close", cf.into());
        set_prop(scope, sink, "abort", cf.into());
        rv.set(ws_obj.into());
    }
});

webidl_cb!(fn cb_doc_parse_html(scope, args, mut rv) -> Option<()> {
    if args.length() < 1 {
        throw_type_error(
            scope,
            &format!(
                "Failed to execute 'parseHTML' on 'Document': 1 argument required, but only {} present.",
                args.length()
            ),
        );
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let opt = if args.length() > 1 {
        args.get(1)
    } else {
        v8::undefined(scope).into()
    };
    let cfg = read_san_cfg(scope, global, opt, true, "parseHTML", "Document").ok()??;
    let html_s = args.get(0).to_string(scope)?;
    let dp_ctor = prop_fn(scope, global, "DOMParser")?;
    let dp = dp_ctor.new_instance(scope, &[])?;
    let mime = v8_str(scope, "text/html");
    let doc = call_method(scope, dp, "parseFromString", &[html_s.into(), mime.into()]).and_then(as_obj)?;
    if let Some(dt) = prop_obj(scope, doc, "doctype") {
        let _ = call_method(scope, dt, "remove", &[]);
    }
    sanitize_children_norm(scope, doc, cfg, true);
    rv.set(doc.into());
});

fn tt_val_priv<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = v8_str(scope, "diting.tt.val");
    v8::Private::for_api(scope, Some(k))
}

fn tt_kind_priv<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = v8_str(scope, "diting.tt.kind");
    v8::Private::for_api(scope, Some(k))
}

pub(crate) fn read_tt_kind(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<i32> {
    let kpriv = tt_kind_priv(scope);
    let v = obj.get_private(scope, kpriv)?;
    if !v.is_int32() {
        return None;
    }
    v.int32_value(scope)
}

pub(crate) fn read_tt_val_v8_str<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
) -> Local<'s, v8::String> {
    let vpriv = tt_val_priv(scope);
    obj.get_private(scope, vpriv)
        .and_then(as_str)
        .unwrap_or_else(|| v8::String::empty(scope))
}

pub(crate) fn read_tt_val_string(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
) -> String {
    read_tt_val_v8_str(scope, obj).to_rust_string_lossy(scope)
}

pub(crate) fn make_trusted_value<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    kind: i32,
    val: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    let ctor_name = match kind {
        0 => "TrustedHTML",
        1 => "TrustedScript",
        _ => "TrustedScriptURL",
    };
    let oc = prop_obj(scope, global, "Object")?;
    let c_proto =
        prop_obj(scope, global, ctor_name).and_then(|c| get_prop(scope, c, "prototype"))?;
    let trusted = call_method(scope, oc, "create", &[c_proto]).and_then(as_obj)?;
    let vpriv = tt_val_priv(scope);
    let kpriv = tt_kind_priv(scope);
    let kv = v8::Integer::new(scope, kind);
    let _ = trusted.set_private(scope, vpriv, val);
    let _ = trusted.set_private(scope, kpriv, kv.into());
    Some(trusted)
}

webidl_cb!(fn cb_tt_to_string(scope, args, mut rv) {
    let d = args.data();
    if d.is_string() {
        rv.set(d);
        return;
    }
    let want_kind = d.int32_value(scope).unwrap_or(-1);
    let this = args.this();
    if read_tt_kind(scope, this) != Some(want_kind) {
        throw_type_error(scope, "Illegal invocation");
        return;
    }
    let vpriv = tt_val_priv(scope);
    let out = this
        .get_private(scope, vpriv)
        .filter(|v| !v.is_undefined())
        .unwrap_or_else(|| v8_str(scope, "").into());
    rv.set(out);
});

fn check_tt_factory(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
) -> bool {
    let ok = prop_obj(scope, global, "TrustedTypePolicyFactory")
        .is_some_and(|c| c.is_function() && is_instance_of_ctor(scope, this.into(), c));
    if !ok {
        throw_type_error(scope, "Illegal invocation");
    }
    ok
}

fn is_html_or_default_ns(scope: &mut v8::PinScope<'_, '_>, v: Local<'_, v8::Value>) -> bool {
    if v.is_undefined() || v.is_null() {
        return true;
    }
    let s = v.to_rust_string_lossy(scope);
    s.is_empty() || s == "http://www.w3.org/1999/xhtml"
}

webidl_cb!(fn cb_tt_create(scope, args, mut rv) -> Option<()> {
    let kind = args.data().int32_value(scope).unwrap_or(0);
    let global = scope.get_current_context().global(scope);
    let this = args.this();

    // Kinds 10..=18 dispatch `TrustedTypePolicyFactory.prototype` getters & methods
    // without adding new snapshot external_refs entries.
    if kind >= 10 {
        if !check_tt_factory(scope, global, this) {
            return None;
        }
        match kind {
            10 | 11 => {
                // emptyHTML (10) / emptyScript (11): cached singleton per realm.
                let slot_name = if kind == 10 {
                    "diting.tt.emptyHTML"
                } else {
                    "diting.tt.emptyScript"
                };
                let sk = v8_str(scope, slot_name);
                let priv_k = v8::Private::for_api(scope, Some(sk));
                if let Some(existing) = global.get_private(scope, priv_k).filter(|v| v.is_object())
                {
                    rv.set(existing);
                    return None;
                }
                let emp = v8_str(scope, "");
                if let Some(obj) = make_trusted_value(scope, global, kind - 10, emp.into()) {
                    let _ = global.set_private(scope, priv_k, obj.into());
                    rv.set(obj.into());
                }
                return None;
            }
            12 => {
                // defaultPolicy
                let sk = v8_str(scope, "diting.tt.defaultPolicy");
                let priv_k = v8::Private::for_api(scope, Some(sk));
                let out = this
                    .get_private(scope, priv_k)
                    .filter(|v| v.is_object())
                    .unwrap_or_else(|| v8::null(scope).into());
                rv.set(out);
                return None;
            }
            13..=15 => {
                // isHTML (13) / isScript (14) / isScriptURL (15): WebIDL requires 1 arg
                let mname = match kind {
                    13 => "isHTML",
                    14 => "isScript",
                    _ => "isScriptURL",
                };
                if args.length() < 1 {
                    throw_type_error(
                        scope,
                        &format!(
                            "Failed to execute '{mname}' on 'TrustedTypePolicyFactory': 1 argument required, but only 0 present."
                        ),
                    );
                    return None;
                }
                let want = kind - 13;
                let ok = as_obj(args.get(0))
                    .and_then(|o| read_tt_kind(scope, o))
                    .is_some_and(|k| k == want);
                rv.set_bool(ok);
                return None;
            }
            16 => {
                // getAttributeType(tagName, attribute, elementNs, attrNs)
                if args.length() < 2 {
                    throw_type_error(
                        scope,
                        "Failed to execute 'getAttributeType' on 'TrustedTypePolicyFactory': 2 arguments required.",
                    );
                    return None;
                }
                let elem_ns = if args.length() < 3 || args.get(2).is_null_or_undefined() {
                    None
                } else {
                    Some(args.get(2).to_rust_string_lossy(scope))
                };
                let attr_ns = if args.length() < 4 || args.get(3).is_null_or_undefined() {
                    None
                } else {
                    Some(args.get(3).to_rust_string_lossy(scope))
                };
                let tag = args.get(0).to_rust_string_lossy(scope).to_ascii_lowercase();
                let attr = args.get(1).to_rust_string_lossy(scope).to_ascii_lowercase();
                match crate::webidl::security::trusted_types::tt_attr_expected_kind(
                    &tag,
                    &attr,
                    elem_ns.as_deref(),
                    attr_ns.as_deref(),
                ) {
                    Some(k) => {
                        rv.set(v8_str(scope, crate::webidl::security::trusted_types::tt_type_name(k)).into())
                    }
                    None => rv.set_null(),
                }
                return None;
            }
            17 => {
                // getPropertyType(tagName, property, elementNs)
                if args.length() < 2 {
                    throw_type_error(
                        scope,
                        "Failed to execute 'getPropertyType' on 'TrustedTypePolicyFactory': 2 arguments required.",
                    );
                    return None;
                }
                let elem_ns = if args.length() < 3 || args.get(2).is_null_or_undefined() {
                    None
                } else {
                    Some(args.get(2).to_rust_string_lossy(scope))
                };
                let tag = args.get(0).to_rust_string_lossy(scope).to_ascii_lowercase();
                let prop = args.get(1).to_rust_string_lossy(scope);
                match crate::webidl::security::trusted_types::tt_prop_expected_kind(
                    &tag,
                    &prop,
                    elem_ns.as_deref(),
                ) {
                    Some(k) => {
                        rv.set(v8_str(scope, crate::webidl::security::trusted_types::tt_type_name(k)).into())
                    }
                    None => rv.set_null(),
                }
                return None;
            }
            18 => {
                // getTypeMapping(ns)
                let out = v8::Object::new(scope);
                if args.length() == 0 || is_html_or_default_ns(scope, args.get(0)) {
                    let star = v8::Object::new(scope);
                    let star_props = v8::Object::new(scope);
                    let th = v8_str(scope, "TrustedHTML");
                    set_prop(scope, star_props, "innerHTML", th.into());
                    set_prop(scope, star_props, "outerHTML", th.into());
                    set_prop(scope, star, "properties", star_props.into());
                    set_prop(scope, out, "*", star.into());
                }
                rv.set(out.into());
                return None;
            }
            _ => return None,
        }
    }

    let (method, slot_k) = match kind {
        0 => ("createHTML", "html"),
        1 => ("createScript", "script"),
        _ => ("createScriptURL", "url"),
    };
    let is_pol = prop_obj(scope, global, "TrustedTypePolicy")
        .is_some_and(|c| c.is_function() && is_instance_of_ctor(scope, this.into(), c));
    if !is_pol {
        throw_type_error(scope, "Illegal invocation");
        return None;
    }
    if args.length() < 1 {
        throw_type_error(
            scope,
            &format!(
                "Failed to execute '{method}' on 'TrustedTypePolicy': 1 argument required, but only 0 present."
            ),
        );
        return None;
    }
    let key_s = v8_str(scope, "diting.tt.policy");
    let sym = v8::Symbol::for_key(scope, key_s);
    let rec = this.get(scope, sym.into()).and_then(as_obj);
    let cb = rec.and_then(|r| get_prop(scope, r, slot_k)).and_then(as_fn);
    let Some(cb_fn) = cb else {
        let who = rec
            .and_then(|r| get_prop(scope, r, "name"))
            .filter(|v| v.boolean_value(scope))
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        throw_type_error(
            scope,
            &format!(
                "Failed to execute '{method}' on 'TrustedTypePolicy': Policy {who}'s TrustedTypePolicyOptions did not specify a '{method}' member."
            ),
        );
        return None;
    };
    let inp: Local<v8::Value> = if args.get(0).is_null_or_undefined() {
        v8_str(scope, "").into()
    } else {
        let s = args.get(0).to_string(scope)?;
        s.into()
    };
    let mut call_args: Vec<Local<v8::Value>> = Vec::with_capacity(args.length().max(1) as usize);
    call_args.push(inp);
    for i in 1..args.length() {
        call_args.push(args.get(i));
    }
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let raw_out = cb_fn.call(scope, undef, &call_args)?;
    let out: Local<v8::Value> = if raw_out.is_null_or_undefined() {
        v8_str(scope, "").into()
    } else if raw_out.is_string() {
        raw_out
    } else {
        throw_type_error(
            scope,
            &format!(
                "Failed to execute '{method}' on 'TrustedTypePolicy': Policy returned a non-string value."
            ),
        );
        return None;
    };
    rv_opt(&mut rv, make_trusted_value(scope, global, kind, out));
});

#[allow(clippy::too_many_arguments)]
fn def_method_if_missing(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    oc: Local<'_, v8::Object>,
    proto: Local<'_, v8::Object>,
    name: &str,
    len: i32,
    cb: RawCb,
    data: i32,
    force_override: bool,
) {
    let ks = v8_str(scope, name);
    if !force_override && proto.has_own_property(scope, ks.into()).unwrap_or(false) {
        return;
    }
    let dv: Local<v8::Value> = v8::Integer::new(scope, data).into();
    let f = mk_fn(scope, cb, name, len, dv);
    let _ = call_global(scope, global, "_markNative", &[f.into()]);
    let desc = v8::Object::new(scope);
    let tv = v8::Boolean::new(scope, true);
    set_prop(scope, desc, "value", f.into());
    set_prop(scope, desc, "writable", tv.into());
    set_prop(scope, desc, "enumerable", tv.into());
    set_prop(scope, desc, "configurable", tv.into());
    let _ = call_method(
        scope,
        oc,
        "defineProperty",
        &[proto.into(), ks.into(), desc.into()],
    );
}

pub fn install_html_insert(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let Some(oc) = prop_obj(scope, global, "Object") else {
        return;
    };

    fn proto_of<'s>(
        sc: &mut v8::PinScope<'s, '_>,
        global: Local<'_, v8::Object>,
        ctor: &str,
    ) -> Option<Local<'s, v8::Object>> {
        get_prop(sc, global, ctor)
            .filter(|v| v.is_function())
            .and_then(as_obj)
            .and_then(|c| get_prop(sc, c, "prototype"))
            .and_then(as_obj)
    }

    let el_p = proto_of(scope, global, "Element");
    let cd_p = proto_of(scope, global, "CharacterData");
    let sr_p = proto_of(scope, global, "ShadowRoot");

    for (idx, &(name, _, _)) in SYNC_ENTRIES.iter().enumerate() {
        let force = name == "setHTMLUnsafe";
        if let Some(p) = el_p {
            def_method_if_missing(
                scope,
                global,
                oc,
                p,
                name,
                1,
                cb_html_sync_insert,
                idx as i32,
                force,
            );
        }
        if let Some(p) = cd_p
            && (name.starts_with("before")
                || name.starts_with("after")
                || name.starts_with("replaceWith"))
        {
            def_method_if_missing(
                scope,
                global,
                oc,
                p,
                name,
                1,
                cb_html_sync_insert,
                (1 << 8) | (idx as i32),
                false,
            );
        }
        if let Some(p) = sr_p
            && (name.starts_with("set")
                || name.starts_with("append")
                || name.starts_with("prepend"))
        {
            def_method_if_missing(
                scope,
                global,
                oc,
                p,
                name,
                1,
                cb_html_sync_insert,
                (2 << 8) | (idx as i32),
                force,
            );
        }
    }

    if get_prop(scope, global, "WritableStream").is_some_and(|v| v.is_function()) {
        for (idx, &(name, _, _)) in STREAM_ENTRIES.iter().enumerate() {
            if let Some(p) = el_p {
                def_method_if_missing(
                    scope,
                    global,
                    oc,
                    p,
                    name,
                    0,
                    cb_html_stream_open,
                    idx as i32,
                    false,
                );
            }
            if let Some(p) = cd_p
                && (name.contains("Before") || name.contains("After") || name.contains("Replace"))
            {
                def_method_if_missing(
                    scope,
                    global,
                    oc,
                    p,
                    name,
                    0,
                    cb_html_stream_open,
                    idx as i32,
                    false,
                );
            }
            if let Some(p) = sr_p
                && name.contains("HTML")
                && !name.contains("Before")
                && !name.contains("After")
                && !name.contains("Replace")
            {
                def_method_if_missing(
                    scope,
                    global,
                    oc,
                    p,
                    name,
                    0,
                    cb_html_stream_open,
                    idx as i32,
                    false,
                );
            }
        }
        if let Some(p) = cd_p {
            for &name in CHARDATA_ORDER {
                let ks = v8_str(scope, name);
                if let Some(d) = call_method(
                    scope,
                    oc,
                    "getOwnPropertyDescriptor",
                    &[p.into(), ks.into()],
                )
                .and_then(as_obj)
                    && prop_bool(scope, d, "configurable")
                {
                    let _ = p.delete(scope, ks.into());
                    let _ = call_method(
                        scope,
                        oc,
                        "defineProperty",
                        &[p.into(), ks.into(), d.into()],
                    );
                }
            }
        }
    }

    if let Some(doc_c) = get_prop(scope, global, "Document")
        .filter(|v| v.is_function())
        .and_then(as_obj)
        && !get_prop(scope, doc_c, "parseHTML").is_some_and(|v| v.is_function())
    {
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        let f = mk_fn(scope, cb_doc_parse_html, "parseHTML", 1, undef);
        let _ = call_global(scope, global, "_markNative", &[f.into()]);
        let desc = v8::Object::new(scope);
        let tv = v8::Boolean::new(scope, true);
        set_prop(scope, desc, "value", f.into());
        set_prop(scope, desc, "writable", tv.into());
        set_prop(scope, desc, "enumerable", tv.into());
        set_prop(scope, desc, "configurable", tv.into());
        let ks = v8_str(scope, "parseHTML");
        let _ = call_method(
            scope,
            oc,
            "defineProperty",
            &[doc_c.into(), ks.into(), desc.into()],
        );
    }

    if let Some(pp) = proto_of(scope, global, "TrustedTypePolicy") {
        for (kind, method, ctor_name) in [
            (0i32, "createHTML", "TrustedHTML"),
            (1, "createScript", "TrustedScript"),
            (2, "createScriptURL", "TrustedScriptURL"),
        ] {
            if !get_prop(scope, global, ctor_name).is_some_and(|v| v.is_function()) {
                continue;
            }
            let ks = v8_str(scope, method);
            let Some(prev) = call_method(
                scope,
                oc,
                "getOwnPropertyDescriptor",
                &[pp.into(), ks.into()],
            )
            .and_then(as_obj) else {
                continue;
            };
            if !prop_bool(scope, prev, "configurable") {
                continue;
            }
            let dv: Local<v8::Value> = v8::Integer::new(scope, kind).into();
            let f = mk_fn(scope, cb_tt_create, method, 1, dv);
            let _ = call_global(scope, global, "_markNative", &[f.into()]);
            let desc = v8::Object::new(scope);
            let tv = v8::Boolean::new(scope, true);
            let ev = get_prop(scope, prev, "enumerable").unwrap_or_else(|| tv.into());
            set_prop(scope, desc, "value", f.into());
            set_prop(scope, desc, "writable", tv.into());
            set_prop(scope, desc, "enumerable", ev);
            set_prop(scope, desc, "configurable", tv.into());
            let _ = call_method(
                scope,
                oc,
                "defineProperty",
                &[pp.into(), ks.into(), desc.into()],
            );
        }
    }

    // Wire `TrustedHTML`/`TrustedScript`/`TrustedScriptURL` prototype `toString` & `toJSON`.
    for (kind, ctor_name) in [
        (0i32, "TrustedHTML"),
        (1, "TrustedScript"),
        (2, "TrustedScriptURL"),
    ] {
        let Some(tp) = proto_of(scope, global, ctor_name) else {
            continue;
        };
        for mname in ["toString", "toJSON"] {
            let ks = v8_str(scope, mname);
            let Some(prev) = call_method(
                scope,
                oc,
                "getOwnPropertyDescriptor",
                &[tp.into(), ks.into()],
            )
            .and_then(as_obj) else {
                continue;
            };
            if !prop_bool(scope, prev, "configurable") {
                continue;
            }
            let dv: Local<v8::Value> = v8::Integer::new(scope, kind).into();
            let f = mk_fn(scope, cb_tt_to_string, mname, 0, dv);
            let _ = call_global(scope, global, "_markNative", &[f.into()]);
            let desc = v8::Object::new(scope);
            let tv = v8::Boolean::new(scope, true);
            let ev = get_prop(scope, prev, "enumerable").unwrap_or_else(|| tv.into());
            set_prop(scope, desc, "value", f.into());
            set_prop(scope, desc, "writable", tv.into());
            set_prop(scope, desc, "enumerable", ev);
            set_prop(scope, desc, "configurable", tv.into());
            let _ = call_method(
                scope,
                oc,
                "defineProperty",
                &[tp.into(), ks.into(), desc.into()],
            );
        }
    }

    // Wire `TrustedTypePolicyFactory.prototype` getters (`emptyHTML`, `emptyScript`,
    // `defaultPolicy`) and methods (`isHTML`, `isScript`, `isScriptURL`,
    // `getAttributeType`, `getPropertyType`, `getTypeMapping`).
    if let Some(fp) = proto_of(scope, global, "TrustedTypePolicyFactory") {
        for (kind, name) in [
            (10i32, "emptyHTML"),
            (11, "emptyScript"),
            (12, "defaultPolicy"),
        ] {
            let ks = v8_str(scope, name);
            let Some(prev) = call_method(
                scope,
                oc,
                "getOwnPropertyDescriptor",
                &[fp.into(), ks.into()],
            )
            .and_then(as_obj) else {
                continue;
            };
            if !prop_bool(scope, prev, "configurable") {
                continue;
            }
            let dv: Local<v8::Value> = v8::Integer::new(scope, kind).into();
            let gname = format!("get {name}");
            let gf = mk_fn(scope, cb_tt_create, &gname, 0, dv);
            let _ = call_global(scope, global, "_markNative", &[gf.into()]);
            let desc = v8::Object::new(scope);
            let tv = v8::Boolean::new(scope, true);
            let ev = get_prop(scope, prev, "enumerable").unwrap_or_else(|| tv.into());
            set_prop(scope, desc, "get", gf.into());
            set_prop(scope, desc, "set", v8::undefined(scope).into());
            set_prop(scope, desc, "enumerable", ev);
            set_prop(scope, desc, "configurable", tv.into());
            let _ = call_method(
                scope,
                oc,
                "defineProperty",
                &[fp.into(), ks.into(), desc.into()],
            );
        }
        for (kind, name, arity) in [
            (13i32, "isHTML", 1),
            (14, "isScript", 1),
            (15, "isScriptURL", 1),
            (16, "getAttributeType", 2),
            (17, "getPropertyType", 2),
            (18, "getTypeMapping", 0),
        ] {
            let ks = v8_str(scope, name);
            let Some(prev) = call_method(
                scope,
                oc,
                "getOwnPropertyDescriptor",
                &[fp.into(), ks.into()],
            )
            .and_then(as_obj) else {
                continue;
            };
            if !prop_bool(scope, prev, "configurable") {
                continue;
            }
            let dv: Local<v8::Value> = v8::Integer::new(scope, kind).into();
            let f = mk_fn(scope, cb_tt_create, name, arity, dv);
            let _ = call_global(scope, global, "_markNative", &[f.into()]);
            let desc = v8::Object::new(scope);
            let tv = v8::Boolean::new(scope, true);
            let ev = get_prop(scope, prev, "enumerable").unwrap_or_else(|| tv.into());
            set_prop(scope, desc, "value", f.into());
            set_prop(scope, desc, "writable", tv.into());
            set_prop(scope, desc, "enumerable", ev);
            set_prop(scope, desc, "configurable", tv.into());
            let _ = call_method(
                scope,
                oc,
                "defineProperty",
                &[fp.into(), ks.into(), desc.into()],
            );
        }
    }
    crate::webidl::security::csp_report::install_csp_report(scope, global);
    crate::webidl::security::trusted_types_sinks::install_trusted_types_sinks(scope, global);
}
