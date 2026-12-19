// DOM 命令 dispatch 脊柱：op_dom 分诊 + 写路径布局失效 + attachShadow — split out of the god file (ratchet, #75).

use diting_dom::tree::Node as DomNode;
use diting_dom::{AttachShadowError, DomTree, NodeData, NodeId, ShadowRootMode};
use diting_ops::diting_op;
use diting_runtime::op_glue::{EncodeError, ToV8Object};
use diting_runtime::state::OpState;

use super::dom_cmds::{dom_cmd_attr_state, dom_cmd_create, dom_cmd_mutate, dom_cmd_tree};
#[cfg(feature = "screenshot")]
use super::dom_style::{
    attr_write_is_layout_inert, hit_test_point_impl, style_write_is_paint_only,
};
use super::dom_style::{dom_cmd_geometry, dom_cmd_scroll_style, dom_cmd_sheets};
use super::SharedState;

/// First ancestor element with a given local name in one crossing (Phase 5
/// 刀2): the form/select owner walks this replaces paid a parentNode edge
/// read PLUS a localName read per hop in JS — the #225 boot-wedge hot loop.
/// Same shape as the isConnected migration: the tree walks itself.
#[diting_op]
pub(super) fn op_ancestor_local_name(state: &OpState, nid: i32, #[string] local: String) -> i32 {
    let gs = state.borrow::<SharedState>().clone();
    let gs = gs.borrow();
    let dom = match &gs.dom {
        Some(d) => d,
        None => return -1,
    };
    let mut cur = dom
        .get_node(NodeId::new(nid.max(0) as u32))
        .and_then(|n| n.parent);
    while let Some(id) = cur {
        let step = dom.with_node(id, |n| match &n.data {
            diting_dom::NodeData::Element { name, .. } if name.local.as_ref() == local => {
                (true, None)
            }
            _ => (false, n.parent),
        });
        match step {
            Some((true, _)) => return id.raw() as i32,
            Some((false, parent)) => cur = parent,
            None => return -1,
        }
    }
    -1
}

fn tree_node<R>(
    state: &OpState,
    nid: i32,
    missing: impl FnOnce() -> R,
    read: impl FnOnce(&DomTree, &DomNode) -> R,
) -> R {
    if nid < 0 {
        return missing();
    }
    let gs = state.borrow::<SharedState>().clone();
    let gs = gs.borrow();
    let dom = match &gs.dom {
        Some(d) => d,
        None => return missing(),
    };
    dom.with_node(NodeId::new(nid as u32), |n| read(dom, n))
        .unwrap_or_else(missing)
}

/// Nullable string return for form live-value reads: absent (null) and
/// empty-valued ("") are different answers, and the op framework's string
/// channel has no Option shape — the object channel constructs either side
/// directly.
pub(super) struct NullableStr(Option<String>);

impl ToV8Object for NullableStr {
    fn to_v8_object<'a, 'i>(
        self,
        scope: &mut v8::PinScope<'a, 'i>,
    ) -> Result<v8::Local<'a, v8::Value>, EncodeError> {
        match self.0 {
            Some(s) => {
                let v = v8::String::new(scope, &s).ok_or(EncodeError("str alloc"))?;
                Ok(v.into())
            }
            None => Ok(v8::null(scope).into()),
        }
    }
}

static KNOWN_HTML_LOCAL_NAMES: std::sync::OnceLock<[diting_html5ever::LocalName; 111]> =
    std::sync::OnceLock::new();

#[inline]
pub(super) fn create_known_html_element_shared(gs: &SharedState, tag_id: u8) -> i32 {
    if tag_id == 0 || usize::from(tag_id) > 111 {
        return -1;
    }
    let table = KNOWN_HTML_LOCAL_NAMES.get_or_init(|| {
        std::array::from_fn(|i| {
            let lower = diting_runtime::dom_wrapper::html_tag_pair((i + 1) as u8)
                .map(|(lo, _)| lo)
                .unwrap_or("");
            diting_html5ever::LocalName::from(lower)
        })
    });
    let gs = gs.borrow();
    let Some(dom) = &gs.dom else {
        return -1;
    };
    let local = table[(tag_id - 1) as usize].clone();
    let is_base = local.as_str() == "base";
    dom.new_plain_html_element(local, is_base).raw() as i32
}

pub(super) fn create_element_shared(gs: &SharedState, name: &str, ns: &str) -> i32 {
    let gs = gs.borrow();
    let Some(dom) = &gs.dom else {
        return -1;
    };
    let ns = if ns == "http://www.w3.org/1999/xhtml" {
        diting_html5ever::ns!(html)
    } else {
        diting_html5ever::Namespace::from(ns)
    };
    dom.new_node(NodeData::Element {
        name: diting_html5ever::QualName::new(None, ns, diting_html5ever::LocalName::from(name)),
        attrs: vec![],
        template_contents: None,
        mathml_annotation_xml_integration_point: false,
        live_value: None,
        live_checked: None,
        live_indeterminate: false,
    })
    .raw() as i32
}

#[diting_op]
pub(super) fn op_create_processing_instruction(
    state: &OpState,
    #[string] target: String,
    #[string] data: String,
) -> i32 {
    let gs = state.borrow::<SharedState>().clone();
    let gs = gs.borrow();
    let dom = match &gs.dom {
        Some(d) => d,
        None => return -1,
    };
    dom.new_node(NodeData::ProcessingInstruction { target, data })
        .raw() as i32
}

#[diting_op]
pub(super) fn op_create_doctype(
    state: &OpState,
    #[string] name: String,
    #[string] public_id: String,
    #[string] system_id: String,
) -> i32 {
    let gs = state.borrow::<SharedState>().clone();
    let gs = gs.borrow();
    let dom = match &gs.dom {
        Some(d) => d,
        None => return -1,
    };
    dom.new_node(NodeData::Doctype {
        name,
        public_id,
        system_id,
    })
    .raw() as i32
}

pub(super) fn set_attribute_shared(
    gs: &SharedState,
    nid: i32,
    name: &str,
    value: &str,
    ns: &str,
) -> super::dom_cmds::SetAttrWrite {
    let nid = NodeId::new(nid.max(0) as u32);
    let gsr = gs.borrow();
    let Some(dom) = &gsr.dom else {
        return super::dom_cmds::SetAttrWrite::default();
    };
    #[cfg(feature = "screenshot")]
    set_attr_layout_triage_ref(&gsr, dom, nid, name, value, ns);
    let ns_opt = if ns.is_empty() { None } else { Some(ns) };
    super::dom_cmds::set_attribute_impl(&gsr, dom, nid, name, value, ns_opt)
}

pub(super) fn remove_attribute_shared(
    gs: &SharedState,
    nid: i32,
    name: &str,
    has_ns: bool,
    ns: &str,
) -> super::dom_cmds::SetAttrWrite {
    let nid = NodeId::new(nid.max(0) as u32);
    let gsr = gs.borrow();
    let Some(dom) = &gsr.dom else {
        return super::dom_cmds::SetAttrWrite::default();
    };
    #[cfg(feature = "screenshot")]
    {
        if !dom.is_connected(nid) {
            gsr.drop_iframe_layout();
        } else {
            let present = has_ns
                || dom
                    .with_node(nid, |n| n.get_attribute(name).is_some())
                    .unwrap_or(false);
            if present {
                let inert = {
                    let names = gsr.attr_selector_names.borrow();
                    attr_write_is_layout_inert(name, names.as_ref())
                };
                if !inert {
                    if name.eq_ignore_ascii_case("class") || name.eq_ignore_ascii_case("id") {
                        gsr.drop_paint_only();
                    } else {
                        gsr.drop_layout();
                    }
                }
            }
        }
    }
    let ns_opt = if ns.is_empty() { None } else { Some(ns) };
    super::dom_cmds::remove_attribute_impl(&gsr, dom, nid, name, has_ns, ns_opt)
}

pub(super) fn set_text_content_shared(gs: &SharedState, nid: i32, text: &str) -> bool {
    let nid = NodeId::new(nid.max(0) as u32);
    let gs = gs.borrow();
    let Some(dom) = &gs.dom else {
        return false;
    };
    #[cfg(feature = "screenshot")]
    {
        if !dom.is_connected(nid) {
            gs.drop_iframe_layout();
        } else {
            let same = dom
                .with_node(nid, |n| match &n.data {
                    NodeData::Text { contents } => contents == text,
                    _ => false,
                })
                .unwrap_or(false);
            if !same {
                gs.drop_layout();
            }
        }
    }
    super::dom_cmds::set_text_content_impl(&gs, dom, nid, text)
}

/// Form control dirty value (`NodeData::Element::live_value`), single-sourced
/// in Rust so JS accessors, CSS selectors, and paint share one copy.
#[diting_op]
#[object]
pub(super) fn op_get_live_value(
    state: &OpState,
    nid: i32,
) -> Result<NullableStr, deno_error::JsErrorBox> {
    Ok(tree_node(
        state,
        nid,
        || NullableStr(None),
        |_, n| NullableStr(n.live_value().map(str::to_string)),
    ))
}

fn mutate_live_node(state: &OpState, nid: i32, f: impl FnOnce(&DomTree, NodeId)) {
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
        f(dom, nid);
        dom.note_live_change();
    }
}

#[diting_op]
pub(super) fn op_set_live_value(state: &OpState, nid: i32, #[string] value: String) {
    mutate_live_node(state, nid, |dom, id| {
        dom.with_node_mut(id, |n| n.set_live_value(value));
    });
}

/// Form control dirty checkedness (`-1` = unset, `0` = false, `1` = true).
#[diting_op]
pub(super) fn op_get_live_checked(state: &OpState, nid: i32) -> i32 {
    tree_node(
        state,
        nid,
        || -1,
        |_, n| match n.live_checked() {
            None => -1,
            Some(false) => 0,
            Some(true) => 1,
        },
    )
}

#[diting_op]
pub(super) fn op_set_live_checked(state: &OpState, nid: i32, checked: bool) {
    mutate_live_node(state, nid, |dom, id| {
        dom.with_node_mut(id, |n| n.set_live_checked(checked));
    });
}

#[diting_op]
pub(super) fn op_get_live_indeterminate(state: &OpState, nid: i32) -> bool {
    tree_node(state, nid, || false, |_, n| n.live_indeterminate())
}

#[diting_op]
pub(super) fn op_set_live_indeterminate(state: &OpState, nid: i32, indeterminate: bool) {
    mutate_live_node(state, nid, |dom, id| {
        dom.with_node_mut(id, |n| n.set_live_indeterminate(indeterminate));
    });
}

pub(super) fn get_scroll_axis_shared(
    gs: &SharedState,
    nid: i32,
    is_root: bool,
    y_axis: bool,
) -> f64 {
    let gs = gs.borrow();
    #[cfg(feature = "screenshot")]
    if is_root {
        return (if y_axis {
            gs.scroll_offset.1
        } else {
            gs.scroll_offset.0
        }) as f64;
    }
    #[cfg(not(feature = "screenshot"))]
    let _ = is_root;
    let Some(dom) = &gs.dom else {
        return 0.0;
    };
    dom.node_scroll(NodeId::new(nid.max(0) as u32))[usize::from(y_axis)] as f64
}

fn set_scroll_axis(state: &OpState, nid: i32, is_root: bool, val: f64, y_axis: bool) -> bool {
    let nv = if val.is_finite() && val > 0.0 {
        val as f32
    } else {
        0.0
    };
    let gs = state.borrow::<SharedState>().clone();
    #[cfg(feature = "screenshot")]
    if is_root {
        let mut gs = gs.borrow_mut();
        let slot = if y_axis {
            &mut gs.scroll_offset.1
        } else {
            &mut gs.scroll_offset.0
        };
        let changed = *slot != nv;
        *slot = nv;
        return changed;
    }
    #[cfg(not(feature = "screenshot"))]
    let _ = is_root;
    let gs = gs.borrow();
    let Some(dom) = &gs.dom else {
        return false;
    };
    let id = NodeId::new(nid.max(0) as u32);
    let cur = dom.node_scroll(id);
    if cur[usize::from(y_axis)] == nv {
        return false;
    }
    if y_axis {
        dom.set_node_scroll(id, cur[0], nv);
    } else {
        dom.set_node_scroll(id, nv, cur[1]);
    }
    true
}

/// Single-source scroll offsets: viewport root lives in `SharedState::scroll_offset`
/// (screenshot) or `DomTree::scroll_offsets`, and element scrollers live in
/// `DomTree::scroll_offsets`. No JS `_scrollLeft`/`_scrollTop` mirror exists.
#[diting_op]
pub(super) fn op_set_scroll_x(state: &OpState, nid: i32, is_root: bool, x: f64) -> bool {
    set_scroll_axis(state, nid, is_root, x, false)
}

#[diting_op]
pub(super) fn op_set_scroll_y(state: &OpState, nid: i32, is_root: bool, y: f64) -> bool {
    set_scroll_axis(state, nid, is_root, y, true)
}

pub(super) struct NodeIdList(Vec<i32>);

impl ToV8Object for NodeIdList {
    fn to_v8_object<'a, 'i>(
        self,
        scope: &mut v8::PinScope<'a, 'i>,
    ) -> Result<v8::Local<'a, v8::Value>, EncodeError> {
        let elements = self
            .0
            .iter()
            .map(|nid| v8::Integer::new(scope, *nid).into())
            .collect::<Vec<v8::Local<v8::Value>>>();
        Ok(v8::Array::new_with_elements(scope, &elements).into())
    }
}

pub(super) struct NullableNodeIdList(Option<Vec<i32>>);

impl ToV8Object for NullableNodeIdList {
    fn to_v8_object<'a, 'i>(
        self,
        scope: &mut v8::PinScope<'a, 'i>,
    ) -> Result<v8::Local<'a, v8::Value>, EncodeError> {
        match self.0 {
            Some(ids) => NodeIdList(ids).to_v8_object(scope),
            None => Ok(v8::null(scope).into()),
        }
    }
}

/// Native hit-test for `document.elementFromPoint` / `elementsFromPoint`.
/// Returns front-to-back matching element `NodeId`s when a layout run is
/// available (`screenshot` feature), or `null` to fall back to the JS grid.
#[diting_op]
#[object]
pub(super) fn op_hit_test_point(
    state: &OpState,
    x: f64,
    y: f64,
) -> Result<NullableNodeIdList, deno_error::JsErrorBox> {
    #[cfg(feature = "screenshot")]
    {
        let gs = state.borrow::<SharedState>().clone();
        let gs = gs.borrow();
        let Some(dom) = &gs.dom else {
            return Ok(NullableNodeIdList(None));
        };
        Ok(NullableNodeIdList(hit_test_point_impl(
            &gs, dom, x as f32, y as f32,
        )))
    }
    #[cfg(not(feature = "screenshot"))]
    {
        let _ = (state, x, y);
        Ok(NullableNodeIdList(None))
    }
}

fn child_id_list(state: &OpState, nid: i32, elements_only: bool) -> NodeIdList {
    tree_node(
        state,
        nid,
        || NodeIdList(Vec::new()),
        |dom, _| {
            let nid = NodeId::new(nid.max(0) as u32);
            NodeIdList(
                dom.children(nid)
                    .into_iter()
                    .filter(|id| {
                        !elements_only || dom.get_node(*id).map(|n| n.is_element()).unwrap_or(false)
                    })
                    .map(|id| id.raw() as i32)
                    .collect(),
            )
        },
    )
}

#[diting_op]
#[object]
pub(super) fn op_element_children(
    state: &OpState,
    nid: i32,
) -> Result<NodeIdList, deno_error::JsErrorBox> {
    Ok(child_id_list(state, nid, true))
}

/// Zero-allocation element child/sibling queries (`childElementCount`,
/// `firstElementChild`, `lastElementChild`, `hasElementChild`,
/// `nextElementSibling`, `previousElementSibling`).
/// `mode`: 0=count, 1=first, 2=last, 3=has_any (0|1), 4=next_sib, 5=prev_sib.
#[diting_op]
pub(super) fn op_element_nav(state: &OpState, nid: i32, mode: i32) -> i32 {
    let default = if matches!(mode, 0 | 3) { 0 } else { -1 };
    if nid < 0 {
        return default;
    }
    let gs = state.borrow::<SharedState>().clone();
    let gs = gs.borrow();
    let Some(dom) = &gs.dom else {
        return default;
    };
    let id = NodeId::new(nid as u32);
    match mode {
        0 => dom.child_element_count(id) as i32,
        1 => dom.first_element_child(id).map_or(-1, |n| n.raw() as i32),
        2 => dom.last_element_child(id).map_or(-1, |n| n.raw() as i32),
        3 => i32::from(dom.has_element_child(id)),
        4 => dom.next_element_sibling(id).map_or(-1, |n| n.raw() as i32),
        5 => dom.prev_element_sibling(id).map_or(-1, |n| n.raw() as i32),
        _ => default,
    }
}

/// Attach a native shadow root to a host element (`Element.prototype.attachShadow`).
/// Returns the root's node id, or -2 when the host already has a shadow root
/// (JS maps that to the spec's NotSupportedError) and -1 for any other failure
/// (missing DOM, non-element host, bad mode).
#[diting_op]
pub(super) fn op_shadow_attach(state: &OpState, host_nid: u32, #[string] mode: String) -> i32 {
    let gs = state.borrow::<SharedState>().clone();
    let gs = gs.borrow();
    let dom = match &gs.dom {
        Some(d) => d,
        None => return -1,
    };
    let mode = match mode.as_str() {
        "open" => ShadowRootMode::Open,
        "closed" => ShadowRootMode::Closed,
        _ => return -1,
    };
    match dom.attach_shadow_root(NodeId::new(host_nid), mode) {
        Ok(root) => root.raw() as i32,
        Err(AttachShadowError::HostAlreadyHasShadowRoot) => -2,
        Err(_) => -1,
    }
}

#[diting_op]
#[string]
pub(super) fn op_dom(
    state: &OpState,
    #[string] cmd: String,
    #[string] arg1: String,
    #[string] arg2: String,
) -> String {
    // Anti-panic boundary: a panic in a DOM op would unwind through deno_core
    // into V8's FFI frame, where V8_Fatal calls abort(3) and takes the whole
    // engine (and every CDP client) down. Catch it so one malformed selector or
    // inconsistent tree node degrades to a null result for that single call.
    // No per-call clone: on the happy path this is just a landing pad, so the
    // hot DOM path (querySelector/getAttribute/...) pays nothing measurable.
    let shared = state.borrow::<SharedState>().clone();
    op_dom_shared_catch(&shared, cmd, arg1, arg2)
}

pub(super) fn op_dom_shared_catch(
    shared: &SharedState,
    cmd: String,
    arg1: String,
    arg2: String,
) -> String {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        op_dom_inner(shared, cmd, arg1, arg2)
    }))
    .unwrap_or_else(|_| {
        tracing::error!("op_dom panicked; returning null");
        "null".to_string()
    })
}

pub(super) fn op_dom_inner(gs_rc: &SharedState, cmd: String, arg1: String, arg2: String) -> String {
    if cmd == "font_table" {
        return crate::font_tables::lookup(&arg1, &arg2);
    }
    #[cfg(feature = "screenshot")]
    drop_layout_on_write(gs_rc, &cmd, &arg1, &arg2);
    let (arg1, arg2) = match dom_cmd_mut_state(gs_rc, &cmd, arg1, arg2) {
        Ok(answer) => return answer,
        Err(args) => args,
    };
    let gs = gs_rc.borrow();
    // The history seed answers without a DOM tree and must survive the
    // no-dom guard: bootstrap reads these to re-seed its history stack
    // before any page script runs (obscura#1105).
    if cmd == "history_pos" {
        return gs.document.history_pos().to_string();
    }
    if cmd == "history_total" {
        return gs.document.history_total().to_string();
    }
    if cmd == "nav_activation" {
        return gs.document.nav_activation();
    }
    if cmd == "history_urls" {
        return gs.document.history_urls();
    }
    let dom = match &gs.dom {
        Some(d) => d,
        None => return "null".to_string(),
    };

    dom_cmd_tree(&gs, dom, &cmd, arg1, arg2)
        .or_else(|(arg1, arg2)| dom_cmd_attr_state(&gs, dom, &cmd, arg1, arg2))
        .or_else(|(arg1, arg2)| dom_cmd_mutate(&gs, dom, &cmd, arg1, arg2))
        .or_else(|(arg1, arg2)| dom_cmd_create(&gs, dom, &cmd, arg1, arg2))
        .or_else(|(arg1, arg2)| dom_cmd_sheets(&gs, dom, &cmd, arg1, arg2))
        .or_else(|(arg1, arg2)| dom_cmd_geometry(&gs, dom, &cmd, arg1, arg2))
        .or_else(|(arg1, arg2)| dom_cmd_scroll_style(&gs, dom, &cmd, arg1, arg2))
        .unwrap_or_else(|_| "null".into())
}

/// Style/tree writes don't all bump the DomTree epoch (attribute-level
/// mutations don't allocate nodes), so the memoized layout run must be
/// dropped explicitly at the write commands — the bootstrap mirrors
/// this set as _DOM_MUTATION_COMMANDS for its getComputedStyle
/// snapshot epoch, and both sides see the same op_dom traffic through
/// the same choke point.
/// The set_attribute arm of drop_layout_on_write, factored for the typed op
/// (Phase 5 刀11): same decision chain — style byte-identity skips all
/// invalidation, transform/opacity-only style writes and class/id writes
/// drop paint but keep the solve, inert attributes skip unless a loaded
/// selector references the name, everything else drops layout. Runs
/// pre-write: the identity/paint diffs read the OLD attribute still on the
/// node. The value here is the clean typed argument — the legacy packed
/// wire's trailing NUL-namespace tail never corrupts the style compare.
#[cfg(feature = "screenshot")]
fn set_attr_layout_triage_ref(
    gsr: &super::state::JsState,
    dom: &diting_dom::DomTree,
    nid: NodeId,
    name: &str,
    value: &str,
    ns: &str,
) {
    if !gsr.has_layout_observers() {
        return;
    }
    if !dom.is_connected(nid) {
        gsr.drop_iframe_layout();
        return;
    }
    let is_style = name.eq_ignore_ascii_case("style");
    let paint_only = if ns.is_empty() {
        let (unchanged, po) = dom
            .with_node(nid, |n| {
                let old = n.get_attribute(name);
                if old == Some(value) {
                    (true, false)
                } else if is_style {
                    (false, style_write_is_paint_only(old, Some(value)))
                } else {
                    (false, false)
                }
            })
            .unwrap_or((false, false));
        if unchanged {
            return;
        }
        po
    } else {
        is_style && style_write_is_paint_only(None, Some(value))
    };
    let inert = {
        let names = gsr.attr_selector_names.borrow();
        attr_write_is_layout_inert(name, names.as_ref())
    };
    let class_or_id = name.eq_ignore_ascii_case("class") || name.eq_ignore_ascii_case("id");
    if !inert {
        if paint_only || class_or_id {
            gsr.drop_paint_only();
        } else {
            gsr.drop_layout();
        }
    }
}

#[cfg(feature = "screenshot")]
pub(super) fn drop_layout_on_write(gs: &SharedState, cmd: &str, arg1: &str, _arg2: &str) {
    if matches!(
        cmd,
        "set_inner_html" | "set_html_unsafe" | "set_contextual_fragment"
    ) {
        let gsr = gs.borrow();
        let connected = arg1
            .split(':')
            .next()
            .and_then(|s| s.parse::<u32>().ok())
            .map(NodeId::new)
            .is_some_and(|nid| gsr.dom.as_ref().is_some_and(|d| d.is_connected(nid)));
        if connected {
            gsr.drop_layout();
        } else {
            gsr.drop_iframe_layout();
        }
        return;
    }
    if matches!(cmd, "set_focused" | "set_selection") {
        gs.borrow().drop_layout();
    }
}

/// `op_dom` commands that write shared state through a mutable borrow
/// (viewport, media env, root scroll, CSS clock, transition registry), so
/// they answer before the read-only borrow the families share.
#[cfg_attr(not(feature = "screenshot"), allow(unused_variables))]
pub(super) fn dom_cmd_mut_state(gs: &SharedState, cmd: &str, arg1: String, arg2: String) -> DomCmd {
    // Persona viewport: needs a mutable borrow, so it runs before the main
    // read-only `gs` alias below (same pattern as set_document_title).
    #[cfg(feature = "screenshot")]
    if cmd == "set_viewport" {
        let w = arg1.parse::<f32>().unwrap_or(1920.0);
        let h = arg2.parse::<f32>().unwrap_or(1000.0);
        if w.is_finite() && w > 0.0 && h.is_finite() && h > 0.0 {
            let mut gs = gs.borrow_mut();
            gs.viewport = (w, h);
            // Any rects memoized under the old ICB are stale now.
            gs.drop_layout();
        }
        return Ok("ok".into());
    }
    // Emulated media environment from CDP `Emulation.setEmulatedMedia`
    // (Playwright's page.emulateMedia). The bootstrap recomputes its
    // matchMedia tables first and then pushes the same pairs here, so the
    // cascade face and the script face flip together; @media arms re-parse
    // on the next layout run.
    #[cfg(feature = "screenshot")]
    if cmd == "set_media_env" {
        let features: Vec<(String, String)> = serde_json::from_str(&arg1).unwrap_or_default();
        let media_type = if arg2.eq_ignore_ascii_case("print") {
            diting_css::CssMediaType::Print
        } else {
            diting_css::CssMediaType::Screen
        };
        {
            let mut gs = gs.borrow_mut();
            gs.media_type = media_type;
            gs.media_overrides.features = features;
            gs.drop_layout();
        }
        return Ok("ok".into());
    }
    // CSS animation clock, driven by the video pump. Negative/NaN rejected;
    // t=0 (the pre-delay state) is a legal sample.
    #[cfg(feature = "screenshot")]
    if cmd == "set_css_time" {
        let t = arg1.parse::<f64>().unwrap_or(f64::NAN);
        if t.is_finite() && t >= 0.0 {
            let mut gs = gs.borrow_mut();
            if gs.css_time != Some(t) {
                gs.css_time = Some(t);
                gs.drop_paint_only();
            }
        }
        return Ok("ok".into());
    }
    // Transition registry (JS face detects the trigger and hands us the
    // before/after computed values). The a2 slot carries a JSON blob —
    // _domRaw only forwards two args. start=0 on the video timeline: page
    // scripts run once during settle, so a registered transition plays from
    // the pump's t=0. Live screenshots keep css_time=None and the sampler
    // no-ops (end state stands) — the settled-posture collapse.
    #[cfg(feature = "screenshot")]
    if cmd == "add_css_transition" {
        let Some(nid) = arg1.parse::<u32>().ok().map(NodeId::new) else {
            return Ok("ok".into());
        };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&arg2) else {
            return Ok("ok".into());
        };
        let Some(prop) = v
            .get("prop")
            .and_then(|x| x.as_str())
            .map(|s| s.to_ascii_lowercase())
        else {
            return Ok("ok".into());
        };
        let parse_val = |name: &str, s: &str| -> Option<diting_css::TransitionValue> {
            match name {
                "opacity" => s
                    .trim()
                    .parse::<f32>()
                    .ok()
                    .filter(|n| n.is_finite())
                    .map(|n| diting_css::TransitionValue::Opacity(n.clamp(0.0, 1.0))),
                "color" | "background-color" => diting_css::parse_color(s).map(|c| {
                    diting_css::TransitionValue::Color([
                        c.0 as f32, c.1 as f32, c.2 as f32, c.3 as f32,
                    ])
                }),
                // The computed snapshot is "none" or a `matrix(...)` string;
                // `none` maps to the identity-side arm of lerp_transform so
                // none↔matrix transitions still interpolate. A percentage
                // translate has no used value at snapshot time (the computed
                // table omits it) and fails to parse — no transition.
                "transform" => {
                    let s = s.trim();
                    if s == "none" || s.is_empty() {
                        Some(diting_css::TransitionValue::Transform(None))
                    } else {
                        diting_css::parse_transform(s)
                            .map(|t| diting_css::TransitionValue::Transform(Some(t)))
                    }
                }
                _ => None,
            }
        };
        let (Some(from), Some(to)) = (
            v.get("from")
                .and_then(|x| x.as_str())
                .and_then(|s| parse_val(&prop, s)),
            v.get("to")
                .and_then(|x| x.as_str())
                .and_then(|s| parse_val(&prop, s)),
        ) else {
            return Ok("ok".into());
        };
        let duration = (v.get("duration").and_then(|x| x.as_f64()).unwrap_or(0.0) as f32) / 1000.0;
        let delay = (v.get("delay").and_then(|x| x.as_f64()).unwrap_or(0.0) as f32) / 1000.0;
        if !duration.is_finite()
            || duration < 0.0
            || !delay.is_finite()
            || delay < 0.0
            || duration + delay <= 0.0
        {
            return Ok("ok".into());
        }
        let easing = v
            .get("easing")
            .and_then(|x| x.as_str())
            .and_then(diting_css::parse_easing_token)
            .unwrap_or(diting_css::Easing::CubicBezier(0.25, 0.1, 0.25, 1.0));
        let gs = gs.borrow_mut();
        let mut list = gs.css_transitions.borrow_mut();
        // A re-trigger on the same (node, property) replaces the pending
        // entry; the cap bounds a page that spams writes every frame.
        list.retain(|tr| !(tr.nid == nid.raw() as usize && tr.property == prop));
        if list.len() >= 256 {
            list.remove(0);
        }
        list.push(diting_css::CssTransition {
            nid: nid.raw() as usize,
            property: prop,
            from,
            to,
            start: 0.0,
            duration,
            delay,
            easing,
        });
        drop(list);
        gs.drop_paint_only();
        return Ok("ok".into());
    }
    Err((arg1, arg2))
}

/// One `op_dom` family's answer, or the args handed back: not this
/// family's command, the dispatcher tries the next one.
pub(crate) type DomCmd = Result<String, (String, String)>;

/// Node-id args that fail to parse must NOT silently become node 0 (the
/// document root) — a fake-receiver call like
/// `Element.prototype.setHTMLUnsafe.call({})` would otherwise wipe the
/// whole document. Mutating commands no-op on an invalid id.
pub(crate) fn parse_nid(s: &str) -> Option<NodeId> {
    s.parse::<u32>().ok().map(NodeId::new)
}
