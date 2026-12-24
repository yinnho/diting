// 脚本启动追踪：动态脚本 prepare / in-order / fetch 门 — split out of the god file (ratchet, #75).

use diting_dom::NodeId;
use diting_ops::diting_op;
use diting_runtime::op_glue::{v8_set_bool, v8_set_str, v8_set_val, EncodeError, ToV8Object};
use diting_runtime::state::OpState;

use super::SharedState;

pub(super) struct ScriptPrepVerdict {
    kind: String,
    src: Option<String>,
    has_src_field: bool,
    code: Option<String>,
    inorder: Option<bool>,
    nonce: Option<String>,
    integrity: Option<String>,
}

impl ScriptPrepVerdict {
    fn simple(kind: &str) -> Self {
        Self {
            kind: kind.to_string(),
            src: None,
            has_src_field: false,
            code: None,
            inorder: None,
            nonce: None,
            integrity: None,
        }
    }
}

impl ToV8Object for ScriptPrepVerdict {
    fn to_v8_object<'a, 'i>(
        self,
        scope: &mut v8::PinScope<'a, 'i>,
    ) -> Result<v8::Local<'a, v8::Value>, EncodeError> {
        let obj = v8::Object::new(scope);
        v8_set_str(scope, obj, "kind", &self.kind);
        if self.has_src_field {
            match self.src {
                Some(s) => v8_set_str(scope, obj, "src", &s),
                None => {
                    let n = v8::null(scope);
                    v8_set_val(scope, obj, "src", n.into());
                }
            }
        }
        if let Some(code) = self.code {
            v8_set_str(scope, obj, "code", &code);
        }
        if let Some(inorder) = self.inorder {
            v8_set_bool(scope, obj, "inorder", inorder);
        }
        if let Some(nonce) = self.nonce {
            v8_set_str(scope, obj, "nonce", &nonce);
        }
        if let Some(integrity) = self.integrity {
            v8_set_str(scope, obj, "integrity", &integrity);
        }
        Ok(obj.into())
    }
}

pub(super) struct SheetPrepVerdict {
    kind: String,
    href: Option<String>,
    as_dest: Option<String>,
    nonce: Option<String>,
    integrity: Option<String>,
}

impl SheetPrepVerdict {
    fn simple(kind: &str) -> Self {
        Self {
            kind: kind.to_string(),
            href: None,
            as_dest: None,
            nonce: None,
            integrity: None,
        }
    }
}

impl ToV8Object for SheetPrepVerdict {
    fn to_v8_object<'a, 'i>(
        self,
        scope: &mut v8::PinScope<'a, 'i>,
    ) -> Result<v8::Local<'a, v8::Value>, EncodeError> {
        let obj = v8::Object::new(scope);
        v8_set_str(scope, obj, "kind", &self.kind);
        if let Some(href) = self.href {
            v8_set_str(scope, obj, "href", &href);
        }
        if let Some(as_dest) = self.as_dest {
            v8_set_str(scope, obj, "as", &as_dest);
        }
        if let Some(nonce) = self.nonce {
            v8_set_str(scope, obj, "nonce", &nonce);
        }
        if let Some(integrity) = self.integrity {
            v8_set_str(scope, obj, "integrity", &integrity);
        }
        Ok(obj.into())
    }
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
#[object]
pub(super) fn op_script_prepare(state: &OpState, nid: u32) -> ScriptPrepVerdict {
    let shared = state.borrow::<SharedState>().clone();
    let state = shared.borrow();
    let Some(dom) = state.dom.as_ref() else {
        return ScriptPrepVerdict::simple("inert");
    };
    let node_id = NodeId::new(nid);
    if !diting_webidl::DomCore::node_is_script(dom, node_id) {
        return ScriptPrepVerdict::simple("inert");
    }
    let attr = |name: &str| {
        dom.with_node(node_id, |n| n.get_attribute(name).map(|s| s.to_string()))
            .flatten()
    };
    let type_attr = attr("type");
    let lang_attr = attr("language");
    let for_attr = attr("for");
    let event_attr = attr("event");
    let is_svg_script = dom
        .with_node(node_id, |n| {
            n.as_element()
                .is_some_and(|e| &*e.ns == "http://www.w3.org/2000/svg")
        })
        .unwrap_or(false);
    let src_attr = if is_svg_script {
        dom.with_node(node_id, |n| {
            if let Some(h) = n.get_attribute("href").filter(|s| !s.is_empty()) {
                return Some(h.to_string());
            }
            if let Some(attrs) = n.attrs() {
                for a in attrs {
                    if &*a.name.local == "href"
                        && &*a.name.ns == "http://www.w3.org/1999/xlink"
                        && !a.value.is_empty()
                    {
                        return Some(a.value.clone());
                    }
                }
            }
            n.get_attribute("xlink:href")
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .flatten()
    } else {
        attr("src").filter(|s| !s.is_empty())
    };
    let code = if src_attr.is_some() {
        String::new()
    } else {
        let mut buf = String::new();
        for ch in dom.children(node_id) {
            dom.with_node(ch, |n| {
                if let Some(t) = n.text_content_of_text_node() {
                    buf.push_str(t);
                }
            });
        }
        buf
    };
    let classified = if is_svg_script {
        crate::module_loader::classify_script_attributes(type_attr.as_deref(), None, None, None)
    } else {
        crate::module_loader::classify_script_attributes(
            type_attr.as_deref(),
            lang_attr.as_deref(),
            for_attr.as_deref(),
            event_attr.as_deref(),
        )
    };
    let is_importmap = classified == "importmap";
    let is_module = classified == "module";
    let is_classic = classified == "classic";
    if is_classic && attr("nomodule").is_some() {
        return ScriptPrepVerdict::simple("inert");
    }
    let executable = is_importmap || is_module || is_classic;
    if !executable {
        return ScriptPrepVerdict::simple("inert");
    }
    // The empty exemption applies to importmaps exactly as to classic
    // scripts — Chrome truth (scriptlife importmap-empty-then-fill-move):
    // an empty insertion claims nothing, so filling the text and moving
    // the element still registers.
    if src_attr.is_none() && code.is_empty() {
        return ScriptPrepVerdict::simple("empty");
    }
    if !state
        .dom_core
        .already_started_scripts
        .borrow_mut()
        .insert(node_id)
    {
        return ScriptPrepVerdict::simple("claimed");
    }
    // … and the non-empty insertion DOES claim — Chrome truth
    // (importmap-move-reregister = [1,0]): a moved importmap never
    // re-registers. The claim must therefore precede the verdict, not
    // trail it as the pre-migration JS had it (dead-code evidence: the
    // importmap branch returned ahead of try_start).
    if is_importmap {
        return ScriptPrepVerdict {
            kind: "importmap".to_string(),
            src: src_attr,
            has_src_field: true,
            code: Some(code),
            inorder: None,
            nonce: None,
            integrity: None,
        };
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
    let inorder = matches!(flavor, "classic" | "module")
        && src_attr.is_some()
        && attr("async").is_none()
        && state.script_async_cleared.borrow().contains(&node_id);
    if inorder {
        state.script_iorder.borrow_mut().push_back(node_id);
    }
    ScriptPrepVerdict {
        kind: format!("{flavor}-{shape}"),
        src: src_attr,
        has_src_field: true,
        code: Some(code),
        inorder: Some(inorder),
        nonce: Some(dom.effective_nonce(node_id).unwrap_or_default()),
        integrity: Some(attr("integrity").unwrap_or_default()),
    }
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
    if nid == 0 {
        return state
            .script_iorder
            .borrow()
            .front()
            .map_or_else(String::new, |id| id.raw().to_string());
    }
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
/// crossing per transition.
#[diting_op]
pub(super) fn op_current_script_swap(state: &OpState, nid: i32) -> i32 {
    let shared = state.borrow::<SharedState>().clone();
    let state = shared.borrow();
    let mut slot = state.current_script.borrow_mut();
    std::mem::replace(&mut *slot, nid.max(0) as u32) as i32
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
#[object]
pub(super) fn op_sheet_prepare(state: &OpState, nid: u32) -> SheetPrepVerdict {
    let shared = state.borrow::<SharedState>().clone();
    let state = shared.borrow();
    let Some(dom) = state.dom.as_ref() else {
        return SheetPrepVerdict::simple("inert");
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
        return SheetPrepVerdict::simple("inert");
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
        return SheetPrepVerdict::simple("inert");
    }
    let href = get("href");
    if href.is_empty() {
        return SheetPrepVerdict::simple("nohref");
    }
    {
        let mut claims = state.sheet_link_claims.borrow_mut();
        if claims.get(&node_id).is_some_and(|u| *u == href) {
            return SheetPrepVerdict::simple("claimed");
        }
        claims.insert(node_id, href.to_string());
    }
    let as_dest = get("as").to_ascii_lowercase();
    let effective_kind =
        if state.disable_css && (kind == "sheet" || (kind == "preload" && as_dest == "style")) {
            "sheet_disabled"
        } else {
            kind
        };
    SheetPrepVerdict {
        kind: effective_kind.to_string(),
        href: Some(href.to_string()),
        as_dest: Some(as_dest),
        nonce: Some(get("nonce").to_string()),
        integrity: Some(get("integrity").to_string()),
    }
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
