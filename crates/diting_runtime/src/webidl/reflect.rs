//! Native HTML reflected-attribute binding engine (Layer 1 of
//! `docs/WEBIDL-NATIVE-REFACTOR.md`, Phase B4).
//!
//! Replaces legacy `crates/diting_runtime/src/native/{reflect,reflect_table}.rs`.
//! Brand checks and attribute reads go straight through [`ReflectHost`] into
//! `diting_js::webapi::reflect` (`OpState -> DomTree`), eliminating all JS
//! `tagName`/`getAttribute`/`hasAttribute` round-trips on reads while preserving
//! JS mutation-hook side effects (`MutationObserver`, custom elements, id/name
//! registries, stylesheet links) on writes until Phase D moves `setAttribute`
//! into Rust.

use super::finalize::{obj_helpers, ObjHelpers};
use super::finalize_window::{define_accessor, make_native_fn, RawCb};
use super::reflect_elem_specs::{find_elem_spec, ELEM_REFLECT_SPECS};
use std::sync::OnceLock;
use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyAttribute, ReturnValue,
};

#[allow(dead_code)]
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

/// Direct `DomTree` reader returning `(lowercase_html_tag, Option<attr_value>)`
/// for HTML element `nid`.
pub type TagAttrReadFn = fn(&v8::Isolate, u32, &str) -> Option<(String, Option<String>)>;

/// Direct `DomTree` reader returning `lowercase_html_tag` for HTML element `nid`.
pub type TagReadFn = fn(&v8::Isolate, u32) -> Option<String>;

/// Host bridge registered by `diting_js::webapi::reflect` (and at snapshot bake
/// time by `build.rs`) so `diting_runtime` stays dependency-pure (R1).
pub struct ReflectHost {
    pub specs: &'static [ReflectSpec],
    /// Returns `None` if `nid` is missing, not an element, or not in the HTML namespace.
    pub read_tag_and_attr: TagAttrReadFn,
    /// Returns `None` if `nid` is missing, not an element, or not in the HTML namespace.
    pub read_tag: TagReadFn,
}

static REFLECT_HOST: OnceLock<ReflectHost> = OnceLock::new();

/// Register the embedder's reflection spec table and direct `DomTree` accessors.
pub fn register_reflect_host(host: ReflectHost) {
    let _ = REFLECT_HOST.set(host);
}

/// Direct `DomTree` pre-insertion probe: given `(parent_nid, node_nid)`, returns
/// `Some((is_host_including_inclusive_ancestor, node_type))` when both nodes
/// live in the active realm's `DomTree`, or `None` to fall back to JS walking.
pub type PreInsertProbeFn = fn(&v8::Isolate, u32, u32) -> Option<(bool, u8)>;

static PRE_INSERT_PROBE: OnceLock<PreInsertProbeFn> = OnceLock::new();

/// Register the embedder's direct `DomTree` pre-insertion validator so DOM
/// tree mutators (`appendChild`/`insertBefore`/`replaceChild`/`moveBefore`)
/// skip per-step JS `parentNode` / `nodeType` getter round-trips.
pub fn register_dom_pre_insert_probe(f: PreInsertProbeFn) {
    let _ = PRE_INSERT_PROBE.set(f);
}

#[inline]
pub(crate) fn probe_dom_pre_insert(
    scope: &v8::Isolate,
    parent_nid: u32,
    node_nid: u32,
) -> Option<(bool, u8)> {
    (PRE_INSERT_PROBE.get()?)(scope, parent_nid, node_nid)
}

pub(crate) fn reflect_external_refs() -> [RawCb; 5] {
    [
        cb_reflect_get,
        cb_reflect_set,
        cb_reflect_install_one,
        cb_elem_reflect_get,
        cb_elem_reflect_set,
    ]
}

/// Install `globalThis.__diting_reflect_one` ahead of `platform_bundle.js`.
pub fn install_reflect_fn(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    if let Some(f) = make_native_fn(
        scope,
        cb_reflect_install_one,
        "__diting_reflect_one",
        3,
        None,
    ) {
        let k = v8::String::new(scope, "__diting_reflect_one").unwrap();
        let _ = global.define_own_property(scope, k.into(), f.into(), PropertyAttribute::DONT_ENUM);
    }
}

fn throw_type_error(scope: &mut v8::PinScope<'_, '_>, msg: &str) {
    let m = v8::String::new(scope, msg).unwrap();
    let e = v8::Exception::type_error(scope, m);
    if let Ok(obj) = Local::<v8::Object>::try_from(e) {
        let key = v8::String::new(scope, "message").unwrap();
        obj.define_own_property(scope, key.into(), m.into(), PropertyAttribute::NONE);
    }
    scope.throw_exception(e);
}

fn illegal(scope: &mut v8::PinScope<'_, '_>) {
    throw_type_error(scope, "Illegal invocation");
}

fn read_nid(scope: &mut v8::PinScope<'_, '_>, this: Local<v8::Object>) -> Option<u32> {
    let key = v8::String::new(scope, "_nid").unwrap();
    let v = this.get(scope, key.into())?;
    let n = v.int32_value(scope)?;
    u32::try_from(n).ok()
}

use super::blob_form_d1e::call_method;

fn set_attr(scope: &mut v8::PinScope<'_, '_>, this: Local<v8::Object>, attr: &str, value: &str) {
    let k = v8::String::new(scope, attr).unwrap();
    let val = v8::String::new(scope, value).unwrap();
    if read_nid(scope, this).is_some() {
        let global = scope.get_current_context().global(scope);
        super::domcore_elem_d2::set_element_attr_native(scope, global, this, k.into(), val.into());
    } else {
        call_method(scope, this, "setAttribute", &[k.into(), val.into()]);
    }
}

fn remove_attr(scope: &mut v8::PinScope<'_, '_>, this: Local<v8::Object>, attr: &str) {
    let k = v8::String::new(scope, attr).unwrap();
    if read_nid(scope, this).is_some() {
        let global = scope.get_current_context().global(scope);
        super::domcore_elem_d2::remove_element_attr_native(scope, global, this, k.into());
    } else {
        call_method(scope, this, "removeAttribute", &[k.into()]);
    }
}

pub(crate) fn doc_prop(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<v8::Object>,
    prop: &str,
) -> String {
    let odk = v8::String::new(scope, "ownerDocument").unwrap();
    let key = v8::String::new(scope, prop).unwrap();
    if let Some(doc) = this
        .get(scope, odk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(s) = doc
            .get(scope, key.into())
            .and_then(|v| Local::<v8::String>::try_from(v).ok())
        {
            let out = s.to_rust_string_lossy(scope);
            if !out.is_empty() {
                return out;
            }
        }
    }
    let global = scope.get_current_context().global(scope);
    let dk = v8::String::new(scope, "document").unwrap();
    if let Some(doc) = global
        .get(scope, dk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(s) = doc
            .get(scope, key.into())
            .and_then(|v| Local::<v8::String>::try_from(v).ok())
        {
            let out = s.to_rust_string_lossy(scope);
            if !out.is_empty() {
                return out;
            }
        }
    }
    if prop == "baseURI" {
        let lk = v8::String::new(scope, "location").unwrap();
        let hk = v8::String::new(scope, "href").unwrap();
        if let Some(loc) = global
            .get(scope, lk.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(s) = loc
                .get(scope, hk.into())
                .and_then(|v| Local::<v8::String>::try_from(v).ok())
            {
                return s.to_rust_string_lossy(scope);
            }
        }
    }
    String::new()
}

pub(crate) fn ascii_lower(v: &str) -> String {
    v.chars()
        .map(|c| {
            if c.is_ascii_uppercase() {
                c.to_ascii_lowercase()
            } else {
                c
            }
        })
        .collect()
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
            super::domcore_elem_d2::has_element_attr_native(scope, global, this, k.into())
        } else {
            call_method(scope, this, "hasAttribute", &[k.into()])
                .is_some_and(|v| v.boolean_value(scope))
        }
    };
    if has_attr(scope, "command") || has_attr(scope, "commandfor") {
        return "button";
    }
    let pk = v8::String::new(scope, "parentElement").unwrap();
    let lnk = v8::String::new(scope, "localName").unwrap();
    let in_select = this
        .get(scope, pk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|p| p.get(scope, lnk.into()))
        .is_some_and(|v| v.is_string() && v.to_rust_string_lossy(scope) == "select");
    if in_select {
        "button"
    } else {
        "submit"
    }
}

fn reflect_eval_get<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<v8::Object>,
    spec: &ReflectSpec,
    attr: Option<String>,
) -> Local<'s, v8::Value> {
    match spec.kind {
        ReflectKind::String | ReflectKind::StringNte => {
            let out = attr.as_deref().unwrap_or(spec.default);
            v8::String::new(scope, out).unwrap().into()
        }
        ReflectKind::BoolPresence => v8::Boolean::new(scope, attr.is_some()).into(),
        ReflectKind::BoolTrueFalse => {
            v8::Boolean::new(scope, attr.as_deref() == Some("true")).into()
        }
        ReflectKind::Enum => {
            if spec.iface == "HTMLButtonElement" && spec.member == "type" {
                let out = match &attr {
                    Some(v) => {
                        let low = ascii_lower(v);
                        if low == "submit" {
                            "submit"
                        } else if low == "reset" {
                            "reset"
                        } else if low == "button" {
                            "button"
                        } else {
                            button_auto_type(scope, this)
                        }
                    }
                    None => button_auto_type(scope, this),
                };
                return v8::String::new(scope, out).unwrap().into();
            }
            let out: &str = match &attr {
                None => spec.default,
                Some(v) => {
                    let low = ascii_lower(v);
                    let keyed = spec
                        .map
                        .iter()
                        .find(|(k, _)| *k == low)
                        .map(|(_, val)| *val);
                    if low.is_empty() {
                        spec.empty.or(keyed).unwrap_or(spec.invalid)
                    } else {
                        keyed.unwrap_or(spec.invalid)
                    }
                }
            };
            v8::String::new(scope, out).unwrap().into()
        }
        ReflectKind::UnsignedLong | ReflectKind::UnsignedLongDim => {
            let max = if matches!(spec.kind, ReflectKind::UnsignedLong) {
                2147483647.0
            } else {
                4294967295.0
            };
            let out = match &attr {
                None => 0.0,
                Some(v) => match parse_int_attr(v) {
                    Some(n) if (0.0..=max).contains(&n) => n,
                    _ => 0.0,
                },
            };
            v8::Number::new(scope, out).into()
        }
        ReflectKind::UlongDef => {
            let out = match &attr {
                None => f64::from(spec.udefault),
                Some(v) => match parse_int_attr(v) {
                    Some(n) if n >= f64::from(spec.min) && n <= 2147483647.0 => n,
                    _ => f64::from(spec.udefault),
                },
            };
            v8::Number::new(scope, out).into()
        }
        ReflectKind::Long => {
            let out = match &attr {
                None => 0.0,
                Some(v) => match parse_int_attr(v) {
                    Some(n) if (-2147483648.0..=2147483647.0).contains(&n) => n,
                    _ => 0.0,
                },
            };
            v8::Number::new(scope, out).into()
        }
        ReflectKind::Crossorigin => match &attr {
            None => v8::null(scope).into(),
            Some(v) => {
                let out = if ascii_lower(v) == "use-credentials" {
                    "use-credentials"
                } else {
                    "anonymous"
                };
                v8::String::new(scope, out).unwrap().into()
            }
        },
        ReflectKind::Url => {
            let out = match &attr {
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
                        Err(_) => v.clone(),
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
    spec: &ReflectSpec,
    v: Local<v8::Value>,
) {
    let prefix = format!(
        "Failed to set the '{}' property on '{}'",
        spec.member, spec.iface
    );
    macro_rules! dom_string {
        () => {{
            if v.is_symbol() {
                throw_type_error(
                    scope,
                    &format!("{prefix}: Cannot convert a Symbol value to a string"),
                );
                return;
            }
            let Some(s) = v.to_string(scope) else {
                return;
            };
            s.to_rust_string_lossy(scope)
        }};
    }
    macro_rules! number {
        () => {{
            if v.is_symbol() {
                throw_type_error(
                    scope,
                    &format!("{prefix}: Cannot convert a Symbol value to a number"),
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
                set_attr(scope, this, spec.attr, "");
            } else {
                remove_attr(scope, this, spec.attr);
            }
        }
        ReflectKind::BoolTrueFalse => {
            let out = if v.boolean_value(scope) {
                "true"
            } else {
                "false"
            };
            set_attr(scope, this, spec.attr, out);
        }
        ReflectKind::UnsignedLong | ReflectKind::UnsignedLongDim => {
            let n = number!();
            let u = to_uint32(n);
            let out = if u > 2147483647 { 0 } else { u };
            set_attr(scope, this, spec.attr, &out.to_string());
        }
        ReflectKind::UlongDef => {
            let n = number!();
            let u = to_uint32(n);
            let out = if u > 2147483647 || u < spec.min {
                spec.udefault
            } else {
                u
            };
            set_attr(scope, this, spec.attr, &out.to_string());
        }
        ReflectKind::Long => {
            let n = number!();
            set_attr(scope, this, spec.attr, &to_int32(n).to_string());
        }
        ReflectKind::Crossorigin => {
            if v.is_null() || v.is_undefined() {
                remove_attr(scope, this, spec.attr);
                return;
            }
            let s = dom_string!();
            set_attr(scope, this, spec.attr, &s);
        }
        ReflectKind::StringNte => {
            let s = if v.is_null() {
                String::new()
            } else {
                dom_string!()
            };
            set_attr(scope, this, spec.attr, &s);
        }
        _ => {
            if spec.null_removes && (v.is_null() || v.is_undefined()) {
                remove_attr(scope, this, spec.attr);
                return;
            }
            let s = dom_string!();
            set_attr(scope, this, spec.attr, &s);
        }
    }
}

unsafe extern "C" fn cb_reflect_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);

    let Some(host) = REFLECT_HOST.get() else {
        illegal(scope);
        return;
    };
    let idx = args.data().int32_value(scope).unwrap_or(0) as usize;
    let Some(spec) = host.specs.get(idx) else {
        illegal(scope);
        return;
    };
    let this = args.this();
    let Some(nid) = read_nid(scope, this) else {
        illegal(scope);
        return;
    };
    let Some((tag, attr)) = (host.read_tag_and_attr)(scope, nid, spec.attr) else {
        illegal(scope);
        return;
    };
    if !spec.tags.iter().any(|&t| t == tag) {
        illegal(scope);
        return;
    }
    let val = reflect_eval_get(scope, this, spec, attr);
    rv.set(val);
}

unsafe extern "C" fn cb_reflect_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    let Some(host) = REFLECT_HOST.get() else {
        illegal(scope);
        return;
    };
    let idx = args.data().int32_value(scope).unwrap_or(0) as usize;
    let Some(spec) = host.specs.get(idx) else {
        illegal(scope);
        return;
    };
    let this = args.this();
    let Some(nid) = read_nid(scope, this) else {
        illegal(scope);
        return;
    };
    let Some(tag) = (host.read_tag)(scope, nid) else {
        illegal(scope);
        return;
    };
    if !spec.tags.iter().any(|&t| t == tag) {
        illegal(scope);
        return;
    }
    reflect_eval_set(scope, this, spec, args.get(0));
}

unsafe extern "C" fn cb_elem_reflect_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let idx = args.data().int32_value(scope).unwrap_or(0) as usize;
    let Some(spec) = ELEM_REFLECT_SPECS.get(idx) else {
        return;
    };
    let this = args.this();
    let ak = v8::String::new(scope, spec.attr).unwrap();
    let attr = if read_nid(scope, this).is_some() {
        let global = scope.get_current_context().global(scope);
        if matches!(spec.kind, ReflectKind::BoolPresence) {
            super::domcore_elem_d2::has_element_attr_native(scope, global, this, ak.into())
                .then(String::new)
        } else {
            super::domcore_elem_d2::get_element_attr_native(scope, global, this, ak.into())
                .filter(|v| !v.is_null_or_undefined())
                .map(|v| v.to_rust_string_lossy(scope))
        }
    } else if matches!(spec.kind, ReflectKind::BoolPresence) {
        let has = call_method(scope, this, "hasAttribute", &[ak.into()])
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false);
        has.then(String::new)
    } else {
        let Some(v) = call_method(scope, this, "getAttribute", &[ak.into()]) else {
            return;
        };
        if v.is_null_or_undefined() {
            None
        } else {
            Some(v.to_rust_string_lossy(scope))
        }
    };
    let val = reflect_eval_get(scope, this, spec, attr);
    ReturnValue::from_function_callback_info(info).set(val);
}

unsafe extern "C" fn cb_elem_reflect_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let idx = args.data().int32_value(scope).unwrap_or(0) as usize;
    let Some(spec) = ELEM_REFLECT_SPECS.get(idx) else {
        return;
    };
    reflect_eval_set(scope, args.this(), spec, args.get(0));
}

pub(super) fn install_host_reflector(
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

pub(super) fn install_elem_reflector(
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

unsafe extern "C" fn cb_reflect_install_one(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    macro_rules! fail {
        () => {{
            rv.set(v8::Boolean::new(scope, false).into());
            return;
        }};
    }
    let Some(host) = REFLECT_HOST.get() else {
        fail!();
    };
    let Ok(proto) = Local::<v8::Object>::try_from(args.get(0)) else {
        fail!();
    };
    let member = args.get(1).to_rust_string_lossy(scope);
    let iface = args.get(2).to_rust_string_lossy(scope);
    if std::env::var("DITING_REFLECT_OFF").is_ok() {
        fail!();
    }
    let Some(idx) = host
        .specs
        .iter()
        .position(|s| s.iface == iface && s.member == member)
    else {
        fail!();
    };
    let data: Local<v8::Value> = v8::Integer::new(scope, idx as i32).into();
    let gname = format!("get {member}");
    let sname = format!("set {member}");
    let Some(g) = make_native_fn(scope, cb_reflect_get, &gname, 0, Some(data)) else {
        fail!();
    };
    let Some(s) = make_native_fn(scope, cb_reflect_set, &sname, 1, Some(data)) else {
        fail!();
    };
    let global = scope.get_current_context().global(scope);
    let Some(h) = obj_helpers(scope, global) else {
        fail!();
    };
    let mk: Local<Name> = v8::String::new(scope, &member).unwrap().into();
    define_accessor(scope, &h, proto, mk, Some(g), Some(s), true, true);
    rv.set(v8::Boolean::new(scope, true).into());
}
