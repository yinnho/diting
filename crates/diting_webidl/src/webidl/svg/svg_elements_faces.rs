//! Prototype installer for the 21 SVG element faces and top-level
//! [`install_svg_root`].
//! Split partner of `svg_elements_d1q.rs`.

use v8::{Local, Name};

use super::svg_animated::{ctor_last, install_svg_animated_and_root};
use super::svg_elements::{
    cb_anim_el_on_get, cb_anim_el_on_set, cb_anim_el_simple_dur, cb_anim_el_start_time,
    cb_anim_el_target_get, cb_el_anim_get, cb_fe_drop_set_std_dev, cb_gfx_viewport_get,
    cb_img_cors_and_decode, cb_img_decoding_get, cb_img_decoding_set, cb_marker_set_orient_angle,
    cb_marker_set_orient_auto, cb_svg_el_autofocus_get, cb_svg_el_autofocus_set,
    cb_svg_el_owner_get, cb_svg_el_style_map_get, cb_svg_el_viewport_get, cb_svga_str_get,
    cb_svga_str_set, cb_tc_char_oor, cb_tc_substr_len,
};
use super::svg_lists::install_svg_lists;
use super::svg_values::{install_svg_values, set_num, svg_dacc, svg_dconst, svg_dmth, svg_proto};
use crate::webidl::core::v8_util::{as_arr, as_obj, prop_obj, set_prop_i32};
use crate::webidl::crypto::crypto_keys::{set_bool, set_str};
use crate::webidl::fetch::blob_form::{call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::make_native_fn;

fn wipe_face<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<'_, v8::Object>,
    keep: &[&'static str],
) -> Vec<(&'static str, Local<'s, v8::Value>)> {
    let mut saved = Vec::new();
    let global = scope.get_current_context().global(scope);
    let Some(obj_ctor) = prop_obj(scope, global, "Object") else {
        return saved;
    };
    let Some(names) =
        call_method(scope, obj_ctor, "getOwnPropertyNames", &[proto.into()]).and_then(as_arr)
    else {
        return saved;
    };
    for i in 0..names.length() {
        let Some(k_val) = names.get_index(scope, i) else {
            continue;
        };
        let Some(k_js) = k_val.to_string(scope) else {
            continue;
        };
        let k_str = k_js.to_rust_string_lossy(scope);
        let k_nm: Local<Name> = k_js.into();
        let desc = proto.get_own_property_descriptor(scope, k_nm);
        for &kp in keep {
            if kp == k_str {
                if let Some(d) = desc.filter(|v| !v.is_undefined()) {
                    saved.push((kp, d));
                }
            }
        }
        if k_str != "constructor" {
            let can_del = desc
                .and_then(as_obj)
                .and_then(|d| get_prop(scope, d, "configurable"))
                .map(|v| v.boolean_value(scope))
                .unwrap_or(true);
            if can_del {
                let _ = proto.delete(scope, k_js.into());
            }
        }
    }
    saved
}

fn restore_saved(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    proto: Local<'_, v8::Object>,
    saved: &[(&'static str, Local<'_, v8::Value>)],
    key: &str,
) {
    let Some(obj_ctor) = prop_obj(scope, global, "Object") else {
        return;
    };
    for &(k, d) in saved {
        if k == key {
            let ks = v8_str(scope, k);
            let _ = call_method(
                scope,
                obj_ctor,
                "defineProperty",
                &[proto.into(), ks.into(), d],
            );
        }
    }
}

fn cfg_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    prop: &str,
    kind: i32,
    brand: Option<&str>,
) -> Local<'s, v8::Object> {
    let o = v8::Object::new(scope);
    set_str(scope, o, "prop", prop);
    set_num(scope, o, "kind", f64::from(kind));
    if let Some(b) = brand {
        set_str(scope, o, "brand", b);
    }
    o
}

fn def_anim_len(
    scope: &mut v8::PinScope<'_, '_>,
    proto: Local<'_, v8::Object>,
    prop: &str,
    dv: f64,
    du: i32,
    no_pct: bool,
) {
    let c = cfg_obj(scope, prop, 0, None);
    set_num(scope, c, "dv", dv);
    set_num(scope, c, "du", f64::from(du));
    set_bool(scope, c, "noPct", no_pct);
    svg_dacc(scope, proto, prop, cb_el_anim_get, None, Some(c.into()));
}

fn kw_map<'s>(scope: &mut v8::PinScope<'s, '_>, pairs: &[(&str, i32)]) -> Local<'s, v8::Object> {
    let o = v8::Object::new(scope);
    for &(k, v) in pairs {
        set_prop_i32(scope, o, k, v);
    }
    o
}

#[allow(clippy::too_many_arguments)]
fn def_anim_enum(
    scope: &mut v8::PinScope<'_, '_>,
    proto: Local<'_, v8::Object>,
    prop: &str,
    attr: &str,
    kw: Option<Local<'_, v8::Object>>,
    def: i32,
    custom_tag: Option<i32>,
    max: i32,
    brand: Option<&str>,
) {
    let c = cfg_obj(scope, prop, 1, brand);
    set_str(scope, c, "attr", attr);
    if let Some(k) = kw {
        set_prop(scope, c, "kw", k.into());
    }
    set_num(scope, c, "def", f64::from(def));
    if let Some(ct) = custom_tag {
        set_num(scope, c, "custom", f64::from(ct));
    }
    set_num(scope, c, "max", f64::from(max));
    svg_dacc(scope, proto, prop, cb_el_anim_get, None, Some(c.into()));
}

fn def_anim_kind(
    scope: &mut v8::PinScope<'_, '_>,
    proto: Local<'_, v8::Object>,
    prop: &str,
    attr: &str,
    kind: i32,
    brand: Option<&str>,
) {
    let c = cfg_obj(scope, prop, kind, brand);
    set_str(scope, c, "attr", attr);
    svg_dacc(scope, proto, prop, cb_el_anim_get, None, Some(c.into()));
}

#[optimize(size)]
fn install_svg_element_faces(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    // 1. SVGMarkerElement
    if let Some((ctor, p)) = svg_proto(scope, global, "SVGMarkerElement") {
        let ctor_obj: Local<v8::Object> = ctor.into();
        let saved = wipe_face(scope, p, &["viewBox"]);
        def_anim_len(scope, p, "refX", 0.0, 1, false);
        def_anim_len(scope, p, "refY", 0.0, 1, false);
        let mu = kw_map(
            scope,
            &[
                ("userSpaceOnUse", 1),
                ("strokeWidth", 2),
                ("stroke-width", 2),
            ],
        );
        def_anim_enum(
            scope,
            p,
            "markerUnits",
            "markerUnits",
            Some(mu),
            2,
            None,
            0,
            None,
        );
        def_anim_len(scope, p, "markerWidth", 3.0, 1, false);
        def_anim_len(scope, p, "markerHeight", 3.0, 1, false);
        def_anim_enum(scope, p, "orientType", "orient", None, 2, Some(1), 0, None);
        def_anim_kind(scope, p, "orientAngle", "orient", 2, None);
        restore_saved(scope, global, p, &saved, "viewBox");
        def_anim_kind(
            scope,
            p,
            "preserveAspectRatio",
            "preserveAspectRatio",
            3,
            None,
        );
        for (n, v) in [
            ("SVG_MARKERUNITS_UNKNOWN", 0),
            ("SVG_MARKERUNITS_USERSPACEONUSE", 1),
            ("SVG_MARKERUNITS_STROKEWIDTH", 2),
            ("SVG_MARKER_ORIENT_UNKNOWN", 0),
            ("SVG_MARKER_ORIENT_AUTO", 1),
            ("SVG_MARKER_ORIENT_ANGLE", 2),
        ] {
            svg_dconst(scope, p, n, v);
            svg_dconst(scope, ctor_obj, n, v);
        }
        svg_dmth(
            scope,
            p,
            "setOrientToAngle",
            1,
            cb_marker_set_orient_angle,
            None,
        );
        svg_dmth(
            scope,
            p,
            "setOrientToAuto",
            0,
            cb_marker_set_orient_auto,
            None,
        );
        ctor_last(scope, p);
    }

    // 2. SVGAnimationElement
    if let Some((_, p)) = svg_proto(scope, global, "SVGAnimationElement") {
        let _ = wipe_face(scope, p, &[]);
        svg_dacc(scope, p, "targetElement", cb_anim_el_target_get, None, None);
        for ev in ["onbegin", "onend", "onrepeat"] {
            let ks = v8_str(scope, ev);
            svg_dacc(
                scope,
                p,
                ev,
                cb_anim_el_on_get,
                Some(cb_anim_el_on_set),
                Some(ks.into()),
            );
        }
        def_anim_kind(
            scope,
            p,
            "requiredExtensions",
            "requiredExtensions",
            10,
            None,
        );
        def_anim_kind(scope, p, "systemLanguage", "systemLanguage", 10, None);
        svg_dmth(
            scope,
            p,
            "beginElement",
            0,
            crate::webidl::core::v8_util::cb_noop,
            None,
        );
        svg_dmth(
            scope,
            p,
            "beginElementAt",
            1,
            crate::webidl::core::v8_util::cb_noop,
            None,
        );
        svg_dmth(
            scope,
            p,
            "endElement",
            0,
            crate::webidl::core::v8_util::cb_noop,
            None,
        );
        svg_dmth(
            scope,
            p,
            "endElementAt",
            1,
            crate::webidl::core::v8_util::cb_noop,
            None,
        );
        svg_dmth(
            scope,
            p,
            "getCurrentTime",
            0,
            crate::webidl::core::v8_util::cb_ret_zero,
            None,
        );
        svg_dmth(
            scope,
            p,
            "getSimpleDuration",
            0,
            cb_anim_el_simple_dur,
            None,
        );
        svg_dmth(scope, p, "getStartTime", 0, cb_anim_el_start_time, None);
        ctor_last(scope, p);
    }

    // 3. SVGTextContentElement
    if let Some((ctor, p)) = svg_proto(scope, global, "SVGTextContentElement") {
        let ctor_obj: Local<v8::Object> = ctor.into();
        let _ = wipe_face(scope, p, &[]);
        def_anim_len(scope, p, "textLength", 0.0, 1, false);
        let la = kw_map(scope, &[("spacing", 1), ("spacingAndGlyphs", 2)]);
        def_anim_enum(
            scope,
            p,
            "lengthAdjust",
            "lengthAdjust",
            Some(la),
            1,
            None,
            0,
            None,
        );
        for (n, v) in [
            ("LENGTHADJUST_UNKNOWN", 0),
            ("LENGTHADJUST_SPACING", 1),
            ("LENGTHADJUST_SPACINGANDGLYPHS", 2),
        ] {
            svg_dconst(scope, p, n, v);
            svg_dconst(scope, ctor_obj, n, v);
        }
        svg_dmth(
            scope,
            p,
            "getCharNumAtPosition",
            1,
            crate::webidl::core::v8_util::cb_ret_neg_one,
            None,
        );
        svg_dmth(
            scope,
            p,
            "getComputedTextLength",
            0,
            crate::webidl::core::v8_util::cb_ret_zero,
            None,
        );
        for (m, arity) in [("getEndPositionOfChar", 1), ("getExtentOfChar", 1)] {
            let ms = v8_str(scope, m);
            svg_dmth(scope, p, m, arity, cb_tc_char_oor, Some(ms.into()));
        }
        svg_dmth(
            scope,
            p,
            "getNumberOfChars",
            0,
            crate::webidl::core::v8_util::cb_ret_zero,
            None,
        );
        for (m, arity) in [("getRotationOfChar", 1), ("getStartPositionOfChar", 1)] {
            let ms = v8_str(scope, m);
            svg_dmth(scope, p, m, arity, cb_tc_char_oor, Some(ms.into()));
        }
        svg_dmth(scope, p, "getSubStringLength", 2, cb_tc_substr_len, None);
        let sel_s = v8_str(scope, "selectSubString");
        svg_dmth(
            scope,
            p,
            "selectSubString",
            2,
            cb_tc_char_oor,
            Some(sel_s.into()),
        );
        ctor_last(scope, p);
    }

    // 4. SVGFEDropShadowElement
    if let Some((_, p)) = svg_proto(scope, global, "SVGFEDropShadowElement") {
        if let Some((_, svg_el_p)) = svg_proto(scope, global, "SVGElement") {
            let _ = p.set_prototype(scope, svg_el_p.into());
        }
        let _ = wipe_face(scope, p, &[]);
        def_anim_kind(scope, p, "in1", "in", 4, None);
        for (prop, attr, pair_idx) in [
            ("dx", "dx", 0),
            ("dy", "dy", 0),
            ("stdDeviationX", "stdDeviation", 0),
            ("stdDeviationY", "stdDeviation", 1),
        ] {
            let c = cfg_obj(scope, prop, 5, None);
            set_str(scope, c, "attr", attr);
            set_num(scope, c, "def", 2.0);
            set_num(scope, c, "pair", f64::from(pair_idx));
            svg_dacc(scope, p, prop, cb_el_anim_get, None, Some(c.into()));
        }
        for k in ["x", "y", "width", "height"] {
            def_anim_len(scope, p, k, 0.0, 2, true);
        }
        def_anim_kind(scope, p, "result", "result", 4, None);
        svg_dmth(scope, p, "setStdDeviation", 2, cb_fe_drop_set_std_dev, None);
        ctor_last(scope, p);
    }

    // 5. SVGPatternElement
    if let Some((_, p)) = svg_proto(scope, global, "SVGPatternElement") {
        let saved = wipe_face(scope, p, &["viewBox"]);
        let pu = kw_map(scope, &[("userSpaceOnUse", 1), ("objectBoundingBox", 2)]);
        def_anim_enum(
            scope,
            p,
            "patternUnits",
            "patternUnits",
            Some(pu),
            2,
            None,
            0,
            None,
        );
        def_anim_enum(
            scope,
            p,
            "patternContentUnits",
            "patternContentUnits",
            Some(pu),
            1,
            None,
            0,
            None,
        );
        def_anim_kind(scope, p, "patternTransform", "patternTransform", 6, None);
        for k in ["x", "y", "width", "height"] {
            def_anim_len(scope, p, k, 0.0, 1, false);
        }
        restore_saved(scope, global, p, &saved, "viewBox");
        def_anim_kind(
            scope,
            p,
            "preserveAspectRatio",
            "preserveAspectRatio",
            3,
            None,
        );
        def_anim_kind(scope, p, "href", "href", 4, None);
        def_anim_kind(
            scope,
            p,
            "requiredExtensions",
            "requiredExtensions",
            10,
            None,
        );
        def_anim_kind(scope, p, "systemLanguage", "systemLanguage", 10, None);
        ctor_last(scope, p);
    }

    // 6. SVGElement
    if let Some((_, p)) = svg_proto(scope, global, "SVGElement") {
        def_anim_kind(scope, p, "className", "class", 4, Some("SVGElement"));
        svg_dacc(scope, p, "ownerSVGElement", cb_svg_el_owner_get, None, None);
        svg_dacc(
            scope,
            p,
            "viewportElement",
            cb_svg_el_viewport_get,
            None,
            None,
        );
        svg_dacc(
            scope,
            p,
            "autofocus",
            cb_svg_el_autofocus_get,
            Some(cb_svg_el_autofocus_set),
            None,
        );
        if let Some((_, html_p)) = svg_proto(scope, global, "HTMLElement") {
            let asm_k: Local<Name> = v8_str(scope, "attributeStyleMap").into();
            if let Some(hget) = html_p
                .get_own_property_descriptor(scope, asm_k)
                .and_then(as_obj)
                .and_then(|d| get_prop(scope, d, "get"))
                .filter(|v| v.is_function())
            {
                svg_dacc(
                    scope,
                    p,
                    "attributeStyleMap",
                    cb_svg_el_style_map_get,
                    None,
                    Some(hget),
                );
            }
        }
    }

    // 7. SVGGraphicsElement
    if let Some((_, p)) = svg_proto(scope, global, "SVGGraphicsElement") {
        let saved = wipe_face(scope, p, &["getBBox", "getCTM", "getScreenCTM"]);
        def_anim_kind(
            scope,
            p,
            "transform",
            "transform",
            6,
            Some("SVGGraphicsElement"),
        );
        let i0 = v8::Integer::new(scope, 0);
        let i1 = v8::Integer::new(scope, 1);
        svg_dacc(
            scope,
            p,
            "nearestViewportElement",
            cb_gfx_viewport_get,
            None,
            Some(i0.into()),
        );
        svg_dacc(
            scope,
            p,
            "farthestViewportElement",
            cb_gfx_viewport_get,
            None,
            Some(i1.into()),
        );
        def_anim_kind(
            scope,
            p,
            "requiredExtensions",
            "requiredExtensions",
            10,
            Some("SVGGraphicsElement"),
        );
        def_anim_kind(
            scope,
            p,
            "systemLanguage",
            "systemLanguage",
            10,
            Some("SVGGraphicsElement"),
        );
        for k in ["getBBox", "getCTM", "getScreenCTM"] {
            restore_saved(scope, global, p, &saved, k);
        }
        ctor_last(scope, p);
    }

    // 8. SVGGradientElement
    if let Some((ctor, p)) = svg_proto(scope, global, "SVGGradientElement") {
        let ctor_obj: Local<v8::Object> = ctor.into();
        let _ = wipe_face(scope, p, &[]);
        let gu = kw_map(scope, &[("userSpaceOnUse", 1), ("objectBoundingBox", 2)]);
        def_anim_enum(
            scope,
            p,
            "gradientUnits",
            "gradientUnits",
            Some(gu),
            2,
            None,
            2,
            Some("SVGGradientElement"),
        );
        def_anim_kind(
            scope,
            p,
            "gradientTransform",
            "gradientTransform",
            6,
            Some("SVGGradientElement"),
        );
        let sm = kw_map(scope, &[("pad", 1), ("reflect", 2), ("repeat", 3)]);
        def_anim_enum(
            scope,
            p,
            "spreadMethod",
            "spreadMethod",
            Some(sm),
            1,
            None,
            3,
            Some("SVGGradientElement"),
        );
        def_anim_kind(scope, p, "href", "href", 4, Some("SVGGradientElement"));
        for (n, v) in [
            ("SVG_SPREADMETHOD_UNKNOWN", 0),
            ("SVG_SPREADMETHOD_PAD", 1),
            ("SVG_SPREADMETHOD_REFLECT", 2),
            ("SVG_SPREADMETHOD_REPEAT", 3),
        ] {
            svg_dconst(scope, p, n, v);
            svg_dconst(scope, ctor_obj, n, v);
        }
        ctor_last(scope, p);
    }

    // 9. SVGAElement
    if let Some((_, p)) = svg_proto(scope, global, "SVGAElement") {
        def_anim_kind(scope, p, "target", "target", 4, Some("SVGAElement"));
        def_anim_kind(scope, p, "href", "href", 4, Some("SVGAElement"));
        for (prop, attr) in [
            ("download", "download"),
            ("ping", "ping"),
            ("hreflang", "hreflang"),
            ("referrerPolicy", "referrerpolicy"),
        ] {
            let ak = v8_str(scope, attr);
            svg_dacc(
                scope,
                p,
                prop,
                cb_svga_str_get,
                Some(cb_svga_str_set),
                Some(ak.into()),
            );
        }
        ctor_last(scope, p);
    }

    // 10. Geometry faces (rect/circle/ellipse/line/foreignObject)
    for (iface, names) in [
        (
            "SVGRectElement",
            &["x", "y", "width", "height", "rx", "ry"][..],
        ),
        ("SVGCircleElement", &["cx", "cy", "r"][..]),
        ("SVGEllipseElement", &["cx", "cy", "rx", "ry"][..]),
        ("SVGLineElement", &["x1", "y1", "x2", "y2"][..]),
        (
            "SVGForeignObjectElement",
            &["x", "y", "width", "height"][..],
        ),
    ] {
        if let Some((_, p)) = svg_proto(scope, global, iface) {
            for &n in names {
                def_anim_len(scope, p, n, 0.0, 1, true);
            }
            ctor_last(scope, p);
        }
    }

    // 11. SVGLinearGradientElement & SVGRadialGradientElement
    if let Some((_, p)) = svg_proto(scope, global, "SVGLinearGradientElement") {
        def_anim_len(scope, p, "x1", 0.0, 2, true);
        def_anim_len(scope, p, "y1", 0.0, 2, true);
        def_anim_len(scope, p, "x2", 100.0, 2, true);
        def_anim_len(scope, p, "y2", 0.0, 2, true);
        ctor_last(scope, p);
    }
    if let Some((_, p)) = svg_proto(scope, global, "SVGRadialGradientElement") {
        for n in ["cx", "cy", "r", "fx", "fy"] {
            def_anim_len(scope, p, n, 50.0, 2, true);
        }
        def_anim_len(scope, p, "fr", 0.0, 2, true);
        ctor_last(scope, p);
    }

    // 12. SVGStopElement, SVGSymbolElement, SVGClipPathElement
    if let Some((_, p)) = svg_proto(scope, global, "SVGStopElement") {
        let c = cfg_obj(scope, "offset", 5, None);
        set_str(scope, c, "attr", "offset");
        set_num(scope, c, "def", 0.0);
        set_bool(scope, c, "pctDiv", true);
        svg_dacc(scope, p, "offset", cb_el_anim_get, None, Some(c.into()));
        ctor_last(scope, p);
    }
    if let Some((_, p)) = svg_proto(scope, global, "SVGSymbolElement") {
        def_anim_kind(scope, p, "viewBox", "viewBox", 9, None);
        def_anim_kind(
            scope,
            p,
            "preserveAspectRatio",
            "preserveAspectRatio",
            3,
            None,
        );
        ctor_last(scope, p);
    }
    if let Some((_, p)) = svg_proto(scope, global, "SVGClipPathElement") {
        let cu = kw_map(scope, &[("userSpaceOnUse", 1), ("objectBoundingBox", 2)]);
        def_anim_enum(
            scope,
            p,
            "clipPathUnits",
            "clipPathUnits",
            Some(cu),
            1,
            None,
            0,
            None,
        );
        def_anim_kind(scope, p, "transform", "transform", 6, None);
        ctor_last(scope, p);
    }

    // 13. SVGImageElement, SVGUseElement, SVGTextPositioningElement
    if let Some((_, p)) = svg_proto(scope, global, "SVGImageElement") {
        let _ = wipe_face(scope, p, &[]);
        for n in ["x", "y", "width", "height"] {
            def_anim_len(scope, p, n, 0.0, 1, true);
        }
        def_anim_kind(
            scope,
            p,
            "preserveAspectRatio",
            "preserveAspectRatio",
            3,
            None,
        );
        svg_dacc(
            scope,
            p,
            "decoding",
            cb_img_decoding_get,
            Some(cb_img_decoding_set),
            None,
        );
        let m0 = v8::Integer::new(scope, 0);
        let m1 = v8::Integer::new(scope, 1);
        let m2 = v8::Integer::new(scope, 2);
        if let (Some(gc), Some(sc)) = (
            make_native_fn(
                scope,
                cb_img_cors_and_decode,
                "get crossOrigin",
                0,
                Some(m0.into()),
            ),
            make_native_fn(
                scope,
                cb_img_cors_and_decode,
                "set crossOrigin",
                1,
                Some(m1.into()),
            ),
        ) {
            let mut d = v8::PropertyDescriptor::new_from_get_set(gc.into(), sc.into());
            d.set_enumerable(true);
            d.set_configurable(true);
            let k: Local<Name> = v8_str(scope, "crossOrigin").into();
            let _ = p.define_property(scope, k, &d);
        }
        def_anim_kind(scope, p, "href", "href", 4, None);
        svg_dmth(
            scope,
            p,
            "decode",
            0,
            cb_img_cors_and_decode,
            Some(m2.into()),
        );
        ctor_last(scope, p);
    }

    if let Some((_, p)) = svg_proto(scope, global, "SVGUseElement") {
        let _ = wipe_face(scope, p, &[]);
        for n in ["x", "y", "width", "height"] {
            def_anim_len(scope, p, n, 0.0, 1, true);
        }
        def_anim_kind(scope, p, "href", "href", 4, None);
        ctor_last(scope, p);
    }

    if let Some((_, p)) = svg_proto(scope, global, "SVGTextPositioningElement") {
        for n in ["x", "y", "dx", "dy"] {
            def_anim_kind(scope, p, n, n, 7, None);
        }
        def_anim_kind(scope, p, "rotate", "rotate", 8, None);
        ctor_last(scope, p);
    }
}

/// Install the complete native SVG value, list, animated, root, and element surface.
/// Replaces `svg_root.js`.
pub fn install_svg_root(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    install_svg_values(scope, global);
    install_svg_lists(scope, global);
    install_svg_animated_and_root(scope, global);
    install_svg_element_faces(scope, global);
}
