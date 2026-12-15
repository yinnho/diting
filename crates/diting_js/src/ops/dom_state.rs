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
        dom.set_focus_visible(target, visible, wk_opt);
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
