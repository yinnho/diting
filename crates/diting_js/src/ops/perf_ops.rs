//! Performance & Resource Timing ops (`op_resource_timings_json`).

use diting_dom::{NodeData, NodeId};
use diting_ops::diting_op;
use diting_runtime::state::OpState;

use super::SharedState;

/// Reset a form control's dirty value and dirty checkedness flags (`live_value = None`,
/// `live_checked = None`) per HTML §4.10.18.7 form reset algorithm.
#[diting_op]
pub(super) fn op_clear_live_state(state: &OpState, nid: i32) {
    let nid = NodeId::new(nid.max(0) as u32);
    let gs = state.borrow::<SharedState>().clone();
    let gs = gs.borrow();
    if let Some(dom) = &gs.dom {
        #[cfg(feature = "screenshot")]
        if dom.is_connected(nid) {
            gs.drop_layout();
        } else {
            gs.drop_iframe_layout();
        }
        dom.with_node_mut(nid, |n| {
            if let NodeData::Element {
                live_value,
                live_checked,
                ..
            } = &mut n.data
            {
                *live_value = None;
                *live_checked = None;
            }
        });
        dom.note_live_change();
    }
}

#[diting_op]
#[string]
pub(super) fn op_resource_timings_json(state: &OpState) -> String {
    let shared = state.borrow::<SharedState>().clone();
    let gs = shared.borrow();
    let list = gs.resource_timings.borrow();
    serde_json::to_string(
        &list
            .iter()
            .map(|r| {
                serde_json::json!({
                    "name": r.name,
                    "initiatorType": r.initiator,
                    "start": r.start_epoch_ms,
                    "duration": r.duration_ms,
                    "status": r.status,
                    "bodySize": r.body_size,
                    "encodedBodySize": r.encoded_body_size.unwrap_or(r.body_size),
                    "renderBlocking": r.render_blocking,
                    "contentType": r.content_type,
                    "contentEncoding": r.content_encoding,
                    "nextHopProtocol": r.next_hop_protocol,
                    "fromCache": r.from_cache,
                    "taoPassed": r.tao_passed,
                    "redirectStart": r.redirect_start_ms,
                    "redirectEnd": r.redirect_end_ms,
                    "serverTiming": r.server_timing,
                    "isOpaqueNoCors": r.is_opaque_no_cors,
                })
            })
            .collect::<Vec<_>>(),
    )
    .unwrap_or_else(|_| "[]".to_string())
}
