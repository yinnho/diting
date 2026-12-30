//! Fast-path Rust helpers for `custom_elements` (`upgrade`, foreign-doc
//! connect/upgrade, and pure-Rust subtree disconnect), split out to keep
//! `custom_elements.rs` and `custom_elements_core.rs` well under 1,500 lines.

use super::super::custom_elements_core::{
    ascii_or_v8_str, ce_binds_active_fast, ce_collect_candidate_nids_in_dom,
    ce_collect_connected_nids_in_dom, ce_extends_ever, ce_get_binding_with_state,
    ce_process_nid_fast_with_foreign, ce_registry_id_with_state, ce_set, cer_has_defs, fast_nid,
    fast_prop, fire_disconnected_nid, get_state, invoke_connected_cb, upgrade_ce_nids_direct,
    upgrade_element_inner,
};
use crate::webidl::core::convert::throw_type_error;
use crate::webidl::core::v8_util::{as_map, as_obj, istr, priv_get_arr, prop_bool};
use crate::webidl::fetch::blob_form::call_global;
use v8::Local;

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
    let Some(reg) = fast_prop(scope, this, b"_registry").and_then(as_map) else {
        return;
    };
    let rid_u = u32::try_from(ce_registry_id_with_state(scope, global, st_opt, slot, this))
        .ok()
        .filter(|&r| r != 0);
    for nid_i in nids {
        let already =
            crate::dom_wrapper::with_fast_realm(scope, |st| st.dom_core.borrow().ce_query(nid_i).0)
                .unwrap_or(false);
        if already {
            continue;
        }
        let el_v = crate::webidl::dom::dom_wrap_sel::wrap_nid_fast(scope, global, nid_i);
        let Some(el) = as_obj(el_v) else {
            continue;
        };
        let Some(ln_v) = fast_prop(scope, el, b"localName").filter(|v| v.is_string()) else {
            continue;
        };
        let Some(cls) = reg
            .get(scope, ln_v)
            .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
        else {
            continue;
        };
        if ce_get_binding_with_state(scope, global, st_opt, slot, el_v).strict_equals(this.into()) {
            upgrade_element_inner(scope, global, st_opt, slot, this, el, cls, false, rid_u);
        }
    }
}

/// Direct Rust upgrade/connect walk for subtrees just inserted into a live
/// foreign (iframe) document whose `_customElementRegistry` is `cer_obj`.
/// Eliminates `call_global("__upgradeCustomElementsIn")`, per-element JS
/// `isConnected` getters (before any user callback runs), and per-element
/// `ownerDocument._customElementRegistry` lookups when no scoped bindings exist.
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
    let reg_map_opt = (no_binds && cer_has_defs(scope, cer_obj))
        .then(|| fast_prop(scope, cer_obj, b"_registry").and_then(as_map))
        .flatten()
        .filter(|m| m.size() > 0);
    let rid_u = reg_map_opt
        .as_ref()
        .and_then(|_| {
            u32::try_from(ce_registry_id_with_state(
                scope, global, st_opt, -1, cer_obj,
            ))
            .ok()
        })
        .filter(|&r| r != 0);
    enum Action {
        Done,
        FireConnected,
        CheckConnThenFire,
        UpgradeInline([u8; 32], usize),
        UpgradeHeap(String),
        Fallback,
    }
    let mut any_cb_fired = false;
    for nid_i in nids {
        let action = with_ce_core_and_tree(scope, |c, dom| {
            let (up, conn, _) = c.ce_query(nid_i);
            if up {
                if conn {
                    return Action::Done;
                }
                if !any_cb_fired {
                    c.ce_mark(dom, nid_i, true, true, None);
                    return Action::FireConnected;
                }
                return Action::CheckConnThenFire;
            }
            if !no_binds {
                return Action::Fallback;
            }
            if reg_map_opt.is_none() {
                return Action::Done;
            }
            dom.with_node(diting_dom::NodeId::new(nid_i as u32), |n| {
                if let diting_dom::NodeData::Element { name, .. } = &n.data
                    && name.ns == diting_dom::diting_html5ever::ns!(html)
                {
                    let s = name.local.as_str();
                    let b = s.as_bytes();
                    if b.len() <= 32 && b.is_ascii() {
                        let mut buf = [0u8; 32];
                        buf[..b.len()].copy_from_slice(b);
                        Action::UpgradeInline(buf, b.len())
                    } else {
                        Action::UpgradeHeap(s.to_string())
                    }
                } else {
                    Action::Done
                }
            })
            .unwrap_or(Action::Done)
        });
        match action {
            Some(Action::Done) => {}
            Some(Action::FireConnected) => {
                any_cb_fired = true;
                if let Some(el) = crate::dom_wrapper::wrapper_get_fast(scope, nid_i).or_else(|| {
                    as_obj(crate::webidl::dom::dom_wrap_sel::wrap_nid_fast(
                        scope, global, nid_i,
                    ))
                }) && !invoke_connected_cb(scope, el)
                {
                    return;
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
                    if !invoke_connected_cb(scope, el) {
                        return;
                    }
                }
            }
            Some(Action::UpgradeInline(buf, len)) => {
                if let Some(reg) = reg_map_opt {
                    let ln_v: Local<v8::Value> = istr(scope, &buf[..len]).into();
                    if let Some(cls) = reg.get(scope, ln_v).filter(|v| v.boolean_value(scope))
                        && let Some(el) = crate::dom_wrapper::wrapper_get_fast(scope, nid_i)
                            .or_else(|| {
                                as_obj(crate::webidl::dom::dom_wrap_sel::wrap_nid_fast(
                                    scope, global, nid_i,
                                ))
                            })
                    {
                        any_cb_fired = true;
                        upgrade_element_inner(
                            scope, global, st_opt, -1, cer_obj, el, cls, false, rid_u,
                        );
                    }
                }
            }
            Some(Action::UpgradeHeap(s)) => {
                if let Some(reg) = reg_map_opt {
                    let ln_v: Local<v8::Value> = ascii_or_v8_str(scope, &s).into();
                    if let Some(cls) = reg.get(scope, ln_v).filter(|v| v.boolean_value(scope))
                        && let Some(el) = crate::dom_wrapper::wrapper_get_fast(scope, nid_i)
                            .or_else(|| {
                                as_obj(crate::webidl::dom::dom_wrap_sel::wrap_nid_fast(
                                    scope, global, nid_i,
                                ))
                            })
                    {
                        any_cb_fired = true;
                        upgrade_element_inner(
                            scope, global, st_opt, -1, cer_obj, el, cls, false, rid_u,
                        );
                    }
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
}
