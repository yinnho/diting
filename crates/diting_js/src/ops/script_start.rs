// 脚本启动追踪：script 标记沿子树传播 + 动态脚本 fetch 门 — split out of the god file (ratchet, #75).

use std::cell::RefCell;
use std::collections::HashSet;

use diting_dom::{DomTree, NodeData, NodeId};
use diting_ops::diting_op;
use diting_runtime::state::OpState;

use super::{JsState, SharedState};

pub(crate) fn node_is_script(dom: &DomTree, node_id: NodeId) -> bool {
    dom.with_node(node_id, |node| {
        node.as_element()
            .and_then(|name| name.local.as_str().rsplit(':').next())
            .map(|local| local.eq_ignore_ascii_case("script"))
            .unwrap_or(false)
    })
    .unwrap_or(false)
}

fn script_nodes_including_template_contents(dom: &DomTree, root: NodeId) -> Vec<NodeId> {
    let mut scripts = Vec::new();
    let mut stack = vec![root];
    while let Some(node_id) = stack.pop() {
        if node_is_script(dom, node_id) {
            scripts.push(node_id);
        }
        let template_contents = dom
            .with_node(node_id, |node| match &node.data {
                NodeData::Element {
                    template_contents, ..
                } => *template_contents,
                _ => None,
            })
            .flatten();
        if let Some(contents) = template_contents {
            stack.push(contents);
        }
        let children = dom.children(node_id);
        for child in children.into_iter().rev() {
            stack.push(child);
        }
    }
    scripts
}

pub(crate) fn mark_script_subtree_started(state: &JsState, root: NodeId) {
    let Some(dom) = state.dom.as_ref() else {
        return;
    };
    let scripts = script_nodes_including_template_contents(dom, root);
    state.already_started_scripts.borrow_mut().extend(scripts);
}

pub(crate) fn propagate_script_start_state(
    dom: &DomTree,
    source_root: NodeId,
    cloned_root: NodeId,
    started: &RefCell<HashSet<NodeId>>,
) {
    let mut pairs = vec![(source_root, cloned_root)];
    let mut additions = Vec::new();
    let current = started.borrow();
    while let Some((source, cloned)) = pairs.pop() {
        if current.contains(&source) {
            additions.push(cloned);
        }

        let source_template = dom
            .with_node(source, |node| match &node.data {
                NodeData::Element {
                    template_contents, ..
                } => *template_contents,
                _ => None,
            })
            .flatten();
        let cloned_template = dom
            .with_node(cloned, |node| match &node.data {
                NodeData::Element {
                    template_contents, ..
                } => *template_contents,
                _ => None,
            })
            .flatten();
        if let (Some(source_contents), Some(cloned_contents)) = (source_template, cloned_template) {
            pairs.push((source_contents, cloned_contents));
        }

        let source_children = dom.children(source);
        let cloned_children = dom.children(cloned);
        for pair in source_children.into_iter().zip(cloned_children).rev() {
            pairs.push(pair);
        }
    }
    drop(current);
    started.borrow_mut().extend(additions);
}

#[diting_op]
pub(super) fn op_script_mark_started(state: &OpState, nid: u32) -> bool {
    let shared = state.borrow::<SharedState>().clone();
    let state = shared.borrow();
    let Some(dom) = state.dom.as_ref() else {
        return false;
    };
    let node_id = NodeId::new(nid);
    if !node_is_script(dom, node_id) {
        return false;
    }
    state.already_started_scripts.borrow_mut().insert(node_id);
    true
}

/// The spec's prepare-a-script decision tree in one atomic crossing:
/// type triage, the empty-script-consumes-no-slot rule, and the
/// already-started claim. JS keeps only what is genuinely author-facing —
/// the fetch, the eval, and the load/error events. Verdict kinds:
/// - inert: non-executable type (or not a script) — nothing happens
/// - empty: no src and no text — preparation deferred, slot UNTOUCHED so a
///   later src= re-enters (the webpack/jsonp chunk-injection idiom)
/// - claimed: already started — moves and re-insertions never re-run
/// - importmap / classic-inline / classic-src / module-inline / module-src:
///   preparation granted, payload carries the src attr or the inline text.
/// The classification mirror of the JS trim+lowercase: unicode whitespace
/// trim and lowercase, matching script_prep.js byte for byte on every
/// realistic input.
#[diting_op]
#[string]
pub(super) fn op_script_prepare(state: &OpState, nid: u32) -> String {
    let shared = state.borrow::<SharedState>().clone();
    let state = shared.borrow();
    let Some(dom) = state.dom.as_ref() else {
        return r#"{"kind":"inert"}"#.into();
    };
    let node_id = NodeId::new(nid);
    if !node_is_script(dom, node_id) {
        return r#"{"kind":"inert"}"#.into();
    }
    let attr = |name: &str| {
        dom.with_node(node_id, |n| n.get_attribute(name).map(|s| s.to_string()))
            .flatten()
    };
    let type_attr = attr("type");
    let lang_attr = attr("language");
    let for_attr = attr("for");
    let event_attr = attr("event");
    let src_attr = attr("src").filter(|s| !s.is_empty());
    let code = if src_attr.is_some() {
        String::new()
    } else {
        dom.text_content(node_id)
    };
    let classified = crate::module_loader::classify_script_attributes(
        type_attr.as_deref(),
        lang_attr.as_deref(),
        for_attr.as_deref(),
        event_attr.as_deref(),
    );
    let is_importmap = classified == "importmap";
    let is_module = classified == "module";
    let is_classic = classified == "classic";
    if is_classic && attr("nomodule").is_some() {
        return r#"{"kind":"inert"}"#.into();
    }
    let executable = is_importmap || is_module || is_classic;
    if !executable {
        return r#"{"kind":"inert"}"#.into();
    }
    // The empty exemption applies to importmaps exactly as to classic
    // scripts — Chrome truth (scriptlife importmap-empty-then-fill-move):
    // an empty insertion claims nothing, so filling the text and moving
    // the element still registers.
    if src_attr.is_none() && code.is_empty() {
        return r#"{"kind":"empty"}"#.into();
    }
    if !state.already_started_scripts.borrow_mut().insert(node_id) {
        return r#"{"kind":"claimed"}"#.into();
    }
    // … and the non-empty insertion DOES claim — Chrome truth
    // (importmap-move-reregister = [1,0]): a moved importmap never
    // re-registers. The claim must therefore precede the verdict, not
    // trail it as the pre-migration JS had it (dead-code evidence: the
    // importmap branch returned ahead of try_start).
    if is_importmap {
        return serde_json::json!({
            "kind": "importmap",
            "src": src_attr,
            "code": code,
        })
        .to_string();
    }
    let flavor = if is_module { "module" } else { "classic" };
    let shape = if src_attr.is_some() { "src" } else { "inline" };
    // In-order execution (the async=false lazy-loader idiom): classic
    // scripts with no async content attribute whose force-async flag the
    // IDL setter cleared join the per-document queue HERE — insertion into
    // the queue is part of script preparation per spec, so it rides the
    // same atomic op rather than a second crossing.
    // Only external scripts join the queue — inline ones never fetch, so
    // they execute in their insertion step regardless of force-async.
    let inorder = flavor == "classic"
        && src_attr.is_some()
        && attr("async").is_none()
        && state.script_async_cleared.borrow().contains(&node_id);
    if inorder {
        state.script_iorder.borrow_mut().push_back(node_id);
    }
    serde_json::json!({
        "kind": format!("{}-{}", flavor, shape),
        "src": src_attr,
        "code": code,
        "inorder": inorder,
        "nonce": attr("nonce").unwrap_or_default(),
        "integrity": attr("integrity").unwrap_or_default(),
    })
    .to_string()
}

/// The async IDL setter mirror: any set clears the spec's force-async flag.
/// Content-attribute mutation stays in the JS setter; this is the part of
/// the flag state the preparation verdict reads.
#[diting_op]
pub(super) fn op_script_async_clear(state: &OpState, nid: u32) {
    let shared = state.borrow::<SharedState>().clone();
    let state = shared.borrow();
    state
        .script_async_cleared
        .borrow_mut()
        .insert(NodeId::new(nid));
}

/// Getter face of the async IDL reflection: was the IDL ever set on this
/// element? The full reflection also weighs the content attribute and
/// parser-createdness, both of which the JS getter has cheaper access to —
/// this op answers only the flag mirror's half.
#[diting_op]
pub(super) fn op_script_async_cleared_q(state: &OpState, nid: u32) -> bool {
    let shared = state.borrow::<SharedState>().clone();
    let state = shared.borrow();
    let flags = state.script_async_cleared.borrow();
    flags.contains(&NodeId::new(nid))
}

/// An in-order script's fetch settled (success or failure — the slot
/// completes either way). Marks it ready and drains the contiguous ready
/// head of the queue, returning the now-executable nids as a comma-separated
/// list IN EXECUTION ORDER. Bodies never cross the bridge: they live in the
/// JS fetcher keyed by nid, the queue is pure scheduling state.
#[diting_op]
#[string]
pub(super) fn op_script_iorder_complete(state: &OpState, nid: u32) -> String {
    let shared = state.borrow::<SharedState>().clone();
    let state = shared.borrow();
    state
        .script_iorder_ready
        .borrow_mut()
        .insert(NodeId::new(nid));
    let mut out = Vec::new();
    loop {
        let head = state.script_iorder.borrow().front().copied();
        let Some(head) = head else { break };
        if !state.script_iorder_ready.borrow().contains(&head) {
            break;
        }
        state.script_iorder.borrow_mut().pop_front();
        state.script_iorder_ready.borrow_mut().remove(&head);
        out.push(head.raw().to_string());
    }
    out.join(",")
}

/// Swap the current-script slot, returning the previous occupant — the
/// eval bracket's exact shape (swap-in before, swap-back after), one
/// crossing per transition. Paired with the zero-query fast op below for
/// `document.currentScript` reads.
#[diting_op]
pub(super) fn op_current_script_swap(state: &OpState, nid: i32) -> i32 {
    let shared = state.borrow::<SharedState>().clone();
    let state = shared.borrow();
    let mut slot = state.current_script.borrow_mut();
    std::mem::replace(&mut *slot, nid.max(0) as u32) as i32
}

/// document.currentScript's read face. Never adjusts the slot.
#[diting_op]
pub(super) fn op_current_script_get(state: &OpState) -> i32 {
    let shared = state.borrow::<SharedState>().clone();
    let state = shared.borrow();
    let slot = *state.current_script.borrow();
    slot as i32
}

/// The sheet-link preparation decision tree in one atomic crossing,
/// mirroring op_script_prepare: rel-token triage, href extraction, and the
/// per-(element, URL) fetch claim. The dedup key is the RAW href — the
/// claim is engine-internal bookkeeping rather than spec state, and per
/// element a raw href always resolves the same way. Verdict kinds:
/// - inert: not a link, or rel carries neither stylesheet nor preload —
///   nothing happens
/// - nohref: no href — nothing happens (HTML: no resource to fetch)
/// - claimed: this element already fetched this URL — moves of the
///   attribute write or re-insertion without reset never refetch
/// - sheet / preload: preparation granted, payload carries the raw href;
///   JS keeps what is author-facing — URL resolution against the live
///   base, the fetch itself, and the load/error events.
#[diting_op]
#[string]
pub(super) fn op_sheet_prepare(state: &OpState, nid: u32) -> String {
    let shared = state.borrow::<SharedState>().clone();
    let state = shared.borrow();
    let Some(dom) = state.dom.as_ref() else {
        return r#"{"kind":"inert"}"#.into();
    };
    let node_id = NodeId::new(nid);
    let attrs = dom.with_node(node_id, |n| {
        if let diting_dom::NodeData::Element { name, attrs, .. } = &n.data {
            if name.local.as_str() == "link" {
                return Some(
                    attrs
                        .iter()
                        .map(|a| (a.name.local.as_str().to_string(), a.value.clone()))
                        .collect::<Vec<_>>(),
                );
            }
        }
        None
    });
    let Some(Some(attrs)) = attrs else {
        return r#"{"kind":"inert"}"#.into();
    };
    let get = |n: &str| {
        attrs
            .iter()
            .find(|(k, _)| k == n)
            .map(|(_, v)| v.as_str())
            .unwrap_or("")
    };
    let rel = get("rel").to_lowercase();
    let tokens: Vec<&str> = rel.split_whitespace().collect();
    let kind = if tokens.contains(&"stylesheet") {
        "sheet"
    } else if tokens.contains(&"modulepreload") {
        "modulepreload"
    } else if tokens.contains(&"preload") {
        "preload"
    } else {
        "inert"
    };
    if kind == "inert" {
        return r#"{"kind":"inert"}"#.into();
    }
    let href = get("href");
    if href.is_empty() {
        return r#"{"kind":"nohref"}"#.into();
    }
    {
        let mut claims = state.sheet_link_claims.borrow_mut();
        if claims.get(&node_id).is_some_and(|u| *u == href) {
            return r#"{"kind":"claimed"}"#.into();
        }
        claims.insert(node_id, href.to_string());
    }
    let as_dest = get("as").to_ascii_lowercase();
    serde_json::json!({
        "kind": kind,
        "href": href,
        "as": as_dest,
        "nonce": get("nonce"),
        "integrity": get("integrity"),
    })
    .to_string()
}

/// Reset sheet-load claims after re-insertion — a re-inserted link restarts
/// its load in a browser (usually from cache), so the per-element URL guard
/// clears and the same href fetches again. Takes a comma-separated nid batch
/// like `ce_query`, one crossing per inserted subtree rather than per link.
#[diting_op]
pub(super) fn op_sheet_link_reset(state: &OpState, #[string] nids: String) {
    let shared = state.borrow::<SharedState>().clone();
    let state = shared.borrow();
    let mut claims = state.sheet_link_claims.borrow_mut();
    let mut ext = state.ext_sheets.borrow_mut();
    for part in nids.split(',') {
        if let Ok(nid) = part.trim().parse::<u32>() {
            claims.remove(&NodeId::new(nid));
            ext.remove(&format!("\u{0}link:{nid}"));
        }
    }
}

/// Bracket a dynamic `<script src>` fetch so the settle loop can distinguish
/// "a script is still loading" from ordinary background XHR/fetch activity.
/// The page-level http_client's active_requests() counter never sees these —
/// they ride the op-level client cache — so without this bracket the settle
/// loop's fast path would strand scripts slower than its 500ms budget.
#[diting_op]
pub(super) fn op_dyn_script_fetch_begin(state: &OpState) {
    let shared = state.borrow::<SharedState>().clone();
    let state = shared.borrow();
    state
        .dynamic_script_fetches
        .set(state.dynamic_script_fetches.get() + 1);
}

#[diting_op]
pub(super) fn op_dyn_script_fetch_end(state: &OpState) {
    let shared = state.borrow::<SharedState>().clone();
    let state = shared.borrow();
    state
        .dynamic_script_fetches
        .set(state.dynamic_script_fetches.get().saturating_sub(1));
}
