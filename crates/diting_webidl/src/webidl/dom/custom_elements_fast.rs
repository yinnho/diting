//! Fast-path Rust helpers for `custom_elements` (`upgrade`, foreign-doc
//! connect/upgrade, and pure-Rust subtree disconnect), split out to keep
//! `custom_elements.rs` and `custom_elements_core.rs` well under 1,500 lines.

use super::super::custom_elements_core::{
    ce_binds_active_fast, ce_extends_ever, ce_get_binding_with_state,
    ce_process_nid_fast_with_foreign, ce_set, cer_has_defs, fast_nid, fast_prop,
    fire_disconnected_nid, get_state, invoke_connected_cb_for_nid, invoke_connected_fn,
    upgrade_element_with_def,
};
use super::ce_registry_store::{self, CeCallbackLookup, CeDef};
use crate::webidl::core::convert::throw_type_error;
use crate::webidl::core::v8_util::{as_obj, priv_get_arr, prop_bool};
use crate::webidl::fetch::blob_form::call_global;
use std::rc::Rc;
use v8::Local;

/// Collect shadow-including preorder `NodeId`s rooted at `root` that are
/// custom-element candidates (either already upgraded & disconnected in
/// `core.ce_state`, or HTML elements with a hyphenated tag name or `is` attr).
/// Skips all plain HTML elements (`div`, `li`, `input`, `span`, etc.) so
/// callers never mint V8 wrappers for non-custom descendants.
pub(crate) fn ce_collect_candidate_nids_in_dom(
    dom: &diting_dom::DomTree,
    core: &crate::dom_core::DomCore,
    root: diting_dom::NodeId,
    include_root: bool,
    check_is_attr: bool,
    fresh_clone: bool,
) -> Vec<i32> {
    let view = dom.read_view();
    let has_shadow = view.has_shadow_roots();
    let ce_state = (!fresh_clone && core.has_ce.get()).then(|| core.ce_state.borrow());
    let mut out = Vec::new();
    let mut inline_stack = [root; 32];
    let mut inline_len = 1usize;
    let mut overflow: Vec<diting_dom::NodeId> = Vec::new();
    let mut steps = 0usize;
    loop {
        let id = if let Some(v) = overflow.pop() {
            v
        } else if inline_len > 0 {
            inline_len -= 1;
            inline_stack[inline_len]
        } else {
            break;
        };
        steps += 1;
        if steps > 100_000 {
            break;
        }
        let Some(node) = view.get(id) else {
            continue;
        };
        if (include_root || id != root)
            && let diting_dom::NodeData::Element { name, attrs, .. } = &node.data
        {
            let already_unconn = ce_state
                .as_ref()
                .and_then(|m| m.get(&id))
                .is_some_and(|st| st.upgraded && !st.connected);
            let is_cand = already_unconn
                || (name.ns == diting_dom::diting_html5ever::ns!(html)
                    && (name.local.as_bytes().contains(&b'-')
                        || (check_is_attr && attrs.iter().any(|a| a.name.local.as_str() == "is"))));
            if is_cand {
                out.push(id.raw() as i32);
            }
        }
        let mut child = node.last_child;
        while let Some(cid) = child {
            if cid == id {
                break;
            }
            if overflow.is_empty() && inline_len < inline_stack.len() {
                inline_stack[inline_len] = cid;
                inline_len += 1;
            } else {
                overflow.push(cid);
            }
            child = view.get(cid).and_then(|n| n.prev_sibling);
        }
        if has_shadow && let Some(sr) = view.shadow_root(id) {
            if overflow.is_empty() && inline_len < inline_stack.len() {
                inline_stack[inline_len] = sr;
                inline_len += 1;
            } else {
                overflow.push(sr);
            }
        }
    }
    out
}

/// Collect shadow-including preorder `NodeId`s rooted at `root` that currently
/// have `connected == true` in `core.ce_state`. Zero V8 allocations for trees
/// with no connected custom elements.
pub(crate) fn ce_collect_connected_nids_in_dom(
    dom: &diting_dom::DomTree,
    core: &crate::dom_core::DomCore,
    root: diting_dom::NodeId,
) -> Vec<i32> {
    if !core.has_ce.get() {
        return Vec::new();
    }
    let ce_state = core.ce_state.borrow();
    if ce_state.is_empty() {
        return Vec::new();
    }
    let view = dom.read_view();
    let has_shadow = view.has_shadow_roots();
    let mut out = Vec::new();
    let mut stack = Vec::with_capacity(16);
    stack.push(root);
    let mut steps = 0usize;
    while let Some(id) = stack.pop() {
        steps += 1;
        if steps > 100_000 {
            break;
        }
        if ce_state.get(&id).is_some_and(|st| st.connected) {
            out.push(id.raw() as i32);
        }
        let Some(node) = view.get(id) else {
            continue;
        };
        let mut child = node.last_child;
        while let Some(cid) = child {
            if cid == id {
                break;
            }
            stack.push(cid);
            child = view.get(cid).and_then(|n| n.prev_sibling);
        }
        if has_shadow && let Some(sr) = view.shadow_root(id) {
            stack.push(sr);
        }
    }
    out
}

/// Direct Rust custom-element upgrade loop for freshly cloned subtrees
/// (`Document.importNode`, `DocumentFragment.cloneNode`), bypassing
/// `call_global("__upgradeCustomElementsIn")`, JS `Map.get`, and V8 String allocs.
pub(crate) fn upgrade_ce_nids_direct(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    nids: &[i32],
    explicit_reg: Option<Local<'_, v8::Object>>,
    owner_doc_for_stamp: Option<Local<'_, v8::Value>>,
    known_fresh: bool,
) {
    if nids.is_empty() {
        return;
    }
    let st_opt = priv_get_arr(scope, global, b"diting#g:ceState");
    if let Some(ce_obj) = explicit_reg
        && !ce_binds_active_fast(scope)
    {
        let Some(rid) = ce_registry_store::ce_registry_id_existing(scope, ce_obj) else {
            return;
        };
        if !ce_registry_store::ce_registry_has_defs(scope, ce_obj) {
            return;
        }
        for &nid_i in nids {
            let Some(def) =
                ce_registry_store::ce_lookup_upgrade_def_for_nid(scope, rid, nid_i, known_fresh)
            else {
                continue;
            };
            let el_v = crate::webidl::dom::dom_wrap_sel::wrap_nid_fast(scope, global, nid_i);
            if let Some(el) = as_obj(el_v) {
                if let Some(od) = owner_doc_for_stamp {
                    crate::webidl::core::v8_util::owner_doc_set(scope, global, el.into(), od);
                }
                upgrade_element_with_def(
                    scope,
                    global,
                    st_opt,
                    -1,
                    ce_obj,
                    el,
                    nid_i,
                    rid,
                    &def,
                    known_fresh,
                );
            }
        }
        return;
    }
    let has_foreign = crate::webidl::dom::domcore_node::foreign_doc_state(scope, global)
        != Some(crate::webidl::dom::domcore_node::FOREIGN_DOC_NONE);
    for &nid_i in nids {
        if !ce_process_nid_fast_with_foreign(scope, global, st_opt, -1, nid_i, false, has_foreign) {
            return;
        }
    }
}

#[inline]
fn with_ce_core_and_tree<R>(
    scope: &v8::PinScope<'_, '_>,
    mut f: impl FnMut(&crate::dom_core::DomCore, &diting_dom::DomTree) -> R,
) -> Option<R> {
    crate::dom_wrapper::with_fast_dom_core_tree(scope, |c, dom, _| f(c, dom))
        .or_else(|| crate::dom_core::with_dom_core_and_tree(scope, |c, dom| f(c, dom)))
}

/// Direct pure-Rust shadow-including disconnect sweep rooted at `root_nid_i`,
/// bypassing `call_global("__disconnectCustomElementsIn")` and JS BFS.
/// Returns `true` when the fast `DomTree` sweep ran (`false` if realm unavailable).
pub(crate) fn disconnect_custom_elements_in_nid(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    root_nid_i: i32,
) -> bool {
    let Some(nids) = with_ce_core_and_tree(scope, |c, dom| {
        ce_collect_connected_nids_in_dom(dom, c, diting_dom::NodeId::new(root_nid_i as u32))
    }) else {
        return false;
    };
    for nid_i in nids {
        fire_disconnected_nid(scope, global, nid_i);
    }
    true
}

/// Fast `CustomElementRegistry.prototype.upgrade(root)` implementation:
/// validates `root` via `fast_nid` (skipping JS `nodeType` on native nodes),
/// skips already-upgraded nids before wrapping, and delegates directly to
/// `upgrade_ce_nids_direct` when no scoped registries are active.
pub(super) fn cer_upgrade_op(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    slot: i32,
    root_v: Local<'_, v8::Value>,
) {
    let Some(root) = as_obj(root_v) else {
        throw_type_error(
            scope,
            "Failed to execute 'upgrade' on 'CustomElementRegistry': parameter 1 is not of type 'Node'.",
        );
        return;
    };
    let root_nid_i = if let Some(nid) = fast_nid(scope, root) {
        nid
    } else if fast_prop(scope, root, b"nodeType").is_some_and(|v| v.is_number()) {
        return;
    } else {
        throw_type_error(
            scope,
            "Failed to execute 'upgrade' on 'CustomElementRegistry': parameter 1 is not of type 'Node'.",
        );
        return;
    };
    if !cer_has_defs(scope, this) {
        return;
    }
    let check_is = ce_extends_ever(scope, global);
    let nids = with_ce_core_and_tree(scope, |c, dom| {
        ce_collect_candidate_nids_in_dom(
            dom,
            c,
            diting_dom::NodeId::new(root_nid_i as u32),
            true,
            check_is,
            true,
        )
    })
    .unwrap_or_default();
    if nids.is_empty() {
        return;
    }
    let st_opt = get_state(scope, slot);
    if !ce_binds_active_fast(scope) {
        let root_reg = ce_get_binding_with_state(scope, global, st_opt, slot, root_v);
        if root_reg.strict_equals(this.into()) {
            upgrade_ce_nids_direct(scope, global, &nids, Some(this), None, false);
        }
        return;
    }
    let Some(rid) = ce_registry_store::ce_registry_id_existing(scope, this) else {
        return;
    };
    for nid_i in nids {
        let Some(def) = ce_registry_store::ce_lookup_upgrade_def_for_nid(scope, rid, nid_i, false)
        else {
            continue;
        };
        let el_v = crate::webidl::dom::dom_wrap_sel::wrap_nid_fast(scope, global, nid_i);
        let Some(el) = as_obj(el_v) else {
            continue;
        };
        if ce_get_binding_with_state(scope, global, st_opt, slot, el_v).strict_equals(this.into()) {
            upgrade_element_with_def(
                scope, global, st_opt, slot, this, el, nid_i, rid, &def, false,
            );
        }
    }
}

/// Direct Rust upgrade/connect walk for subtrees just inserted into a live
/// foreign (iframe) document whose `_customElementRegistry` is `cer_obj`.
/// Eliminates `call_global("__upgradeCustomElementsIn")`, JS `Map.get`,
/// `LookupIterator` on `connectedCallback`, and per-element JS `isConnected`.
pub(crate) fn upgrade_or_connect_foreign_ce_subtree(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    root: Local<'_, v8::Object>,
    cer_obj: Local<'_, v8::Object>,
) {
    let Some(root_nid_i) = fast_nid(scope, root) else {
        let bt = v8::Boolean::new(scope, true);
        let _ = call_global(
            scope,
            global,
            "__upgradeCustomElementsIn",
            &[root.into(), bt.into()],
        );
        return;
    };
    let check_is = ce_extends_ever(scope, global);
    let Some(nids) = with_ce_core_and_tree(scope, |c, dom| {
        ce_collect_candidate_nids_in_dom(
            dom,
            c,
            diting_dom::NodeId::new(root_nid_i as u32),
            true,
            check_is,
            false,
        )
    }) else {
        return;
    };
    if nids.is_empty() {
        return;
    }
    let st_opt = priv_get_arr(scope, global, b"diting#g:ceState");
    let no_binds = !ce_binds_active_fast(scope);
    let rid_opt = (no_binds && cer_has_defs(scope, cer_obj))
        .then(|| ce_registry_store::ce_registry_id_existing(scope, cer_obj))
        .flatten();
    enum Action {
        Done,
        FireConnected,
        CheckConnThenFire,
        Upgrade(u32, Rc<CeDef>),
        Fallback,
    }
    let mut any_cb_fired = false;
    for nid_i in nids {
        let action = crate::dom_wrapper::with_fast_realm(scope, |st| {
            let core = st.dom_core.borrow();
            let dom_g = st.dom_tree.borrow();
            let dom = dom_g.as_ref()?;
            let (up, conn, _) = core.ce_query(nid_i);
            if up {
                if conn {
                    return Some(Action::Done);
                }
                if !any_cb_fired {
                    core.ce_mark(dom, nid_i, true, true, None);
                    return Some(Action::FireConnected);
                }
                return Some(Action::CheckConnThenFire);
            }
            if !no_binds {
                return Some(Action::Fallback);
            }
            let Some(rid) = rid_opt else {
                return Some(Action::Done);
            };
            let store = st.ce_registries.borrow();
            let Some(reg) = store.registries.get(&rid) else {
                return Some(Action::Done);
            };
            let def_opt = dom
                .with_node(diting_dom::NodeId::new(nid_i as u32), |n| {
                    if let diting_dom::NodeData::Element { name, .. } = &n.data
                        && name.ns == diting_dom::diting_html5ever::ns!(html)
                    {
                        reg.by_name.get(name.local.as_str()).cloned()
                    } else {
                        None
                    }
                })
                .flatten();
            Some(match def_opt {
                Some(def) => Action::Upgrade(rid, def),
                None => Action::Done,
            })
        })
        .flatten();
        match action {
            Some(Action::Done) => {}
            Some(Action::FireConnected) => {
                match ce_registry_store::ce_lookup_connected_cb(scope, nid_i, None) {
                    CeCallbackLookup::Defined(None) => {}
                    CeCallbackLookup::Defined(Some(cb)) => {
                        any_cb_fired = true;
                        if let Some(el) = crate::dom_wrapper::wrapper_get_fast(scope, nid_i)
                            .or_else(|| {
                                as_obj(crate::webidl::dom::dom_wrap_sel::wrap_nid_fast(
                                    scope, global, nid_i,
                                ))
                            })
                            && !invoke_connected_fn(scope, el, cb)
                        {
                            return;
                        }
                    }
                    CeCallbackLookup::UnknownDef => {
                        any_cb_fired = true;
                        if let Some(el) = crate::dom_wrapper::wrapper_get_fast(scope, nid_i)
                            .or_else(|| {
                                as_obj(crate::webidl::dom::dom_wrap_sel::wrap_nid_fast(
                                    scope, global, nid_i,
                                ))
                            })
                            && !invoke_connected_cb_for_nid(scope, nid_i, el)
                        {
                            return;
                        }
                    }
                }
            }
            Some(Action::CheckConnThenFire) => {
                if let Some(el) = crate::dom_wrapper::wrapper_get_fast(scope, nid_i).or_else(|| {
                    as_obj(crate::webidl::dom::dom_wrap_sel::wrap_nid_fast(
                        scope, global, nid_i,
                    ))
                }) && prop_bool(scope, el, "isConnected")
                {
                    any_cb_fired = true;
                    ce_set(scope, global, i64::from(nid_i), true, true, None);
                    if !invoke_connected_cb_for_nid(scope, nid_i, el) {
                        return;
                    }
                }
            }
            Some(Action::Upgrade(rid, def)) => {
                if let Some(el) = crate::dom_wrapper::wrapper_get_fast(scope, nid_i).or_else(|| {
                    as_obj(crate::webidl::dom::dom_wrap_sel::wrap_nid_fast(
                        scope, global, nid_i,
                    ))
                }) {
                    any_cb_fired = true;
                    upgrade_element_with_def(
                        scope, global, st_opt, -1, cer_obj, el, nid_i, rid, &def, false,
                    );
                }
            }
            Some(Action::Fallback) | None => {
                any_cb_fired = true;
                if !ce_process_nid_fast_with_foreign(scope, global, st_opt, -1, nid_i, false, true)
                {
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod wave14a_e2e_tests {
    use crate::layout_host::{
        DomFallbackBoxGeom, DomFontCssRule, DomInnerTextStyle, DomIoStyleProps, DomSyncedFontFace,
        LayoutStyleHost, RegisteredPropReply, WritePlacement,
    };
    use diting_dom::DomTree;
    use diting_runtime::vm::Vm;
    use std::rc::Rc;

    struct NoopLayoutHost;
    impl LayoutStyleHost for NoopLayoutHost {
        fn scroll_pos(&self, _: i32, _: bool) -> (f64, f64) {
            (0.0, 0.0)
        }
        fn set_scroll_axis(&self, _: i32, _: bool, _: bool, _: f64) -> bool {
            false
        }
        fn has_layout_observers(&self) -> bool {
            false
        }
        fn invalidate_layout(&self, _: bool) {}
        fn invalidate_attr_layout(&self, _: i32, _: &str, _: Option<&str>, _: Option<&str>) {}
        fn csp_meta(&self, _: Option<&str>) -> bool {
            false
        }
        fn set_viewport(&self, _: f32, _: f32) {}
        fn set_media_env(&self, _: Vec<(String, String)>, _: bool) {}
        fn document_base_url(&self) -> String {
            "https://example.test/".to_string()
        }
        fn document_write(&self, _: Option<&str>) -> Vec<WritePlacement> {
            Vec::new()
        }
        fn computed_style_prop(&self, _: i32, _: &str) -> String {
            String::new()
        }
        fn computed_style_entries(&self, _: i32, _: &str) -> Option<Vec<(String, String)>> {
            None
        }
        fn io_style_props(&self, _: i32) -> Option<DomIoStyleProps> {
            None
        }
        fn dom_custom_prop_for(&self, _: i32, _: &str, _: &str) -> String {
            String::new()
        }
        fn dom_custom_props_all_for(&self, _: i32, _: &str) -> Vec<(String, String)> {
            Vec::new()
        }
        fn registered_prop_query(&self, _: Option<&str>) -> RegisteredPropReply {
            RegisteredPropReply::Entries(Vec::new())
        }
        fn css_zoom(&self, _: i32) -> f64 {
            1.0
        }
        fn anim_candidate_selectors(&self) -> Option<(String, String)> {
            None
        }
        fn add_css_transition(&self, _: i32, _: &str, _: &str, _: &str, _: f64, _: f64, _: &str) {}
        fn layout_rect(&self, _: i32, _: Option<(f32, f32, bool)>) -> Option<[f64; 4]> {
            None
        }
        fn local_geom(&self, _: i32, _: Option<(f32, f32, bool)>) -> Option<[f64; 10]> {
            None
        }
        fn iframe_host_geom(&self, _: i32, _: &str) -> Option<[f64; 15]> {
            None
        }
        fn client_offset_geom(&self, _: i32, _: &str) -> Option<[f64; 6]> {
            None
        }
        fn viewport_bars(&self, _: i32, _: &str) -> Option<[f64; 6]> {
            None
        }
        fn scroll_extent(&self, _: i32, _: &str) -> Option<[f64; 2]> {
            None
        }
        fn implicit_root_viewport(&self) -> Option<(f64, f64)> {
            Some((1280.0, 720.0))
        }
        fn fallback_box_geom(&self, _: i32, _: bool) -> DomFallbackBoxGeom {
            DomFallbackBoxGeom::default()
        }
        fn is_viewport_fixed(&self, _: i32) -> bool {
            false
        }
        fn is_scroll_container(&self, _: i32, _: &str) -> bool {
            false
        }
        fn scrollbar_hit(&self, _: i32, _: f32, _: f32, _: &str) -> Option<(u8, f64)> {
            None
        }
        fn text_elem_rects(&self, _: bool, _: i32, _: u32, _: u32) -> Option<Vec<[f64; 4]>> {
            None
        }
        fn paint_order(&self) -> Vec<i32> {
            Vec::new()
        }
        fn event_offset(&self, _: i32, _: f32, _: f32) -> Option<[f64; 2]> {
            None
        }
        fn observer_geom_stamp(&self) -> String {
            "0".to_string()
        }
        fn inner_text(&self, _: i32) -> Option<String> {
            None
        }
        fn inner_text_style(&self, _: i32) -> Option<DomInnerTextStyle> {
            None
        }
        fn font_validate(&self, _: u64, _: &str) -> bool {
            false
        }
        fn font_sync(&self, _: u32, _: Vec<DomSyncedFontFace>) {}
        fn font_css_rules(&self, _: u32, _: &str) -> Vec<DomFontCssRule> {
            Vec::new()
        }
    }

    fn boot_full_dom_vm() -> Vm {
        let mut vm = Vm::new();
        let dom = DomTree::new();
        let html = dom
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("html"), false);
        let head = dom
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("head"), false);
        let body = dom
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("body"), false);
        dom.append_child(dom.document(), html);
        dom.append_child(html, head);
        dom.append_child(html, body);
        crate::set_dom_tree(&mut vm, Some(dom));
        crate::set_dom_core(&mut vm, Rc::new(crate::DomCore::new()));
        crate::set_layout_host(&mut vm, Rc::new(NoopLayoutHost));
        vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            crate::native::event::install(scope, g);
            crate::native::event_target::install(scope, g);
            crate::webidl::install_core_bootstrap(scope, g);
            crate::webidl::install_dom_core(scope, g);
            crate::webidl::install_html_core(scope, g);
            crate::webidl::install_streams_and_async(scope, g);
            crate::webidl::install_cssom_and_elements(scope, g);
            crate::webidl::install_fetch_and_forms_early(scope, g);
            crate::webidl::install_persona_and_timers(scope, g);
            crate::webidl::install_canvas_and_media_early(scope, g);
            crate::webidl::install_workers_iframes_storage(scope, g);
            crate::webidl::install_dom_html_apis(scope, g);
            crate::webidl::install_crypto_net_perf(scope, g);
            crate::webidl::apply_surface_stage(scope, g);
            crate::webidl::apply_interface_sweep_stage(scope, g);
            crate::webidl::install_cssom_svg_gaps(scope, g);
            crate::webidl::install_tail_and_security(scope, g);
            crate::webidl::apply_prototype_ladders_and_mixins(scope, g);
            crate::webidl::apply_final_chrome_shape(scope, g);
            crate::webidl::run_diting_init(scope, g, true);
        });
        vm
    }

    #[test]
    fn wave14a_end_to_end_iframe_prune_ce_tt_inserts_and_dialog_focus() {
        let mut vm = boot_full_dom_vm();
        let res = vm
            .eval_string(
                r#"
                (() => {
                    // --- Target 1: iframe frame-pruning across disjoint, nested, shadow, and direct remove ---
                    const runner = document.createElement('iframe');
                    document.body.appendChild(runner);
                    if (window.frames.length !== 1) {
                        throw new Error('expected 1 frame after runner append, got ' + window.frames.length);
                    }
                    const bigBox = document.createElement('div');
                    for (let i = 0; i < 45; i++) bigBox.appendChild(document.createElement('span'));
                    document.body.appendChild(bigBox);
                    document.body.removeChild(bigBox);
                    if (window.frames.length !== 1) {
                        throw new Error('disjoint big subtree removal pruned runner frame');
                    }

                    const wrap = document.createElement('div');
                    const nested = document.createElement('iframe');
                    wrap.appendChild(nested);
                    document.body.appendChild(wrap);
                    const shHost = document.createElement('div');
                    const sr = shHost.attachShadow({ mode: 'open' });
                    const shFrame = document.createElement('iframe');
                    sr.appendChild(shFrame);
                    document.body.appendChild(shHost);
                    if (window.frames.length !== 3) {
                        throw new Error('expected 3 frames, got ' + window.frames.length);
                    }
                    document.body.removeChild(wrap);
                    if (window.frames.length !== 2) {
                        throw new Error('nested iframe not pruned on ancestor remove: ' + window.frames.length);
                    }
                    document.body.removeChild(shHost);
                    if (window.frames.length !== 1) {
                        throw new Error('shadow iframe not pruned on host remove: ' + window.frames.length);
                    }

                    // --- Target 2 & 3: iframe CE attr/connect/disconnect/upgrade + TT fast inserts under focus ---
                    const iwin = runner.contentWindow;
                    const idoc = runner.contentDocument;
                    const log = [];
                    class XCard extends iwin.HTMLElement {
                        static get observedAttributes() { return ['label', 'count']; }
                        constructor() {
                            super();
                            this.attachShadow({ mode: 'open' });
                        }
                        connectedCallback() { log.push('conn:' + this.getAttribute('label')); }
                        disconnectedCallback() { log.push('disconn:' + this.getAttribute('label')); }
                        attributeChangedCallback(name, o, n) { log.push('attr:' + name + ':' + o + '->' + n); }
                    }
                    iwin.customElements.define('x-card', XCard);
                    if (iwin.customElements.get('x-card') !== XCard) {
                        throw new Error('customElements.get failed');
                    }

                    // Focus an input inside the iframe so `diting#g:focused` is active during mutations.
                    const inp = idoc.createElement('input');
                    idoc.body.appendChild(inp);
                    inp.focus();
                    if (idoc.activeElement !== inp) {
                        throw new Error('iframe input focus failed');
                    }

                    const card = idoc.createElement('x-card');
                    card.setAttribute('label', 'one');
                    card.setAttribute('data-unobserved', 'skip');
                    card.setAttribute('label', 'two');
                    // Plain element setAttribute in a CE-active realm still works and preserves class/id.
                    const plain = idoc.createElement('div');
                    plain.setAttribute('class', 'item');
                    plain.setAttribute('class', 'item');
                    if (plain.getAttribute('class') !== 'item') throw new Error('plain attr failed');

                    // Append CE into iframe body (CeOnly fast path -> upgrade_or_connect_foreign_ce_subtree).
                    idoc.body.appendChild(card);
                    // Append <link> into shadow root (HTML_TAG_LINK inline fast path).
                    const lk = idoc.createElement('link');
                    lk.setAttribute('rel', 'stylesheet');
                    card.shadowRoot.appendChild(lk);
                    if (card.shadowRoot.firstChild !== lk) throw new Error('shadow link append failed');

                    // Form & Select proxy appendChild / insertBefore / innerHTML / textContent.
                    const form = idoc.createElement('form');
                    const sel = idoc.createElement('select');
                    const opt1 = idoc.createElement('option');
                    const opt2 = idoc.createElement('option');
                    opt1.textContent = 'A';
                    opt2.textContent = 'B';
                    sel.appendChild(opt2);
                    sel.insertBefore(opt1, opt2);
                    form.appendChild(sel);
                    idoc.body.appendChild(form);
                    if (sel.children.length !== 2 || sel.firstChild !== opt1) {
                        throw new Error('select proxy insertBefore failed');
                    }

                    // Multi-arg append (>64 args) + prepend + bulk fragment append while input is focused.
                    const list = idoc.createElement('ul');
                    idoc.body.appendChild(list);
                    const batch = [];
                    for (let i = 0; i < 80; i++) {
                        const li = idoc.createElement('li');
                        li.textContent = String(i);
                        batch.push(li);
                    }
                    list.append(...batch);
                    const headLi = idoc.createElement('li');
                    headLi.textContent = 'first';
                    list.prepend(headLi);
                    const frag = idoc.createDocumentFragment();
                    for (let i = 0; i < 5; i++) frag.appendChild(idoc.createElement('li'));
                    list.appendChild(frag);
                    if (list.children.length !== 86 || list.firstChild !== headLi) {
                        throw new Error('multi-arg append/prepend/frag count wrong: ' + list.children.length);
                    }
                    // Removing a non-focused child preserves focus on `inp`.
                    list.removeChild(headLi);
                    if (idoc.activeElement !== inp) {
                        throw new Error('removing unrelated child unexpectedly cleared focus');
                    }

                    // Remove CE -> fires disconnectedCallback via direct payload.ce loop.
                    idoc.body.removeChild(card);

                    // `customElements.upgrade` on detached fragment with un-upgraded CE.
                    const upHost = idoc.createElement('div');
                    upHost.innerHTML = '<x-card label="u1"></x-card>';
                    // Note: innerHTML inside iframe parses without upgrading until upgrade() or connect;
                    // calling upgrade() twice must only upgrade once.
                    const beforeLogLen = log.length;
                    iwin.customElements.upgrade(upHost);
                    iwin.customElements.upgrade(upHost);
                    const u1 = upHost.firstChild;
                    if (!(u1 instanceof XCard)) {
                        throw new Error('customElements.upgrade did not upgrade x-card');
                    }
                    // Removing the focused input itself MUST clear focus.
                    idoc.body.removeChild(inp);
                    if (idoc.activeElement === inp) {
                        throw new Error('removing focused input failed to clear focus');
                    }

                    const expectedPrefix = [
                        'attr:label:null->one',
                        'attr:label:one->two',
                        'conn:two',
                        'disconn:two',
                    ];
                    for (let i = 0; i < expectedPrefix.length; i++) {
                        if (log[i] !== expectedPrefix[i]) {
                            throw new Error(
                                'CE log mismatch at ' + i + ': ' + JSON.stringify(log)
                                + ' | sameCER=' + (iwin.customElements === window.customElements)
                                + ' | docCER=' + (idoc._customElementRegistry === iwin.customElements)
                                + ' | u1Attr=' + u1.getAttribute('label')
                                + ' | cardConnAfter=' + (typeof card.connectedCallback)
                                + ' | bodyConn=' + idoc.body.isConnected
                                + ' | cardHasSR=' + !!card.shadowRoot
                            );
                        }
                    }
                    if (log.length - beforeLogLen > 1) {
                        throw new Error('duplicate upgrade fired callback twice: ' + JSON.stringify(log));
                    }

                    // Remove runner iframe itself -> frames length returns to 0.
                    document.body.removeChild(runner);
                    if (window.frames.length !== 0) {
                        throw new Error('runner iframe not pruned on direct remove: ' + window.frames.length);
                    }

                    // --- Target 4: direct cb_el_focus inert / label / modal dialog / SVGElement guard ---
                    const btn = document.createElement('button');
                    document.body.appendChild(btn);
                    btn.focus();
                    if (document.activeElement !== btn) throw new Error('normal button focus failed');

                    const inertBox = document.createElement('div');
                    inertBox.setAttribute('inert', '');
                    const inertBtn = document.createElement('button');
                    inertBox.appendChild(inertBtn);
                    document.body.appendChild(inertBox);
                    inertBtn.focus();
                    if (document.activeElement !== btn) {
                        throw new Error('inert ancestor did not block focus');
                    }

                    // HTML §4.10.4: inert <label> without tabindex forwards focus to non-inert control.
                    const liveInp = document.createElement('input');
                    liveInp.id = 'live-target-inp';
                    document.body.appendChild(liveInp);
                    const inertLbl = document.createElement('label');
                    inertLbl.setAttribute('inert', '');
                    inertLbl.setAttribute('for', 'live-target-inp');
                    document.body.appendChild(inertLbl);
                    inertLbl.focus();
                    if (document.activeElement !== liveInp) {
                        throw new Error('inert label did not forward focus to non-inert control');
                    }
                    btn.focus();
                    inertLbl.setAttribute('tabindex', '0');
                    inertLbl.focus();
                    if (document.activeElement !== btn) {
                        throw new Error('inert label with tabindex must NOT forward focus');
                    }

                    // SVGElement.prototype.focus respects [inert].
                    const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
                    svg.setAttribute('tabindex', '0');
                    inertBox.appendChild(svg);
                    svg.focus();
                    if (document.activeElement !== btn) {
                        throw new Error('inert SVGElement must not receive focus');
                    }

                    // Modal <dialog> blocks outside focus, allows inside focus, restores after close.
                    const dlg = document.createElement('dialog');
                    const dlgBtn = document.createElement('button');
                    dlg.appendChild(dlgBtn);
                    document.body.appendChild(dlg);
                    dlg.showModal();
                    if (document.activeElement !== dlgBtn) {
                        throw new Error('showModal did not focus inside dialog');
                    }
                    btn.focus();
                    if (document.activeElement !== dlgBtn) {
                        throw new Error('modal dialog failed to block outside button focus');
                    }
                    dlg.close();
                    btn.focus();
                    if (document.activeElement !== btn) {
                        throw new Error('closing modal dialog did not restore outside focusability');
                    }

                    return 'OK';
                })()
                "#,
            )
            .unwrap();
        assert_eq!(res, "OK");
    }

    #[test]
    fn wave22b_ce_define_time_capture_and_zero_own_prop_shadow_root_and_iframe_purge() {
        let mut vm = boot_full_dom_vm();

        // 1. HTML §4.13.4 define-time lifecycle callback capture + spec errors
        let res1 = vm
            .eval_string(
                r#"
                (() => {
                    const log = [];
                    class CapEl extends HTMLElement {
                        static get observedAttributes() { return ['data-k']; }
                        connectedCallback() { log.push('orig-conn'); }
                        disconnectedCallback() { log.push('orig-disconn'); }
                        attributeChangedCallback(n, o, v) { log.push('orig-attr:' + n + ':' + o + '>' + v); }
                    }
                    customElements.define('x-cap-22b', CapEl);
                    // Mutate prototype callbacks AND instance callback AFTER define():
                    // HTML §4.13.4 mandates the define-time captured callbacks still fire!
                    CapEl.prototype.connectedCallback = function() { log.push('MUTATED-CONN'); };
                    CapEl.prototype.disconnectedCallback = function() { log.push('MUTATED-DISCONN'); };
                    CapEl.prototype.attributeChangedCallback = function() { log.push('MUTATED-ATTR'); };

                    const el = document.createElement('x-cap-22b');
                    el.connectedCallback = function() { log.push('OWN-MUTATED-CONN'); };
                    el.disconnectedCallback = function() { log.push('OWN-MUTATED-DISCONN'); };
                    document.body.appendChild(el);
                    el.setAttribute('data-k', 'v1');
                    document.body.removeChild(el);

                    // Late-added callback on a class that had NO connectedCallback at define() time must NOT fire!
                    class NoCbEl extends HTMLElement {}
                    customElements.define('x-nocb-22b', NoCbEl);
                    NoCbEl.prototype.connectedCallback = function() { log.push('LATE-CONN'); };
                    NoCbEl.prototype.disconnectedCallback = function() { log.push('LATE-DISCONN'); };
                    const el2 = document.createElement('x-nocb-22b');
                    document.body.appendChild(el2);
                    document.body.removeChild(el2);

                    // Non-function connectedCallback throws TypeError and recovers defining flag.
                    let badCbErr = false;
                    class BadCb extends HTMLElement {}
                    BadCb.prototype.connectedCallback = 123;
                    try { customElements.define('x-badcb-22b', BadCb); } catch (e) { badCbErr = e instanceof TypeError; }
                    class AfterBad extends HTMLElement {}
                    customElements.define('x-afterbad-22b', AfterBad);

                    // Zero own properties on fresh unused CustomElementRegistry
                    const freshReg = new CustomElementRegistry();
                    const freshKeys = Object.getOwnPropertyNames(freshReg).length;

                    // getName + whenDefined round-trip via pure-Rust CeRegistryStore
                    const nameMatch = customElements.getName(CapEl) === 'x-cap-22b'
                        && customElements.get('x-cap-22b') === CapEl
                        && customElements.get('x-afterbad-22b') === AfterBad;

                    return JSON.stringify({ log, badCbErr, freshKeys, nameMatch });
                })()
                "#,
            )
            .unwrap();
        assert_eq!(
            res1,
            r#"{"log":["orig-conn","orig-attr:data-k:null>v1","orig-disconn"],"badCbErr":true,"freshKeys":0,"nameMatch":true}"#
        );

        // 2. ShadowRoot getters + event_hooks + getHTML with ZERO own JS properties,
        //    plus zero-alloc Element.prototype.className & id getters.
        let res2 = vm
            .eval_string(
                r#"
                (() => {
                    const host = document.createElement('div');
                    host.id = 'sr-host-22b';
                    host.className = 'alpha beta';
                    document.body.appendChild(host);
                    const sr = host.attachShadow({
                        mode: 'closed',
                        delegatesFocus: true,
                        slotAssignment: 'manual',
                        clonable: true,
                        serializable: true,
                    });
                    // Strip ALL legacy hidden own properties to prove readers work purely from DomTree!
                    for (const k of ['_host', '_mode', '_delegatesFocus', '_slotAssignment', '_clonable', '_serializable']) {
                        delete sr[k];
                    }
                    const ownProps = Object.getOwnPropertyNames(sr);
                    const btn = document.createElement('button');
                    sr.appendChild(btn);

                    // Verify closed ShadowRoot composedPath hiding + retargeting without `_host`/`_mode`
                    let outerTargetIsHost = false;
                    let outerHidesClosedSr = false;
                    host.addEventListener('ping-22b', (e) => {
                        outerTargetIsHost = e.target === host;
                        outerHidesClosedSr = !e.composedPath().includes(sr);
                    });
                    btn.dispatchEvent(new CustomEvent('ping-22b', { bubbles: true, composed: true }));

                    // Verify getHTML({ shadowRoots: [sr] }) recognizes ShadowRoot without `_host`
                    const html = host.getHTML({ shadowRoots: [sr] });

                    // Zero-alloc className & id reads (empty, ASCII, Unicode)
                    const emptyEl = document.createElement('span');
                    const uniEl = document.createElement('span');
                    uniEl.className = '类-α';
                    uniEl.id = '标识-1';

                    return JSON.stringify({
                        ownLen: ownProps.length,
                        hostEq: sr.host === host,
                        mode: sr.mode,
                        delegatesFocus: sr.delegatesFocus,
                        slotAssignment: sr.slotAssignment,
                        clonable: sr.clonable,
                        serializable: sr.serializable,
                        outerTargetIsHost,
                        outerHidesClosedSr,
                        htmlHasShadow: html.includes('shadowrootmode="closed"'),
                        hostClass: host.className,
                        hostId: host.id,
                        emptyClass: emptyEl.className,
                        emptyId: emptyEl.id,
                        uniClass: uniEl.className,
                        uniId: uniEl.id,
                    });
                })()
                "#,
            )
            .unwrap();
        assert_eq!(
            res2,
            r#"{"ownLen":0,"hostEq":true,"mode":"closed","delegatesFocus":true,"slotAssignment":"manual","clonable":true,"serializable":true,"outerTargetIsHost":true,"outerHidesClosedSr":true,"htmlHasShadow":true,"hostClass":"alpha beta","hostId":"sr-host-22b","emptyClass":"","emptyId":"","uniClass":"类-α","uniId":"标识-1"}"#
        );

        // 3. Child iframe CustomElementRegistry + scoped registry inside iframe purged cleanly on removal
        let (base_regs, base_defs) = vm.with_scope(|scope| {
            crate::dom_wrapper::with_fast_realm(scope, |st| {
                let s = st.ce_registries.borrow();
                (s.registry_count(), s.total_def_count())
            })
            .unwrap()
        });
        let res3 = vm
            .eval_string(
                r#"
                (() => {
                    const f = document.createElement('iframe');
                    document.body.appendChild(f);
                    const iwin = f.contentWindow;
                    iwin.eval(`
                        class IframeEl extends HTMLElement {
                            connectedCallback() { this.dataset.ok = '1'; }
                        }
                        customElements.define('x-if-22b', IframeEl);
                        const scoped = new CustomElementRegistry();
                        class ScopedIfEl extends HTMLElement {}
                        scoped.define('x-if-scoped-22b', ScopedIfEl);
                        const e = document.createElement('x-if-22b');
                        document.body.appendChild(e);
                        window.__ifOk = e.dataset.ok === '1';
                    `);
                    globalThis.__testFrame22b = f;
                    return String(iwin.__ifOk);
                })()
                "#,
            )
            .unwrap();
        assert_eq!(res3, "true");
        let (during_regs, during_defs) = vm.with_scope(|scope| {
            crate::dom_wrapper::with_fast_realm(scope, |st| {
                let s = st.ce_registries.borrow();
                (s.registry_count(), s.total_def_count())
            })
            .unwrap()
        });
        assert_eq!(during_regs, base_regs + 2);
        assert_eq!(during_defs, base_defs + 2);

        vm.eval_string("document.body.removeChild(globalThis.__testFrame22b); delete globalThis.__testFrame22b;")
            .unwrap();
        let (after_regs, after_defs) = vm.with_scope(|scope| {
            crate::dom_wrapper::with_fast_realm(scope, |st| {
                let s = st.ce_registries.borrow();
                (s.registry_count(), s.total_def_count())
            })
            .unwrap()
        });
        assert_eq!(
            (after_regs, after_defs),
            (base_regs, base_defs),
            "child iframe CE registries leaked in CeRegistryStore after iframe removal"
        );
    }

    #[test]
    fn wave23c_ce_no_compat_maps_adopted_sheets_and_shadow_retarget() {
        let mut vm = boot_full_dom_vm();
        let res = vm
            .eval_string(
                r#"
                (() => {
                    // 1. CE without legacy JS compat Maps (`_registry`/`_byCtor`/`_extendsByCtor`):
                    //    autonomous ctor, customized built-in ctor, attachInternals, moveBefore.
                    let moveCount = 0;
                    class W23Auto extends HTMLElement {
                        constructor() {
                            super();
                            this._int = this.attachInternals();
                        }
                        connectedMoveCallback() { moveCount++; }
                    }
                    class W23Div extends HTMLDivElement {}
                    customElements.define('w23-auto', W23Auto);
                    customElements.define('w23-div', W23Div, { extends: 'div' });

                    const noCompatMaps =
                        customElements._registry === undefined &&
                        customElements._byCtor === undefined &&
                        customElements._extendsByCtor === undefined;

                    const a = new W23Auto();
                    const d = new W23Div();
                    const box1 = document.createElement('div');
                    const box2 = document.createElement('div');
                    document.body.appendChild(box1);
                    document.body.appendChild(box2);
                    box1.appendChild(a);
                    box1.appendChild(d);
                    box2.moveBefore(a, null);

                    // 2. ShadowRoot adoptedStyleSheets assign + push + zero own properties
                    const s1 = new CSSStyleSheet();
                    s1.replaceSync('.t { color: red; }');
                    const s2 = new CSSStyleSheet();
                    s2.replaceSync('.b { color: blue; }');
                    const s3 = new CSSStyleSheet();
                    s3.replaceSync('.e { display: block; }');
                    const host1 = document.createElement('div');
                    document.body.appendChild(host1);
                    const sr1 = host1.attachShadow({ mode: 'open' });
                    sr1.adoptedStyleSheets = [s1, s2];
                    sr1.adoptedStyleSheets.push(s3);
                    const sr1OwnLen = Object.getOwnPropertyNames(sr1).length;
                    const sr1SheetsLen = sr1.adoptedStyleSheets.length;
                    const sr1Sheet2Eq = sr1.adoptedStyleSheets[2] === s3;
                    sr1.adoptedStyleSheets.pop();
                    const sr1AfterPop = sr1.adoptedStyleSheets.length;

                    // 3. 3-level nested Shadow DOM retargeting + dataset.id + compareDocumentPosition
                    const host2 = document.createElement('div');
                    sr1.appendChild(host2);
                    const sr2 = host2.attachShadow({ mode: 'open' });
                    const innerBtn = document.createElement('button');
                    innerBtn.setAttribute('data-id', '42');
                    innerBtn.setAttribute('data-foo-bar', 'baz');
                    sr2.appendChild(innerBtn);

                    const seen = [];
                    innerBtn.addEventListener('w23-ev', (e) => seen.push(e.target === innerBtn ? 'btn' : 'other'));
                    sr2.addEventListener('w23-ev', (e) => seen.push(e.target === innerBtn ? 'btn' : 'other'));
                    host2.addEventListener('w23-ev', (e) => seen.push(e.target === host2 ? 'host2' : 'other'));
                    sr1.addEventListener('w23-ev', (e) => seen.push(e.target === host2 ? 'host2' : 'other'));
                    host1.addEventListener('w23-ev', (e) => seen.push(e.target === host1 ? 'host1' : 'other'));
                    window.addEventListener('w23-ev', (e) => seen.push(e.target === host1 ? 'host1' : 'other'));
                    innerBtn.dispatchEvent(new CustomEvent('w23-ev', { bubbles: true, composed: true }));

                    const posContains = box1.compareDocumentPosition(d);
                    const posContainedBy = d.compareDocumentPosition(box1);
                    const posFollowing = box1.compareDocumentPosition(box2);
                    const posPreceding = box2.compareDocumentPosition(box1);
                    const detached = document.createElement('span');
                    const posDisconn = (box1.compareDocumentPosition(detached) & 1) !== 0;

                    return JSON.stringify({
                        noCompatMaps,
                        autoTag: a.localName,
                        autoInt: !!a._int,
                        divTag: d.localName,
                        divInst: d instanceof W23Div,
                        divCeIs: d._ceIs,
                        divIsAttrNull: d.getAttribute('is') === null,
                        moveCount,
                        sr1OwnLen,
                        sr1SheetsLen,
                        sr1Sheet2Eq,
                        sr1AfterPop,
                        seen: seen.join(','),
                        dsId: innerBtn.dataset.id,
                        dsCamel: innerBtn.dataset.fooBar,
                        dsMiss: innerBtn.dataset.missing === undefined,
                        containsOk: box1.contains(d) && !box1.contains(null) && box1.hasChildNodes() && !detached.hasChildNodes(),
                        posContains,
                        posContainedBy,
                        posFollowing,
                        posPreceding,
                        posDisconn,
                    });
                })()
                "#,
            )
            .unwrap();
        assert_eq!(
            res,
            r#"{"noCompatMaps":true,"autoTag":"w23-auto","autoInt":true,"divTag":"div","divInst":true,"divCeIs":"w23-div","divIsAttrNull":true,"moveCount":1,"sr1OwnLen":0,"sr1SheetsLen":3,"sr1Sheet2Eq":true,"sr1AfterPop":2,"seen":"btn,btn,host2,host2,host1,host1","dsId":"42","dsCamel":"baz","dsMiss":true,"containsOk":true,"posContains":20,"posContainedBy":10,"posFollowing":4,"posPreceding":2,"posDisconn":true}"#
        );
    }
}
