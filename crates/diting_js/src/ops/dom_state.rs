//! DOM `:modal` dialog state op (retained for WPT `_OPS.op_set_modal_dialog` hook tests).

use diting_dom::NodeId;
use diting_ops::diting_op;
use diting_runtime::state::OpState;

use super::SharedState;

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
        #[cfg(feature = "screenshot")]
        if dom.is_connected(id) {
            gs.drop_layout();
        } else {
            gs.drop_iframe_layout();
        }
        dom.set_modal_dialog(id, is_modal);
    }
}
