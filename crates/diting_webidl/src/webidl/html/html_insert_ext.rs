//! Trusted Types `TrustedHTMLParserOptions` resolution, fragment context
//! parsing (namespace / quirks / scripting flag / DSD), and incremental
//! streaming HTML write/close/abort mechanics for `html_insert.rs`.

use v8::{self, Local};

use crate::webidl::core::convert::throw_type_error;
use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_obj, idx_arr, idx_bool, idx_obj, idx_str_lossy, owner_doc_get, priv_get,
    priv_set, prop_i32, prop_obj, prop_str_lossy, prop_u32, set_prop_bool, webidl_cb,
};
use crate::webidl::dom::domcore_node::throw_dom_in_node_realm;
use crate::webidl::dom::event_hooks::is_instance_of_ctor;
use crate::webidl::fetch::blob_form::{call_method, get_prop, set_prop, v8_str};

pub(super) use super::html_sanitizer_exec::{
    cfg_allows_dsd, default_norm_cfg, read_san_cfg, sanitize_children_norm, snapshot_child_nodes,
};

pub(super) const NS_XHTML: &str = "http://www.w3.org/1999/xhtml";
pub(super) const NS_SVG: &str = "http://www.w3.org/2000/svg";

const PRIV_STREAM_STYLE_OPEN: &[u8] = b"diting#streamStyleOpen";
const PRIV_TT_PARSER_OPTS: &[u8] = b"diting#ttParserOpts";

// ---------------------------------------------------------------------------
// Helpers: script / template / ShadowRoot / document checks
// ---------------------------------------------------------------------------

pub(super) fn elem_ns_str(scope: &mut v8::PinScope<'_, '_>, obj: Local<'_, v8::Object>) -> String {
    get_prop(scope, obj, "namespaceURI")
        .filter(|v| !v.is_null_or_undefined())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| NS_XHTML.to_string())
}

pub(super) fn is_html_elem(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    want_local: &str,
) -> bool {
    prop_i32(scope, obj, "nodeType") == Some(1)
        && prop_str_lossy(scope, obj, "localName").as_deref() == Some(want_local)
        && elem_ns_str(scope, obj) == NS_XHTML
}

pub(super) fn is_html_or_svg_script(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
) -> bool {
    if prop_i32(scope, obj, "nodeType") != Some(1) {
        return false;
    }
    if prop_str_lossy(scope, obj, "localName").as_deref() != Some("script") {
        return false;
    }
    let ns = elem_ns_str(scope, obj);
    ns == NS_XHTML || ns == NS_SVG
}

pub(super) fn is_shadow_root_obj(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    obj: Local<'_, v8::Object>,
) -> bool {
    prop_obj(scope, global, "ShadowRoot")
        .is_some_and(|c| c.is_function() && is_instance_of_ctor(scope, obj.into(), c))
}

pub(super) fn template_host_of<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    prop_obj(scope, obj, "_templateHost")
}

pub(super) fn is_valid_positional_parent(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    parent: Local<'_, v8::Object>,
) -> bool {
    let nt = prop_i32(scope, parent, "nodeType").unwrap_or(0);
    if nt == 1 {
        !is_html_elem(scope, parent, "html") && !is_html_elem(scope, parent, "template")
    } else if nt == 11 {
        is_shadow_root_obj(scope, global, parent) || template_host_of(scope, parent).is_some()
    } else {
        false
    }
}

pub(super) fn owner_doc_of<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    node: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if prop_i32(scope, node, "nodeType") == Some(9) {
        return Some(Local::new(scope, node));
    }
    if let Some(th) = template_host_of(scope, node) {
        return owner_doc_of(scope, global, th);
    }
    if is_shadow_root_obj(scope, global, node)
        && let Some(host) = prop_obj(scope, node, "host")
    {
        return owner_doc_of(scope, global, host);
    }
    owner_doc_get(scope, node.into())
        .and_then(as_obj)
        .or_else(|| prop_obj(scope, node, "ownerDocument"))
        .or_else(|| prop_obj(scope, global, "document"))
}

pub(super) fn doc_is_active_for_scripts(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
) -> bool {
    let main_doc = prop_obj(scope, global, "document");
    if main_doc.is_some_and(|md| md.strict_equals(doc.into())) {
        return true;
    }
    let has_win =
        get_prop(scope, doc, "defaultView").is_some_and(|v| v.is_object() && !v.is_null());
    if !has_win {
        return false;
    }
    if let Some(ifr) = prop_obj(scope, doc, "_iframeEl") {
        let sb_k = v8_str(scope, "sandbox");
        if call_method(scope, ifr, "hasAttribute", &[sb_k.into()])
            .is_some_and(|v| v.boolean_value(scope))
        {
            let sb_val = call_method(scope, ifr, "getAttribute", &[sb_k.into()])
                .filter(|v| !v.is_null_or_undefined())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            return sb_val
                .split_ascii_whitespace()
                .any(|t| t.eq_ignore_ascii_case("allow-scripts"));
        }
    }
    true
}

pub(super) fn doc_is_quirks(scope: &mut v8::PinScope<'_, '_>, doc: Local<'_, v8::Object>) -> bool {
    prop_str_lossy(scope, doc, "compatMode").as_deref() == Some("BackCompat")
}

pub(super) fn context_elem_for_target<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    if let Some(th) = template_host_of(scope, target) {
        return th;
    }
    if is_shadow_root_obj(scope, global, target)
        && let Some(host) = prop_obj(scope, target, "host")
    {
        return host;
    }
    Local::new(scope, target)
}

// ---------------------------------------------------------------------------
// Trusted Types & `TrustedHTMLParserOptions` resolution
// ---------------------------------------------------------------------------

pub(super) struct ResolvedUnsafeOpts<'s> {
    pub eff_opt: Local<'s, v8::Value>,
    pub vetted_by_parser_opts: bool,
}

fn is_vetting_free_options(scope: &mut v8::PinScope<'_, '_>, opt: Local<'_, v8::Value>) -> bool {
    if opt.is_null_or_undefined() {
        return true;
    }
    let Some(o) = as_obj(opt) else {
        return true;
    };
    let rs = get_prop(scope, o, "runScripts").is_some_and(|v| v.boolean_value(scope));
    if rs {
        return false;
    }
    !get_prop(scope, o, "sanitizer").is_some_and(|v| !v.is_undefined())
}

fn default_policy_parse_fn<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Function>> {
    let dp = get_prop(scope, global, "trustedTypes")
        .and_then(as_obj)
        .and_then(|tt| get_prop(scope, tt, "defaultPolicy"))
        .and_then(as_obj)?;
    let sym_k = v8_str(scope, "diting.tt.policy");
    let sym = v8::Symbol::for_key(scope, sym_k);
    let rec = dp.get(scope, sym.into()).and_then(as_obj)?;
    get_prop(scope, rec, "parse").and_then(as_fn)
}

fn build_parser_opts_arg<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    opt: Local<'_, v8::Value>,
) -> Local<'s, v8::Object> {
    let arg_obj = v8::Object::new(scope);
    if let Some(o) = as_obj(opt) {
        let rs = get_prop(scope, o, "runScripts")
            .filter(|v| !v.is_undefined())
            .is_some_and(|v| v.boolean_value(scope));
        set_prop_bool(scope, arg_obj, "runScripts", rs);
        if let Some(san) = get_prop(scope, o, "sanitizer").filter(|v| !v.is_undefined()) {
            set_prop(scope, arg_obj, "sanitizer", san);
        }
    } else {
        set_prop_bool(scope, arg_obj, "runScripts", false);
    }
    arg_obj
}

pub(super) fn resolve_unsafe_html_options<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    opt: Local<'s, v8::Value>,
    sink_name: &str,
    is_streaming: bool,
) -> Option<ResolvedUnsafeOpts<'s>> {
    // 1. Pre-vetted `TrustedHTMLParserOptions` always bypasses default policy
    //    `createParserOptions` and `createHTML`.
    if let Some(o) = as_obj(opt)
        && priv_get(scope, o, PRIV_TT_PARSER_OPTS).is_some()
        && let Some(inner) =
            crate::webidl::window::tail_chrome157::resolve_stream_parser_options(scope, global, opt)
    {
        return Some(ResolvedUnsafeOpts {
            eff_opt: inner,
            vetted_by_parser_opts: true,
        });
    }

    let tt_flags = crate::webidl::security::trusted_types::tt_sink_flags(scope, global);
    if tt_flags == 0 {
        return Some(ResolvedUnsafeOpts {
            eff_opt: opt,
            vetted_by_parser_opts: false,
        });
    }
    let enforced = (tt_flags & 1) != 0;

    if let Some(parse_fn) = default_policy_parse_fn(scope, global) {
        let arg_obj = build_parser_opts_arg(scope, opt);
        let type_v = v8_str(scope, "TrustedHTMLParserOptions");
        let sink_v = v8_str(scope, sink_name);
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        let out = parse_fn.call(
            scope,
            undef,
            &[arg_obj.into(), type_v.into(), sink_v.into()],
        )?;
        if !out.is_object() || out.is_null() || out.is_function() {
            if enforced {
                throw_type_error(
                    scope,
                    "Failed to vet parser options: default policy's createParserOptions must return an object.",
                );
                return None;
            }
            return Some(ResolvedUnsafeOpts {
                eff_opt: opt,
                vetted_by_parser_opts: false,
            });
        }
        return Some(ResolvedUnsafeOpts {
            eff_opt: out,
            vetted_by_parser_opts: true,
        });
    }

    let needs_vetting = is_streaming || !is_vetting_free_options(scope, opt);
    if needs_vetting {
        crate::webidl::security::trusted_types::record_tt_violation_and_flush(
            scope,
            global,
            sink_name,
            "TrustedHTMLParserOptions",
        );
        if enforced {
            throw_type_error(
                scope,
                "This document requires 'TrustedHTMLParserOptions' assignment.",
            );
            return None;
        }
    }
    Some(ResolvedUnsafeOpts {
        eff_opt: opt,
        vetted_by_parser_opts: false,
    })
}

// ---------------------------------------------------------------------------
// Context-aware fragment parsing (namespace, quirks mode, scripting flag, DSD)
// ---------------------------------------------------------------------------

fn parse_into_host_el(
    scope: &mut v8::PinScope<'_, '_>,
    host_el: Local<'_, v8::Object>,
    html: &str,
    allow_dsd: bool,
    scripting_enabled: bool,
    quirks: bool,
) {
    let Some(cnid) = crate::dom_wrapper::dom_node_nid_opt(scope, host_el) else {
        return;
    };
    if !crate::webidl::core::bootstrap::check_dom_numeric_arg_val(scope, cnid) {
        return;
    }
    let Some(cnid_i) = cnid.int32_value(scope) else {
        return;
    };
    if scripting_enabled && !quirks {
        if let Some(hw) = crate::dom_core::with_dom_core_tree_host(scope, |c, dom, h| {
            c.set_inner_html(dom, h, cnid_i, html, allow_dsd)
        }) && !hw.detached.is_empty()
        {
            crate::dom_wrapper::wrapper_demote_nids(scope, &hw.detached);
            crate::dom_wrapper::queue_detached_roots_for_gc(scope, &hw.detached_roots);
        }
        return;
    }
    let target = diting_dom::NodeId::new(cnid_i as u32);
    let _ = crate::dom_core::with_dom_core_and_tree(scope, |_c, dom| {
        use diting_dom::diting_html5ever::tendril::TendrilSink;
        use diting_dom::diting_html5ever::tokenizer::TokenizerOpts;
        use diting_dom::diting_html5ever::tree_builder::{QuirksMode, TreeBuilderOpts};
        use diting_dom::diting_html5ever::{LocalName, Namespace, ParseOpts, QualName};

        let ctx_name = dom
            .with_node(target, |node| match &node.data {
                diting_dom::NodeData::Element { name, .. } => Some(name.clone()),
                diting_dom::NodeData::DocumentFragment => Some(QualName::new(
                    None,
                    Namespace::from(NS_XHTML),
                    LocalName::from("template"),
                )),
                _ => None,
            })
            .flatten()
            .unwrap_or_else(|| {
                QualName::new(None, Namespace::from(NS_XHTML), LocalName::from("body"))
            });

        let fragment = if !quirks {
            diting_dom::parse_fragment_with_options(html, ctx_name, scripting_enabled, allow_dsd)
        } else {
            let tree = diting_dom::DomTree::new();
            tree.set_fragment_parse(true);
            tree.set_scripting_enabled(scripting_enabled);
            let opts = ParseOpts {
                tokenizer: TokenizerOpts {
                    discard_bom: false,
                    ..Default::default()
                },
                tree_builder: TreeBuilderOpts {
                    scripting_enabled,
                    quirks_mode: QuirksMode::Quirks,
                    ..Default::default()
                },
            };
            diting_dom::diting_html5ever::parse_fragment(tree, opts, ctx_name, vec![], true)
                .from_utf8()
                .one(html.as_bytes())
        };
        let import_root = fragment.fragment_root();
        dom.import_children_from(target, &fragment, import_root);
    });
}

pub(super) fn parse_html_nodes_in_ctx_ex<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ctx_el: Local<'_, v8::Object>,
    html: &str,
    safe: bool,
    cfg: Option<Local<'_, v8::Object>>,
) -> Vec<Local<'s, v8::Object>> {
    let Some(main_doc) = prop_obj(scope, global, "document") else {
        return Vec::new();
    };
    let owner_doc = owner_doc_of(scope, global, ctx_el).unwrap_or(main_doc);
    let scripting_enabled = doc_is_active_for_scripts(scope, global, owner_doc);
    let quirks = doc_is_quirks(scope, owner_doc);

    let ctx_tag = prop_str_lossy(scope, ctx_el, "localName").unwrap_or_default();
    let ctx_ns = elem_ns_str(scope, ctx_el);
    let use_template = ctx_tag.is_empty()
        || (ctx_ns == NS_XHTML
            && matches!(
                ctx_tag.as_str(),
                "template" | "head" | "body" | "#document" | "#document-fragment"
            ));
    let host_el = if use_template {
        let t_tag = v8_str(scope, "template");
        let Some(tpl) =
            call_method(scope, main_doc, "createElement", &[t_tag.into()]).and_then(as_obj)
        else {
            return Vec::new();
        };
        let Some(content) = prop_obj(scope, tpl, "content") else {
            return Vec::new();
        };
        content
    } else if ctx_ns != NS_XHTML && !ctx_ns.is_empty() {
        let ns_v = v8_str(scope, &ctx_ns);
        let tag_v = v8_str(scope, &ctx_tag);
        let Some(el) = call_method(
            scope,
            main_doc,
            "createElementNS",
            &[ns_v.into(), tag_v.into()],
        )
        .and_then(as_obj) else {
            return Vec::new();
        };
        el
    } else {
        let tag_v = v8_str(scope, &ctx_tag);
        let Some(el) =
            call_method(scope, main_doc, "createElement", &[tag_v.into()]).and_then(as_obj)
        else {
            return Vec::new();
        };
        el
    };

    let allow_dsd = cfg_allows_dsd(scope, cfg, safe);
    parse_into_host_el(scope, host_el, html, allow_dsd, scripting_enabled, quirks);

    if let Some(c) = cfg {
        sanitize_children_norm(scope, host_el, c, false);
    } else if safe && let Some(c) = default_norm_cfg(scope, global, true, "") {
        sanitize_children_norm(scope, host_el, c, false);
    }
    snapshot_child_nodes(scope, host_el)
}

// ---------------------------------------------------------------------------
// Streaming state helpers: chunk completion & unclosed `<style>` detection
// ---------------------------------------------------------------------------

fn is_void_html_tag(tag: &str) -> bool {
    matches!(
        tag,
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

fn has_dangling_char_ref(buf: &str) -> bool {
    let bytes = buf.as_bytes();
    let Some(amp) = bytes.iter().rposition(|&b| b == b'&') else {
        return false;
    };
    let rest = &bytes[amp + 1..];
    if rest.is_empty() || rest.len() > 16 {
        return false;
    }
    rest.iter().all(|&b| b.is_ascii_alphanumeric() || b == b'#')
}

fn is_complete_html_chunk(buf: &str, ctx_tag: &str, ctx_ns: &str, scripting_enabled: bool) -> bool {
    if ctx_ns == NS_XHTML {
        match ctx_tag {
            "style" | "plaintext" | "xmp" | "iframe" | "noembed" | "noframes" => return true,
            "noscript" if scripting_enabled => return true,
            "textarea" | "title" => return !has_dangling_char_ref(buf),
            "script" => return false,
            _ => {}
        }
    }
    let bytes = buf.as_bytes();
    let mut i = 0usize;
    let mut depth = 0i32;
    let mut in_raw_end: Option<&'static str> = None;
    while i < bytes.len() {
        if let Some(end_tag) = in_raw_end {
            if bytes[i] == b'<'
                && i + 2 + end_tag.len() < bytes.len()
                && bytes[i + 1] == b'/'
                && buf[i + 2..i + 2 + end_tag.len()].eq_ignore_ascii_case(end_tag)
            {
                let after = i + 2 + end_tag.len();
                if let Some(gt) = bytes[after..].iter().position(|&b| b == b'>') {
                    in_raw_end = None;
                    depth = (depth - 1).max(0);
                    i = after + gt + 1;
                    continue;
                }
            }
            i += 1;
            continue;
        }
        if bytes[i] == b'&' {
            let rest = &bytes[i + 1..];
            let has_semi = rest.iter().take(16).any(|&b| b == b';');
            let all_ref_chars = rest.iter().all(|&b| b.is_ascii_alphanumeric() || b == b'#');
            if !has_semi && !rest.is_empty() && all_ref_chars {
                return false;
            }
            i += 1;
            continue;
        }
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if bytes[i..].starts_with(b"<!--") {
            let Some(end) = buf[i + 4..].find("-->") else {
                return false;
            };
            i = i + 4 + end + 3;
            continue;
        }
        let mut j = i + 1;
        let mut quote: u8 = 0;
        let mut found_gt = false;
        while j < bytes.len() {
            let b = bytes[j];
            if quote != 0 {
                if b == quote {
                    quote = 0;
                }
            } else if b == b'"' || b == b'\'' {
                quote = b;
            } else if b == b'>' {
                found_gt = true;
                break;
            }
            j += 1;
        }
        if !found_gt {
            return false;
        }
        let inner = buf[i + 1..j].trim();
        if inner.starts_with('!') || inner.starts_with('?') {
            i = j + 1;
            continue;
        }
        let closing = inner.starts_with('/');
        let self_closing = !closing && inner.ends_with('/');
        let name_part = if closing { &inner[1..] } else { inner };
        let tag_end = name_part
            .find(|c: char| c.is_ascii_whitespace() || c == '/')
            .unwrap_or(name_part.len());
        let tag = name_part[..tag_end].to_ascii_lowercase();
        if tag.is_empty() {
            i = j + 1;
            continue;
        }
        if closing {
            if depth == 0 {
                return false;
            }
            depth -= 1;
        } else if !self_closing && !is_void_html_tag(&tag) {
            depth += 1;
            if tag == "script" {
                in_raw_end = Some("script");
            } else if tag == "style" {
                in_raw_end = Some("style");
            } else if tag == "textarea" {
                in_raw_end = Some("textarea");
            } else if tag == "title" {
                in_raw_end = Some("title");
            }
        }
        i = j + 1;
    }
    depth == 0 && in_raw_end.is_none()
}

fn has_unclosed_style_tag(buf: &str) -> bool {
    let lower = buf.to_ascii_lowercase();
    let Some(last_open) = lower.rfind("<style") else {
        return false;
    };
    let after = &lower[last_open + 6..];
    if !after.starts_with(|c: char| c == '>' || c.is_ascii_whitespace() || c == '/') {
        return false;
    }
    !after.contains("</style")
}

fn find_last_style_in_nodes<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    nodes: &[Local<'s, v8::Object>],
) -> Option<Local<'s, v8::Object>> {
    let q = v8_str(scope, "style");
    let mut found: Option<Local<'s, v8::Object>> = None;
    for &n in nodes {
        if prop_i32(scope, n, "nodeType") != Some(1) {
            continue;
        }
        if prop_str_lossy(scope, n, "localName").as_deref() == Some("style") {
            found = Some(n);
        } else if let Some(list) =
            call_method(scope, n, "querySelectorAll", &[q.into()]).and_then(as_obj)
        {
            let len = prop_u32(scope, list, "length").unwrap_or(0);
            if len > 0
                && let Some(last) = idx_obj(scope, list, len - 1)
            {
                found = Some(last);
            }
        }
    }
    found
}

fn pop_open_style(scope: &mut v8::PinScope<'_, '_>, st: Local<'_, v8::Array>) {
    let Some(style_el) = idx_obj(scope, st, 11) else {
        return;
    };
    let fl = v8::Boolean::new(scope, false);
    priv_set(scope, style_el, PRIV_STREAM_STYLE_OPEN, fl.into());
    let nv: Local<v8::Value> = v8::null(scope).into();
    st.set_index(scope, 11, nv);
    if let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, style_el) {
        let _ = crate::dom_core::with_dom_core_tree_host(scope, |_c, dom, h| {
            let id = diting_dom::NodeId::new(nid as u32);
            if let Some(host) = h {
                host.invalidate_layout(dom.is_connected(id));
            }
        });
    }
    if let Some(tc) = get_prop(scope, style_el, "textContent") {
        set_prop(scope, style_el, "textContent", tc);
    }
}

fn check_marker_valid(
    scope: &mut v8::PinScope<'_, '_>,
    parent: Local<'_, v8::Object>,
    marker: Local<'_, v8::Value>,
) -> bool {
    if marker.is_null_or_undefined() {
        return true;
    }
    let Some(m_obj) = as_obj(marker) else {
        return true;
    };
    if prop_obj(scope, m_obj, "parentNode").is_some_and(|p| p.strict_equals(parent.into())) {
        return true;
    }
    throw_dom_in_node_realm(
        scope,
        parent,
        "The reference node is no longer a child of the target parent.",
        "HierarchyRequestError",
    );
    false
}

// ---------------------------------------------------------------------------
// Streaming write / close / abort callbacks
// ---------------------------------------------------------------------------

webidl_cb!(pub(super) fn cb_html_stream_write_ex(scope, args) -> Option<()> {
    let st = as_arr(args.data())?;
    let global = scope.get_current_context().global(scope);
    let chunk_s = args.get(0).to_string(scope)?;
    let chunk = chunk_s.to_rust_string_lossy(scope);

    let parent = idx_obj(scope, st, 3)?;
    let marker = st
        .get_index(scope, 4)
        .unwrap_or_else(|| v8::null(scope).into());
    if !check_marker_valid(scope, parent, marker) {
        return None;
    }

    let prev_buf = idx_str_lossy(scope, st, 0).unwrap_or_default();
    let ctx_el = idx_obj(scope, st, 8).unwrap_or(parent);
    let ctx_tag = prop_str_lossy(scope, ctx_el, "localName").unwrap_or_default();
    let ctx_ns = elem_ns_str(scope, ctx_el);
    let owner_doc_now = owner_doc_of(scope, global, ctx_el);
    let scripting_enabled = owner_doc_now.is_none_or(|d| doc_is_active_for_scripts(scope, global, d));
    let is_rawtext_ctx = ctx_ns == NS_XHTML
        && (matches!(
            ctx_tag.as_str(),
            "style" | "plaintext" | "xmp" | "iframe" | "noembed" | "noframes"
        ) || (ctx_tag == "noscript" && scripting_enabled));
    let is_rcdata_ctx = ctx_ns == NS_XHTML && matches!(ctx_tag.as_str(), "textarea" | "title");
    let raw_ctx = is_rawtext_ctx || is_rcdata_ctx;

    let plain_append_ok = prev_buf.is_empty()
        && (is_rawtext_ctx
            || (is_rcdata_ctx && !chunk.contains('&'))
            || (!raw_ctx && !chunk.contains('<') && !chunk.contains('&')));
    if plain_append_ok {
        if chunk.is_empty() {
            return Some(());
        }
        let prev_sib = if marker.is_null_or_undefined() {
            prop_obj(scope, parent, "lastChild")
        } else {
            as_obj(marker).and_then(|m| prop_obj(scope, m, "previousSibling"))
        };
        if let Some(ps) = prev_sib.filter(|p| prop_i32(scope, *p, "nodeType") == Some(3)) {
            let cv = v8_str(scope, &chunk);
            let _ = call_method(scope, ps, "appendData", &[cv.into()]);
        } else {
            let doc = owner_doc_of(scope, global, parent)
                .or_else(|| prop_obj(scope, global, "document"))?;
            let cv = v8_str(scope, &chunk);
            if let Some(tn) = call_method(scope, doc, "createTextNode", &[cv.into()]) {
                let _ = call_method(scope, parent, "insertBefore", &[tn, marker]);
            }
        }
        if ctx_tag == "style" && ctx_ns == NS_XHTML
            && let Some(tc) = get_prop(scope, parent, "textContent")
        {
            set_prop(scope, parent, "textContent", tc);
        }
        return Some(());
    }

    let new_buf = format!("{prev_buf}{chunk}");
    let initial_doc = idx_obj(scope, st, 9);

    if let Some(coal) = idx_arr(scope, st, 10)
        && let Some(tn) = idx_obj(scope, coal, 0)
        && let Some(orig_len) = coal.get_index(scope, 1).and_then(|v| v.uint32_value(scope))
    {
        let cur_len = prop_u32(scope, tn, "length").unwrap_or(0);
        if cur_len > orig_len {
            let off_v = v8::Integer::new_from_unsigned(scope, orig_len);
            let cnt_v = v8::Integer::new_from_unsigned(scope, cur_len - orig_len);
            let _ = call_method(scope, tn, "deleteData", &[off_v.into(), cnt_v.into()]);
        }
        let nv: Local<v8::Value> = v8::null(scope).into();
        st.set_index(scope, 10, nv);
    }

    let mut moved_script_other_doc = false;
    if let Some(old_nodes) = idx_arr(scope, st, 1) {
        for i in 0..old_nodes.length() {
            if let Some(n) = idx_obj(scope, old_nodes, i) {
                if prop_str_lossy(scope, n, "localName").as_deref() == Some("script")
                    && let (Some(idoc), Some(cur_od)) =
                        (initial_doc, owner_doc_of(scope, global, n))
                    && !cur_od.strict_equals(idoc.into())
                {
                    moved_script_other_doc = true;
                    continue;
                }
                if prop_obj(scope, n, "parentNode")
                    .is_some_and(|p| p.strict_equals(parent.into()))
                {
                    let _ = call_method(scope, n, "remove", &[]);
                }
            }
        }
    }

    let safe = idx_bool(scope, st, 5);
    let cfg = idx_obj(scope, st, 6);
    let mut nodes = parse_html_nodes_in_ctx_ex(scope, global, ctx_el, &new_buf, safe, cfg);
    if moved_script_other_doc {
        nodes.retain(|&n| prop_str_lossy(scope, n, "localName").as_deref() != Some("script"));
    }

    let mut coalesced_text = false;
    let mut coalesced_info: Option<(Local<v8::Object>, u32)> = None;
    if let Some(&first) = nodes.first()
        && prop_i32(scope, first, "nodeType") == Some(3)
    {
        let prev_sib = if marker.is_null_or_undefined() {
            prop_obj(scope, parent, "lastChild")
        } else {
            as_obj(marker).and_then(|m| prop_obj(scope, m, "previousSibling"))
        };
        if let Some(ps) = prev_sib.filter(|p| prop_i32(scope, *p, "nodeType") == Some(3)) {
            let orig_len = prop_u32(scope, ps, "length").unwrap_or(0);
            let txt = prop_str_lossy(scope, first, "data").unwrap_or_default();
            let tv = v8_str(scope, &txt);
            let _ = call_method(scope, ps, "appendData", &[tv.into()]);
            nodes.remove(0);
            coalesced_text = true;
            coalesced_info = Some((ps, orig_len));
        }
    }

    let unclosed_style = !raw_ctx && has_unclosed_style_tag(&new_buf);
    if unclosed_style {
        if let Some(style_el) = find_last_style_in_nodes(scope, &nodes) {
            let tv = v8::Boolean::new(scope, true);
            priv_set(scope, style_el, PRIV_STREAM_STYLE_OPEN, tv.into());
            st.set_index(scope, 11, style_el.into());
        }
    } else if idx_obj(scope, st, 11).is_some() {
        pop_open_style(scope, st);
    }

    if !check_marker_valid(scope, parent, marker) {
        return None;
    }
    for &n in &nodes {
        let _ = call_method(scope, parent, "insertBefore", &[n.into(), marker]);
    }

    let complete = is_complete_html_chunk(&new_buf, &ctx_tag, &ctx_ns, scripting_enabled)
        || (coalesced_text && nodes.is_empty() && !raw_ctx && !has_dangling_char_ref(&new_buf));
    if complete {
        let empty_s = v8_str(scope, "");
        let empty_a = v8::Array::new(scope, 0);
        let nv: Local<v8::Value> = v8::null(scope).into();
        st.set_index(scope, 0, empty_s.into());
        st.set_index(scope, 1, empty_a.into());
        st.set_index(scope, 10, nv);
    } else {
        let bv = v8_str(scope, &new_buf);
        st.set_index(scope, 0, bv.into());
        let new_arr = v8::Array::new(scope, nodes.len() as i32);
        for (i, &n) in nodes.iter().enumerate() {
            new_arr.set_index(scope, i as u32, n.into());
        }
        st.set_index(scope, 1, new_arr.into());
        if let Some((ps, orig_len)) = coalesced_info {
            let ca = v8::Array::new(scope, 2);
            ca.set_index(scope, 0, ps.into());
            let ol_v = v8::Integer::new_from_unsigned(scope, orig_len);
            ca.set_index(scope, 1, ol_v.into());
            st.set_index(scope, 10, ca.into());
        }
    }

    if idx_bool(scope, st, 7) && !moved_script_other_doc {
        let cur_doc = owner_doc_of(scope, global, parent);
        let same_doc = match (initial_doc, cur_doc) {
            (Some(idoc), Some(cdoc)) => idoc.strict_equals(cdoc.into()),
            _ => true,
        };
        let in_template = template_host_of(scope, parent).is_some();
        if same_doc
            && !in_template
            && cur_doc.is_some_and(|d| doc_is_active_for_scripts(scope, global, d))
        {
            super::html_insert::run_inserted_scripts_async(scope, global, &nodes);
        }
    }
});

webidl_cb!(pub(super) fn cb_html_stream_close_or_abort(scope, args) {
    let Some(st) = as_arr(args.data()) else {
        return;
    };
    pop_open_style(scope, st);
    let empty_s = v8_str(scope, "");
    let empty_a = v8::Array::new(scope, 0);
    st.set_index(scope, 0, empty_s.into());
    st.set_index(scope, 1, empty_a.into());
});
