//! Cached `v8::ObjectTemplate` boilerplate and lazy special-constructor
//! materializers for `_IframeWindow`.
//!
//! Eliminates per-iframe `~700× set_lazy_data_property_with_data`, `~110×`
//! `on*` `PropertyDescriptor` + `define_property`, per-iframe `protos` scans,
//! eager mirroring of 13 unused constructors (`CSSStyleDeclaration`,
//! `DOMException`, `MessageEvent`, `Blob`, `Image`, `Audio`, `Text`,
//! `Comment`, `DOMParser`, `CSSStyleSheet`, `CSSRule`, `CSSStyleRule`,
//! `trustedTypes`), and repeated V8 `DescriptorArray::SortImpl` on every
//! iframe creation.

use std::collections::HashSet;
use std::rc::Rc;

use crate::dom_wrapper::{
    IframeWinExtraKind, IframeWinExtraProp, IframeWinTmplCache, iframe_fast_get_win_tmpl,
    iframe_fast_store_win_tmpl, prop_attr_bits, prop_attr_from_bits,
};
use crate::webidl::core::v8_util::{
    as_fn, as_obj, idx_arr, idx_fn, istr, priv_get_arr, priv_set, prop_bool, prop_obj,
};
use crate::webidl::fetch::blob_form::{get_prop, v8_str};
use v8::{Local, PropertyAttribute};

use super::super::iframe_context;
use super::super::iframe_win_native::{
    build_child_css_illegal_ctor, build_child_css_stylesheet_ctor, build_child_dom_ex_ctor,
    build_child_img_audio_ctor, build_child_subproto_ctor, build_child_trusted_types,
    make_iframe_doc_ctor_proxy, wrap_iframe_fn_native,
};
use super::{cb_iframe_win_forced_get, cb_iframe_win_on_get, cb_iframe_win_on_set};

const PRIV_IFRAME_LAZY_FN_TABLE: &[u8] = b"diting#g:iframeLazyFnTable";

// Negative sentinel `data` indices for special per-iframe constructors installed
// lazily on `_IframeWindow`'s `ObjectTemplate`.
const LAZY_DOM_EXCEPTION: i32 = -1;
const LAZY_TRUSTED_TYPES: i32 = -2;
const LAZY_MESSAGE_EVENT: i32 = -3;
const LAZY_BLOB: i32 = -4;
const LAZY_IMAGE: i32 = -5;
const LAZY_AUDIO: i32 = -6;
const LAZY_CSS_STYLESHEET: i32 = -7;
const LAZY_TEXT: i32 = -8;
const LAZY_COMMENT: i32 = -9;
const LAZY_DOM_PARSER: i32 = -10;
const LAZY_CSS_STYLE_DECL: i32 = -11;
const LAZY_CSS_RULE: i32 = -12;
const LAZY_CSS_STYLE_RULE: i32 = -13;

/// Keep template property count safely under V8's `kMaxNumberOfDescriptors`
/// (1020) so the boilerplate + per-iframe properties stay in fast mode.
const MAX_TMPL_PROPS: usize = 920;

fn cb_iframe_lazy_global_idx(
    scope: &mut v8::PinScope<'_, '_>,
    _key: Local<v8::Name>,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Value>,
) {
    let Some(idx) = args.data().int32_value(scope) else {
        return;
    };
    let win = Local::new(scope, args.holder());
    let Some(win_ctx) = win.get_creation_context(scope) else {
        return;
    };
    let win_g = win_ctx.global(scope);
    let host_global = iframe_context::top_global_for_child_global(scope, win_g).unwrap_or(win_g);
    let host_ctx = if host_global.strict_equals(win_g.into()) {
        win_ctx
    } else if let Some(hc) = host_global.get_creation_context(scope) {
        hc
    } else {
        return;
    };
    let cscope = &mut v8::ContextScope::new(scope, host_ctx);
    if idx < 0 {
        let val_opt: Option<Local<v8::Value>> = match idx {
            LAZY_DOM_EXCEPTION => build_child_dom_ex_ctor(cscope, host_global, win),
            LAZY_TRUSTED_TYPES => build_child_trusted_types(cscope, host_global, win),
            LAZY_MESSAGE_EVENT => {
                build_child_subproto_ctor(cscope, host_global, win, "MessageEvent", 1)
            }
            LAZY_BLOB => build_child_subproto_ctor(cscope, host_global, win, "Blob", 0),
            LAZY_IMAGE => build_child_img_audio_ctor(
                cscope,
                host_global,
                win,
                "Image",
                "HTMLImageElement",
                crate::webidl::html::htmlelem_img_win::cb_image_ctor,
            ),
            LAZY_AUDIO => build_child_img_audio_ctor(
                cscope,
                host_global,
                win,
                "Audio",
                "HTMLAudioElement",
                crate::webidl::html::htmlelem_img_win::cb_audio_ctor,
            ),
            LAZY_CSS_STYLESHEET => build_child_css_stylesheet_ctor(cscope, host_global, win),
            LAZY_TEXT => prop_obj(cscope, host_global, "Text")
                .and_then(|bc| make_iframe_doc_ctor_proxy(cscope, host_global, bc, win)),
            LAZY_COMMENT => prop_obj(cscope, host_global, "Comment")
                .and_then(|bc| make_iframe_doc_ctor_proxy(cscope, host_global, bc, win)),
            LAZY_DOM_PARSER => {
                Some(crate::webidl::dom::domparser::make_iframe_domparser(cscope, win).into())
            }
            LAZY_CSS_STYLE_DECL => {
                build_child_css_illegal_ctor(cscope, host_global, win, "CSSStyleDeclaration")
            }
            LAZY_CSS_RULE => build_child_css_illegal_ctor(cscope, host_global, win, "CSSRule"),
            LAZY_CSS_STYLE_RULE => {
                build_child_css_illegal_ctor(cscope, host_global, win, "CSSStyleRule")
            }
            _ => None,
        };
        if let Some(v) = val_opt {
            if let Some(v_obj) = as_obj(v)
                && let Some(cp) = get_prop(cscope, v_obj, "prototype").and_then(as_obj)
            {
                super::super::iframe_xo_wrap::wrap_single_xo_child_proto_ctor(cscope, win, cp);
            }
            rv.set(v);
        }
        return;
    }
    let Some(tbl) = priv_get_arr(cscope, host_global, PRIV_IFRAME_LAZY_FN_TABLE) else {
        return;
    };
    let Some(host_fn) = idx_fn(cscope, tbl, idx as u32) else {
        return;
    };
    if let Some(wrapped) = wrap_iframe_fn_native(cscope, host_global, host_fn, win) {
        rv.set(wrapped);
    } else {
        rv.set(host_fn.into());
    }
}

fn desc_attrs_bits(scope: &mut v8::PinScope<'_, '_>, d: Local<'_, v8::Object>) -> u8 {
    prop_attr_bits(
        prop_bool(scope, d, "writable"),
        prop_bool(scope, d, "enumerable"),
        prop_bool(scope, d, "configurable"),
    )
}

fn extract_extra_prop(
    scope: &mut v8::PinScope<'_, '_>,
    kname: Local<'_, v8::Name>,
    d: Local<'_, v8::Object>,
    vk: Local<'_, v8::String>,
) -> IframeWinExtraProp {
    let en = prop_bool(scope, d, "enumerable");
    let cf = prop_bool(scope, d, "configurable");
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let kind = if d.has(scope, vk.into()).unwrap_or(false) {
        let val = d.get(scope, vk.into()).unwrap_or(undef);
        IframeWinExtraKind::Data {
            val: v8::Global::new(scope, val),
            attrs_bits: desc_attrs_bits(scope, d),
        }
    } else {
        let gk = istr(scope, b"get");
        let sk = istr(scope, b"set");
        let g = d.get(scope, gk.into()).unwrap_or(undef);
        let s = d.get(scope, sk.into()).unwrap_or(undef);
        IframeWinExtraKind::Accessor {
            get: v8::Global::new(scope, g),
            set: v8::Global::new(scope, s),
            enumerable: en,
            configurable: cf,
        }
    };
    IframeWinExtraProp {
        key: v8::Global::new(scope, kname),
        kind,
    }
}

fn build_iframe_win_tmpl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    win_proto: Local<'_, v8::Object>,
    fg: Local<'_, v8::Array>,
    fon: Local<'_, v8::Array>,
) -> (
    Local<'s, v8::ObjectTemplate>,
    Rc<Vec<IframeWinExtraProp>>,
    Rc<Vec<IframeWinExtraProp>>,
) {
    let tmpl = v8::ObjectTemplate::new(scope);
    let mut tmpl_count = 0usize;
    let mut extra_all: Vec<IframeWinExtraProp> = Vec::new();
    let mut extra_xo: Vec<IframeWinExtraProp> = Vec::new();
    let mut seen_own: HashSet<String> = HashSet::with_capacity(1024);

    let lazy_tbl = v8::Array::new(scope, 0);
    let mut lazy_len = 0u32;

    let undef_v: Local<v8::Value> = v8::undefined(scope).into();
    let vk = istr(scope, b"value");

    // 1. Pre-declare unconditionally set own writable data slots on `tmpl`
    // so `cb_iframe_win_ctor` populates them in-place without Map transitions.
    // `_url` is non-enumerable (`DONT_ENUM`) to match `_IframeWindow` parity.
    for &k in &[
        "document",
        "self",
        "top",
        "parent",
        "window",
        "frames",
        "frameElement",
        "length",
        "closed",
        "origin",
    ] {
        let kn = istr(scope, k.as_bytes());
        tmpl.set_with_attr(kn.into(), undef_v.into(), PropertyAttribute::NONE);
        tmpl_count += 1;
        seen_own.insert(k.to_string());
    }
    {
        let kn = istr(scope, b"_url");
        tmpl.set_with_attr(kn.into(), undef_v.into(), PropertyAttribute::DONT_ENUM);
        tmpl_count += 1;
        seen_own.insert("_url".to_string());
    }

    // Reserve keys explicitly defined per-iframe inside `cb_iframe_win_ctor`.
    for &k in &[
        "name",
        "location",
        "innerWidth",
        "innerHeight",
        "outerWidth",
        "outerHeight",
        "crossOriginIsolated",
        "customElements",
        "localStorage",
        "sessionStorage",
        "indexedDB",
        "history",
        "navigation",
        "ByteLengthQueuingStrategy",
        "CountQueuingStrategy",
        "eval",
        "Function",
    ] {
        seen_own.insert(k.to_string());
    }

    // 2. Forced own properties (`isSecureContext`, `scrollX/Y`, `pageX/YOffset`).
    for (k, kind) in [
        ("isSecureContext", 0i32),
        ("scrollX", 1),
        ("scrollY", 2),
        ("pageXOffset", 1),
        ("pageYOffset", 2),
    ] {
        let ks = istr(scope, k.as_bytes());
        let Some(d) = global
            .get_own_property_descriptor(scope, ks.into())
            .and_then(as_obj)
        else {
            continue;
        };
        seen_own.insert(k.to_string());
        if d.has(scope, vk.into()).unwrap_or(false) {
            extra_all.push(extract_extra_prop(scope, ks.into(), d, vk));
        } else {
            let en = prop_bool(scope, d, "enumerable");
            let cf = prop_bool(scope, d, "configurable");
            let mut attr = PropertyAttribute::NONE;
            if !en {
                attr = attr | PropertyAttribute::DONT_ENUM;
            }
            if !cf {
                attr = attr | PropertyAttribute::DONT_DELETE;
            }
            let cfg = v8::Array::new(scope, 2);
            let orig_g = get_prop(scope, d, "get").unwrap_or_else(|| v8::null(scope).into());
            let kv = v8::Integer::new(scope, kind);
            cfg.set_index(scope, 0, orig_g);
            cfg.set_index(scope, 1, kv.into());
            let g_tmpl = v8::FunctionTemplate::builder_raw(cb_iframe_win_forced_get)
                .data(cfg.into())
                .length(0)
                .constructor_behavior(v8::ConstructorBehavior::Throw)
                .build(scope);
            g_tmpl.remove_prototype();
            let gn = v8_str(scope, &format!("get {k}"));
            g_tmpl.set_class_name(gn);
            if let Some(orig_s) = get_prop(scope, d, "set").filter(|v| v.is_function()) {
                // Rare writable forced property: preserve original setter in `extra_all`.
                if let Some(gf) = g_tmpl.get_function(scope) {
                    gf.set_name(gn);
                    extra_all.push(IframeWinExtraProp {
                        key: v8::Global::new(scope, Local::<v8::Name>::from(ks)),
                        kind: IframeWinExtraKind::Accessor {
                            get: v8::Global::new(scope, Local::<v8::Value>::from(gf)),
                            set: v8::Global::new(scope, orig_s),
                            enumerable: en,
                            configurable: cf,
                        },
                    });
                }
            } else {
                tmpl.set_accessor_property(ks.into(), Some(g_tmpl), None, attr);
                tmpl_count += 1;
            }
        }
    }

    // 3. Special per-iframe constructors installed lazily on `tmpl` (only
    // materialized when accessed, eliminating ~15 eager prototype copies!).
    for &(name, tag, dont_enum, check_global) in &[
        ("DOMException", LAZY_DOM_EXCEPTION, true, true),
        ("trustedTypes", LAZY_TRUSTED_TYPES, false, false),
        ("MessageEvent", LAZY_MESSAGE_EVENT, true, true),
        ("Blob", LAZY_BLOB, true, true),
        ("Image", LAZY_IMAGE, true, false),
        ("Audio", LAZY_AUDIO, true, false),
        ("CSSStyleSheet", LAZY_CSS_STYLESHEET, false, false),
        ("Text", LAZY_TEXT, false, true),
        ("Comment", LAZY_COMMENT, false, true),
        ("DOMParser", LAZY_DOM_PARSER, false, false),
        ("CSSStyleDeclaration", LAZY_CSS_STYLE_DECL, false, true),
        ("CSSRule", LAZY_CSS_RULE, false, true),
        ("CSSStyleRule", LAZY_CSS_STYLE_RULE, false, true),
    ] {
        let kn = istr(scope, name.as_bytes());
        let present = if check_global {
            global.get(scope, kn.into()).is_some_and(|v| v.is_object())
        } else if name == "trustedTypes" {
            prop_obj(scope, global, "TrustedTypePolicyFactory")
                .and_then(|c| get_prop(scope, c, "prototype"))
                .is_some_and(|v| v.is_object())
        } else {
            true
        };
        if !present {
            continue;
        }
        let attr = if dont_enum {
            PropertyAttribute::DONT_ENUM
        } else {
            PropertyAttribute::NONE
        };
        let tv = v8::Integer::new(scope, tag);
        tmpl.set_lazy_data_property(kn.into(), cb_iframe_lazy_global_idx, Some(tv.into()), attr);
        tmpl_count += 1;
        seen_own.insert(name.to_string());
    }

    // Collect prototype chain (`_IframeWindow.prototype -> Window.prototype -> EventTarget.prototype`).
    let mut protos: Vec<Local<v8::Object>> = Vec::with_capacity(8);
    let mut cur: Option<Local<v8::Value>> = Some(win_proto.into());
    for _ in 0..64 {
        let Some(po) = cur.and_then(as_obj) else {
            break;
        };
        protos.push(po);
        cur = po.get_prototype(scope);
    }

    let is_so_sensitive = |ks: &str| {
        matches!(
            ks,
            "screen"
                | "devicePixelRatio"
                | "crypto"
                | "console"
                | "chrome"
                | "navigator"
                | "performance"
        )
    };

    // 4. Snapshot frame globals (`diting#g:frame_globals`): install lazy wrappers
    // directly on `tmpl` (skipping anything already on `win_proto` chain).
    let mut kbuf = [0u8; 96];
    for i in 0..fg.length() {
        let Some(entry) = idx_arr(scope, fg, i) else {
            continue;
        };
        let (Some(k), Some(d_val)) = (entry.get_index(scope, 0), entry.get_index(scope, 1)) else {
            continue;
        };
        let Ok(kname) = Local::<v8::Name>::try_from(k) else {
            continue;
        };
        let ks_owned;
        let ks: &str = if let Ok(kstr) = Local::<v8::String>::try_from(k) {
            match crate::dom_wrapper::v8_str_ascii_fast(scope, kstr, &mut kbuf) {
                Some(s) => s,
                None => {
                    ks_owned = kstr.to_rust_string_lossy(scope);
                    &ks_owned
                }
            }
        } else {
            continue;
        };
        if ks == "onerror" || ks == "performance" || seen_own.contains(ks) {
            continue;
        }
        if win_proto.has(scope, k).unwrap_or(true) {
            continue;
        }
        let Some(d) = as_obj(d_val) else {
            continue;
        };
        if is_so_sensitive(ks) {
            // Same-origin iframes already set these in `cb_iframe_win_ctor`;
            // cross-origin iframes copy them via `extra_xo` (if not already set).
            if let Some(fn_val) = get_prop(scope, d, "value").and_then(as_fn) {
                let idx = lazy_len as i32;
                lazy_tbl.set_index(scope, lazy_len, fn_val.into());
                lazy_len += 1;
                extra_xo.push(IframeWinExtraProp {
                    key: v8::Global::new(scope, kname),
                    kind: IframeWinExtraKind::LazyIdx {
                        idx,
                        attrs_bits: desc_attrs_bits(scope, d),
                    },
                });
            } else {
                extra_xo.push(extract_extra_prop(scope, kname, d, vk));
            }
            seen_own.insert(ks.to_string());
            continue;
        }
        seen_own.insert(ks.to_string());
        if let Some(fn_val) = get_prop(scope, d, "value").and_then(as_fn) {
            let idx = lazy_len as i32;
            lazy_tbl.set_index(scope, lazy_len, fn_val.into());
            lazy_len += 1;
            let attrs_bits = desc_attrs_bits(scope, d);
            if tmpl_count < MAX_TMPL_PROPS {
                let iv = v8::Integer::new(scope, idx);
                tmpl.set_lazy_data_property(
                    kname,
                    cb_iframe_lazy_global_idx,
                    Some(iv.into()),
                    prop_attr_from_bits(attrs_bits),
                );
                tmpl_count += 1;
            } else {
                extra_all.push(IframeWinExtraProp {
                    key: v8::Global::new(scope, kname),
                    kind: IframeWinExtraKind::LazyIdx { idx, attrs_bits },
                });
            }
        } else {
            extra_all.push(extract_extra_prop(scope, kname, d, vk));
        }
    }

    // 5. Census parity (`diting#g:frame_own_names`): install `on*` accessors on
    // `tmpl` and cache remaining prototype/global descriptors into `extra_all`/`extra_xo`.
    for i in 0..fon.length() {
        let Some(kv) = fon.get_index(scope, i) else {
            continue;
        };
        let Ok(kstr) = Local::<v8::String>::try_from(kv) else {
            continue;
        };
        let kname: Local<v8::Name> = kstr.into();
        let ks_owned;
        let ks: &str = match crate::dom_wrapper::v8_str_ascii_fast(scope, kstr, &mut kbuf) {
            Some(s) => s,
            None => {
                ks_owned = kstr.to_rust_string_lossy(scope);
                &ks_owned
            }
        };
        if ks == "constructor"
            || ks.starts_with('_')
            || ks.contains("diting")
            || ks.contains("Diting")
            || crate::webidl::finalize::finalize_sweeps::is_ecmascript_intrinsic_global(ks)
        {
            continue;
        }
        let so_sens = is_so_sensitive(ks);
        if !so_sens && seen_own.contains(ks) {
            continue;
        }
        if so_sens && (ks == "performance" || seen_own.contains(ks)) {
            continue;
        }
        if !so_sens
            && ks.starts_with("on")
            && !protos.iter().any(|po| {
                po.get_own_property_descriptor(scope, kname)
                    .and_then(as_obj)
                    .is_some()
            })
            && let Some(md) = global
                .get_own_property_descriptor(scope, kname)
                .and_then(as_obj)
            && !md.has(scope, vk.into()).unwrap_or(false)
        {
            let en = prop_bool(scope, md, "enumerable");
            let cf = prop_bool(scope, md, "configurable");
            let mut attr = PropertyAttribute::NONE;
            if !en {
                attr = attr | PropertyAttribute::DONT_ENUM;
            }
            if !cf {
                attr = attr | PropertyAttribute::DONT_DELETE;
            }
            let g_tmpl = v8::FunctionTemplate::builder_raw(cb_iframe_win_on_get)
                .data(kv)
                .length(0)
                .constructor_behavior(v8::ConstructorBehavior::Throw)
                .build(scope);
            g_tmpl.remove_prototype();
            let gn = v8_str(scope, &format!("get {ks}"));
            g_tmpl.set_class_name(gn);
            let s_tmpl = v8::FunctionTemplate::builder_raw(cb_iframe_win_on_set)
                .data(kv)
                .length(1)
                .constructor_behavior(v8::ConstructorBehavior::Throw)
                .build(scope);
            s_tmpl.remove_prototype();
            let sn = v8_str(scope, &format!("set {ks}"));
            s_tmpl.set_class_name(sn);
            seen_own.insert(ks.to_string());
            if tmpl_count < MAX_TMPL_PROPS {
                tmpl.set_accessor_property(kname, Some(g_tmpl), Some(s_tmpl), attr);
                tmpl_count += 1;
            } else if let (Some(gf), Some(sf)) =
                (g_tmpl.get_function(scope), s_tmpl.get_function(scope))
            {
                gf.set_name(gn);
                sf.set_name(sn);
                extra_all.push(IframeWinExtraProp {
                    key: v8::Global::new(scope, kname),
                    kind: IframeWinExtraKind::Accessor {
                        get: v8::Global::new(scope, Local::<v8::Value>::from(gf)),
                        set: v8::Global::new(scope, Local::<v8::Value>::from(sf)),
                        enumerable: en,
                        configurable: cf,
                    },
                });
            }
            continue;
        }
        seen_own.insert(ks.to_string());
        let dst = if so_sens {
            &mut extra_xo
        } else {
            &mut extra_all
        };
        let desc_opt = protos.iter().find_map(|po| {
            po.get_own_property_descriptor(scope, kname)
                .and_then(as_obj)
        });
        if let Some(d) = desc_opt {
            dst.push(extract_extra_prop(scope, kname, d, vk));
        } else if let Some(md) = global
            .get_own_property_descriptor(scope, kname)
            .and_then(as_obj)
        {
            if let Some(val_fn) = md.get(scope, vk.into()).and_then(as_fn) {
                let idx = lazy_len as i32;
                lazy_tbl.set_index(scope, lazy_len, val_fn.into());
                lazy_len += 1;
                let attrs_bits = desc_attrs_bits(scope, md);
                if !so_sens && tmpl_count < MAX_TMPL_PROPS {
                    let iv = v8::Integer::new(scope, idx);
                    tmpl.set_lazy_data_property(
                        kname,
                        cb_iframe_lazy_global_idx,
                        Some(iv.into()),
                        prop_attr_from_bits(attrs_bits),
                    );
                    tmpl_count += 1;
                } else {
                    dst.push(IframeWinExtraProp {
                        key: v8::Global::new(scope, kname),
                        kind: IframeWinExtraKind::LazyIdx { idx, attrs_bits },
                    });
                }
            } else {
                dst.push(extract_extra_prop(scope, kname, md, vk));
            }
        }
    }

    priv_set(scope, global, PRIV_IFRAME_LAZY_FN_TABLE, lazy_tbl.into());
    let extra_all = Rc::new(extra_all);
    let extra_xo = Rc::new(extra_xo);
    iframe_fast_store_win_tmpl(
        scope,
        global,
        IframeWinTmplCache {
            tmpl: v8::Global::new(scope, tmpl),
            extra_all: Rc::clone(&extra_all),
            extra_xo: Rc::clone(&extra_xo),
            fg_len: fg.length(),
            fon_len: fon.length(),
        },
    );
    (tmpl, extra_all, extra_xo)
}

pub(super) struct IframeWinFastInit {
    pub(super) extra_all: Rc<Vec<IframeWinExtraProp>>,
    pub(super) extra_xo: Rc<Vec<IframeWinExtraProp>>,
}

/// Instantiate a new `_IframeWindow` from the per-realm cached boilerplate
/// `ObjectTemplate` (falling back to `None` in minimal test realms without
/// `diting#g:frame_globals` / `diting#g:frame_own_names`).
pub(super) fn instantiate_iframe_win<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    win_proto: Local<'_, v8::Object>,
) -> Option<(Local<'s, v8::Object>, IframeWinFastInit)> {
    let fg = priv_get_arr(scope, global, b"diting#g:frame_globals")?;
    let fon = priv_get_arr(scope, global, b"diting#g:frame_own_names")?;
    let (tmpl, extra_all, extra_xo) =
        if let Some(hit) = iframe_fast_get_win_tmpl(scope, fg.length(), fon.length()) {
            hit
        } else {
            build_iframe_win_tmpl(scope, global, win_proto, fg, fon)
        };
    let obj = tmpl.new_instance(scope)?;
    let _ = obj.set_prototype(scope, win_proto.into());
    Some((
        obj,
        IframeWinFastInit {
            extra_all,
            extra_xo,
        },
    ))
}

#[cfg_attr(not(debug_assertions), inline(always))]
fn apply_extra_list(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    list: &[IframeWinExtraProp],
) {
    v8::tc_scope!(let tc, scope);
    for prop in list {
        let k = Local::new(tc, &prop.key);
        if this.has_own_property(tc, k).unwrap_or(false) {
            continue;
        }
        match &prop.kind {
            IframeWinExtraKind::Data { val, attrs_bits } => {
                let v = Local::new(tc, val);
                let _ = this.define_own_property(tc, k, v, prop_attr_from_bits(*attrs_bits));
            }
            IframeWinExtraKind::Accessor {
                get,
                set,
                enumerable,
                configurable,
            } => {
                let g = Local::new(tc, get);
                let s = Local::new(tc, set);
                let mut pd = v8::PropertyDescriptor::new_from_get_set(g, s);
                pd.set_enumerable(*enumerable);
                pd.set_configurable(*configurable);
                let _ = this.define_property(tc, k, &pd);
            }
            IframeWinExtraKind::LazyIdx { idx, attrs_bits } => {
                let iv = v8::Integer::new(tc, *idx);
                let _ = this.set_lazy_data_property_with_data(
                    tc,
                    k,
                    cb_iframe_lazy_global_idx,
                    iv.into(),
                    prop_attr_from_bits(*attrs_bits),
                    v8::SideEffectType::HasNoSideEffect,
                    v8::SideEffectType::HasSideEffect,
                );
            }
        }
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
    }
}

pub(super) fn finish_iframe_win_fast_props(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    init: &IframeWinFastInit,
    same_origin_with_top: bool,
) {
    apply_extra_list(scope, this, &init.extra_all);
    if !same_origin_with_top {
        apply_extra_list(scope, this, &init.extra_xo);
    }
}
