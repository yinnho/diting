//! Prototype sink wrappers for W3C Trusted Types, `Function` family code-like
//! wrappers, `SharedWorker`, `javascript:` URLs, and HTML §2.6.9 nonce hiding.

#[path = "trusted_types_sinks_ext.rs"]
pub(crate) mod ext;

use super::trusted_types::{
    PRIV_SCRIPT_TAINTED, PRIV_SCRIPT_TEXT, PRIV_SVG_SCRIPT_HREF, check_element_attribute_tt,
    check_iframe_tt_sink, find_owner_iframe_csp, get_crypto_nonce_slot,
    get_trusted_type_compliant_string, get_trusted_type_compliant_string_ex, is_script_element,
    is_skip_attr_tt_check, priv_key, set_crypto_nonce_slot, tt_sink_flags, with_skip_attr_tt_check,
};
use crate::webidl::core::convert::throw_type_error;
use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_obj, as_str, idx_bool, idx_fn, idx_i32, idx_str_lossy, priv_key_bytes,
    prop_bool, prop_fn, prop_i32, prop_obj, prop_str, webidl_cb,
};
use crate::webidl::dom::domcore_node::nid_val;
use crate::webidl::fetch::blob_form::{get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::{
    RawCb, alloc_patch_slot, make_native_fn, read_patch_slot,
};
use crate::webidl::html::html_insert::{read_tt_kind, read_tt_val_v8_str};
use crate::webidl::worker::worker_core::call_method;
use v8::{Local, PropertyAttribute};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_tt_setter_wrap, cb_tt_el_inner_html_set, cb_tt_method_wrap, cb_tt_attr_setter_wrap,
    cb_tt_attr_node_wrap, cb_tt_svg_href_get_wrap, cb_tt_svg_baseval_wrap, cb_tt_js_url_wrap,
    cb_tt_fn_ctor_wrap, cb_tt_shared_worker_wrap, cb_nonce_get_wrap, cb_nonce_set_wrap,
    cb_clone_node_nonce_wrap, ext::EXT_REFS[0], ext::EXT_REFS[1], ext::EXT_REFS[2],
    ext::EXT_REFS[3], ext::EXT_REFS[4], ext::EXT_REFS[5], ext::EXT_REFS[6], ext::EXT_REFS[7],
    ext::EXT_REFS[8], ext::EXT_REFS[9], ext::EXT_REFS[10],
);

#[inline(never)]
fn tt_setter_wrap_slow(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    args: &v8::FunctionCallbackArguments<'_>,
) -> Option<()> {
    let cfg = read_patch_slot(scope, args.data()).and_then(as_arr)?;
    let orig = idx_fn(scope, cfg, 0)?;
    let this = args.this();
    if is_skip_attr_tt_check() {
        let _ = orig.call(scope, this.into(), &[args.get(0)]);
        return None;
    }
    let script_only = idx_bool(scope, cfg, 4);
    if script_only && !is_script_element(scope, this) {
        let _ = orig.call(scope, this.into(), &[args.get(0)]);
        return None;
    }
    let kind = idx_i32(scope, cfg, 1).unwrap_or(0);
    let save_script_text = idx_bool(scope, cfg, 5);

    let val_arg = args.get(0);
    let iframe_ctx = find_owner_iframe_csp(scope, global, this);
    let is_expected_tt = as_obj(val_arg).is_some_and(|o| read_tt_kind(scope, o) == Some(kind));
    if iframe_ctx.is_none() && !is_expected_tt && tt_sink_flags(scope, global) == 0 {
        if save_script_text || (kind == 0 && is_script_element(scope, this)) {
            let pk = priv_key(scope, PRIV_SCRIPT_TEXT);
            let _ = this.delete_private(scope, pk);
            let tpk = priv_key(scope, PRIV_SCRIPT_TAINTED);
            let tv = v8::Boolean::new(scope, true);
            let _ = this.set_private(scope, tpk, tv.into());
        }
        orig.call(scope, this.into(), &[val_arg])?;
        if kind == 0 && ext::is_doc_head(scope, global, this) {
            ext::scan_head_meta_csp(scope, global, this);
        }
        return None;
    }
    let sink = idx_str_lossy(scope, cfg, 2).unwrap_or_default();
    let legacy_null = idx_bool(scope, cfg, 3);
    let (compliant, _) = (if let Some((iframe_csp, doc, win)) = iframe_ctx {
        check_iframe_tt_sink(
            scope,
            global,
            iframe_csp,
            doc,
            win,
            kind,
            val_arg,
            &sink,
            legacy_null,
        )
    } else {
        get_trusted_type_compliant_string_ex(scope, global, kind, val_arg, &sink, legacy_null)
    })?;
    if save_script_text {
        let pk = priv_key(scope, PRIV_SCRIPT_TEXT);
        let _ = this.set_private(scope, pk, compliant.into());
        let tpk = priv_key(scope, PRIV_SCRIPT_TAINTED);
        let _ = this.delete_private(scope, tpk);
    } else if kind == 0 && is_script_element(scope, this) {
        let pk = priv_key(scope, PRIV_SCRIPT_TEXT);
        let _ = this.delete_private(scope, pk);
        let tpk = priv_key(scope, PRIV_SCRIPT_TAINTED);
        let tv = v8::Boolean::new(scope, true);
        let _ = this.set_private(scope, tpk, tv.into());
    }
    let ok =
        with_skip_attr_tt_check(|| orig.call(scope, this.into(), &[compliant.into()])).is_some();
    if !ok {
        return None;
    }
    if kind == 0 && ext::is_doc_head(scope, global, this) {
        ext::scan_head_meta_csp(scope, global, this);
    }
    Some(())
}

webidl_cb!(fn cb_tt_setter_wrap(scope, global, args) -> Option<()> {
    tt_setter_wrap_slow(scope, global, &args)?;
});

/// Zero-`CallbackScope`, zero-TLS fast no-op for `Element.prototype.innerHTML = ""`
/// when Trusted Types internal bypass (`is_skip_attr_tt_check`) is active and the
/// target element is already childless (plain non-script/head/style/textarea/template/select).
#[inline]
fn try_tt_el_inner_html_empty_noop_zero_tls(
    iso: &v8::Isolate,
    args: &v8::FunctionCallbackArguments<'_>,
) -> bool {
    if !is_skip_attr_tt_check() {
        return false;
    }
    let val_arg = args.get(0);
    let is_empty =
        val_arg.is_null() || Local::<v8::String>::try_from(val_arg).is_ok_and(|s| s.length() == 0);
    if !is_empty {
        return false;
    }
    // fast-path: non-packed / proxy / non-empty receivers fall back to `cb_tt_el_inner_html_set` slow.
    let Some((nid, brand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(args.this()) else {
        return false;
    };
    if nid < 0 || (brand & crate::dom_wrapper::DOM_BRAND_ELEMENT) == 0 {
        return false;
    }
    let tid = crate::dom_wrapper::dom_brand_tag_id(brand);
    if tid == 0
        || matches!(
            tid,
            crate::dom_wrapper::HTML_TAG_SCRIPT
                | crate::dom_wrapper::HTML_TAG_HEAD
                | crate::dom_wrapper::HTML_TAG_STYLE
                | crate::dom_wrapper::HTML_TAG_TEXTAREA
                | crate::dom_wrapper::HTML_TAG_TEMPLATE
                | crate::dom_wrapper::HTML_TAG_SELECT
        )
    {
        return false;
    }
    let Some(fp) = crate::dom_wrapper::fast_ptrs_from_iso(iso) else {
        return false;
    };
    let rp = fp.realm_state.get();
    if rp.is_null() {
        return false;
    }
    // SAFETY: `fp.alive && fp.active` guarantees `WebidlRealmState` is live.
    let st = unsafe { &*rp };
    let Ok(dom_g) = st.dom_tree.try_borrow() else {
        return false;
    };
    let Some(dom) = dom_g.as_ref() else {
        return false;
    };
    dom.read_view()
        .get(diting_dom::NodeId::new(nid as u32))
        .is_some_and(|n| n.first_child.is_none())
}

crate::webidl::core::v8_util::webidl_fast_cb!(
    /// Dedicated flattened fast setter for `Element.prototype.innerHTML`:
    /// skips patch-slot `cfg` array lookups, `"Element innerHTML"` heap String
    /// allocation, `is_script_element`, `orig.call` V8 trampoline bounce, and
    /// `is_doc_head` for ordinary packed non-`<script>`/non-`<head>` elements
    /// whenever Trusted Types & iframe CSP policies are inactive.
    fn cb_tt_el_inner_html_set(
        fast(iso, args) {
            try_tt_el_inner_html_empty_noop_zero_tls(iso, &args)
        }
        slow(scope, args) {
            let global = scope.get_current_context().global(scope);
            let this = args.this();
            let val_arg = args.get(0);
            let html_s_opt = if let Ok(s) = Local::<v8::String>::try_from(val_arg) {
                Some(s)
            } else if val_arg.is_null() {
                Some(v8::String::empty(scope))
            } else {
                None
            };
            if let Some(html_s) = html_s_opt
                && let Some((nid, brand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(this)
                    .or_else(|| crate::dom_wrapper::dom_node_nid_and_brand(scope, this))
                && nid >= 0
                && (brand & crate::dom_wrapper::DOM_BRAND_ELEMENT) != 0
            {
                let tid = crate::dom_wrapper::dom_brand_tag_id(brand);
                let non_script_non_head = if tid != 0 {
                    tid != crate::dom_wrapper::HTML_TAG_SCRIPT
                        && tid != crate::dom_wrapper::HTML_TAG_HEAD
                } else {
                    ext::tt_zero_tid_pair_clean(scope, Some(nid), None)
                };
                if non_script_non_head
                    && (is_skip_attr_tt_check()
                        || ext::is_tt_el_inner_html_unrestricted(scope, global, this, nid))
                {
                    if html_s.length() == 0
                        && tid != 0
                        && !matches!(
                            tid,
                            crate::dom_wrapper::HTML_TAG_STYLE
                                | crate::dom_wrapper::HTML_TAG_TEXTAREA
                                | crate::dom_wrapper::HTML_TAG_TEMPLATE
                                | crate::dom_wrapper::HTML_TAG_SELECT
                        )
                        && crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
                            h.0.read_view()
                                .get(diting_dom::NodeId::new(nid as u32))
                                .is_some_and(|n| n.first_child.is_none())
                        }) == Some(true)
                    {
                        return;
                    }
                    crate::webidl::dom::domcore_elem::el_inner_html_set_packed(
                        scope, global, this, nid, brand, html_s,
                    );
                    return;
                }
            }
            let _ = tt_setter_wrap_slow(scope, global, &args);
        }
    )
);

webidl_cb!(fn cb_tt_method_wrap(scope, global, args, mut rv) -> Option<()> {
    let cfg = read_patch_slot(scope, args.data()).and_then(as_arr)?;
    let orig = idx_fn(scope, cfg, 0)?;
    let arg_idx = idx_i32(scope, cfg, 1).unwrap_or(0);
    let kind = idx_i32(scope, cfg, 2).unwrap_or(0);
    let sink = idx_str_lossy(scope, cfg, 3).unwrap_or_default();

    let mut fwd: Vec<Local<v8::Value>> = (0..args.length()).map(|i| args.get(i)).collect();
    if is_skip_attr_tt_check() {
        rv_opt(&mut rv, orig.call(scope, args.this().into(), &fwd));
        return None;
    }
    if args.length() > arg_idx {
        let (compliant, _) = (if let Some((iframe_csp, doc, win)) =
            find_owner_iframe_csp(scope, global, args.this())
        {
            check_iframe_tt_sink(
                scope,
                global,
                iframe_csp,
                doc,
                win,
                kind,
                args.get(arg_idx),
                &sink,
                false,
            )
        } else {
            get_trusted_type_compliant_string(scope, global, kind, args.get(arg_idx), &sink)
        })?;
        fwd[arg_idx as usize] = compliant.into();
    }
    if let Some(res) = with_skip_attr_tt_check(|| orig.call(scope, args.this().into(), &fwd)) {
        if sink == "Element insertAdjacentHTML" && ext::is_doc_head(scope, global, args.this()) {
            ext::scan_head_meta_csp(scope, global, args.this());
        }
        rv.set(res);
    }
});

webidl_cb!(fn cb_tt_attr_setter_wrap(scope, global, args) -> Option<()> {
    let orig = read_patch_slot(scope, args.data()).and_then(as_fn)?;
    let this = args.this();
    // `Attr.prototype.value` is typed as WebIDL `DOMString` (not a Trusted Type
    // union), so Trusted Type objects stringify first and still consult the
    // default policy per W3C Trusted Types §4.1.1.
    let val_s = args.get(0).to_string(scope)?;
    let mut val: Local<v8::Value> = val_s.into();
    if let Some(owner) = prop_obj(scope, this, "ownerElement") {
        let attr_local = get_prop(scope, this, "localName")
            .or_else(|| get_prop(scope, this, "name"))
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let attr_ns = prop_str(scope, this, "namespaceURI");
        let checked = check_element_attribute_tt(scope, global, owner, &attr_local, attr_ns.as_deref(), val)?;
        val = checked.into();
    }
    with_skip_attr_tt_check(|| {
        let _ = orig.call(scope, this.into(), &[val]);
    });
});

webidl_cb!(fn cb_tt_attr_node_wrap(scope, global, args, mut rv) -> Option<()> {
    let cfg = read_patch_slot(scope, args.data()).and_then(as_arr)?;
    let orig = idx_fn(scope, cfg, 0)?;
    let is_nnm = idx_bool(scope, cfg, 1);
    let this = args.this();
    let owner_opt = if is_nnm {
        ext::lookup_nnm_owner(scope, global, this).or_else(|| {
            get_prop(scope, this, "_owner")
                .or_else(|| get_prop(scope, this, "_el"))
                .and_then(as_obj)
        })
    } else {
        Some(this)
    };
    if let (Some(owner), Ok(attr)) = (owner_opt, Local::<v8::Object>::try_from(args.get(0))) {
        let attr_local = get_prop(scope, attr, "localName")
            .or_else(|| get_prop(scope, attr, "name"))
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let attr_ns = prop_str(scope, attr, "namespaceURI");
        let cur_val = get_prop(scope, attr, "value").unwrap_or_else(|| v8_str(scope, "").into());
        let checked = check_element_attribute_tt(
            scope,
            global,
            owner,
            &attr_local,
            attr_ns.as_deref(),
            cur_val,
        )?;
        if checked.to_rust_string_lossy(scope) != cur_val.to_rust_string_lossy(scope) {
            with_skip_attr_tt_check(|| {
                set_prop(scope, attr, "value", checked.into());
            });
        }
    }
    let fwd: Vec<Local<v8::Value>> = (0..args.length()).map(|i| args.get(i)).collect();
    rv_opt(&mut rv, with_skip_attr_tt_check(|| orig.call(scope, this.into(), &fwd)));
});

webidl_cb!(fn cb_tt_svg_href_get_wrap(scope, args, mut rv) -> Option<()> {
    let orig = read_patch_slot(scope, args.data()).and_then(as_fn)?;
    let res = orig.call(scope, args.this().into(), &[])?;
    if let Some(anim_str) = as_obj(res) {
        let pk = priv_key(scope, PRIV_SVG_SCRIPT_HREF);
        let tv = v8::Boolean::new(scope, true);
        let _ = anim_str.set_private(scope, pk, tv.into());
    }
    rv.set(res);
});

webidl_cb!(fn cb_tt_svg_baseval_wrap(scope, global, args) -> Option<()> {
    let orig = read_patch_slot(scope, args.data()).and_then(as_fn)?;
    let this = args.this();
    let pk = priv_key(scope, PRIV_SVG_SCRIPT_HREF);
    let mut val = args.get(0);
    if this.has_private(scope, pk) == Some(true) {
        let (compliant, _) = get_trusted_type_compliant_string(scope, global, 2, val, "SVGScriptElement href")?;
        val = compliant.into();
    }
    with_skip_attr_tt_check(|| {
        let _ = orig.call(scope, this.into(), &[val]);
    });
});

webidl_cb!(fn cb_tt_js_url_wrap(scope, global, args, mut rv) -> Option<()> {
    let cfg = read_patch_slot(scope, args.data()).and_then(as_arr)?;
    let orig = idx_fn(scope, cfg, 0)?;
    let _sink = idx_str_lossy(scope, cfg, 1).unwrap_or_default();
    let is_iframe_src = idx_bool(scope, cfg, 2);
    let is_immediate_nav = idx_bool(scope, cfg, 3);

    let this = args.this();
    let arg0 = args.get(0);
    if let Some(s) = arg0.to_string(scope) {
        let raw = s.to_rust_string_lossy(scope);
        let trimmed = raw.trim_start_matches(|c: char| c <= '\u{0020}');
        let low = trimmed.to_ascii_lowercase();
        if low.starts_with("javascript:") && is_immediate_nav && !is_iframe_src {
            crate::webidl::perf::js_nav::schedule_js_url_nav_current(scope, global, trimmed);
            return None;
        } else if is_iframe_src
            && !trimmed.is_empty()
            && low != "about:blank"
            && low != "about:srcdoc"
            && !low.starts_with("javascript:")
            && !super::csp_report::is_same_doc_fragment_nav_pub(scope, global, this.into(), trimmed)
            && (prop_bool(scope, this, "isConnected")
                || prop_obj(scope, this, "ownerDocument")
                    .is_some_and(|d| prop_obj(scope, d, "_iframeEl").is_some()))
            && !{
                if let Some(od) = prop_obj(scope, this, "ownerDocument")
                    .filter(|d| prop_obj(scope, *d, "_iframeEl").is_some())
                {
                    super::csp_report::check_iframe_subresource_csp(
                        scope,
                        global,
                        od,
                        Some(this),
                        "frame",
                        trimmed,
                    )
                } else {
                    super::csp_report::check_element_csp(scope, global, "frame", trimmed, "")
                }
            }
        {
            let sk = v8_str(scope, "src");
            crate::webidl::dom::domcore_elem_attr::set_element_attr_native(
                scope,
                global,
                this,
                sk.into(),
                arg0,
            );
            let tv = v8::Boolean::new(scope, true);
            crate::webidl::html::htmlelem_core::def_own_hidden(
                scope,
                this,
                "_iframeBlocked",
                tv.into(),
            );
            return None;
        }
    }
    rv_opt(&mut rv, with_skip_attr_tt_check(|| orig.call(scope, this.into(), &[arg0])));
});

webidl_cb!(fn cb_tt_fn_ctor_wrap(scope, args, mut rv) {
    let Some(orig) = read_patch_slot(scope, args.data()).and_then(as_fn) else {
        return;
    };
    let argc = args.length();
    let mut all_trusted = true;
    let mut call_args: Vec<Local<v8::Value>> = Vec::with_capacity(argc as usize);
    for i in 0..argc {
        let a = args.get(i);
        let is_ts = as_obj(a).is_some_and(|o| read_tt_kind(scope, o) == Some(1));
        if is_ts
            && let Some(o) = as_obj(a) {
                call_args.push(read_tt_val_v8_str(scope, o).into());
                continue;
            }
        all_trusted = false;
        call_args.push(a);
    }
    let body_has_import = call_args
        .last()
        .and_then(|v| v.to_string(scope))
        .is_some_and(|s| s.to_rust_string_lossy(scope).contains("import"));
    let caller_opts = if body_has_import {
        crate::document::capture_active_script_options(scope)
            .filter(|o| !o.base_url.is_empty() || o.opaque_base)
    } else {
        None
    };
    let is_construct = args.is_construct_call();
    let new_target = is_construct.then(|| args.new_target());
    let this_v: Local<v8::Value> = args.this().into();
    let mut invoke = |s: &mut v8::PinScope<'_, '_>| {
        let out = if let Some(nt) = new_target {
            let global = s.get_current_context().global(s);
            let rk = v8_str(s, "Reflect");
            let ck = v8_str(s, "construct");
            if let Some(reflect) = global.get(s, rk.into()).and_then(as_obj) {
                if let Some(cf) = reflect.get(s, ck.into()).and_then(as_fn) {
                    let arr = v8::Array::new(s, call_args.len() as i32);
                    for (idx, v) in call_args.iter().enumerate() {
                        arr.set_index(s, idx as u32, *v);
                    }
                    cf.call(s, reflect.into(), &[orig.into(), arr.into(), nt])
                } else {
                    orig.new_instance(s, &call_args).map(Into::into)
                }
            } else {
                orig.new_instance(s, &call_args).map(Into::into)
            }
        } else {
            orig.call(s, this_v, &call_args)
        };
        // Avoid V8 `CompilationCacheEval` aliasing dynamic `Function` bodies
        // across scripts with distinct base URLs (crbug.com/990810,
        // `code-cache-base-url.html`): when the function contains `import` and
        // was constructed directly (not a subclass), recompile its V8-validated
        // source with an explicit `ScriptOrigin` carrying `caller_opts`.
        if let (Some(out_v), Some(opts)) = (out, caller_opts.as_ref()) {
            let is_plain_target = !is_construct
                || as_obj(out_v)
                    .and_then(|o| o.get_prototype(s))
                    .zip(get_prop(s, orig.into(), "prototype"))
                    .is_some_and(|(a, b)| a.strict_equals(b));
            if is_plain_target && out_v.is_function()
                && let Some(fn_src) = out_v.to_string(s).map(|v| v.to_rust_string_lossy(s)) {
                    let wrapped = format!("({fn_src})");
                    v8::tc_scope!(let tc, s);
                    if let (Some(code_v), Some(name_v)) = (
                        v8::String::new(tc, &wrapped),
                        v8::String::new(tc, &opts.base_url),
                    ) {
                        let opts_v8 = opts.to_v8(tc);
                        let origin = v8::ScriptOrigin::new(
                            tc,
                            name_v.into(),
                            0,
                            0,
                            true,
                            -1,
                            None,
                            false,
                            false,
                            false,
                            Some(opts_v8),
                        );
                        if let Some(sc) = v8::Script::compile(tc, code_v, Some(&origin))
                            && let Some(rebuilt) = sc.run(tc)
                                && !tc.has_caught() && rebuilt.is_function() {
                                    rv.set(rebuilt);
                                    return;
                                }
                    }
                    if tc.has_caught() {
                        diting_runtime::tc_reset_safe!(tc);
                    }
                }
        }
        rv_opt(&mut rv, out);
    };
    diting_runtime::vm::with_in_function_ctor(scope, |s| {
        if all_trusted {
            diting_runtime::vm::with_trusted_function_args(s, invoke);
        } else {
            invoke(s);
        }
    });
});

webidl_cb!(fn cb_tt_shared_worker_wrap(scope, global, args, mut rv) -> Option<()> {
    let orig = read_patch_slot(scope, args.data()).and_then(as_fn)?;
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Failed to construct 'SharedWorker': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return None;
    }
    if args.length() < 1 {
        throw_type_error(
            scope,
            "Failed to construct 'SharedWorker': 1 argument required, but only 0 present.",
        );
        return None;
    }
    let (url_s, _) = get_trusted_type_compliant_string(
        scope,
        global,
        2,
        args.get(0),
        "SharedWorker constructor",
    )?;
    let mut fwd: Vec<Local<v8::Value>> = Vec::with_capacity(args.length() as usize);
    fwd.push(url_s.into());
    for i in 1..args.length() {
        fwd.push(args.get(i));
    }
    rv_opt(&mut rv, orig.new_instance(scope, &fwd));
});

// ---- Nonce hiding wrappers (HTML §2.6.9) ----

webidl_cb!(fn cb_nonce_get_wrap(scope, args, mut rv) -> Option<()> {
    let this = args.this();
    let orig = read_patch_slot(scope, args.data()).and_then(as_fn)?;
    let orig_v = orig.call(scope, this.into(), &[])?;
    if let Some(slot_s) = get_crypto_nonce_slot(scope, this) {
        rv.set(slot_s.into());
        return None;
    }
    if orig_v.is_string() && !orig_v.to_rust_string_lossy(scope).is_empty() {
        set_crypto_nonce_slot(scope, this, orig_v);
        rv.set(orig_v);
        return None;
    }
    if let Some(nid_i) = nid_val(scope, this).int32_value(scope)
        && let Some(raw_s) = crate::dom_direct::with_dom_tree_ref(scope, |h| {
            h.hidden_nonce(nid_i)
                .filter(|s| !s.is_empty())
                .or_else(|| h.get_attribute(nid_i, "nonce").filter(|s| !s.is_empty()))
        })
        .flatten()
        {
            let raw: Local<v8::Value> = v8_str(scope, &raw_s).into();
            set_crypto_nonce_slot(scope, this, raw);
            rv.set(raw);
            return None;
        }
    rv.set(orig_v);
});

webidl_cb!(fn cb_nonce_set_wrap(scope, args) -> Option<()> {
    let this = args.this();
    let orig = read_patch_slot(scope, args.data()).and_then(as_fn)?;
    let val = args.get(0);
    orig.call(scope, this.into(), &[val])?;
    if let Some(s) = val.to_string(scope) {
        set_crypto_nonce_slot(scope, this, s.into());
    }
});

webidl_cb!(fn cb_clone_node_nonce_wrap(scope, args, mut rv) -> Option<()> {
    let this = args.this();
    let orig = read_patch_slot(scope, args.data()).and_then(as_fn)?;
    let nargs = args.length();
    let cloned = if nargs == 0 {
        orig.call(scope, this.into(), &[])
    } else if nargs == 1 {
        let a0 = args.get(0);
        orig.call(scope, this.into(), &[a0])
    } else {
        let fwd: Vec<Local<v8::Value>> = (0..nargs).map(|i| args.get(i)).collect();
        orig.call(scope, this.into(), &fwd)
    }?;
    // fast-path: non-Element packed nodes (Text/Comment/DocumentFragment/Document)
    // never carry `[[CryptographicNonce]]`; non-packed/proxy objects fall through below.
    if let Some((nid_i, brand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(this) {
        if (brand & crate::dom_wrapper::DOM_BRAND_ELEMENT) != 0
            && let Some(cloned_obj) = as_obj(cloned)
        {
            let pk = priv_key_bytes(scope, b"diting#crypto_nonce");
            if this.has_private(scope, pk) == Some(true)
                && let Some(n) = this.get_private(scope, pk).and_then(as_str)
            {
                let _ = cloned_obj.set_private(scope, pk, n.into());
            } else if nid_i >= 0
                && let Some(raw_s) = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
                    h.hidden_nonce(nid_i)
                        .filter(|s| !s.is_empty())
                        .or_else(|| h.get_attribute(nid_i, "nonce").filter(|s| !s.is_empty()))
                })
                .flatten()
            {
                let raw: Local<v8::Value> = v8_str(scope, &raw_s).into();
                let _ = cloned_obj.set_private(scope, pk, raw);
            }
        }
        rv.set(cloned);
        return None;
    }
    if let Some(cloned_obj) = as_obj(cloned) {
        if let Some(n) = get_crypto_nonce_slot(scope, this) {
            set_crypto_nonce_slot(scope, cloned_obj, n.into());
        } else if prop_i32(scope, this, "nodeType") == Some(1)
            && let Some(nid_i) = nid_val(scope, this).int32_value(scope)
            && let Some(raw_s) = crate::dom_direct::with_dom_tree_ref(scope, |h| {
                h.hidden_nonce(nid_i)
                    .filter(|s| !s.is_empty())
                    .or_else(|| h.get_attribute(nid_i, "nonce").filter(|s| !s.is_empty()))
            })
            .flatten()
        {
            let raw: Local<v8::Value> = v8_str(scope, &raw_s).into();
            set_crypto_nonce_slot(scope, cloned_obj, raw);
        }
    }
    rv.set(cloned);
});

// ---- Snapshot installation helpers ----

pub(crate) fn get_proto_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ctor_name: &str,
) -> Option<Local<'s, v8::Object>> {
    prop_obj(scope, global, ctor_name)
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)
}

#[allow(clippy::too_many_arguments)] // Shared descriptor wrapper takes V8 scope, target, prop metadata, callback, and optional Fast API CFunction
pub(crate) fn wrap_own_desc_fn<'s, 'i>(
    scope: &mut v8::PinScope<'s, 'i>,
    global: Local<'_, v8::Object>,
    obj: Local<'_, v8::Object>,
    prop_name: &str,
    field: &str,
    copy_fields: &[&str],
    label: &str,
    arity_override: Option<i32>,
    cb: RawCb,
    fast_cf: Option<&'static crate::webidl::finalize::finalize_window::SyncCFunction>,
    tag: Option<i32>,
    build_data: impl FnOnce(&mut v8::PinScope<'s, 'i>, Local<'s, v8::Function>) -> Local<'s, v8::Value>,
) {
    let Some(oc) = prop_obj(scope, global, "Object") else {
        return;
    };
    let pk = v8_str(scope, prop_name);
    let Some(desc) = call_method(
        scope,
        oc,
        "getOwnPropertyDescriptor",
        &[obj.into(), pk.into()],
    )
    .and_then(as_obj) else {
        return;
    };
    let Some(orig_fn) = prop_fn(scope, desc, field) else {
        return;
    };
    let arity =
        arity_override.unwrap_or_else(|| prop_i32(scope, orig_fn.into(), "length").unwrap_or(1));
    let data = build_data(scope, orig_fn);
    let slot = alloc_patch_slot(scope, global, data);
    let cb_data: Local<v8::Value> = match tag {
        Some(t) => {
            let slot_i = slot.int32_value(scope).unwrap_or(0);
            v8::Integer::new(scope, (t << 20) | (slot_i & 0xF_FFFF)).into()
        }
        None => slot,
    };
    let wrapped = if let Some(cf) = fast_cf {
        crate::webidl::finalize::finalize_window::make_native_fn_fast(
            scope,
            cb,
            cf.as_slice(),
            label,
            arity,
            Some(cb_data),
        )
    } else {
        make_native_fn(scope, cb, label, arity, Some(cb_data))
    };
    let Some(wrapped) = wrapped else {
        return;
    };
    let new_desc = v8::Object::new(scope);
    for &k in copy_fields {
        if let Some(v) = get_prop(scope, desc, k) {
            set_prop(scope, new_desc, k, v);
        }
    }
    set_prop(scope, new_desc, field, wrapped.into());
    let _ = call_method(
        scope,
        oc,
        "defineProperty",
        &[obj.into(), pk.into(), new_desc.into()],
    );
}

pub(crate) fn wrap_accessor_setter<'s, 'i>(
    scope: &mut v8::PinScope<'s, 'i>,
    global: Local<'_, v8::Object>,
    obj: Local<'_, v8::Object>,
    prop_name: &str,
    cb: RawCb,
    build_data: impl FnOnce(&mut v8::PinScope<'s, 'i>, Local<'s, v8::Function>) -> Local<'s, v8::Value>,
) {
    wrap_own_desc_fn(
        scope,
        global,
        obj,
        prop_name,
        "set",
        &["get", "enumerable", "configurable"],
        &format!("set {prop_name}"),
        Some(1),
        cb,
        None,
        None,
        build_data,
    );
}

pub(crate) fn wrap_accessor_getter(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    obj: Local<'_, v8::Object>,
    prop_name: &str,
    cb: RawCb,
) {
    wrap_own_desc_fn(
        scope,
        global,
        obj,
        prop_name,
        "get",
        &["set", "enumerable", "configurable"],
        &format!("get {prop_name}"),
        Some(0),
        cb,
        None,
        None,
        |_, orig| orig.into(),
    );
}

pub(crate) fn wrap_method<'s, 'i>(
    scope: &mut v8::PinScope<'s, 'i>,
    global: Local<'_, v8::Object>,
    obj: Local<'_, v8::Object>,
    method_name: &str,
    cb: RawCb,
    build_data: impl FnOnce(&mut v8::PinScope<'s, 'i>, Local<'s, v8::Function>) -> Local<'s, v8::Value>,
) {
    wrap_own_desc_fn(
        scope,
        global,
        obj,
        method_name,
        "value",
        &["writable", "enumerable", "configurable"],
        method_name,
        None,
        cb,
        None,
        None,
        build_data,
    );
}

fn wrap_js_url_cfg<'s>(
    s: &mut v8::PinScope<'s, '_>,
    orig: Local<'s, v8::Function>,
    sink: &str,
    is_iframe: bool,
    is_nav: bool,
) -> Local<'s, v8::Value> {
    let sink_v = v8_str(s, sink);
    let if_v = v8::Boolean::new(s, is_iframe);
    let nv = v8::Boolean::new(s, is_nav);
    let a = v8::Array::new(s, 4);
    a.set_index(s, 0, orig.into());
    a.set_index(s, 1, sink_v.into());
    a.set_index(s, 2, if_v.into());
    a.set_index(s, 3, nv.into());
    a.into()
}

pub(crate) fn wrap_function_ctor_family_in_context(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    use_patch_slots: bool,
) {
    use crate::webidl::core::v8_util::istr;
    let mut targets: Vec<(Option<&str>, Local<v8::Function>, Local<v8::Object>)> =
        Vec::with_capacity(4);
    let pk = istr(scope, b"prototype");
    let ck = istr(scope, b"constructor");
    if let Some(fctor) = prop_fn(scope, global, "Function")
        && let Some(fproto) = fctor.get(scope, pk.into()).and_then(as_obj)
    {
        targets.push((Some("Function"), fctor, fproto));
    }
    // Single tiny compile instead of 3 separate `v8::Script::compile` + `run`
    // round-trips on every new iframe child context.
    let expr = istr(scope, b"[async()=>{},function*(){},async function*(){}]");
    if let Some(script) = v8::Script::compile(scope, expr, None)
        && let Some(arr) = script.run(scope).and_then(as_arr)
    {
        for i in 0..arr.length() {
            let Some(fn_obj) = arr.get_index(scope, i).and_then(as_obj) else {
                continue;
            };
            let Some(proto) = fn_obj.get_prototype(scope).and_then(as_obj) else {
                continue;
            };
            let Some(ctor) = proto.get(scope, ck.into()).and_then(as_fn) else {
                continue;
            };
            targets.push((None, ctor, proto));
        }
    }

    let mut wrapped_function_ctor: Option<Local<v8::Object>> = None;
    for (global_key, orig_ctor, proto) in targets {
        let cname =
            prop_str(scope, orig_ctor.into(), "name").unwrap_or_else(|| "Function".to_string());
        let data: Local<v8::Value> = if use_patch_slots {
            alloc_patch_slot(scope, global, orig_ctor.into())
        } else {
            orig_ctor.into()
        };
        let name_v = v8_str(scope, &cname);
        let Some(wrapped) = v8::Function::builder_raw(cb_tt_fn_ctor_wrap)
            .data(data)
            .length(1)
            .build(scope)
        else {
            continue;
        };
        wrapped.set_name(name_v);
        let wobj: Local<v8::Object> = wrapped.into();
        if global_key.is_none()
            && let Some(wf) = wrapped_function_ctor
        {
            let _ = wobj.set_prototype(scope, wf.into());
        }
        let _ = wobj.define_own_property(
            scope,
            pk.into(),
            proto.into(),
            PropertyAttribute::READ_ONLY
                | PropertyAttribute::DONT_ENUM
                | PropertyAttribute::DONT_DELETE,
        );
        let c_attr = if global_key.is_some() {
            PropertyAttribute::DONT_ENUM
        } else {
            PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM
        };
        let _ = proto.define_own_property(scope, ck.into(), wobj.into(), c_attr);
        if let Some(gk) = global_key {
            let k = istr(scope, gk.as_bytes());
            let _ = global.define_own_property(
                scope,
                k.into(),
                wobj.into(),
                PropertyAttribute::DONT_ENUM,
            );
            if gk == "Function" {
                wrapped_function_ctor = Some(wobj);
            }
        }
    }
}

pub fn install_trusted_types_sinks(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    type TtSetterSpec<'a> = (&'a str, &'a str, i32, &'a str, bool, bool, bool, RawCb);
    ext::ensure_html_script_text_accessors(scope, global);
    let setter_specs: &[TtSetterSpec<'_>] = &[
        (
            "Element",
            "innerHTML",
            0,
            "Element innerHTML",
            true,
            false,
            false,
            cb_tt_el_inner_html_set,
        ),
        (
            "Element",
            "outerHTML",
            0,
            "Element outerHTML",
            true,
            false,
            false,
            cb_tt_setter_wrap,
        ),
        (
            "ShadowRoot",
            "innerHTML",
            0,
            "ShadowRoot innerHTML",
            true,
            false,
            false,
            cb_tt_setter_wrap,
        ),
        (
            "HTMLIFrameElement",
            "srcdoc",
            0,
            "HTMLIFrameElement srcdoc",
            false,
            false,
            false,
            cb_tt_setter_wrap,
        ),
        (
            "HTMLScriptElement",
            "src",
            2,
            "HTMLScriptElement src",
            false,
            false,
            false,
            cb_tt_setter_wrap,
        ),
        (
            "HTMLScriptElement",
            "text",
            1,
            "HTMLScriptElement text",
            false,
            false,
            true,
            cb_tt_setter_wrap,
        ),
        (
            "HTMLScriptElement",
            "textContent",
            1,
            "HTMLScriptElement textContent",
            true,
            false,
            true,
            cb_tt_setter_wrap,
        ),
        (
            "HTMLScriptElement",
            "innerText",
            1,
            "HTMLScriptElement innerText",
            true,
            false,
            true,
            cb_tt_setter_wrap,
        ),
    ];
    for &(iface, prop, kind, sink, legacy_null, script_only, save_text, cb) in setter_specs {
        if let Some(proto) = get_proto_obj(scope, global, iface) {
            wrap_accessor_setter(scope, global, proto, prop, cb, |s, orig| {
                let kv = v8::Integer::new(s, kind);
                let sv = v8_str(s, sink);
                let lnv = v8::Boolean::new(s, legacy_null);
                let sov = v8::Boolean::new(s, script_only);
                let stv = v8::Boolean::new(s, save_text);
                let a = v8::Array::new(s, 6);
                a.set_index(s, 0, orig.into());
                a.set_index(s, 1, kv.into());
                a.set_index(s, 2, sv.into());
                a.set_index(s, 3, lnv.into());
                a.set_index(s, 4, sov.into());
                a.set_index(s, 5, stv.into());
                a.into()
            });
        }
    }

    let method_specs: &[(&str, bool, &str, i32, i32, &str)] = &[
        (
            "Element",
            true,
            "insertAdjacentHTML",
            1,
            0,
            "Element insertAdjacentHTML",
        ),
        (
            "Element",
            true,
            "setHTMLUnsafe",
            0,
            0,
            "Element setHTMLUnsafe",
        ),
        (
            "ShadowRoot",
            true,
            "setHTMLUnsafe",
            0,
            0,
            "ShadowRoot setHTMLUnsafe",
        ),
        (
            "Document",
            false,
            "parseHTMLUnsafe",
            0,
            0,
            "Document parseHTMLUnsafe",
        ),
        (
            "DOMParser",
            true,
            "parseFromString",
            0,
            0,
            "DOMParser parseFromString",
        ),
        (
            "Range",
            true,
            "createContextualFragment",
            0,
            0,
            "Range createContextualFragment",
        ),
    ];
    for &(iface, on_proto, method, arg_idx, kind, sink) in method_specs {
        let target = if on_proto {
            get_proto_obj(scope, global, iface)
        } else {
            prop_obj(scope, global, iface)
        };
        if let Some(obj) = target {
            wrap_method(scope, global, obj, method, cb_tt_method_wrap, |s, orig| {
                let av = v8::Integer::new(s, arg_idx);
                let kv = v8::Integer::new(s, kind);
                let sv = v8_str(s, sink);
                let a = v8::Array::new(s, 4);
                a.set_index(s, 0, orig.into());
                a.set_index(s, 1, av.into());
                a.set_index(s, 2, kv.into());
                a.set_index(s, 3, sv.into());
                a.into()
            });
        }
    }

    if let Some(attr_p) = get_proto_obj(scope, global, "Attr") {
        for prop in ["value", "textContent", "nodeValue"] {
            wrap_accessor_setter(
                scope,
                global,
                attr_p,
                prop,
                cb_tt_attr_setter_wrap,
                |_, o| o.into(),
            );
        }
    }
    for (iface, methods, is_nnm) in [
        (
            "Element",
            &["setAttributeNode", "setAttributeNodeNS"][..],
            false,
        ),
        (
            "NamedNodeMap",
            &["setNamedItem", "setNamedItemNS"][..],
            true,
        ),
    ] {
        if let Some(p) = get_proto_obj(scope, global, iface) {
            for &m in methods {
                wrap_method(scope, global, p, m, cb_tt_attr_node_wrap, |s, orig| {
                    let bv = v8::Boolean::new(s, is_nnm);
                    let a = v8::Array::new(s, 2);
                    a.set_index(s, 0, orig.into());
                    a.set_index(s, 1, bv.into());
                    a.into()
                });
            }
        }
    }

    if let Some(svg_sp) = get_proto_obj(scope, global, "SVGScriptElement") {
        wrap_accessor_getter(scope, global, svg_sp, "href", cb_tt_svg_href_get_wrap);
    }
    if let Some(svg_as) = get_proto_obj(scope, global, "SVGAnimatedString") {
        wrap_accessor_setter(
            scope,
            global,
            svg_as,
            "baseVal",
            cb_tt_svg_baseval_wrap,
            |_, o| o.into(),
        );
    }

    if let Some(loc_p) = get_proto_obj(scope, global, "Location") {
        wrap_accessor_setter(
            scope,
            global,
            loc_p,
            "href",
            cb_tt_js_url_wrap,
            |s, orig| wrap_js_url_cfg(s, orig, "Location href", false, true),
        );
        for m in ["assign", "replace"] {
            wrap_method(scope, global, loc_p, m, cb_tt_js_url_wrap, |s, orig| {
                wrap_js_url_cfg(s, orig, &format!("Location {m}"), false, true)
            });
        }
    }
    if let Some(loc_obj) = prop_obj(scope, global, "location") {
        wrap_accessor_setter(
            scope,
            global,
            loc_obj,
            "href",
            cb_tt_js_url_wrap,
            |s, orig| wrap_js_url_cfg(s, orig, "Location href", false, true),
        );
    }
    if let Some(if_p) = get_proto_obj(scope, global, "HTMLIFrameElement") {
        wrap_accessor_setter(scope, global, if_p, "src", cb_tt_js_url_wrap, |s, orig| {
            wrap_js_url_cfg(s, orig, "HTMLIFrameElement src", true, false)
        });
    }
    if let Some(fr_p) = get_proto_obj(scope, global, "HTMLFrameElement") {
        wrap_accessor_setter(scope, global, fr_p, "src", cb_tt_js_url_wrap, |s, orig| {
            wrap_js_url_cfg(s, orig, "HTMLFrameElement src", true, false)
        });
    }

    if let Some(sw_ctor) = prop_fn(scope, global, "SharedWorker")
        && let Some(sw_proto) = prop_obj(scope, sw_ctor.into(), "prototype")
    {
        let slot = alloc_patch_slot(scope, global, sw_ctor.into());
        let name_v = v8_str(scope, "SharedWorker");
        let tmpl = v8::FunctionTemplate::builder_raw(cb_tt_shared_worker_wrap)
            .data(slot)
            .length(1)
            .build(scope);
        tmpl.set_class_name(name_v);
        if let Some(wrapped) = tmpl.get_function(scope) {
            wrapped.set_name(name_v);
            let wobj: Local<v8::Object> = wrapped.into();
            let pk = v8_str(scope, "prototype");
            let _ = wobj.define_own_property(
                scope,
                pk.into(),
                sw_proto.into(),
                PropertyAttribute::READ_ONLY
                    | PropertyAttribute::DONT_ENUM
                    | PropertyAttribute::DONT_DELETE,
            );
            let ck = v8_str(scope, "constructor");
            let _ = sw_proto.define_own_property(
                scope,
                ck.into(),
                wobj.into(),
                PropertyAttribute::DONT_ENUM,
            );
            let _ = global.define_own_property(
                scope,
                name_v.into(),
                wobj.into(),
                PropertyAttribute::DONT_ENUM,
            );
        }
    }

    wrap_function_ctor_family_in_context(scope, global, true);

    for iface in ["HTMLElement", "SVGElement", "MathMLElement"] {
        if let Some(proto) = get_proto_obj(scope, global, iface) {
            wrap_accessor_getter(scope, global, proto, "nonce", cb_nonce_get_wrap);
            wrap_accessor_setter(scope, global, proto, "nonce", cb_nonce_set_wrap, |_, o| {
                o.into()
            });
        }
    }
    if let Some(node_p) = get_proto_obj(scope, global, "Node") {
        wrap_method(
            scope,
            global,
            node_p,
            "cloneNode",
            cb_clone_node_nonce_wrap,
            |_, o| o.into(),
        );
    }
    ext::install_trusted_types_sinks_ext(scope, global);
    crate::webidl::worker::worklet::install_worklets(scope, global);
    crate::webidl::perf::js_nav::install_js_nav(scope, global);
}
