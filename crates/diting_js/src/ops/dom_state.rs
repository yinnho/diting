//! DOM live selector state ops (`:modal`, `:focus-visible`, `:active`) and
//! CSSOM selector validation/serialization.

use diting_dom::NodeId;
use diting_ops::diting_op;
use diting_runtime::state::OpState;

use super::SharedState;

fn drop_layout_for_node(gs: &super::JsState, dom: &diting_dom::DomTree, nid: Option<NodeId>) {
    #[cfg(feature = "screenshot")]
    {
        if let Some(id) = nid {
            if dom.is_connected(id) {
                gs.drop_layout();
            } else {
                gs.drop_iframe_layout();
            }
        } else {
            gs.drop_layout();
        }
    }
    #[cfg(not(feature = "screenshot"))]
    let _ = (gs, dom, nid);
}

#[diting_op]
pub(super) fn op_set_modal_dialog(state: &OpState, nid: i32, is_modal: bool) {
    if nid < 0 {
        return;
    }
    let id = NodeId::new(nid as u32);
    let gs = state.borrow::<SharedState>().clone();
    let gs = gs.borrow();
    if let Some(dom) = &gs.dom {
        if is_modal && !dom.has_node(id) {
            return;
        }
        drop_layout_for_node(&gs, dom, Some(id));
        dom.set_modal_dialog(id, is_modal);
    }
}

#[diting_op]
pub(super) fn op_set_focus_visible(
    state: &OpState,
    nid: i32,
    focused: bool,
    visible: bool,
    was_kbd: i32,
) {
    let explicit_false = was_kbd == -2;
    let wk_opt = if was_kbd < 0 {
        None
    } else {
        Some(was_kbd != 0)
    };
    let gs = state.borrow::<SharedState>().clone();
    let gs = gs.borrow();
    if let Some(dom) = &gs.dom {
        // When `nid < 0 && focused`, update ONLY the keyboard modality flag
        // without disturbing the currently focused element (e.g. keydown /
        // pointerdown updates before focus changes).
        if nid < 0 && focused {
            if let Some(wk) = wk_opt {
                if wk {
                    if let Some(cur) = dom.focused_node() {
                        if !dom.is_focus_visible(cur) {
                            drop_layout_for_node(&gs, dom, Some(cur));
                            dom.set_focus_visible(Some(cur), true, Some(true));
                            return;
                        }
                    }
                }
                dom.set_last_input_was_keyboard(wk);
            }
            return;
        }
        let target = if focused && nid >= 0 {
            let id = NodeId::new(nid as u32);
            if !dom.has_node(id) {
                return;
            }
            Some(id)
        } else {
            None
        };
        drop_layout_for_node(&gs, dom, target);
        dom.set_focus_visible_ex(target, visible, wk_opt, explicit_false);
    }
}

#[diting_op]
pub(super) fn op_set_user_interacted(state: &OpState, nid: i32, interacted: bool) {
    if nid < 0 {
        return;
    }
    let id = NodeId::new(nid as u32);
    let gs = state.borrow::<SharedState>().clone();
    let gs = gs.borrow();
    if let Some(dom) = &gs.dom {
        if interacted && !dom.has_node(id) {
            return;
        }
        drop_layout_for_node(&gs, dom, Some(id));
        dom.set_user_interacted(id, interacted);
    }
}

#[diting_op]
#[string]
pub(super) fn op_get_focus_state(state: &OpState) -> String {
    let gs = state.borrow::<SharedState>().clone();
    let gs = gs.borrow();
    if let Some(dom) = &gs.dom {
        let focused = dom.focused_node();
        let fid = focused.map(|n| n.index() as i32).unwrap_or(-1);
        let vis = focused.is_some_and(|n| dom.is_focus_visible(n)) as i32;
        let kbd = dom.last_input_was_keyboard() as i32;
        return format!("{fid},{vis},{kbd}");
    }
    "-1,0,1".to_string()
}

#[diting_op]
pub(super) fn op_set_active_node(state: &OpState, nid: i32) {
    let gs = state.borrow::<SharedState>().clone();
    let gs = gs.borrow();
    if let Some(dom) = &gs.dom {
        let target = if nid >= 0 {
            let id = NodeId::new(nid as u32);
            if !dom.has_node(id) {
                return;
            }
            Some(id)
        } else {
            None
        };
        drop_layout_for_node(&gs, dom, target);
        dom.set_active_node(target);
    }
}

#[diting_op]
pub(super) fn op_selector_valid(#[string] sel: String) -> bool {
    diting_dom::selector::parse_and_serialize_cssom_selector(&sel).is_some()
}

#[diting_op]
#[string]
pub(super) fn op_selector_normalize(#[string] sel: String) -> String {
    diting_dom::selector::parse_and_serialize_cssom_selector(&sel).unwrap_or_default()
}

fn session_props_for_lookup(
    state: &OpState,
) -> (
    Option<diting_css::props::RegistrySnapshot>,
    Vec<super::state::RegisteredPropEntry>,
) {
    let Some(shared) = state.try_borrow::<SharedState>().cloned() else {
        return (None, Vec::new());
    };
    let gs = shared.borrow();
    #[cfg(feature = "screenshot")]
    let sheet_snap = {
        if let Some(dom) = gs.dom.as_ref() {
            let epoch = dom.layout_epoch();
            super::layout_run::ensure_styles_needed(&gs, dom, epoch, None);
        }
        gs.sheet_parse_cache
            .borrow()
            .as_ref()
            .map(|(_, parsed)| parsed.3.clone())
    };
    #[cfg(not(feature = "screenshot"))]
    let sheet_snap: Option<diting_css::props::RegistrySnapshot> = None;
    let reg_props = gs.registered_props.borrow().clone();
    (sheet_snap, reg_props)
}

#[diting_op]
#[string]
pub(super) fn op_registered_prop_info(state: &mut OpState, #[string] name: String) -> String {
    let (sheet_snap, reg_props) = session_props_for_lookup(state);
    let _guard = diting_css::props::PropsScopeGuard::enter(sheet_snap.as_ref(), &reg_props);
    match diting_css::props::registered_info(&name) {
        Some((syntax, inherits, initial)) => serde_json::json!({
            "syntax": syntax,
            "inherits": inherits,
            "initial": initial.unwrap_or_default(),
        })
        .to_string(),
        None => String::new(),
    }
}

#[diting_op]
#[string]
pub(super) fn op_registered_prop_names(state: &mut OpState) -> String {
    let (sheet_snap, reg_props) = session_props_for_lookup(state);
    let _guard = diting_css::props::PropsScopeGuard::enter(sheet_snap.as_ref(), &reg_props);
    let names = diting_css::props::registered_prop_names();
    serde_json::to_string(&names).unwrap_or_else(|_| "[]".to_string())
}
