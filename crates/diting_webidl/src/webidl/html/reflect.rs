//! Native HTML reflected-attribute binding engine (Layer 1 of
//! `docs/WEBIDL-NATIVE-REFACTOR.md`, Phase B4 / B1).
//!
//! Brand checks and attribute reads go straight through `dom_direct`
//! (`DomTree`) against static `crate::webapi::reflect_gen::SPECS`, eliminating
//! both JS `tagName`/`getAttribute`/`hasAttribute` round-trips and cross-crate
//! reverse-registration bridges.

use super::reflect_elem_specs::{ELEM_REFLECT_SPECS, find_elem_spec};
use crate::webidl::core::convert::fail as throw_decorated_type_error;
use crate::webidl::core::v8_util::{as_obj, as_str, istr, webidl_cb};
use crate::webidl::finalize::finalize_core::ObjHelpers;
use crate::webidl::finalize::finalize_window::{define_accessor, make_native_fn};
use v8::{Local, Name};

#[derive(Clone, Copy)]
pub enum ReflectKind {
    String,
    StringNte,
    BoolPresence,
    BoolTrueFalse,
    Enum,
    UnsignedLong,
    UnsignedLongDim,
    UlongDef,
    Long,
    Crossorigin,
    Url,
}

#[derive(Clone, Copy)]
pub struct ReflectSpec {
    pub iface: &'static str,
    pub member: &'static str,
    pub attr: &'static str,
    pub kind: ReflectKind,
    /// string default; enum missing-state value
    pub default: &'static str,
    /// enum invalid-state value
    pub invalid: &'static str,
    /// enum empty-string value (`None`: `""` falls through to invalid)
    pub empty: Option<&'static str>,
    /// enum keyword map: ascii-lowercased attribute value -> reflected value
    pub map: &'static [(&'static str, &'static str)],
    /// ulong-def minimum
    pub min: u32,
    /// ulong-def numeric default
    pub udefault: u32,
    /// url kind: absent attribute reads `document.URL` (`formAction`)
    pub fallback_doc: bool,
    /// null/undefined set removes the attribute instead of stringifying
    pub null_removes: bool,
    /// lowercase HTML tag names belonging to this concrete interface
    pub tags: &'static [&'static str],
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum WrapConv {
    None,
    Str,
    Nte,
}

#[derive(Clone, Copy)]
pub enum ConstGetterVal {
    Null,
    Str(&'static str),
}

#[derive(Clone, Copy)]
pub enum ReflectEntry {
    Reflect {
        member: &'static str,
        spec_idx: u16,
        force: bool,
        wrap: WrapConv,
    },
    TokenList {
        member: &'static str,
        attr: &'static str,
        supported: Option<&'static [&'static str]>,
    },
    ConstGetter {
        member: &'static str,
        val: ConstGetterVal,
        force: bool,
    },
    ImplGetter {
        member: &'static str,
        key: &'static str,
        force: bool,
    },
    ImplAccessor {
        member: &'static str,
        key: &'static str,
        force: bool,
        wrap: WrapConv,
        wrap_own: bool,
    },
    ImplMethod {
        member: &'static str,
        key: &'static str,
        arity: u8,
    },
    Delegate {
        member: &'static str,
        wrap: WrapConv,
        wrap_own: bool,
    },
    DelegateFn {
        member: &'static str,
        arity: u8,
    },
    Constant {
        member: &'static str,
        val: i32,
    },
}

#[derive(Clone, Copy)]
pub struct ReflectIfacePlan {
    pub iface: &'static str,
    pub entries: &'static [ReflectEntry],
    pub order: &'static [&'static str],
}

#[inline]
pub(crate) fn probe_dom_pre_insert(
    scope: &v8::PinScope<'_, '_>,
    parent_nid: u32,
    node_nid: u32,
) -> Option<(bool, u8)> {
    crate::dom_direct::with_dom_tree_ref(scope, |dom| {
        let p = diting_dom::NodeId::new(parent_nid);
        let n = diting_dom::NodeId::new(node_nid);
        dom.0.with_node(p, |_| ())?;
        let node_type = dom.0.with_node(n, |node| match &node.data {
            diting_dom::NodeData::Element { .. } => 1u8,
            diting_dom::NodeData::Text { .. } => 3,
            diting_dom::NodeData::ProcessingInstruction { .. } => 7,
            diting_dom::NodeData::Comment { .. } => 8,
            diting_dom::NodeData::Document => 9,
            diting_dom::NodeData::Doctype { .. } => 10,
            diting_dom::NodeData::DocumentFragment => 11,
        })?;
        let is_ancestor = dom.0.is_host_including_inclusive_ancestor(p, n);
        Some((is_ancestor, node_type))
    })?
}

// Stack-only short-lived return value avoiding heap allocation on hot reflected attribute reads.
#[allow(clippy::large_enum_variant)]
enum SmallAttrVal {
    None,
    Inline([u8; 256], u16),
    Heap(String),
}

impl SmallAttrVal {
    #[inline]
    fn from_opt(v: Option<&str>) -> Self {
        let Some(s) = v else {
            return Self::None;
        };
        let b = s.as_bytes();
        if b.len() <= 256 {
            let mut buf = [0u8; 256];
            buf[..b.len()].copy_from_slice(b);
            Self::Inline(buf, b.len() as u16)
        } else {
            Self::Heap(s.to_string())
        }
    }

    #[inline]
    fn as_deref(&self) -> Option<&str> {
        match self {
            Self::None => None,
            // SAFETY: always initialized from valid UTF-8 `&str`.
            Self::Inline(buf, len) => {
                Some(unsafe { std::str::from_utf8_unchecked(&buf[..usize::from(*len)]) })
            }
            Self::Heap(s) => Some(s.as_str()),
        }
    }

    #[inline]
    fn is_some(&self) -> bool {
        !matches!(self, Self::None)
    }
}

fn dom_read_attr_if_html_tag_matches(
    scope: &v8::PinScope<'_, '_>,
    nid: u32,
    brand: i32,
    tags: &[&str],
    attr: &str,
) -> Option<SmallAttrVal> {
    let tag_checked = (brand & crate::dom_wrapper::DOM_BRAND_HTML) != 0
        && crate::dom_wrapper::dom_brand_tag_id(brand) != 0;
    if tag_checked {
        let tid = crate::dom_wrapper::dom_brand_tag_id(brand);
        let (lo, _) = crate::dom_wrapper::html_tag_pair(tid)?;
        if !tags.contains(&lo) {
            return None;
        }
    }
    crate::dom_wrapper::with_fast_dom_tree(scope, |dom| {
        let view = dom.0.read_view();
        let n = view.get(diting_dom::NodeId::new(nid))?;
        if !tag_checked {
            let name = n.as_element()?;
            if name.ns != diting_dom::diting_html5ever::ns!(html)
                || !tags
                    .iter()
                    .any(|&t| name.local.as_str().eq_ignore_ascii_case(t))
            {
                return None;
            }
        }
        Some(SmallAttrVal::from_opt(n.get_attribute_ns("", attr)))
    })?
}

fn dom_has_attr_if_html_tag_matches(
    scope: &v8::PinScope<'_, '_>,
    nid: u32,
    brand: i32,
    tags: &[&str],
    attr: &str,
) -> Option<bool> {
    let tag_checked = (brand & crate::dom_wrapper::DOM_BRAND_HTML) != 0
        && crate::dom_wrapper::dom_brand_tag_id(brand) != 0;
    if tag_checked {
        let tid = crate::dom_wrapper::dom_brand_tag_id(brand);
        let (lo, _) = crate::dom_wrapper::html_tag_pair(tid)?;
        if !tags.contains(&lo) {
            return None;
        }
    }
    crate::dom_wrapper::with_fast_dom_tree(scope, |dom| {
        let view = dom.0.read_view();
        let n = view.get(diting_dom::NodeId::new(nid))?;
        if !tag_checked {
            let name = n.as_element()?;
            if name.ns != diting_dom::diting_html5ever::ns!(html)
                || !tags
                    .iter()
                    .any(|&t| name.local.as_str().eq_ignore_ascii_case(t))
            {
                return None;
            }
        }
        Some(n.get_attribute_ns("", attr).is_some())
    })?
}

#[inline]
fn check_html_tag_matches(
    scope: &v8::PinScope<'_, '_>,
    nid: u32,
    brand: i32,
    tags: &[&str],
) -> bool {
    if (brand & crate::dom_wrapper::DOM_BRAND_HTML) != 0 {
        let tid = crate::dom_wrapper::dom_brand_tag_id(brand);
        if tid != 0 {
            return crate::dom_wrapper::html_tag_pair(tid)
                .is_some_and(|(lo, _)| tags.contains(&lo));
        }
    }
    crate::dom_wrapper::with_fast_dom_tree(scope, |dom| {
        let view = dom.0.read_view();
        let Some(n) = view.get(diting_dom::NodeId::new(nid)) else {
            return false;
        };
        let Some(name) = n.as_element() else {
            return false;
        };
        name.ns == diting_dom::diting_html5ever::ns!(html)
            && tags
                .iter()
                .any(|&t| name.local.as_str().eq_ignore_ascii_case(t))
    })
    .unwrap_or(false)
}

crate::webidl::core::v8_util::ext_refs!(=>
    cb_reflect_get, cb_reflect_set, cb_elem_reflect_get, cb_elem_reflect_set,
);

fn illegal(scope: &mut v8::PinScope<'_, '_>) {
    throw_decorated_type_error(scope, "Illegal invocation", Some(""));
}

#[inline]
fn read_nid_and_brand(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<v8::Object>,
) -> Option<(u32, i32)> {
    if let Some((n, b)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(this) {
        return u32::try_from(n).ok().map(|u| (u, b));
    }
    crate::dom_wrapper::dom_node_nid(scope, this)
        .and_then(|n| u32::try_from(n).ok())
        .map(|u| (u, 0))
}

#[inline]
fn read_nid(scope: &mut v8::PinScope<'_, '_>, this: Local<v8::Object>) -> Option<u32> {
    read_nid_and_brand(scope, this).map(|(n, _)| n)
}

#[inline]
fn is_side_effect_set_attr(attr: &str) -> bool {
    matches!(
        attr,
        "class"
            | "disabled"
            | "data"
            | "form"
            | "href"
            | "id"
            | "name"
            | "nonce"
            | "open"
            | "popover"
            | "style"
            | "src"
            | "srcdoc"
            | "selected"
            | "srcset"
            | "type"
            | "xlink:href"
            | "rel"
            | "slot"
            | "size"
            | "multiple"
    ) || attr.starts_with("on")
        || attr.starts_with("aria-")
}

/// Single-borrow direct write for non-special reflected attributes, eliminating
/// the duplicate `SlowGetAlignedPointer` + `istr` + `normalize_html_attr_name_cow`
/// round-trip through `set_element_attr_native`.
#[inline]
fn try_write_plain_reflect_attr_fast(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<v8::Object>,
    nid: u32,
    attr: &str,
    value: &str,
) -> bool {
    if is_side_effect_set_attr(attr)
        || crate::webidl::dom::domcore_elem_attr::any_surrogate_attr_ever()
    {
        return false;
    }
    let has_cr = crate::dom_wrapper::has_creation_realms(scope);
    let Some((need_cr_cold, root_info, w)) =
        crate::webidl::dom::domcore_elem_attr::try_fast_plain_attr_write_iso(
            scope, nid as i32, attr, value, false, has_cr,
        )
    else {
        return false;
    };
    if need_cr_cold {
        crate::webidl::dom::domcore_elem_attr::record_attr_realm_from_root_info(
            scope, this, nid as i32, attr, root_info,
        );
    }
    if w.has_reactions() || w.sh {
        if let Some(ce) = &w.ce
            && w.nd.is_none()
            && !w.mo
            && w.sc.is_empty()
            && !w.sh
        {
            crate::webidl::dom::dom_patches_api::invoke_ce_attr_changed_direct(
                scope,
                None,
                this,
                &ce.local,
                ce.old.as_deref(),
                ce.new.as_deref(),
                ce.ns.as_deref(),
                true,
            );
            return true;
        }
        let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
        crate::webidl::dom::domcore_elem_attr::handle_dom_attr_write(scope, global, this, &w, true);
        if w.sh {
            let _ = crate::webidl::fetch::blob_form::call_global(
                scope,
                global,
                "__prepareInsertedStylesheetLink",
                &[this.into()],
            );
        }
    }
    true
}

use crate::webidl::fetch::blob_form::call_method;

fn set_attr_with_nid(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<v8::Object>,
    nid_opt: Option<u32>,
    attr: &str,
    value: &str,
) {
    if let Some(nid) = nid_opt {
        if try_write_plain_reflect_attr_fast(scope, this, nid, attr, value) {
            return;
        }
        let k = istr(scope, attr.as_bytes());
        let val = if value.is_empty() {
            v8::String::empty(scope)
        } else {
            v8::String::new(scope, value).unwrap()
        };
        let global = scope.get_current_context().global(scope);
        crate::webidl::dom::domcore_elem::set_element_attr_native(
            scope,
            global,
            this,
            k.into(),
            val.into(),
        );
    } else {
        let k = istr(scope, attr.as_bytes());
        let val = v8::String::new(scope, value).unwrap();
        call_method(scope, this, "setAttribute", &[k.into(), val.into()]);
    }
}

fn set_attr_v8_with_nid(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<v8::Object>,
    nid_opt: Option<u32>,
    attr: &str,
    js_s: Local<v8::String>,
) {
    if let Some(nid) = nid_opt {
        if !is_side_effect_set_attr(attr)
            && !crate::webidl::dom::domcore_elem_attr::any_surrogate_attr_ever()
        {
            let s_ref: &v8::String = &js_s;
            let len = s_ref.length();
            if len == 0 {
                if try_write_plain_reflect_attr_fast(scope, this, nid, attr, "") {
                    return;
                }
            } else if s_ref.is_onebyte() && len <= 256 {
                let mut buf = [0u8; 256];
                s_ref.write_one_byte_v2(scope, 0, &mut buf[..len], v8::WriteFlags::empty());
                if buf[..len].is_ascii() {
                    // SAFETY: verified ASCII above.
                    let val_str = unsafe { std::str::from_utf8_unchecked(&buf[..len]) };
                    if try_write_plain_reflect_attr_fast(scope, this, nid, attr, val_str) {
                        return;
                    }
                }
            } else if s_ref.is_onebyte() && len <= 1024 {
                let mut buf = [0u8; 1024];
                s_ref.write_one_byte_v2(scope, 0, &mut buf[..len], v8::WriteFlags::empty());
                if buf[..len].is_ascii() {
                    // SAFETY: verified ASCII above.
                    let val_str = unsafe { std::str::from_utf8_unchecked(&buf[..len]) };
                    if try_write_plain_reflect_attr_fast(scope, this, nid, attr, val_str) {
                        return;
                    }
                }
            }
        }
        let k = istr(scope, attr.as_bytes());
        let global = scope.get_current_context().global(scope);
        crate::webidl::dom::domcore_elem::set_element_attr_native(
            scope,
            global,
            this,
            k.into(),
            js_s.into(),
        );
    } else {
        crate::webidl::dom::domcore_elem_attr::sync_raw_attr_surrogate(scope, this, attr, js_s);
        let k = istr(scope, attr.as_bytes());
        call_method(scope, this, "setAttribute", &[k.into(), js_s.into()]);
    }
}

fn remove_attr_with_nid(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<v8::Object>,
    nid_opt: Option<u32>,
    attr: &str,
) {
    if let Some(nid) = nid_opt {
        // Per DOM §4.9 ("remove an attribute by name"), removing a non-existent
        // attribute is a complete no-op: zero MutationObserver record, zero CE
        // attributeChangedCallback, zero style/layout invalidation.
        if attr != "selected" {
            let present = crate::dom_wrapper::with_fast_dom_tree(scope, |dom| {
                dom.0
                    .read_view()
                    .get(diting_dom::NodeId::new(nid))
                    .is_some_and(|n| n.get_attribute_ns("", attr).is_some())
            });
            if present == Some(false) {
                if crate::webidl::dom::domcore_elem_attr::any_surrogate_attr_ever() {
                    crate::webidl::dom::domcore_elem_attr::clear_raw_attr_surrogate(
                        scope, this, attr,
                    );
                }
                return;
            }
        }
        let k = istr(scope, attr.as_bytes());
        let global = scope.get_current_context().global(scope);
        crate::webidl::dom::domcore_elem::remove_element_attr_native(scope, global, this, k.into());
    } else {
        let k = istr(scope, attr.as_bytes());
        call_method(scope, this, "removeAttribute", &[k.into()]);
    }
}

pub(crate) fn doc_prop(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<v8::Object>,
    prop: &str,
) -> String {
    let odk = istr(scope, b"ownerDocument");
    let key = v8::String::new(scope, prop).unwrap();
    if let Some(doc) = this.get(scope, odk.into()).and_then(as_obj)
        && let Some(s) = doc.get(scope, key.into()).and_then(as_str)
    {
        let out = s.to_rust_string_lossy(scope);
        if !out.is_empty() {
            return out;
        }
    }
    let global = scope.get_current_context().global(scope);
    let dk = istr(scope, b"document");
    if let Some(doc) = global.get(scope, dk.into()).and_then(as_obj)
        && let Some(s) = doc.get(scope, key.into()).and_then(as_str)
    {
        let out = s.to_rust_string_lossy(scope);
        if !out.is_empty() {
            return out;
        }
    }
    if prop == "baseURI" {
        let lk = istr(scope, b"location");
        let hk = istr(scope, b"href");
        if let Some(loc) = global.get(scope, lk.into()).and_then(as_obj)
            && let Some(s) = loc.get(scope, hk.into()).and_then(as_str)
        {
            return s.to_rust_string_lossy(scope);
        }
    }
    String::new()
}

pub(crate) fn parse_int_attr(v: &str) -> Option<f64> {
    let b = v.as_bytes();
    let mut i = 0;
    while i < b.len() && matches!(b[i], b'\t' | b'\n' | 0x0c | b'\r' | b' ') {
        i += 1;
    }
    let neg = if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
        let n = b[i] == b'-';
        i += 1;
        n
    } else {
        false
    };
    let start = i;
    let mut n: f64 = 0.0;
    while i < b.len() && b[i].is_ascii_digit() {
        n = n * 10.0 + f64::from(b[i] - b'0');
        i += 1;
    }
    if i == start {
        return None;
    }
    Some(if neg && n != 0.0 { -n } else { n })
}

pub(crate) fn to_int32(n: f64) -> i32 {
    if !n.is_finite() {
        return 0;
    }
    let t = n.trunc() % 4294967296.0;
    let t = if t < 0.0 { t + 4294967296.0 } else { t };
    if t > 2147483647.0 {
        (t - 4294967296.0) as i64 as i32
    } else {
        t as i64 as i32
    }
}

pub(crate) fn to_uint32(n: f64) -> u32 {
    if !n.is_finite() {
        return 0;
    }
    let t = n.trunc() % 4294967296.0;
    let t = if t < 0.0 { t + 4294967296.0 } else { t };
    t as i64 as u32
}

fn button_auto_type(scope: &mut v8::PinScope<'_, '_>, this: Local<v8::Object>) -> &'static str {
    let has_attr = |scope: &mut v8::PinScope<'_, '_>, name: &str| -> bool {
        let k = v8::String::new(scope, name).unwrap();
        if read_nid(scope, this).is_some() {
            let global = scope.get_current_context().global(scope);
            crate::webidl::dom::domcore_elem::has_element_attr_native(scope, global, this, k.into())
        } else {
            call_method(scope, this, "hasAttribute", &[k.into()])
                .is_some_and(|v| v.boolean_value(scope))
        }
    };
    if has_attr(scope, "command") || has_attr(scope, "commandfor") {
        return "button";
    }
    let pk = istr(scope, b"parentElement");
    let lnk = istr(scope, b"localName");
    let in_select = this
        .get(scope, pk.into())
        .and_then(as_obj)
        .and_then(|p| p.get(scope, lnk.into()))
        .is_some_and(|v| v.is_string() && v.to_rust_string_lossy(scope) == "select");
    if in_select { "button" } else { "submit" }
}

fn reflect_eval_get<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<v8::Object>,
    spec: &ReflectSpec,
    attr: SmallAttrVal,
) -> Local<'s, v8::Value> {
    let attr_s = attr.as_deref();
    match spec.kind {
        ReflectKind::String | ReflectKind::StringNte => {
            if attr.is_some()
                && let Some(raw_v) = crate::webidl::dom::domcore_elem_attr::get_raw_attr_surrogate(
                    scope, this, spec.attr,
                )
            {
                return raw_v;
            }
            let out = attr_s.unwrap_or(spec.default);
            if out.is_empty() {
                v8::String::empty(scope).into()
            } else {
                v8::String::new(scope, out).unwrap().into()
            }
        }
        ReflectKind::BoolPresence => v8::Boolean::new(scope, attr.is_some()).into(),
        ReflectKind::BoolTrueFalse => v8::Boolean::new(scope, attr_s == Some("true")).into(),
        ReflectKind::Enum => {
            if spec.iface == "HTMLButtonElement" && spec.member == "type" {
                let out = match attr_s {
                    Some(v) if v.eq_ignore_ascii_case("submit") => "submit",
                    Some(v) if v.eq_ignore_ascii_case("reset") => "reset",
                    Some(v) if v.eq_ignore_ascii_case("button") => "button",
                    _ => button_auto_type(scope, this),
                };
                return istr(scope, out.as_bytes()).into();
            }
            let out: &str = match attr_s {
                None => spec.default,
                Some(v) => {
                    let keyed = spec
                        .map
                        .iter()
                        .find(|(k, _)| v.eq_ignore_ascii_case(k))
                        .map(|(_, val)| *val);
                    if v.is_empty() {
                        spec.empty.or(keyed).unwrap_or(spec.invalid)
                    } else {
                        keyed.unwrap_or(spec.invalid)
                    }
                }
            };
            if out.is_empty() {
                v8::String::empty(scope).into()
            } else {
                v8::String::new(scope, out).unwrap().into()
            }
        }
        ReflectKind::UnsignedLong | ReflectKind::UnsignedLongDim => {
            let max = if matches!(spec.kind, ReflectKind::UnsignedLong) {
                2147483647.0
            } else {
                4294967295.0
            };
            let out = match attr_s {
                None => 0.0,
                Some(v) => match parse_int_attr(v) {
                    Some(n) if (0.0..=max).contains(&n) => n,
                    _ => 0.0,
                },
            };
            v8::Number::new(scope, out).into()
        }
        ReflectKind::UlongDef => {
            let out = match attr_s {
                None => f64::from(spec.udefault),
                Some(v) => match parse_int_attr(v) {
                    Some(n) if n >= f64::from(spec.min) && n <= 2147483647.0 => n,
                    _ => f64::from(spec.udefault),
                },
            };
            v8::Number::new(scope, out).into()
        }
        ReflectKind::Long => {
            let out = match attr_s {
                None => 0.0,
                Some(v) => match parse_int_attr(v) {
                    Some(n) if (-2147483648.0..=2147483647.0).contains(&n) => n,
                    _ => 0.0,
                },
            };
            v8::Number::new(scope, out).into()
        }
        ReflectKind::Crossorigin => match attr_s {
            None => v8::null(scope).into(),
            Some(v) => {
                let out = if v.eq_ignore_ascii_case("use-credentials") {
                    b"use-credentials".as_slice()
                } else {
                    b"anonymous".as_slice()
                };
                istr(scope, out).into()
            }
        },
        ReflectKind::Url => {
            let out = match attr_s {
                None => {
                    if spec.fallback_doc {
                        doc_prop(scope, this, "URL")
                    } else {
                        spec.default.to_string()
                    }
                }
                Some(v) => {
                    let base = doc_prop(scope, this, "baseURI");
                    let resolved = url::Url::parse(&base)
                        .and_then(|b| b.join(v))
                        .or_else(|_| url::Url::parse(v));
                    match resolved {
                        Ok(u) => u.to_string(),
                        Err(_) => v.to_string(),
                    }
                }
            };
            v8::String::new(scope, &out).unwrap().into()
        }
    }
}

fn reflect_eval_set(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<v8::Object>,
    nid_opt: Option<u32>,
    spec: &ReflectSpec,
    v: Local<v8::Value>,
) {
    macro_rules! symbol_prefix {
        () => {
            format!(
                "Failed to set the '{}' property on '{}'",
                spec.member, spec.iface
            )
        };
    }
    macro_rules! number {
        () => {{
            if v.is_symbol() {
                let prefix = symbol_prefix!();
                throw_decorated_type_error(
                    scope,
                    "Cannot convert a Symbol value to a number",
                    Some(&prefix),
                );
                return;
            }
            let Some(n) = v.number_value(scope) else {
                return;
            };
            n
        }};
    }
    match spec.kind {
        ReflectKind::BoolPresence => {
            if v.boolean_value(scope) {
                set_attr_with_nid(scope, this, nid_opt, spec.attr, "");
            } else {
                remove_attr_with_nid(scope, this, nid_opt, spec.attr);
            }
        }
        ReflectKind::BoolTrueFalse => {
            let out = if v.boolean_value(scope) {
                "true"
            } else {
                "false"
            };
            set_attr_with_nid(scope, this, nid_opt, spec.attr, out);
        }
        ReflectKind::UnsignedLong | ReflectKind::UnsignedLongDim => {
            let n = number!();
            let u = to_uint32(n);
            let out = if u > 2147483647 { 0 } else { u };
            let mut buf = [0u8; 24];
            let s = crate::webidl::dom::domcore_elem_attr::fmt_i64_ascii(i64::from(out), &mut buf);
            set_attr_with_nid(scope, this, nid_opt, spec.attr, s);
        }
        ReflectKind::UlongDef => {
            let n = number!();
            let u = to_uint32(n);
            let out = if u > 2147483647 || u < spec.min {
                spec.udefault
            } else {
                u
            };
            let mut buf = [0u8; 24];
            let s = crate::webidl::dom::domcore_elem_attr::fmt_i64_ascii(i64::from(out), &mut buf);
            set_attr_with_nid(scope, this, nid_opt, spec.attr, s);
        }
        ReflectKind::Long => {
            let n = number!();
            let mut buf = [0u8; 24];
            let s = crate::webidl::dom::domcore_elem_attr::fmt_i64_ascii(
                i64::from(to_int32(n)),
                &mut buf,
            );
            set_attr_with_nid(scope, this, nid_opt, spec.attr, s);
        }
        ReflectKind::Crossorigin => {
            if v.is_null() || v.is_undefined() {
                remove_attr_with_nid(scope, this, nid_opt, spec.attr);
                return;
            }
            if v.is_symbol() {
                let prefix = symbol_prefix!();
                throw_decorated_type_error(
                    scope,
                    "Cannot convert a Symbol value to a string",
                    Some(&prefix),
                );
                return;
            }
            let Some(js_s) = Local::<v8::String>::try_from(v)
                .ok()
                .or_else(|| v.to_string(scope))
            else {
                return;
            };
            set_attr_v8_with_nid(scope, this, nid_opt, spec.attr, js_s);
        }
        ReflectKind::StringNte => {
            if v.is_null() {
                if crate::webidl::dom::domcore_elem_attr::any_surrogate_attr_ever() {
                    crate::webidl::dom::domcore_elem_attr::clear_raw_attr_surrogate(
                        scope, this, spec.attr,
                    );
                }
                set_attr_with_nid(scope, this, nid_opt, spec.attr, "");
            } else {
                let Some(js_s) = Local::<v8::String>::try_from(v)
                    .ok()
                    .or_else(|| v.to_string(scope))
                else {
                    return;
                };
                set_attr_v8_with_nid(scope, this, nid_opt, spec.attr, js_s);
            }
        }
        _ => {
            if spec.null_removes && (v.is_null() || v.is_undefined()) {
                if crate::webidl::dom::domcore_elem_attr::any_surrogate_attr_ever() {
                    crate::webidl::dom::domcore_elem_attr::clear_raw_attr_surrogate(
                        scope, this, spec.attr,
                    );
                }
                remove_attr_with_nid(scope, this, nid_opt, spec.attr);
                return;
            }
            let Some(js_s) = Local::<v8::String>::try_from(v)
                .ok()
                .or_else(|| v.to_string(scope))
            else {
                return;
            };
            set_attr_v8_with_nid(scope, this, nid_opt, spec.attr, js_s);
        }
    }
}

webidl_cb!(fn cb_reflect_get(scope, args, mut rv) {
    let idx = args.data().int32_value(scope).unwrap_or(0) as usize;
    let Some(spec) = crate::webapi::reflect_gen::SPECS.get(idx) else {
        illegal(scope);
        return;
    };
    let this = args.this();
    let Some((nid, brand)) = read_nid_and_brand(scope, this) else {
        illegal(scope);
        return;
    };
    if matches!(spec.kind, ReflectKind::BoolPresence) {
        let Some(has) = dom_has_attr_if_html_tag_matches(scope, nid, brand, spec.tags, spec.attr)
        else {
            illegal(scope);
            return;
        };
        rv.set_bool(has);
        return;
    }
    let Some(attr) = dom_read_attr_if_html_tag_matches(scope, nid, brand, spec.tags, spec.attr)
    else {
        illegal(scope);
        return;
    };
    let val = reflect_eval_get(scope, this, spec, attr);
    rv.set(val);
});

webidl_cb!(fn cb_reflect_set(scope, args) {
    let idx = args.data().int32_value(scope).unwrap_or(0) as usize;
    let Some(spec) = crate::webapi::reflect_gen::SPECS.get(idx) else {
        illegal(scope);
        return;
    };
    let this = args.this();
    let Some((nid, brand)) = read_nid_and_brand(scope, this) else {
        illegal(scope);
        return;
    };
    if !check_html_tag_matches(scope, nid, brand, spec.tags) {
        illegal(scope);
        return;
    }
    reflect_eval_set(scope, this, Some(nid), spec, args.get(0));
});

webidl_cb!(fn cb_elem_reflect_get(scope, args, mut rv) -> Option<()> {
    let idx = args.data().int32_value(scope).unwrap_or(0) as usize;
    let spec = ELEM_REFLECT_SPECS.get(idx)?;
    let this = args.this();
    let nid_opt = read_nid(scope, this);
    if matches!(spec.kind, ReflectKind::BoolPresence) {
        if let Some(nid) = nid_opt {
            let has = crate::dom_wrapper::with_fast_dom_tree(scope, |dom| {
                dom.0
                    .read_view()
                    .get(diting_dom::NodeId::new(nid))
                    .is_some_and(|n| n.get_attribute_ns("", spec.attr).is_some())
            })
            .unwrap_or(false);
            rv.set_bool(has);
            return None;
        }
        let ak = istr(scope, spec.attr.as_bytes());
        let has = call_method(scope, this, "hasAttribute", &[ak.into()])
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false);
        rv.set_bool(has);
        return None;
    }
    let ak = istr(scope, spec.attr.as_bytes());
    let attr = if nid_opt.is_some() {
        let global = scope.get_current_context().global(scope);
        crate::webidl::dom::domcore_elem::get_element_attr_native(scope, global, this, ak.into())
            .filter(|v| !v.is_null_or_undefined())
            .map(|v| v.to_rust_string_lossy(scope))
    } else {
        let v = call_method(scope, this, "getAttribute", &[ak.into()])?;
        if v.is_null_or_undefined() {
            None
        } else {
            Some(v.to_rust_string_lossy(scope))
        }
    };
    let val = reflect_eval_get(
        scope,
        this,
        spec,
        attr.map_or(SmallAttrVal::None, SmallAttrVal::Heap),
    );
    rv.set(val);
});

webidl_cb!(fn cb_elem_reflect_set(scope, args) -> Option<()> {
    let idx = args.data().int32_value(scope).unwrap_or(0) as usize;
    let spec = ELEM_REFLECT_SPECS.get(idx)?;
    let this = args.this();
    let nid_opt = read_nid(scope, this);
    reflect_eval_set(scope, this, nid_opt, spec, args.get(0));
});

pub(crate) fn install_host_reflector(
    scope: &mut v8::PinScope<'_, '_>,
    h: &ObjHelpers<'_>,
    proto: Local<v8::Object>,
    member: &str,
    spec_idx: u16,
) -> bool {
    if std::env::var("DITING_REFLECT_OFF").is_ok() {
        return false;
    }
    let data: Local<v8::Value> = v8::Integer::new(scope, i32::from(spec_idx)).into();
    let gname = format!("get {member}");
    let sname = format!("set {member}");
    let (Some(g), Some(s)) = (
        make_native_fn(scope, cb_reflect_get, &gname, 0, Some(data)),
        make_native_fn(scope, cb_reflect_set, &sname, 1, Some(data)),
    ) else {
        return false;
    };
    let mk: Local<Name> = v8::String::new(scope, member).unwrap().into();
    define_accessor(scope, h, proto, mk, Some(g), Some(s), true, true);
    true
}

pub(crate) fn install_elem_reflector(
    scope: &mut v8::PinScope<'_, '_>,
    h: &ObjHelpers<'_>,
    proto: Local<v8::Object>,
    iface: &str,
    member: &str,
) -> bool {
    let Some(idx) = find_elem_spec(iface, member) else {
        return false;
    };
    let data: Local<v8::Value> = v8::Integer::new(scope, idx as i32).into();
    let gname = format!("get {member}");
    let sname = format!("set {member}");
    let (Some(g), Some(s)) = (
        make_native_fn(scope, cb_elem_reflect_get, &gname, 0, Some(data)),
        make_native_fn(scope, cb_elem_reflect_set, &sname, 1, Some(data)),
    ) else {
        return false;
    };
    let mk: Local<Name> = v8::String::new(scope, member).unwrap().into();
    define_accessor(scope, h, proto, mk, Some(g), Some(s), true, true);
    true
}
