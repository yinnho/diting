//! split: `Element` attribute reflectors (`slot`, `tabIndex`,
//! `ARIAMixin`) and Shadow DOM (`attachShadow`, `shadowRoot`), split out of
//! `domcore_elem_query_d2.rs` to stay below the production-line ceiling.

use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{as_obj, istr, priv_set, prop_to_str, webidl_cb};
use v8::{Local, Name};

use super::domcore_elem_query::cb_resolve_inline_handler;
use crate::webidl::fetch::blob_form::{call_method, get_prop, v8_str};
use crate::webidl::finalize::finalize_window::make_native_fn;
use crate::webidl::svg::svg_values::{svg_dacc, svg_dmth, svg_throw_dom, svg_throw_type};

webidl_cb!(pub(crate) fn cb_refl_str_get(scope, args, mut rv) -> Option<()> {
    let attr = args.data();
    if !attr.is_string() {
        return None;
    }
    let nl = v8::null(scope);
    let v = call_method(scope, args.this(), "getAttributeNS", &[nl.into(), attr])
        .or_else(|| call_method(scope, args.this(), "getAttribute", &[attr]))?;
    if v.is_null() {
        rv.set(v8_str(scope, "").into());
    } else {
        rv.set(v);
    }
});

webidl_cb!(pub(crate) fn cb_refl_str_set(scope, args) -> Option<()> {
    let attr = args.data();
    if !attr.is_string() {
        return None;
    }
    let sv = args.get(0).to_string(scope)?;
    let _ = call_method(scope, args.this(), "setAttribute", &[attr, sv.into()]);
});

webidl_cb!(pub(crate) fn cb_refl_null_get(scope, args, mut rv) {
    let attr = args.data();
    if !attr.is_string() {
        return;
    }
    let nl = v8::null(scope);
    let v = call_method(scope, args.this(), "getAttributeNS", &[nl.into(), attr])
        .or_else(|| call_method(scope, args.this(), "getAttribute", &[attr]));
    rv_opt(&mut rv, v);
});

webidl_cb!(pub(crate) fn cb_refl_null_set(scope, args) {
    let attr = args.data();
    if !attr.is_string() {
        return;
    }
    let val = args.get(0);
    if val.is_null_or_undefined() {
        let _ = call_method(scope, args.this(), "removeAttribute", &[attr]);
    } else if let Some(sv) = val.to_string(scope) {
        let _ = call_method(scope, args.this(), "setAttribute", &[attr, sv.into()]);
    }
});

webidl_cb!(pub(crate) fn cb_tab_index_get(scope, args, mut rv) {
    let this = args.this();
    let tk = v8_str(scope, "tabindex");
    if let Some(raw_s) = call_method(scope, this, "getAttribute", &[tk.into()])
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| v.to_string(scope))
    {
        let s = raw_s.to_rust_string_lossy(scope);
        let trimmed = s.trim_start_matches([' ', '\t', '\n', '\x0c', '\r']);
        let (sign, rest) = if let Some(r) = trimmed.strip_prefix('-') {
            (-1i64, r)
        } else if let Some(r) = trimmed.strip_prefix('+') {
            (1i64, r)
        } else {
            (1i64, trimmed)
        };
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if !digits.is_empty()
            && let Ok(u) = digits.parse::<i64>() {
                let signed = u.saturating_mul(sign);
                if (i32::MIN as i64..=i32::MAX as i64).contains(&signed) {
                    rv.set_int32(signed as i32);
                    return;
                }
            }
    }
    let ln = prop_to_str(scope, this, "localName").unwrap_or_default();
    let dflt = if matches!(ln.as_str(), "a" | "area") {
        0
    } else if ln == "link" {
        let hk = v8_str(scope, "href");
        if call_method(scope, this, "hasAttribute", &[hk.into()])
            .is_some_and(|v| v.boolean_value(scope))
        {
            0
        } else {
            -1
        }
    } else if matches!(
        ln.as_str(),
        "button" | "input" | "select" | "textarea" | "iframe"
    ) {
        0
    } else {
        -1
    };
    rv.set_int32(dflt);
});

webidl_cb!(pub(crate) fn cb_tab_index_set(scope, args) -> Option<()> {
    let i = args.get(0).int32_value(scope)?;
    let tk = v8_str(scope, "tabindex");
    let sv = v8_str(scope, &i.to_string());
    let _ = call_method(scope, args.this(), "setAttribute", &[tk.into(), sv.into()]);
});

webidl_cb!(pub(crate) fn cb_attach_shadow(scope, args, mut rv) -> Option<()> {
    let opts_v = args.get(0);
    let opts_obj = as_obj(opts_v);
    let mode_k = istr(scope, b"mode");
    let mode_s = opts_obj
        .and_then(|o| o.get(scope, mode_k.into()))
        .filter(|v| v.is_string())
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if mode_s != "open" && mode_s != "closed" {
        svg_throw_type(
            scope,
            "Failed to execute attachShadow on Element: the mode value is not a valid ShadowRootMode.",
        );
        return None;
    }
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    let Some(nid_i) = crate::dom_wrapper::dom_node_nid(scope, this).filter(|&n| n >= 0) else {
        svg_throw_dom(
            scope,
            "Failed to execute attachShadow on Element: this element does not support attachShadow",
            "NotSupportedError",
        );
        return None;
    };
    let (rn, had_sr, host_connected) = crate::dom_direct::with_dom_tree_ref(scope, |d| {
        let host_id = diting_dom::NodeId::new(nid_i as u32);
        if !d.0.is_valid_shadow_host_element(host_id) {
            return (-3, false, false);
        }
        let had = d.0.has_shadow_roots();
        let root_nid = d.shadow_attach(nid_i as u32, &mode_s);
        let conn = root_nid >= 0 && d.is_connected(nid_i);
        (root_nid, had, conn)
    })
    .unwrap_or((-1, false, false));
    if rn == -2 {
        svg_throw_dom(
            scope,
            "Failed to execute attachShadow on Element: the element already hosts a shadow tree.",
            "NotSupportedError",
        );
        return None;
    }
    if rn < 0 {
        svg_throw_dom(
            scope,
            "Failed to execute attachShadow on Element: this element does not support attachShadow",
            "NotSupportedError",
        );
        return None;
    }
    let is_closed = mode_s == "closed";
    let del_f = opts_obj
        .and_then(|o| {
            let k = istr(scope, b"delegatesFocus");
            o.get(scope, k.into())
        })
        .is_some_and(|v| v.boolean_value(scope));
    let clon = opts_obj
        .and_then(|o| {
            let k = istr(scope, b"clonable");
            o.get(scope, k.into())
        })
        .is_some_and(|v| v.boolean_value(scope));
    let ser = opts_obj
        .and_then(|o| {
            let k = istr(scope, b"serializable");
            o.get(scope, k.into())
        })
        .is_some_and(|v| v.boolean_value(scope));
    let man = opts_obj
        .and_then(|o| {
            let k = istr(scope, b"slotAssignment");
            o.get(scope, k.into())
        })
        .filter(|v| v.is_string())
        .and_then(|v| v.to_string(scope))
        .is_some_and(|s| s.to_rust_string_lossy(scope) == "manual");
    let shadow = super::dom_wrap_sel::mint_shadow_root(
        scope,
        global,
        rn,
        this.into(),
        is_closed,
        man,
        del_f,
        clon,
        ser,
    )?;
    if del_f || clon || ser || man {
        let _ = crate::dom_direct::with_dom_tree_ref(scope, |d| {
            d.set_shadow_flags(rn as u32, del_f, clon, ser, man);
        });
    }
    crate::dom_wrapper::wrapper_birth(scope, rn, shadow);
    if !host_connected {
        let main_doc = super::dom_wrap_sel::cached_main_document(scope, global)
            .or_else(|| get_prop(scope, global, "document"));
        if let Some(host_doc) = get_prop(scope, this, "ownerDocument")
            .filter(|v| v.is_object() && !v.is_null())
            .filter(|v| !main_doc.is_some_and(|md| v.strict_equals(md)))
        {
            crate::webidl::core::v8_util::owner_doc_set(scope, global, shadow.into(), host_doc);
        }
    }
    let sr_k = istr(scope, b"_shadowRoot");
    let _ = this.define_own_property(
        scope,
        sr_k.into(),
        shadow.into(),
        v8::PropertyAttribute::DONT_ENUM,
    );
    if !had_sr {
        let tv = v8::Boolean::new(scope, true);
        priv_set(scope, global, b"diting#g:shadowEver", tv.into());
    }
    rv.set(shadow.into());
});

webidl_cb!(pub(crate) fn cb_shadow_root_get(scope, args, mut rv) {
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    if let Some(host_nid) = crate::dom_wrapper::dom_node_nid(scope, this).filter(|&n| n >= 0) {
        let sr_info = crate::dom_direct::with_dom_tree_ref(scope, |d| {
            if !d.0.has_shadow_roots() {
                return None;
            }
            let sr_id = d.0.shadow_root(diting_dom::NodeId::new(host_nid as u32))?;
            let is_open = matches!(
                d.0.shadow_root_info(sr_id).map(|i| i.mode),
                Some(diting_dom::ShadowRootMode::Open)
            );
            Some((sr_id.raw() as i32, is_open))
        })
        .flatten();
        let Some((sr_nid, is_open)) = sr_info else {
            rv.set_null();
            return;
        };
        if let Some(sr_obj) = crate::dom_wrapper::wrapper_get_fast(scope, sr_nid) {
            if is_open {
                rv.set(sr_obj.into());
            } else {
                rv.set_null();
            }
            return;
        }
        // Declarative shadow root not yet lazily wrapped into V8: materialize
        // it now and stamp `_shadowRoot` for BiDi/CDP closed-shadow observers.
        if let Some(meta) =
            crate::dom_direct::with_dom_tree_ref(scope, |h| h.shadow_root_meta(host_nid)).flatten()
            && let Some(sr) = super::dom_wrap_sel::mint_shadow_root(
                scope,
                global,
                meta.root_nid,
                this.into(),
                meta.is_closed,
                meta.manual_slots,
                meta.delegates_focus,
                meta.clonable,
                meta.serializable,
            )
        {
            crate::dom_wrapper::wrapper_birth(scope, meta.root_nid, sr);
            let sr_k = istr(scope, b"_shadowRoot");
            let _ = this.define_own_property(
                scope,
                sr_k.into(),
                sr.into(),
                v8::PropertyAttribute::DONT_ENUM,
            );
            if !meta.is_closed {
                rv.set(sr.into());
                return;
            }
        }
        rv.set_null();
        return;
    }
    if let Some(sr) = get_prop(scope, this, "_shadowRoot")
        .filter(|v| v.boolean_value(scope))
        .and_then(as_obj)
    {
        let is_open = get_prop(scope, sr, "mode")
            .and_then(|v| v.to_string(scope))
            .is_some_and(|s| s.to_rust_string_lossy(scope) == "open");
        if is_open {
            rv.set(sr.into());
            return;
        }
    }
    rv.set_null();
});

#[rustfmt::skip]
const ARIA_PROPS: [(&str, &str); 46] = [
    ("ariaAtomic", "aria-atomic"), ("ariaAutoComplete", "aria-autocomplete"),
    ("ariaBrailleLabel", "aria-braillelabel"),
    ("ariaBrailleRoleDescription", "aria-brailleroledescription"), ("ariaBusy", "aria-busy"),
    ("ariaChecked", "aria-checked"), ("ariaColCount", "aria-colcount"),
    ("ariaColIndex", "aria-colindex"), ("ariaColIndexText", "aria-colindextext"),
    ("ariaColSpan", "aria-colspan"), ("ariaCurrent", "aria-current"),
    ("ariaDescription", "aria-description"), ("ariaDisabled", "aria-disabled"),
    ("ariaExpanded", "aria-expanded"), ("ariaHasPopup", "aria-haspopup"),
    ("ariaHidden", "aria-hidden"), ("ariaInvalid", "aria-invalid"),
    ("ariaKeyShortcuts", "aria-keyshortcuts"), ("ariaLabel", "aria-label"),
    ("ariaLevel", "aria-level"), ("ariaLive", "aria-live"), ("ariaModal", "aria-modal"),
    ("ariaMultiLine", "aria-multiline"), ("ariaMultiSelectable", "aria-multiselectable"),
    ("ariaOrientation", "aria-orientation"), ("ariaPlaceholder", "aria-placeholder"),
    ("ariaPosInSet", "aria-posinset"), ("ariaPressed", "aria-pressed"),
    ("ariaReadOnly", "aria-readonly"), ("ariaRelevant", "aria-relevant"),
    ("ariaRequired", "aria-required"), ("ariaRoleDescription", "aria-roledescription"),
    ("ariaRowCount", "aria-rowcount"), ("ariaRowIndex", "aria-rowindex"),
    ("ariaRowIndexText", "aria-rowindextext"), ("ariaRowSpan", "aria-rowspan"),
    ("ariaSelected", "aria-selected"), ("ariaSetSize", "aria-setsize"),
    ("ariaSort", "aria-sort"), ("ariaValueMax", "aria-valuemax"),
    ("ariaValueMin", "aria-valuemin"), ("ariaValueNow", "aria-valuenow"),
    ("ariaValueText", "aria-valuetext"), ("role", "role"), ("slot", "slot"),
    ("tabIndex", "tabindex"),
];

pub(crate) fn install_element_aria_and_shadow(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ep: Local<'_, v8::Object>,
) {
    if let Some(rih) = make_native_fn(
        scope,
        cb_resolve_inline_handler,
        "_resolveInlineHandler",
        2,
        None,
    ) {
        priv_set(scope, global, b"diting#g:resolveInlineHandler", rih.into());
    }

    // slot, tabIndex & 43 ARIAMixin properties
    {
        let ss = v8_str(scope, "slot");
        let sslot: Local<v8::Value> = ss.into();
        svg_dacc(
            scope,
            ep,
            "slot",
            cb_refl_str_get,
            Some(cb_refl_str_set),
            Some(sslot),
        );
    }
    svg_dacc(
        scope,
        ep,
        "tabIndex",
        cb_tab_index_get,
        Some(cb_tab_index_set),
        None,
    );
    for &(prop, attr) in &ARIA_PROPS[..43] {
        let pk: Local<Name> = v8_str(scope, prop).into();
        if ep.has_own_property(scope, pk).unwrap_or(false) {
            continue;
        }
        let as_v = v8_str(scope, attr);
        let aslot: Local<v8::Value> = as_v.into();
        svg_dacc(
            scope,
            ep,
            prop,
            cb_refl_null_get,
            Some(cb_refl_null_set),
            Some(aslot),
        );
    }

    svg_dmth(scope, ep, "attachShadow", 1, cb_attach_shadow, None);
    svg_dacc(scope, ep, "shadowRoot", cb_shadow_root_get, None, None);
}
