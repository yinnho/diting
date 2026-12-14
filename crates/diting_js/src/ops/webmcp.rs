//! Selector-state op behind WebMCP's declarative `:tool-form-active` /
//! `:tool-submit-active` pseudo-classes.

use diting_dom::NodeId;
use diting_ops::diting_op;
use diting_runtime::state::OpState;

use super::SharedState;

#[diting_op]
pub(super) fn op_set_tool_active(state: &OpState, nid: i32, submit: bool, on: bool) {
    if nid < 0 {
        return;
    }
    let nid = NodeId::new(nid as u32);
    let gs = state.borrow::<SharedState>().clone();
    let gs = gs.borrow();
    if let Some(dom) = &gs.dom {
        if on && !dom.has_node(nid) {
            return;
        }
        #[cfg(feature = "screenshot")]
        if dom.is_connected(nid) {
            gs.drop_layout();
        } else {
            gs.drop_iframe_layout();
        }
        dom.set_tool_active(nid, submit, on);
        dom.note_live_change();
    }
}
