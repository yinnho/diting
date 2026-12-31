//! Cached per-realm V8 `ObjectTemplate` allocators, zero-closure
//! `set_native_data_property` bindings, `IndexedPropertyHandler`, `@page`
//! `NamedPropertyHandler`, and V8 snapshot external-reference registration for
//! native `CSSStyleDeclaration` instances.

use std::borrow::Cow;
use std::collections::HashSet;

use v8::{Local, MapFnTo, Name, PropertyAttribute};

use crate::dom_wrapper::v8_str_ascii_fast;
use crate::webidl::core::v8_util::{as_arr, as_obj, istr, priv_get, priv_set};
use crate::webidl::fetch::blob_form::{get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::RawCb;

use super::fast_api::{pull_style_attr_with_handle, with_realm_fast};
use super::props_fast::{
    CSS_DECL_FIELD_COUNT, DeclFastMeta, FAST_CSS_FLOAT_SET, HOT_CSS_PROPS, INFO_HOT_PROP_SET,
    RK_NONE, RK_PAGE, cb_css_decl_cssfloat_get, cb_css_decl_cssfloat_set, cb_css_hot_prop_get,
    cb_css_hot_prop_set, decl_owner_obj_fast, read_decl_meta_fast, read_prop_value_into_rv,
    rule_kind_from_code, rule_kind_to_code,
};
use super::{
    CssDeclState, attach_decl_state, css_decl_proto, css_decl_pull, helpers, set_property_resolved,
};

const PRIV_DECL_ALLOC_FN: &[u8] = b"diting#g:cssDeclAllocFn";
const PRIV_PAGE_DECL_ALLOC_FN: &[u8] = b"diting#g:cssPageDeclAllocFn";

// ============================================================================
// 1. Cross-realm holder helper & zero-allocation CSS IDL property normalization
// ============================================================================

#[inline]
fn with_decl_holder_realm<R>(
    scope: &mut v8::PinScope<'_, '_>,
    holder: Local<'_, v8::Object>,
    f: impl FnOnce(&mut v8::PinScope<'_, '_>) -> R,
) -> R {
    let cur_ctx = scope.get_current_context();
    if let Some(owner_ctx) = holder.get_creation_context(scope)
        && owner_ctx != cur_ctx
    {
        let cscope = &mut v8::ContextScope::new(scope, owner_ctx);
        return f(cscope);
    }
    f(scope)
}

#[inline]
fn idl_css_prop_to_kebab<'a>(raw: &'a str, buf: &'a mut [u8; 96]) -> Cow<'a, str> {
    if raw.contains('-') {
        return if raw == "-webkit-line-clamp" {
            Cow::Borrowed("line-clamp")
        } else {
            Cow::Borrowed(raw)
        };
    }
    if raw.bytes().all(|b| b.is_ascii_lowercase()) {
        return Cow::Borrowed(raw);
    }
    let bytes = raw.as_bytes();
    let is_webkit = (raw.starts_with("webkit") || raw.starts_with("Webkit"))
        && bytes.get(6).is_some_and(u8::is_ascii_uppercase);
    let is_epub = raw.starts_with("epub") && bytes.get(4).is_some_and(u8::is_ascii_uppercase);
    let mut len = 0usize;
    let start = if is_webkit {
        let pfx = b"-webkit";
        buf[..pfx.len()].copy_from_slice(pfx);
        len = pfx.len();
        6
    } else if is_epub {
        let pfx = b"-epub";
        buf[..pfx.len()].copy_from_slice(pfx);
        len = pfx.len();
        4
    } else {
        0
    };
    for &b in &bytes[start..] {
        if b.is_ascii_uppercase() {
            if len + 2 > buf.len() {
                return Cow::Owned(super::super::css_dom::camel_to_kebab(raw));
            }
            buf[len] = b'-';
            buf[len + 1] = b.to_ascii_lowercase();
            len += 2;
        } else {
            if len + 1 > buf.len() {
                return Cow::Owned(super::super::css_dom::camel_to_kebab(raw));
            }
            buf[len] = b;
            len += 1;
        }
    }
    // SAFETY: all bytes written into `buf[..len]` are ASCII.
    let s = std::str::from_utf8(&buf[..len]).unwrap();
    if s == "-webkit-line-clamp" {
        Cow::Borrowed("line-clamp")
    } else {
        Cow::Borrowed(s)
    }
}

// ============================================================================
// 2. Zero-closure `set_native_data_property` callbacks
// ============================================================================

fn cb_css_native_prop_get(
    scope: &mut v8::PinScope<'_, '_>,
    property: Local<'_, v8::Name>,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Value>,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        let holder = args.holder();
        let Some(meta) = read_decl_meta_fast(holder) else {
            rv.set_undefined();
            return;
        };
        with_decl_holder_realm(scope, holder, |rscope| {
            let Ok(ps) = Local::<v8::String>::try_from(property) else {
                rv.set_undefined();
                return;
            };
            let mut raw_buf = [0u8; 96];
            let Some(prop_str) = v8_str_ascii_fast(rscope, ps, &mut raw_buf) else {
                rv.set_undefined();
                return;
            };
            let mut kebab_buf = [0u8; 96];
            let kebab = idl_css_prop_to_kebab(prop_str, &mut kebab_buf);
            if meta.rule_kind != RK_NONE
                && !helpers::prop_allowed_in_rule_kind(
                    rule_kind_from_code(meta.rule_kind),
                    kebab.as_ref(),
                )
            {
                rv.set_undefined();
                return;
            }
            read_prop_value_into_rv(rscope, holder, meta, kebab.as_ref(), &mut rv);
        });
    });
}

fn native_prop_set_in_realm(
    rscope: &mut v8::PinScope<'_, '_>,
    holder: Local<'_, v8::Object>,
    meta: DeclFastMeta,
    kebab: &str,
    value: Local<'_, v8::Value>,
) {
    let owner_opt = decl_owner_obj_fast(rscope, holder);
    set_property_resolved(
        rscope,
        holder,
        meta.handle,
        owner_opt,
        kebab,
        value,
        Ok(false),
    );
}

fn cb_css_native_prop_set(
    scope: &mut v8::PinScope<'_, '_>,
    property: Local<'_, v8::Name>,
    value: Local<'_, v8::Value>,
    args: v8::PropertyCallbackArguments<'_>,
    _rv: v8::ReturnValue<()>,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        let holder = args.holder();
        let Some(meta) = read_decl_meta_fast(holder) else {
            return;
        };
        with_decl_holder_realm(scope, holder, |rscope| {
            let Ok(ps) = Local::<v8::String>::try_from(property) else {
                return;
            };
            let mut raw_buf = [0u8; 96];
            let Some(prop_str) = v8_str_ascii_fast(rscope, ps, &mut raw_buf) else {
                return;
            };
            let mut kebab_buf = [0u8; 96];
            let kebab = idl_css_prop_to_kebab(prop_str, &mut kebab_buf);
            native_prop_set_in_realm(rscope, holder, meta, kebab.as_ref(), value);
        });
    });
}

// ============================================================================
// 3. `IndexedPropertyHandler` (`el.style[0..length]`)
// ============================================================================

#[inline]
fn pull_holder_if_owned(
    rscope: &mut v8::PinScope<'_, '_>,
    holder: Local<'_, v8::Object>,
    meta: DeclFastMeta,
) {
    if meta.has_owner
        && let Some(owner) = decl_owner_obj_fast(rscope, holder)
    {
        pull_style_attr_with_handle(rscope, holder, meta.handle, owner);
    }
}

fn css_decl_idx_getter(
    scope: &mut v8::PinScope<'_, '_>,
    index: u32,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Value>,
) -> v8::Intercepted {
    diting_runtime::op_reg::guard_v8_boundary(v8::Intercepted::kNo, || {
        let holder = args.holder();
        let Some(meta) = read_decl_meta_fast(holder) else {
            return v8::Intercepted::kNo;
        };
        with_decl_holder_realm(scope, holder, |rscope| {
            pull_holder_if_owned(rscope, holder, meta);
            let key = with_realm_fast(rscope, |realm| {
                realm
                    .css_decls
                    .borrow()
                    .get(meta.handle)
                    .and_then(|st| st.key_at(index as usize).map(str::to_string))
            })
            .flatten();
            if let Some(k) = key {
                rv.set(v8_str(rscope, &k).into());
                v8::Intercepted::kYes
            } else {
                v8::Intercepted::kNo
            }
        })
    })
}

fn css_decl_idx_setter(
    _scope: &mut v8::PinScope<'_, '_>,
    _index: u32,
    _value: Local<'_, v8::Value>,
    _args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Boolean>,
) -> v8::Intercepted {
    rv.set_bool(true);
    v8::Intercepted::kYes
}

fn css_decl_idx_query(
    scope: &mut v8::PinScope<'_, '_>,
    index: u32,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Integer>,
) -> v8::Intercepted {
    diting_runtime::op_reg::guard_v8_boundary(v8::Intercepted::kNo, || {
        let holder = args.holder();
        let Some(meta) = read_decl_meta_fast(holder) else {
            return v8::Intercepted::kNo;
        };
        with_decl_holder_realm(scope, holder, |rscope| {
            pull_holder_if_owned(rscope, holder, meta);
            let len = with_realm_fast(rscope, |realm| {
                realm
                    .css_decls
                    .borrow()
                    .get(meta.handle)
                    .map(|st| st.len() as u32)
            })
            .flatten()
            .unwrap_or(0);
            if index < len {
                rv.set_int32(1);
                v8::Intercepted::kYes
            } else {
                v8::Intercepted::kNo
            }
        })
    })
}

fn css_decl_idx_enumerator(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Array>,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        let holder = args.holder();
        let Some(meta) = read_decl_meta_fast(holder) else {
            return;
        };
        with_decl_holder_realm(scope, holder, |rscope| {
            pull_holder_if_owned(rscope, holder, meta);
            const MAX_CSS_OWN_KEYS: u32 = 65_536;
            let len = with_realm_fast(rscope, |realm| {
                realm
                    .css_decls
                    .borrow()
                    .get(meta.handle)
                    .map(|st| (st.len() as u32).min(MAX_CSS_OWN_KEYS))
            })
            .flatten()
            .unwrap_or(0);
            let out = v8::Array::new(rscope, len as i32);
            for i in 0..len {
                let iv = v8::Integer::new_from_unsigned(rscope, i);
                out.set_index(rscope, i, iv.into());
            }
            rv.set(out);
        });
    });
}

fn css_decl_idx_descriptor(
    scope: &mut v8::PinScope<'_, '_>,
    index: u32,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Value>,
) -> v8::Intercepted {
    diting_runtime::op_reg::guard_v8_boundary(v8::Intercepted::kNo, || {
        let holder = args.holder();
        let Some(meta) = read_decl_meta_fast(holder) else {
            return v8::Intercepted::kNo;
        };
        with_decl_holder_realm(scope, holder, |rscope| {
            pull_holder_if_owned(rscope, holder, meta);
            let key = with_realm_fast(rscope, |realm| {
                realm
                    .css_decls
                    .borrow()
                    .get(meta.handle)
                    .and_then(|st| st.key_at(index as usize).map(str::to_string))
            })
            .flatten();
            if let Some(k) = key {
                let d = v8::Object::new(rscope);
                let val: Local<v8::Value> = v8_str(rscope, &k).into();
                let f = v8::Boolean::new(rscope, false);
                let t = v8::Boolean::new(rscope, true);
                set_prop(rscope, d, "value", val);
                set_prop(rscope, d, "writable", f.into());
                set_prop(rscope, d, "enumerable", t.into());
                set_prop(rscope, d, "configurable", t.into());
                rv.set(d.into());
                v8::Intercepted::kYes
            } else {
                v8::Intercepted::kNo
            }
        })
    })
}

// ============================================================================
// 4. `@page` rule `NON_MASKING` `NamedPropertyHandler` (`page_decl_alloc_fn` only)
// ============================================================================

fn page_allowed_kebab<'a>(prop_str: &'a str, buf: &'a mut [u8; 96]) -> Option<Cow<'a, str>> {
    if prop_str.is_empty()
        || prop_str == "cssFloat"
        || prop_str == "cssText"
        || prop_str == "length"
        || prop_str == "parentRule"
        || prop_str.starts_with('_')
    {
        return None;
    }
    if !prop_str.as_bytes()[0].is_ascii_lowercase() {
        return None;
    }
    let kebab = idl_css_prop_to_kebab(prop_str, buf);
    if helpers::is_known_css_property(kebab.as_ref(), Some("page"))
        && helpers::prop_allowed_in_rule_kind(Some("page"), kebab.as_ref())
    {
        Some(kebab)
    } else {
        None
    }
}

fn css_page_named_getter(
    scope: &mut v8::PinScope<'_, '_>,
    key: Local<'_, v8::Name>,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Value>,
) -> v8::Intercepted {
    diting_runtime::op_reg::guard_v8_boundary(v8::Intercepted::kNo, || {
        let holder = args.holder();
        let Some(meta) = read_decl_meta_fast(holder) else {
            return v8::Intercepted::kNo;
        };
        with_decl_holder_realm(scope, holder, |rscope| {
            let Ok(ks) = Local::<v8::String>::try_from(key) else {
                return v8::Intercepted::kNo;
            };
            let mut raw_buf = [0u8; 96];
            let Some(prop_str) = v8_str_ascii_fast(rscope, ks, &mut raw_buf) else {
                return v8::Intercepted::kNo;
            };
            let mut kebab_buf = [0u8; 96];
            let Some(kebab) = page_allowed_kebab(prop_str, &mut kebab_buf) else {
                return v8::Intercepted::kNo;
            };
            read_prop_value_into_rv(rscope, holder, meta, kebab.as_ref(), &mut rv);
            v8::Intercepted::kYes
        })
    })
}

fn css_page_named_setter(
    scope: &mut v8::PinScope<'_, '_>,
    key: Local<'_, v8::Name>,
    value: Local<'_, v8::Value>,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Boolean>,
) -> v8::Intercepted {
    diting_runtime::op_reg::guard_v8_boundary(v8::Intercepted::kNo, || {
        let holder = args.holder();
        let Some(meta) = read_decl_meta_fast(holder) else {
            return v8::Intercepted::kNo;
        };
        with_decl_holder_realm(scope, holder, |rscope| {
            let Ok(ks) = Local::<v8::String>::try_from(key) else {
                return v8::Intercepted::kNo;
            };
            let mut raw_buf = [0u8; 96];
            let Some(prop_str) = v8_str_ascii_fast(rscope, ks, &mut raw_buf) else {
                return v8::Intercepted::kNo;
            };
            let mut kebab_buf = [0u8; 96];
            let Some(kebab) = page_allowed_kebab(prop_str, &mut kebab_buf) else {
                return v8::Intercepted::kNo;
            };
            set_property_resolved(
                rscope,
                holder,
                meta.handle,
                None,
                kebab.as_ref(),
                value,
                Ok(false),
            );
            rv.set_bool(true);
            v8::Intercepted::kYes
        })
    })
}

fn css_page_named_query(
    scope: &mut v8::PinScope<'_, '_>,
    key: Local<'_, v8::Name>,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Integer>,
) -> v8::Intercepted {
    diting_runtime::op_reg::guard_v8_boundary(v8::Intercepted::kNo, || {
        let holder = args.holder();
        if read_decl_meta_fast(holder).is_none() {
            return v8::Intercepted::kNo;
        }
        with_decl_holder_realm(scope, holder, |rscope| {
            let Ok(ks) = Local::<v8::String>::try_from(key) else {
                return v8::Intercepted::kNo;
            };
            let mut raw_buf = [0u8; 96];
            let Some(prop_str) = v8_str_ascii_fast(rscope, ks, &mut raw_buf) else {
                return v8::Intercepted::kNo;
            };
            let mut kebab_buf = [0u8; 96];
            if page_allowed_kebab(prop_str, &mut kebab_buf).is_some() {
                rv.set_int32(0);
                v8::Intercepted::kYes
            } else {
                v8::Intercepted::kNo
            }
        })
    })
}

fn css_page_named_descriptor(
    scope: &mut v8::PinScope<'_, '_>,
    key: Local<'_, v8::Name>,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Value>,
) -> v8::Intercepted {
    diting_runtime::op_reg::guard_v8_boundary(v8::Intercepted::kNo, || {
        let holder = args.holder();
        let Some(meta) = read_decl_meta_fast(holder) else {
            return v8::Intercepted::kNo;
        };
        with_decl_holder_realm(scope, holder, |rscope| {
            let Ok(ks) = Local::<v8::String>::try_from(key) else {
                return v8::Intercepted::kNo;
            };
            let mut raw_buf = [0u8; 96];
            let Some(prop_str) = v8_str_ascii_fast(rscope, ks, &mut raw_buf) else {
                return v8::Intercepted::kNo;
            };
            let mut kebab_buf = [0u8; 96];
            let Some(kebab) = page_allowed_kebab(prop_str, &mut kebab_buf) else {
                return v8::Intercepted::kNo;
            };
            let raw_val = with_realm_fast(rscope, |realm| {
                realm
                    .css_decls
                    .borrow()
                    .get(meta.handle)
                    .map(|st| st.read_prop_value(kebab.as_ref()))
            })
            .flatten()
            .unwrap_or_default();
            let d = v8::Object::new(rscope);
            let val: Local<v8::Value> = v8_str(rscope, &raw_val).into();
            let tv = v8::Boolean::new(rscope, true);
            set_prop(rscope, d, "value", val);
            set_prop(rscope, d, "writable", tv.into());
            set_prop(rscope, d, "enumerable", tv.into());
            set_prop(rscope, d, "configurable", tv.into());
            rv.set(d.into());
            v8::Intercepted::kYes
        })
    })
}

fn css_decl_native_alloc_cb(
    _scope: &mut v8::PinScope<'_, '_>,
    _args: v8::FunctionCallbackArguments<'_>,
    _rv: v8::ReturnValue<'_, v8::Value>,
) {
}

// ============================================================================
// 5. Cached per-realm `ObjectTemplate` allocators & `CSSStyleDeclaration` ctors
// ============================================================================

const EXTRA_DASHED_WEBKIT_PROPS: &[&str] = &[
    "-webkit-transform",
    "-webkit-line-clamp",
    "webkitTransform",
    "WebkitTransform",
    "stroke-width",
    "fill-opacity",
];

fn get_or_build_style_decl_alloc_fn_cached<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    top_global: Local<'_, v8::Object>,
    cache_owner: Local<'_, v8::Object>,
    proto: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Function>> {
    if let Some(f) = priv_get(scope, cache_owner, PRIV_DECL_ALLOC_FN)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        return Some(f);
    }
    let tmpl = v8::FunctionTemplate::builder(css_decl_native_alloc_cb).build(scope);
    let inst = tmpl.instance_template(scope);
    inst.set_internal_field_count(CSS_DECL_FIELD_COUNT);
    inst.set_indexed_property_handler(
        v8::IndexedPropertyHandlerConfiguration::new()
            .getter(css_decl_idx_getter)
            .setter(css_decl_idx_setter)
            .query(css_decl_idx_query)
            .enumerator(css_decl_idx_enumerator)
            .descriptor(css_decl_idx_descriptor),
    );

    let mut installed: HashSet<String> = HashSet::with_capacity(1024);

    // 1. Install the 46 hottest CSS properties as own `AccessorPair`s with V8 158
    //    `Type::Void` Fast API setters. No `NamedPropertyHandler` is installed on
    //    `inst`, so `map.has_named_interceptor() == false` and TurboFan emits
    //    direct `FastApiCall` instructions for `el.style.<prop> = val`.
    for (idx, desc) in HOT_CSS_PROPS.iter().enumerate() {
        let data_v: Local<v8::Value> = v8::Integer::new(scope, idx as i32).into();
        let g = v8::FunctionTemplate::builder_raw(cb_css_hot_prop_get)
            .data(data_v)
            .length(0)
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope);
        g.remove_prototype();
        let g_lbl = v8_str(scope, &format!("get {}", desc.js_name));
        g.set_class_name(g_lbl);

        let s = v8::FunctionTemplate::builder_raw(cb_css_hot_prop_set)
            .data(data_v)
            .length(1)
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build_fast(scope, desc.fast_cfunc.as_slice());
        s.remove_prototype();
        let s_lbl = v8_str(scope, &format!("set {}", desc.js_name));
        s.set_class_name(s_lbl);

        let key: Local<Name> = istr(scope, desc.js_name.as_bytes()).into();
        inst.set_accessor_property(key, Some(g), Some(s), PropertyAttribute::NONE);
        installed.insert(desc.js_name.to_string());
    }

    // 2. Remaining camelCase CSS property names via `set_native_data_property`
    //    (`AccessorInfo` — zero `JSFunction` allocations!).
    let mut installed_count = HOT_CSS_PROPS.len();
    const MAX_FAST_DESCRIPTORS: usize = 1015;

    let mut add_native = |sc: &mut v8::PinScope<'_, '_>, name: &str, hidden: bool| {
        if installed_count >= MAX_FAST_DESCRIPTORS
            || name.is_empty()
            || name.len() > 80
            || !name.is_ascii()
            || name == "cssFloat"
        {
            return;
        }
        if !installed.insert(name.to_string()) {
            return;
        }
        let key: Local<Name> = istr(sc, name.as_bytes()).into();
        let cfg = v8::AccessorConfiguration::new(cb_css_native_prop_get)
            .setter(cb_css_native_prop_set)
            .property_attribute(if hidden {
                PropertyAttribute::DONT_ENUM
            } else {
                PropertyAttribute::NONE
            });
        inst.set_native_data_property(key, cfg);
        installed_count += 1;
    };

    let mut loaded_from_realm = false;
    if let Some(cn) = priv_get(scope, top_global, b"diting#g:cssNames").and_then(as_obj) {
        let lk = istr(scope, b"list");
        if let Some(list) = cn.get(scope, lk.into()).and_then(as_arr) {
            let n = list.length().min(800);
            for i in 0..n {
                if let Some(v) = list.get_index(scope, i)
                    && let Ok(s) = Local::<v8::String>::try_from(v)
                {
                    let mut buf = [0u8; 80];
                    if let Some(name) = v8_str_ascii_fast(scope, s, &mut buf)
                        && name.bytes().all(|b| b.is_ascii_alphanumeric())
                    {
                        add_native(scope, name, name.starts_with("epub"));
                        loaded_from_realm = true;
                    }
                }
            }
        }
    }
    if !loaded_from_realm {
        for &name in super::super::css_dom::CSS_PROPERTY_NAMES {
            add_native(scope, name, false);
        }
    }

    // 3. Multi-word dashed CSS names + Webkit/SVG aliases (non-enumerable so
    //    `Object.keys(el.style)` stays camelCase-only while `'object-fit' in s`
    //    and `s['background-color'] = ...` work and descriptors stay <= 1015).
    for &name in super::super::css_dom::CSS_PROPERTY_NAMES {
        if name.bytes().any(|b| b.is_ascii_uppercase()) {
            let kebab = super::super::css_dom::camel_to_kebab(name);
            add_native(scope, &kebab, true);
        }
    }
    for &extra in EXTRA_DASHED_WEBKIT_PROPS {
        add_native(scope, extra, true);
    }

    let alloc_fn = tmpl.get_function(scope)?;
    let pk = istr(scope, b"prototype");
    alloc_fn.set(scope, pk.into(), proto.into());
    priv_set(scope, cache_owner, PRIV_DECL_ALLOC_FN, alloc_fn.into());
    Some(alloc_fn)
}

fn get_or_build_style_decl_alloc_fn<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _global: Local<'_, v8::Object>,
    proto: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Function>> {
    let top_g = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
    get_or_build_style_decl_alloc_fn_cached(scope, top_g, proto, proto)
}

fn get_or_build_page_decl_alloc_fn<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Function>> {
    if let Some(f) = priv_get(scope, proto, PRIV_PAGE_DECL_ALLOC_FN)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        return Some(f);
    }
    let tmpl = v8::FunctionTemplate::builder(css_decl_native_alloc_cb).build(scope);
    let inst = tmpl.instance_template(scope);
    inst.set_internal_field_count(CSS_DECL_FIELD_COUNT);
    inst.set_indexed_property_handler(
        v8::IndexedPropertyHandlerConfiguration::new()
            .getter(css_decl_idx_getter)
            .setter(css_decl_idx_setter)
            .query(css_decl_idx_query)
            .enumerator(css_decl_idx_enumerator)
            .descriptor(css_decl_idx_descriptor),
    );
    inst.set_named_property_handler(
        v8::NamedPropertyHandlerConfiguration::new()
            .getter(css_page_named_getter)
            .setter(css_page_named_setter)
            .query(css_page_named_query)
            .descriptor(css_page_named_descriptor)
            .flags(
                v8::PropertyHandlerFlags::NON_MASKING
                    | v8::PropertyHandlerFlags::ONLY_INTERCEPT_STRINGS,
            ),
    );
    let alloc_fn = tmpl.get_function(scope)?;
    let pk = istr(scope, b"prototype");
    alloc_fn.set(scope, pk.into(), proto.into());
    priv_set(scope, proto, PRIV_PAGE_DECL_ALLOC_FN, alloc_fn.into());
    Some(alloc_fn)
}

pub(super) fn alloc_style_decl_for_proto<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    proto: Local<'_, v8::Object>,
    is_page: bool,
) -> Option<Local<'s, v8::Object>> {
    let alloc_fn = if is_page {
        get_or_build_page_decl_alloc_fn(scope, proto)?
    } else {
        get_or_build_style_decl_alloc_fn(scope, global, proto)?
    };
    alloc_fn.new_instance(scope, &[])
}

pub(super) fn alloc_style_decl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    is_page: bool,
) -> Option<Local<'s, v8::Object>> {
    let proto = css_decl_proto(scope, global)?;
    alloc_style_decl_for_proto(scope, global, proto, is_page)
}

pub(crate) fn create_rule_decl_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    text: &str,
    parent_rule: Local<'_, v8::Object>,
    rule_kind: &str,
) -> Option<Local<'s, v8::Object>> {
    let rk_opt = (!rule_kind.is_empty()).then_some(rule_kind);
    let rk_code = rule_kind_to_code(rk_opt);
    let raw = alloc_style_decl(scope, global, rk_code == RK_PAGE)?;
    if let Some(rk) = rk_opt {
        if rk == "page" {
            super::super::css_dom::apply_page_descriptors_proto(scope, global, raw);
        }
        if rk == "font-face" {
            let tag = v8::Symbol::get_to_string_tag(scope);
            let tv = v8_str(scope, "CSSFontFaceDescriptors");
            let mut td = v8::PropertyDescriptor::new_from_value_writable(tv.into(), false);
            td.set_enumerable(false);
            td.set_configurable(true);
            let _ = raw.define_property(scope, tag.into(), &td);
        }
    }
    let mut state = CssDeclState::default();
    if !text.is_empty() {
        state.parse_css_str(text, rk_opt, true, None);
    }
    let _ = attach_decl_state(scope, raw, state, rk_code, None);
    let prk = v8_str(scope, "_parentRule");
    let _ = raw.define_own_property(
        scope,
        prk.into(),
        parent_rule.into(),
        v8::PropertyAttribute::DONT_ENUM,
    );
    Some(raw)
}

pub(crate) fn create_decl_raw_with_kind<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    owner: Option<Local<'_, v8::Value>>,
    rule_kind: u8,
) -> Option<Local<'s, v8::Object>> {
    let top_g = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
    let iframe_info: Option<(Local<'s, v8::Object>, Option<Local<'s, v8::Context>>)> =
        if crate::dom_wrapper::has_child_iframes(scope) {
            owner
                .and_then(as_obj)
                .and_then(|o| {
                    crate::webidl::core::v8_util::owner_doc_get(scope, o.into())
                        .and_then(as_obj)
                        .or_else(|| get_prop(scope, o, "ownerDocument").and_then(as_obj))
                })
                .and_then(|d| {
                    let win = get_prop(scope, d, "_win").and_then(as_obj);
                    let child_ctx = win.and_then(|w| {
                        (!crate::webidl::iframe::iframe_context::is_win_xo_or_sb(scope, w))
                            .then(|| {
                                crate::webidl::iframe::iframe_context::existing_child_context_for_win(
                                    scope, w,
                                )
                            })
                            .flatten()
                    });
                    if let Some(cached) = crate::webidl::core::v8_util::priv_get_obj(
                        scope,
                        d,
                        b"diting#iframeCssDeclProto",
                    ) {
                        return Some((cached, child_ctx));
                    }
                    let ip = win
                        .and_then(|w| get_prop(scope, w, "CSSStyleDeclaration"))
                        .and_then(as_obj)
                        .and_then(|c| get_prop(scope, c, "prototype"))
                        .and_then(as_obj)?;
                    priv_set(scope, d, b"diting#iframeCssDeclProto", ip.into());
                    Some((ip, child_ctx))
                })
        } else {
            None
        };
    let base_proto = css_decl_proto(scope, top_g).or_else(|| css_decl_proto(scope, global))?;
    // For same-origin iframes with an active `child_ctx`, allocate the
    // `CSSStyleDeclaration` inside `child_ctx` and cache its allocator on
    // `child_ctx.global()` (NEVER on `iframe_proto`, which would retain
    // `child_ctx` after disposal!). This gives all 46 `HOT_CSS_PROPS` own
    // setters 100% V8 158 Fast API hits inside iframes with zero leaks.
    let raw = if rule_kind != RK_PAGE
        && let Some((ip, Some(child_ctx))) = iframe_info
    {
        let cscope = &mut v8::ContextScope::new(scope, child_ctx);
        let child_g = child_ctx.global(cscope);
        let alloc_fn = get_or_build_style_decl_alloc_fn_cached(cscope, top_g, child_g, ip)?;
        alloc_fn.new_instance(cscope, &[])?
    } else if rule_kind != RK_PAGE
        && let Some((ip, None)) = iframe_info
    {
        // Pre-`child_ctx` / cross-origin iframe: allocate in `top_ctx` so we
        // never pin a `child_ctx` allocator on `ip`.
        let cur_g = scope.get_current_context().global(scope);
        if !cur_g.strict_equals(top_g.into())
            && let Some(top_ctx) = top_g.get_creation_context(scope)
        {
            let tscope = &mut v8::ContextScope::new(scope, top_ctx);
            alloc_style_decl_for_proto(tscope, top_g, ip, false)?
        } else {
            alloc_style_decl_for_proto(scope, top_g, ip, false)?
        }
    } else {
        let target_proto = iframe_info.map(|(ip, _)| ip).unwrap_or(base_proto);
        alloc_style_decl_for_proto(scope, top_g, target_proto, rule_kind == RK_PAGE)?
    };
    let has_owner = owner.is_some_and(|v| !v.is_null_or_undefined());
    let state = CssDeclState {
        last_attr_dom_synced: has_owner,
        ..CssDeclState::default()
    };
    let _ = attach_decl_state(scope, raw, state, rule_kind, owner);
    if has_owner
        && let Some(owner_o) = owner.and_then(as_obj)
        && super::super::css_dom::owner_style_has_url(scope, owner_o)
    {
        css_decl_pull(scope, raw);
    }
    Some(raw)
}

#[cfg(test)]
pub(super) fn warm_templates_for_snapshot_test(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    if let Some(proto) = css_decl_proto(scope, global) {
        let _ = get_or_build_style_decl_alloc_fn(scope, global, proto);
        let _ = get_or_build_page_decl_alloc_fn(scope, proto);
    }
}

// ============================================================================
// 6. V8 Snapshot external-reference registration
// ============================================================================

#[inline]
fn push_ptr_ref(refs: &mut Vec<RawCb>, ptr: *const std::ffi::c_void) {
    // SAFETY: `v8::ExternalReference` is a pointer-sized C union overlapping
    // `function`, `named_getter`, `indexed_getter`, `enumerator`, `pointer`,
    // and `type_info`; storing static addresses via `RawCb` populates V8's
    // external-reference table identically.
    unsafe {
        refs.push(std::mem::transmute::<*const std::ffi::c_void, RawCb>(ptr));
    }
}

pub(super) fn push_css_props_fast_refs(refs: &mut Vec<RawCb>) {
    push_ptr_ref(
        refs,
        (&INFO_HOT_PROP_SET.0 as *const v8::fast_api::CFunctionInfo).cast(),
    );
    for desc in HOT_CSS_PROPS {
        let cf = &desc.fast_cfunc.0[0];
        push_ptr_ref(refs, (cf as *const v8::fast_api::CFunction).cast());
        push_ptr_ref(refs, cf.address());
    }
    let float_cf = &FAST_CSS_FLOAT_SET.0[0];
    push_ptr_ref(refs, (float_cf as *const v8::fast_api::CFunction).cast());
    push_ptr_ref(refs, float_cf.address());

    refs.push(cb_css_hot_prop_get);
    refs.push(cb_css_hot_prop_set);
    refs.push(cb_css_decl_cssfloat_get);
    refs.push(cb_css_decl_cssfloat_set);
    let alloc_cb: v8::FunctionCallback = css_decl_native_alloc_cb.map_fn_to();
    refs.push(alloc_cb);

    let ng: v8::AccessorNameGetterCallback = cb_css_native_prop_get.map_fn_to();
    let ns: v8::AccessorNameSetterCallback = cb_css_native_prop_set.map_fn_to();
    push_ptr_ref(refs, ng as *const std::ffi::c_void);
    push_ptr_ref(refs, ns as *const std::ffi::c_void);

    let ig: v8::IndexedPropertyGetterCallback = css_decl_idx_getter.map_fn_to();
    let iset: v8::IndexedPropertySetterCallback = css_decl_idx_setter.map_fn_to();
    let iq: v8::IndexedPropertyQueryCallback = css_decl_idx_query.map_fn_to();
    let ie: v8::IndexedPropertyEnumeratorCallback = css_decl_idx_enumerator.map_fn_to();
    let id: v8::IndexedPropertyDescriptorCallback = css_decl_idx_descriptor.map_fn_to();
    push_ptr_ref(refs, ig as *const std::ffi::c_void);
    push_ptr_ref(refs, iset as *const std::ffi::c_void);
    push_ptr_ref(refs, iq as *const std::ffi::c_void);
    push_ptr_ref(refs, ie as *const std::ffi::c_void);
    push_ptr_ref(refs, id as *const std::ffi::c_void);

    let pg: v8::NamedPropertyGetterCallback = css_page_named_getter.map_fn_to();
    let pset: v8::NamedPropertySetterCallback = css_page_named_setter.map_fn_to();
    let pq: v8::NamedPropertyQueryCallback = css_page_named_query.map_fn_to();
    let pd: v8::NamedPropertyDescriptorCallback = css_page_named_descriptor.map_fn_to();
    push_ptr_ref(refs, pg as *const std::ffi::c_void);
    push_ptr_ref(refs, pset as *const std::ffi::c_void);
    push_ptr_ref(refs, pq as *const std::ffi::c_void);
    push_ptr_ref(refs, pd as *const std::ffi::c_void);
}
