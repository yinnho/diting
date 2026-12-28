//! Native Rust V8 WAI-ARIA Accessibility Tree & AccName 1.2 engine (Wave L2).
//!
//! Single source of truth for both:
//! - CDP `Accessibility.{getFullAXTree,getRootAXNode,getPartialAXTree,queryAXTree}`
//!   (replaces `diting-browser/src/cdp/accessibility.rs::AX_JS`, 820L of JS)
//! - Session `/state` & `/snapshot` role and accessible-name computation
//!   (`interactive_state.rs`).

use std::collections::HashMap;
use std::time::Duration;

use serde_json::{Value, json};
use v8::Local;

use super::JsRuntime;
use super::subresource_boot::{
    call_method, el_get_attr, el_has_attr, get_bool, get_obj, get_prop, get_str_opt, s_val,
};

const MAX_AX_NODES: usize = 16_384;
const MAX_AX_DEPTH: usize = 256;
pub(super) const MAX_ID_REFS: usize = 64;
pub(super) const MAX_TEXT_DEPTH: usize = 128;
pub(super) const MAX_TEXT_NODES: usize = 4_096;
pub(super) const MAX_TEXT_LEN: usize = 65_536;

/// Sentinel error returned when `AxRequest::require_cdp_dom` is set and the
/// realm has not yet installed `globalThis.__diting_cdp.domInit`.
pub const AX_NO_DOM_HELPER: &str = "__diting_no_dom_helper";

#[derive(Clone, Debug)]
pub enum AxTarget {
    /// Root document, or a child iframe document identified by `child_frame_id`.
    Document { child_frame_id: Option<String> },
    /// Specific node resolved by CDP `nodeId`, `backendNodeId`, or `objectId`.
    Node {
        node_id: Option<i64>,
        backend_node_id: Option<i64>,
        object_id: Option<String>,
        session_id: Option<String>,
    },
}

#[derive(Clone, Debug)]
pub struct AxRequest {
    pub target: AxTarget,
    pub frame_id: String,
    /// `None` or `< 0` means unlimited depth; `0` means target node only.
    pub depth: Option<i64>,
    pub dom_next: i64,
    /// Optional `(accessibleName, role)` filter for `Accessibility.queryAXTree`.
    pub query: Option<(Option<String>, Option<String>)>,
    /// When true, synchronize `backendDOMNodeId` through the engine's private
    /// `diting#g:cdpDom` registry (returning [`AX_NO_DOM_HELPER`] if `domInit`
    /// is not yet installed).
    pub require_cdp_dom: bool,
}

#[derive(Clone, Debug)]
pub struct AxResponse {
    pub nodes: Vec<Value>,
    pub dom_next: i64,
}

mod accname;
mod dom_role;

pub(crate) use accname::compute_accessible_name;
pub(crate) use dom_role::compute_role;

use accname::{NameEnv, resolve_by_ids};
use dom_role::{
    AncestorState, compute_ancestor_state, effective_visibility, flat_children, get_style,
    is_content_vis_hidden, is_display_none_self, is_inert_self, is_skip_tag, node_type, norm_ascii,
    tag_upper,
};

fn compute_properties(
    scope: &mut v8::PinScope<'_, '_>,
    active_el: Option<Local<'_, v8::Object>>,
    el: Local<'_, v8::Object>,
    role: &str,
) -> Vec<Value> {
    let mut props = Vec::new();
    let tag = tag_upper(scope, el);
    if role == "heading" {
        let lvl = el_get_attr(scope, el, "aria-level")
            .and_then(|s| s.trim().parse::<i64>().ok())
            .filter(|&n| n >= 1)
            .unwrap_or(match tag.as_str() {
                "H1" => 1,
                "H2" => 2,
                "H3" => 3,
                "H4" => 4,
                "H5" => 5,
                "H6" => 6,
                _ => 2,
            });
        props.push(json!({ "name": "level", "value": { "type": "integer", "value": lvl } }));
    }
    let is_disabled = get_bool(scope, el, "disabled")
        || el_get_attr(scope, el, "aria-disabled").as_deref() == Some("true");
    if is_disabled {
        props.push(json!({ "name": "disabled", "value": { "type": "boolean", "value": true } }));
    }
    if matches!(role, "checkbox" | "radio" | "switch") || el_has_attr(scope, el, "aria-checked") {
        let chk = el_get_attr(scope, el, "aria-checked")
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                if get_bool(scope, el, "indeterminate") {
                    "mixed".to_string()
                } else if get_bool(scope, el, "checked") {
                    "true".to_string()
                } else {
                    "false".to_string()
                }
            });
        props.push(json!({ "name": "checked", "value": { "type": "tristate", "value": chk } }));
    }
    if matches!(role, "option" | "tab" | "treeitem") || el_has_attr(scope, el, "aria-selected") {
        let sel = match el_get_attr(scope, el, "aria-selected") {
            Some(s) => s == "true",
            None => get_bool(scope, el, "selected"),
        };
        props.push(json!({ "name": "selected", "value": { "type": "boolean", "value": sel } }));
    }
    if let Some(ae) = el_get_attr(scope, el, "aria-expanded") {
        props.push(
            json!({ "name": "expanded", "value": { "type": "boolean", "value": ae == "true" } }),
        );
    } else if tag == "DETAILS" {
        let open = el_has_attr(scope, el, "open");
        props.push(json!({ "name": "expanded", "value": { "type": "boolean", "value": open } }));
    }
    if active_el.is_some_and(|ae| ae.same_value(el.into())) {
        props.push(json!({ "name": "focused", "value": { "type": "boolean", "value": true } }));
    }
    if !is_disabled {
        let is_focusable = matches!(
            tag.as_str(),
            "BUTTON" | "INPUT" | "SELECT" | "TEXTAREA" | "OPTION" | "SUMMARY"
        ) || (matches!(tag.as_str(), "A" | "AREA")
            && el_has_attr(scope, el, "href"))
            || matches!(
                role,
                "option" | "tab" | "menuitem" | "menuitemcheckbox" | "menuitemradio" | "treeitem"
            )
            || el_has_attr(scope, el, "tabindex")
            || (el_has_attr(scope, el, "contenteditable")
                && el_get_attr(scope, el, "contenteditable").as_deref() != Some("false"));
        if is_focusable {
            props.push(json!({
                "name": "focusable",
                "value": { "type": "booleanOrUndefined", "value": true }
            }));
        }
    }
    if get_bool(scope, el, "required")
        || el_get_attr(scope, el, "aria-required").as_deref() == Some("true")
    {
        props.push(json!({ "name": "required", "value": { "type": "boolean", "value": true } }));
    }
    if get_bool(scope, el, "readOnly")
        || el_get_attr(scope, el, "aria-readonly").as_deref() == Some("true")
    {
        props.push(json!({ "name": "readonly", "value": { "type": "boolean", "value": true } }));
    }
    if el_get_attr(scope, el, "aria-modal").as_deref() == Some("true") {
        props.push(json!({ "name": "modal", "value": { "type": "boolean", "value": true } }));
    }
    if let Some(ap) = el_get_attr(scope, el, "aria-pressed") {
        props.push(json!({ "name": "pressed", "value": { "type": "tristate", "value": ap } }));
    }
    if let Some(ai) = el_get_attr(scope, el, "aria-invalid")
        && ai != "false"
    {
        props.push(json!({ "name": "invalid", "value": { "type": "token", "value": ai } }));
    }
    if role == "link" && el_has_attr(scope, el, "href") {
        let url = get_str_opt(scope, el, "href")
            .filter(|s| !s.is_empty())
            .or_else(|| el_get_attr(scope, el, "href"))
            .unwrap_or_default();
        props.push(json!({ "name": "url", "value": { "type": "string", "value": url } }));
    }
    props
}

fn compute_value(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    role: &str,
) -> Option<String> {
    if let Some(avt) = el_get_attr(scope, el, "aria-valuetext") {
        return Some(avt);
    }
    if let Some(avn) = el_get_attr(scope, el, "aria-valuenow") {
        return Some(avn);
    }
    let tag = tag_upper(scope, el);
    if tag == "INPUT" {
        let tp = el_get_attr(scope, el, "type")
            .unwrap_or_else(|| "text".to_string())
            .to_ascii_lowercase();
        if !matches!(
            tp.as_str(),
            "button" | "submit" | "reset" | "checkbox" | "radio"
        ) {
            return Some(get_str_opt(scope, el, "value").unwrap_or_default());
        }
    }
    if tag == "TEXTAREA" {
        return Some(get_str_opt(scope, el, "value").unwrap_or_default());
    }
    if tag == "SELECT" {
        let idx = get_prop(scope, el, "selectedIndex")
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(-1);
        if idx >= 0
            && let Some(opt) = get_obj(scope, el, "options")
                .and_then(|opts| opts.get_index(scope, idx as u32))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let v = get_str_opt(scope, opt, "textContent")
                .filter(|s| !s.is_empty())
                .or_else(|| get_str_opt(scope, opt, "value"))
                .unwrap_or_default();
            return Some(v);
        }
        return Some(get_str_opt(scope, el, "value").unwrap_or_default());
    }
    if role == "progressbar" || role == "meter" {
        return Some(el_get_attr(scope, el, "value").unwrap_or_default());
    }
    None
}

#[derive(Clone, Copy, Default)]
struct AxStyleFlags {
    display_none: bool,
    display_contents: bool,
    display_explicit: bool,
    vis_hidden: Option<bool>,
    cv_hidden: bool,
}

struct AxBuilder<'s> {
    global: Local<'s, v8::Object>,
    doc: Local<'s, v8::Object>,
    active_el: Option<Local<'s, v8::Object>>,
    cdp_dom: Option<Local<'s, v8::Object>>,
    cdp_dom_id_fn: Option<Local<'s, v8::Function>>,
    ax_styles: HashMap<i32, AxStyleFlags>,
    next_fallback_id: i64,
    frame_id: String,
    depth_limit: Option<i64>,
    seen: Local<'s, v8::Set>,
    label_cache: Local<'s, v8::Map>,
    nodes: Vec<Value>,
}

impl<'s> AxBuilder<'s> {
    fn backend_id(&mut self, scope: &mut v8::PinScope<'_, '_>, node: Local<'_, v8::Object>) -> i64 {
        if let (Some(dom), Some(id_fn)) = (self.cdp_dom, self.cdp_dom_id_fn) {
            v8::tc_scope!(let tc, scope);
            let res = id_fn
                .call(tc, dom.into(), &[node.into()])
                .and_then(|v| v.integer_value(tc));
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            } else if let Some(bid) = res {
                return bid;
            }
        } else if let Some(dom) = self.cdp_dom {
            v8::tc_scope!(let tc, scope);
            let res = call_method(tc, dom, "id", &[node.into()]).and_then(|v| v.integer_value(tc));
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            } else if let Some(bid) = res {
                return bid;
            }
        }
        if let Some(nid) = diting_webidl::dom_wrapper::dom_node_nid(scope, node).filter(|&n| n >= 0)
        {
            return i64::from(nid) + 1;
        }
        let id = self.next_fallback_id;
        self.next_fallback_id += 1;
        id
    }

    fn final_dom_next(&self, scope: &mut v8::PinScope<'_, '_>) -> i64 {
        if let Some(dom) = self.cdp_dom
            && let Some(n) = get_obj(scope, dom, "reg")
                .and_then(|reg| get_prop(scope, reg, "backendNext"))
                .and_then(|v| v.integer_value(scope))
        {
            return n;
        }
        self.next_fallback_id
    }

    fn can_descend(&self, cur_depth: usize) -> bool {
        if cur_depth >= MAX_AX_DEPTH {
            return false;
        }
        match self.depth_limit {
            None => true,
            Some(lim) if lim < 0 => true,
            Some(lim) => (cur_depth as i64) < lim,
        }
    }

    fn build_node(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        node: Local<'_, v8::Object>,
        parent_id: Option<&str>,
        cur_depth: usize,
        anc: AncestorState,
    ) -> Vec<String> {
        if cur_depth > MAX_AX_DEPTH || self.nodes.len() >= MAX_AX_NODES {
            return Vec::new();
        }
        if self.seen.has(scope, node.into()).unwrap_or(false) {
            return Vec::new();
        }
        let _ = self.seen.add(scope, node.into());

        let nt = node_type(scope, node);
        if nt == 11 {
            for kid in flat_children(scope, node) {
                if self.nodes.len() >= MAX_AX_NODES {
                    break;
                }
                self.build_node(scope, kid, parent_id, cur_depth, anc);
            }
            return Vec::new();
        }

        let bid = self.backend_id(scope, node);
        let nid = bid.to_string();

        if nt == 9 {
            let title = get_str_opt(scope, node, "title").unwrap_or_default();
            let idx = self.nodes.len();
            self.nodes.push(json!({
                "nodeId": nid,
                "ignored": false,
                "role": { "type": "role", "value": "RootWebArea" },
                "name": { "type": "computedString", "value": title },
                "properties": [{ "name": "focusable", "value": { "type": "booleanOrUndefined", "value": true } }],
                "childIds": [],
                "backendDOMNodeId": bid,
                "frameId": self.frame_id,
            }));
            let mut child_ids = Vec::new();
            if self.can_descend(cur_depth) {
                for c in flat_children(scope, node) {
                    if self.nodes.len() >= MAX_AX_NODES {
                        break;
                    }
                    if node_type(scope, c) == 1 && !is_skip_tag(&tag_upper(scope, c)) {
                        child_ids.extend(self.build_node(
                            scope,
                            c,
                            Some(&nid),
                            cur_depth + 1,
                            AncestorState::default(),
                        ));
                    }
                }
            }
            if let Some(obj) = self.nodes[idx].as_object_mut() {
                obj.insert(
                    "childIds".into(),
                    Value::Array(child_ids.into_iter().map(Value::String).collect()),
                );
            }
            return vec![nid];
        }

        if nt == 3 {
            let txt = norm_ascii(&get_str_opt(scope, node, "nodeValue").unwrap_or_default());
            if txt.is_empty() {
                return Vec::new();
            }
            let ignored = anc.aria_hidden || anc.inert || anc.not_rendered || anc.vis_hidden;
            let mut obj = serde_json::Map::new();
            obj.insert("nodeId".into(), Value::String(nid.clone()));
            obj.insert("ignored".into(), Value::Bool(ignored));
            obj.insert(
                "role".into(),
                json!({ "type": "internalRole", "value": "StaticText" }),
            );
            obj.insert(
                "name".into(),
                json!({ "type": "computedString", "value": txt }),
            );
            obj.insert("properties".into(), Value::Array(Vec::new()));
            obj.insert("childIds".into(), Value::Array(Vec::new()));
            if let Some(pid) = parent_id {
                obj.insert("parentId".into(), Value::String(pid.to_string()));
            }
            obj.insert("backendDOMNodeId".into(), Value::from(bid));
            if ignored {
                let reason = if anc.aria_hidden {
                    "ariaHiddenSubtree"
                } else if anc.not_rendered {
                    "notRendered"
                } else {
                    "notVisible"
                };
                obj.insert(
                    "ignoredReasons".into(),
                    json!([{ "name": reason, "value": { "type": "boolean", "value": true } }]),
                );
            }
            self.nodes.push(Value::Object(obj));
            return vec![nid];
        }

        if nt != 1 {
            return Vec::new();
        }
        let tag = tag_upper(scope, node);
        if is_skip_tag(&tag) {
            return Vec::new();
        }

        let fast_flags = (!self.ax_styles.is_empty())
            .then(|| diting_webidl::dom_wrapper::dom_node_nid(scope, node))
            .flatten()
            .and_then(|nid| self.ax_styles.get(&nid).copied());
        let (vis_hidden, self_display_none, cv_hidden) = if let Some(fl) = fast_flags {
            let vis = fl.vis_hidden.unwrap_or(anc.vis_hidden);
            let disp_none = if tag == "OPTION" || tag == "OPTGROUP" {
                false
            } else if fl.display_none
                || (tag == "INPUT"
                    && el_get_attr(scope, node, "type")
                        .unwrap_or_default()
                        .eq_ignore_ascii_case("hidden"))
            {
                true
            } else if el_has_attr(scope, node, "hidden") {
                !el_get_attr(scope, node, "hidden")
                    .unwrap_or_default()
                    .eq_ignore_ascii_case("until-found")
                    && !fl.display_explicit
            } else {
                false
            };
            let cv = !fl.display_contents && fl.cv_hidden;
            (vis, disp_none, cv)
        } else {
            let cs = get_style(scope, self.global, node);
            let vis = effective_visibility(scope, node, cs, anc.vis_hidden);
            let disp = is_display_none_self(scope, node, cs);
            let cv = is_content_vis_hidden(scope, node, cs);
            (vis, disp, cv)
        };
        let not_rendered = anc.not_rendered || self_display_none;
        let self_inert = is_inert_self(scope, node);
        let inert = anc.inert || self_inert;
        let self_aria_hidden = el_get_attr(scope, node, "aria-hidden").as_deref() == Some("true");
        let aria_hidden = anc.aria_hidden || self_aria_hidden;

        let child_anc = AncestorState {
            vis_hidden,
            aria_hidden,
            inert,
            not_rendered,
        };

        if tag == "SLOT" {
            if !not_rendered && !inert && self.can_descend(cur_depth) {
                let mut ids = Vec::new();
                for sk in flat_children(scope, node) {
                    if self.nodes.len() >= MAX_AX_NODES {
                        break;
                    }
                    ids.extend(self.build_node(scope, sk, parent_id, cur_depth + 1, child_anc));
                }
                return ids;
            }
            return Vec::new();
        }

        let role = compute_role(scope, node);
        let ignored = not_rendered
            || inert
            || aria_hidden
            || vis_hidden
            || role == "none"
            || role == "presentation";
        let idx = self.nodes.len();
        let mut obj = serde_json::Map::new();
        obj.insert("nodeId".into(), Value::String(nid.clone()));
        obj.insert("ignored".into(), Value::Bool(ignored));
        obj.insert(
            "role".into(),
            json!({ "type": "role", "value": if ignored { "none" } else { role.as_str() } }),
        );
        obj.insert("childIds".into(), Value::Array(Vec::new()));
        obj.insert("backendDOMNodeId".into(), Value::from(bid));
        if let Some(pid) = parent_id {
            obj.insert("parentId".into(), Value::String(pid.to_string()));
        }

        if ignored {
            let reason = if not_rendered {
                "notRendered"
            } else if self_inert {
                "inertElement"
            } else if anc.inert {
                "inertSubtree"
            } else if self_aria_hidden {
                "ariaHiddenElement"
            } else if anc.aria_hidden {
                "ariaHiddenSubtree"
            } else if vis_hidden {
                "notVisible"
            } else {
                "presentationalRole"
            };
            obj.insert(
                "ignoredReasons".into(),
                json!([{ "name": reason, "value": { "type": "boolean", "value": true } }]),
            );
            self.nodes.push(Value::Object(obj));
            if !not_rendered && !inert && !cv_hidden && self.can_descend(cur_depth) {
                let child_ids = self.collect_children(scope, node, &nid, cur_depth, child_anc);
                if let Some(o) = self.nodes[idx].as_object_mut() {
                    o.insert(
                        "childIds".into(),
                        Value::Array(child_ids.into_iter().map(Value::String).collect()),
                    );
                }
            }
            return vec![nid];
        }

        let (nm_val, nm_src) = compute_accessible_name(
            scope,
            self.global,
            self.doc,
            node,
            &role,
            cv_hidden,
            Some(self.label_cache),
        );
        if !nm_val.is_empty()
            || matches!(
                role.as_str(),
                "heading" | "button" | "link" | "textbox" | "image"
            )
        {
            obj.insert(
                "name".into(),
                json!({ "type": "computedString", "value": nm_val }),
            );
        }
        let consumed = v8::Set::new(scope);
        let mut desc_env = NameEnv {
            global: self.global,
            doc: self.doc,
            outer_root: node,
            consumed_text: consumed,
            nodes_budget: 0,
        };
        let mut desc = resolve_by_ids(scope, &mut desc_env, node, "aria-describedby");
        if desc.is_empty()
            && nm_src != "title"
            && let Some(ttl) = el_get_attr(scope, node, "title")
        {
            desc = norm_ascii(&ttl);
        }
        if !desc.is_empty() {
            obj.insert(
                "description".into(),
                json!({ "type": "computedString", "value": desc }),
            );
        }
        if let Some(val) = compute_value(scope, node, &role) {
            obj.insert("value".into(), json!({ "type": "string", "value": val }));
        }
        obj.insert(
            "properties".into(),
            Value::Array(compute_properties(scope, self.active_el, node, &role)),
        );
        self.nodes.push(Value::Object(obj));

        if !cv_hidden && self.can_descend(cur_depth) {
            let next_anc = AncestorState {
                vis_hidden,
                aria_hidden: false,
                inert: false,
                not_rendered: false,
            };
            let child_ids = self.collect_children(scope, node, &nid, cur_depth, next_anc);
            if let Some(o) = self.nodes[idx].as_object_mut() {
                o.insert(
                    "childIds".into(),
                    Value::Array(child_ids.into_iter().map(Value::String).collect()),
                );
            }
        }
        vec![nid]
    }

    fn collect_children(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        el: Local<'_, v8::Object>,
        parent_id: &str,
        cur_depth: usize,
        anc: AncestorState,
    ) -> Vec<String> {
        if cur_depth >= MAX_AX_DEPTH || self.nodes.len() >= MAX_AX_NODES {
            return Vec::new();
        }
        let mut out = Vec::new();
        for ch in flat_children(scope, el) {
            if self.nodes.len() >= MAX_AX_NODES {
                break;
            }
            out.extend(self.build_node(scope, ch, Some(parent_id), cur_depth + 1, anc));
        }
        out
    }
}

fn ensure_cdp_dom<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    dom_next: i64,
    require_cdp_dom: bool,
) -> Result<Option<Local<'s, v8::Object>>, String> {
    if let Some(existing) = diting_webidl::global_priv_get(scope, global, b"diting#g:cdpDom")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let same_doc = get_obj(scope, existing, "reg")
            .and_then(|reg| get_obj(scope, reg, "doc"))
            .is_some_and(|d| d.same_value(doc.into()));
        if same_doc {
            if let Some(reg) = get_obj(scope, existing, "reg") {
                let cur = get_prop(scope, reg, "backendNext")
                    .and_then(|v| v.integer_value(scope))
                    .unwrap_or(1);
                if dom_next > cur {
                    let nv = v8::Number::new(scope, dom_next as f64);
                    super::subresource_boot::set_prop(scope, reg, "backendNext", nv.into());
                }
            }
            return Ok(Some(existing));
        }
    }
    let dom_init = diting_webidl::global_priv_get(scope, global, b"diting#g:cdpDomInit")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok());
    let Some(dom_init) = dom_init else {
        if require_cdp_dom {
            return Err(AX_NO_DOM_HELPER.to_string());
        }
        return Ok(None);
    };
    v8::tc_scope!(let tc, scope);
    let nv = v8::Number::new(tc, dom_next as f64);
    let dom = dom_init
        .call(tc, global.into(), &[nv.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
        return Err("failed to initialize CDP DOM registry".to_string());
    }
    Ok(dom)
}

impl JsRuntime {
    /// Build or query the WAI-ARIA accessibility tree natively inside V8 with
    /// zero JS compilation.
    pub fn collect_ax_tree(
        &mut self,
        req: &AxRequest,
        timeout: Duration,
    ) -> Result<AxResponse, String> {
        self.heal_before_entry();
        let held_oid = match &req.target {
            AxTarget::Node {
                object_id: Some(oid),
                ..
            } => {
                let key = Self::id_key(oid);
                self.object_store.contains_key(key).then(|| key.to_string())
            }
            _ => None,
        };
        // Precompute lightweight Rust visibility/display flags from the layout
        // style cache once per tree when no shadow roots exist, avoiding N×
        // `window.getComputedStyle(el)` + `el.style` + `el.getRootNode()` V8 calls.
        #[cfg(feature = "screenshot")]
        let precomputed_ax_styles: HashMap<i32, AxStyleFlags> = {
            let has_waapi = self.runtime.with_active_scope(|scope| {
                diting_webidl::realm_state::realm_has_waapi_or_reg_props(scope)
            });
            if has_waapi {
                HashMap::new()
            } else {
                let st = self.state.borrow();
                crate::ops::with_computed_styles_map(&st, |dom, styles, _, _| {
                    if dom.has_shadow_roots() {
                        return HashMap::new();
                    }
                    let mut out = HashMap::with_capacity(styles.len());
                    for (&nid, cs) in styles {
                        out.insert(
                            nid.raw() as i32,
                            AxStyleFlags {
                                display_none: cs.display == Some(diting_css::Display::None),
                                display_contents: cs.display_contents,
                                display_explicit: cs.display.is_some() || cs.display_contents,
                                vis_hidden: cs.visibility.map(|v| {
                                    matches!(
                                        v,
                                        diting_css::Visibility::Hidden
                                            | diting_css::Visibility::Collapse
                                    )
                                }),
                                cv_hidden: cs.content_visibility
                                    == Some(diting_css::ContentVisibility::Hidden),
                            },
                        );
                    }
                    out
                })
                .unwrap_or_default()
            }
        };
        #[cfg(not(feature = "screenshot"))]
        let precomputed_ax_styles: HashMap<i32, AxStyleFlags> = HashMap::new();
        let token = self.arm_watchdog(timeout);
        let result = diting_runtime::vm::with_cdp_bridge_privileged(|| {
            self.runtime.with_active_scope(|scope| {
                v8::tc_scope!(let tc, scope);
                let global = tc.get_current_context().global(tc);
                let Some(doc) = get_obj(tc, global, "document") else {
                    return Err("No document available".to_string());
                };
                let cdp_dom = ensure_cdp_dom(tc, global, doc, req.dom_next, req.require_cdp_dom)?;

                let root_node: Local<'_, v8::Object> = match &req.target {
                    AxTarget::Document {
                        child_frame_id: None,
                    } => doc,
                    AxTarget::Document {
                        child_frame_id: Some(cfid),
                    } => {
                        let fid_v = s_val(tc, cfid);
                        let found = diting_webidl::global_priv_call(
                            tc,
                            global,
                            b"diting#g:findIframeById",
                            &[fid_v.into()],
                        )
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        .and_then(|ifr| {
                            diting_webidl::get_iframe_doc(tc, ifr)
                                .or_else(|| get_obj(tc, ifr, "contentDocument"))
                                .or_else(|| diting_webidl::get_iframe_doc(tc, ifr))
                        });
                        if tc.has_caught() {
                            diting_runtime::tc_reset_safe!(tc);
                            return Err("Frame with the given id was not found.".to_string());
                        }
                        found.ok_or_else(|| "Frame with the given id was not found.".to_string())?
                    }
                    AxTarget::Node {
                        node_id,
                        backend_node_id,
                        object_id,
                        session_id,
                    } => {
                        if let Some(nid) = node_id {
                            let Some(dom) = cdp_dom else {
                                return Err("Could not find node with given id".to_string());
                            };
                            let idv = v8::Number::new(tc, *nid as f64);
                            let sidv: Local<'_, v8::Value> = match session_id.as_deref() {
                                Some(s) => s_val(tc, s).into(),
                                None => v8::undefined(tc).into(),
                            };
                            let n = call_method(tc, dom, "byFrontId", &[idv.into(), sidv])
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
                            if tc.has_caught() {
                                diting_runtime::tc_reset_safe!(tc);
                                return Err("Could not find node with given id".to_string());
                            }
                            n.ok_or_else(|| "Could not find node with given id".to_string())?
                        } else if let Some(bid) = backend_node_id {
                            let Some(dom) = cdp_dom else {
                                return Err("No node found for given backend id".to_string());
                            };
                            let idv = v8::Number::new(tc, *bid as f64);
                            let n = call_method(tc, dom, "byId", &[idv.into()])
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
                            if tc.has_caught() {
                                diting_runtime::tc_reset_safe!(tc);
                                return Err("No node found for given backend id".to_string());
                            }
                            n.ok_or_else(|| "No node found for given backend id".to_string())?
                        } else if object_id.is_some() {
                            let Some(oid_key) = held_oid.as_deref() else {
                                return Err("Could not find object with given id".to_string());
                            };
                            let local = super::remote_eval::get_or_create_objects_table(tc)
                                .and_then(|table| {
                                    super::remote_eval::get_obj_prop(tc, table, oid_key)
                                });
                            let Some(obj) =
                                local.and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            else {
                                return Err("Object id doesn't reference a Node".to_string());
                            };
                            let is_node_instance =
                                diting_webidl::dom_wrapper::dom_node_nid(tc, obj).is_some()
                                    || get_obj(tc, global, "Node")
                                        .and_then(|c| get_obj(tc, c, "prototype"))
                                        .is_some_and(|np| {
                                            let mut cur = obj.get_prototype(tc);
                                            for _ in 0..32 {
                                                let Some(p) = cur else {
                                                    break;
                                                };
                                                if p.strict_equals(np.into()) {
                                                    return true;
                                                }
                                                cur = Local::<v8::Object>::try_from(p)
                                                    .ok()
                                                    .and_then(|o| o.get_prototype(tc));
                                            }
                                            false
                                        });
                            if !is_node_instance || node_type(tc, obj) == 0 {
                                return Err("Object id doesn't reference a Node".to_string());
                            }
                            obj
                        } else {
                            return Err(
                                "Either nodeId, backendNodeId or objectId must be specified"
                                    .to_string(),
                            );
                        }
                    }
                };

                let anc = match node_type(tc, root_node) {
                    1 => compute_ancestor_state(tc, global, root_node),
                    11 => get_obj(tc, root_node, "host")
                        .map(|h| compute_ancestor_state(tc, global, h))
                        .unwrap_or_default(),
                    _ => AncestorState::default(),
                };

                let depth_limit = if req.query.is_some() {
                    Some(-1)
                } else {
                    req.depth
                };
                let target_doc = if node_type(tc, root_node) == 9 {
                    root_node
                } else {
                    get_obj(tc, root_node, "ownerDocument").unwrap_or(doc)
                };
                let is_main_doc = target_doc.same_value(doc.into());
                let active_el = get_obj(tc, target_doc, "activeElement");
                let cdp_dom_id_fn = cdp_dom
                    .and_then(|d| get_prop(tc, d, "id"))
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok());
                let seen = v8::Set::new(tc);
                let label_cache = v8::Map::new(tc);
                let mut builder = AxBuilder {
                    global,
                    doc: target_doc,
                    active_el,
                    cdp_dom,
                    cdp_dom_id_fn,
                    ax_styles: if is_main_doc {
                        precomputed_ax_styles
                    } else {
                        HashMap::new()
                    },
                    next_fallback_id: req.dom_next.max(1),
                    frame_id: req.frame_id.clone(),
                    depth_limit,
                    seen,
                    label_cache,
                    nodes: Vec::new(),
                };
                builder.build_node(tc, root_node, None, 0, anc);
                let dom_next = builder.final_dom_next(tc);
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                }

                let nodes = if let Some((ref want_name, ref want_role)) = req.query {
                    let norm_want_role = want_role.as_ref().map(|r| {
                        let low = r.to_ascii_lowercase();
                        if low == "img" {
                            "image".to_string()
                        } else {
                            low
                        }
                    });
                    builder
                        .nodes
                        .into_iter()
                        .filter(|n| {
                            if n.get("ignored").and_then(Value::as_bool) == Some(true) {
                                return false;
                            }
                            if let Some(wn) = want_name.as_deref() {
                                let nv = n
                                    .get("name")
                                    .and_then(|v| v.get("value"))
                                    .and_then(Value::as_str)
                                    .unwrap_or("");
                                if nv != wn {
                                    return false;
                                }
                            }
                            if let Some(wr) = norm_want_role.as_deref() {
                                let rv = n
                                    .get("role")
                                    .and_then(|v| v.get("value"))
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_ascii_lowercase();
                                let rv = if rv == "img" { "image" } else { rv.as_str() };
                                if rv != wr {
                                    return false;
                                }
                            }
                            true
                        })
                        .collect()
                } else {
                    builder.nodes
                };

                Ok(AxResponse { nodes, dom_next })
            })
        });
        let fired = self.disarm_watchdog(token);
        if fired {
            return Err("accessibility tree extraction timed out".to_string());
        }
        result
    }
}
