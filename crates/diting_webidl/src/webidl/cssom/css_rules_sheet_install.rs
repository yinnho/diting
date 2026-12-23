//! Prototype installer and arity checks split out of [`super::css_rules_sheet`].

use super::css_rules::{cb_rule_get, cb_rule_set, mk_fn, pack_data};
use super::css_rules_keyframes::{cb_kf_length_get, cb_rule_method};
use super::css_rules_sheet::{
    cb_cs_get, cb_cs_set, cb_global_helper, cb_list_op, cb_media_list_op, cb_sheet_method,
};
use crate::webidl::core::v8_util::{as_obj, priv_set, prop_obj};
use crate::webidl::fetch::blob_form::{get_prop, set_prop, v8_str};
use v8::{Local, ReturnValue};

#[rustfmt::skip]
const CHAIN_PAIRS: &[(&str, &str)] = &[
    ("CSSGroupingRule", "CSSRule"), ("CSSConditionRule", "CSSGroupingRule"),
    ("CSSStyleRule", "CSSGroupingRule"), ("CSSMediaRule", "CSSConditionRule"),
    ("CSSSupportsRule", "CSSConditionRule"), ("CSSContainerRule", "CSSConditionRule"),
    ("CSSLayerBlockRule", "CSSGroupingRule"), ("CSSScopeRule", "CSSGroupingRule"),
    ("CSSStartingStyleRule", "CSSGroupingRule"), ("CSSPageRule", "CSSGroupingRule"),
    ("CSSMarginRule", "CSSRule"), ("CSSKeyframesRule", "CSSRule"),
    ("CSSKeyframeRule", "CSSRule"), ("CSSFontFaceRule", "CSSRule"),
    ("CSSFontFeatureValuesRule", "CSSRule"), ("CSSImportRule", "CSSRule"),
    ("CSSNamespaceRule", "CSSRule"), ("CSSPropertyRule", "CSSRule"),
    ("CSSCounterStyleRule", "CSSRule"), ("CSSLayerStatementRule", "CSSRule"),
    ("CSSNestedDeclarations", "CSSRule"),
];

#[rustfmt::skip]
const RULE_CONSTS: &[(&str, i32)] = &[
    ("STYLE_RULE", 1), ("CHARSET_RULE", 2), ("IMPORT_RULE", 3), ("MEDIA_RULE", 4),
    ("FONT_FACE_RULE", 5), ("PAGE_RULE", 6), ("KEYFRAMES_RULE", 7), ("KEYFRAME_RULE", 8),
    ("MARGIN_RULE", 9), ("NAMESPACE_RULE", 10), ("COUNTER_STYLE_RULE", 11),
    ("SUPPORTS_RULE", 12), ("FONT_FEATURE_VALUES_RULE", 14),
];

fn def_acc(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    cls_name: &str,
    prop_name: &str,
    slot: i32,
    get_op: i32,
    set_op: Option<i32>,
) {
    let Some(proto) = prop_obj(scope, global, cls_name)
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)
    else {
        return;
    };
    let g = mk_fn(
        scope,
        cb_rule_get,
        &format!("get {prop_name}"),
        0,
        pack_data(slot, get_op),
    );
    let s: Local<v8::Value> = match set_op {
        Some(so) => mk_fn(
            scope,
            cb_rule_set,
            &format!("set {prop_name}"),
            1,
            pack_data(slot, so),
        )
        .into(),
        None => v8::undefined(scope).into(),
    };
    let k = v8_str(scope, prop_name);
    let mut desc = v8::PropertyDescriptor::new_from_get_set(g.into(), s);
    desc.set_enumerable(true);
    desc.set_configurable(true);
    let _ = proto.define_property(scope, k.into(), &desc);
}

fn def_proto_fn(
    scope: &mut v8::PinScope<'_, '_>,
    proto: Local<v8::Object>,
    name: &str,
    f: Local<v8::Function>,
) {
    let k = v8_str(scope, name);
    let mut desc = v8::PropertyDescriptor::new_from_value_writable(f.into(), true);
    desc.set_configurable(true);
    desc.set_enumerable(false);
    let _ = proto.define_property(scope, k.into(), &desc);
}

pub fn install_css_rules(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let slot = 0;

    // 1. Prototype inheritance chain
    for &(child, parent) in CHAIN_PAIRS {
        if let (Some(c), Some(p)) = (
            prop_obj(scope, global, child),
            prop_obj(scope, global, parent),
        ) {
            if let (Some(cp), Some(pp)) = (
                prop_obj(scope, c, "prototype"),
                prop_obj(scope, p, "prototype"),
            ) {
                let cur = cp.get_prototype(scope);
                if !cur.is_some_and(|x| x.same_value(pp.into())) {
                    let _ = cp.set_prototype(scope, pp.into());
                }
                let cur_ctor = c.get_prototype(scope);
                if !cur_ctor.is_some_and(|x| x.same_value(p.into())) {
                    let _ = c.set_prototype(scope, p.into());
                }
            }
        }
    }

    // 2. CSSRule constants + core accessors
    if let Some(r_ctor) = prop_obj(scope, global, "CSSRule") {
        if let Some(r_proto) = prop_obj(scope, r_ctor, "prototype") {
            for &(cname, val) in RULE_CONSTS {
                let k = v8_str(scope, cname);
                let vv = v8::Integer::new(scope, val);
                let mut d1 = v8::PropertyDescriptor::new_from_value_writable(vv.into(), false);
                d1.set_enumerable(true);
                d1.set_configurable(true);
                let _ = r_ctor.define_property(scope, k.into(), &d1);
                let mut d2 = v8::PropertyDescriptor::new_from_value_writable(vv.into(), false);
                d2.set_enumerable(true);
                d2.set_configurable(true);
                let _ = r_proto.define_property(scope, k.into(), &d2);
            }
            def_acc(scope, global, "CSSRule", "type", slot, 0, None);
            def_acc(scope, global, "CSSRule", "cssText", slot, 1, Some(0));
            def_acc(scope, global, "CSSRule", "parentRule", slot, 2, None);
            def_acc(scope, global, "CSSRule", "parentStyleSheet", slot, 3, None);
        }
    }

    // 3. Grouping / Style / Keyframes rules
    for cls in ["CSSGroupingRule", "CSSStyleRule", "CSSKeyframesRule"] {
        def_acc(scope, global, cls, "cssRules", slot, 4, None);
    }
    for cls in ["CSSGroupingRule", "CSSStyleRule"] {
        if let Some(proto) = prop_obj(scope, global, cls)
            .and_then(|c| get_prop(scope, c, "prototype"))
            .and_then(as_obj)
        {
            let f_ins = mk_fn(scope, cb_rule_method, "insertRule", 2, pack_data(slot, 0));
            let f_del = mk_fn(scope, cb_rule_method, "deleteRule", 1, pack_data(slot, 1));
            def_proto_fn(scope, proto, "insertRule", f_ins);
            def_proto_fn(scope, proto, "deleteRule", f_del);
        }
    }

    def_acc(
        scope,
        global,
        "CSSStyleRule",
        "selectorText",
        slot,
        5,
        Some(1),
    );
    def_acc(scope, global, "CSSStyleRule", "style", slot, 6, None);
    for cls in [
        "CSSFontFaceRule",
        "CSSPageRule",
        "CSSKeyframeRule",
        "CSSMarginRule",
        "CSSNestedDeclarations",
    ] {
        def_acc(scope, global, cls, "style", slot, 6, None);
    }
    def_acc(scope, global, "CSSMarginRule", "name", slot, 9, None);
    def_acc(
        scope,
        global,
        "CSSPageRule",
        "selectorText",
        slot,
        7,
        Some(5),
    );
    def_acc(
        scope,
        global,
        "CSSKeyframeRule",
        "keyText",
        slot,
        8,
        Some(2),
    );
    def_acc(scope, global, "CSSKeyframesRule", "name", slot, 9, Some(3));
    if let Some(proto) = prop_obj(scope, global, "CSSKeyframesRule")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)
    {
        let f_app = mk_fn(scope, cb_rule_method, "appendRule", 1, pack_data(slot, 2));
        let f_del = mk_fn(scope, cb_rule_method, "deleteRule", 1, pack_data(slot, 3));
        let f_fnd = mk_fn(scope, cb_rule_method, "findRule", 1, pack_data(slot, 4));
        def_proto_fn(scope, proto, "appendRule", f_app);
        def_proto_fn(scope, proto, "deleteRule", f_del);
        def_proto_fn(scope, proto, "findRule", f_fnd);
        let g_klen = mk_fn(scope, cb_kf_length_get, "get length", 0, pack_data(slot, 0));
        let lk = v8_str(scope, "length");
        let mut dl =
            v8::PropertyDescriptor::new_from_get_set(g_klen.into(), v8::undefined(scope).into());
        dl.set_enumerable(true);
        dl.set_configurable(true);
        let _ = proto.define_property(scope, lk.into(), &dl);
    }

    def_acc(scope, global, "CSSMediaRule", "media", slot, 10, None);
    def_acc(
        scope,
        global,
        "CSSConditionRule",
        "conditionText",
        slot,
        11,
        None,
    );
    def_acc(
        scope,
        global,
        "CSSContainerRule",
        "containerName",
        slot,
        12,
        None,
    );
    def_acc(
        scope,
        global,
        "CSSContainerRule",
        "containerQuery",
        slot,
        13,
        None,
    );
    def_acc(
        scope,
        global,
        "CSSContainerRule",
        "conditions",
        slot,
        14,
        None,
    );
    def_acc(scope, global, "CSSLayerBlockRule", "name", slot, 9, None);
    def_acc(
        scope,
        global,
        "CSSLayerStatementRule",
        "nameList",
        slot,
        15,
        None,
    );
    def_acc(scope, global, "CSSImportRule", "href", slot, 16, None);
    def_acc(scope, global, "CSSImportRule", "media", slot, 17, None);
    def_acc(scope, global, "CSSImportRule", "styleSheet", slot, 18, None);
    def_acc(scope, global, "CSSImportRule", "layerName", slot, 19, None);
    def_acc(
        scope,
        global,
        "CSSImportRule",
        "supportsText",
        slot,
        26,
        None,
    );
    def_acc(
        scope,
        global,
        "CSSFontFeatureValuesRule",
        "fontFamily",
        slot,
        27,
        Some(4),
    );
    for &(prop, op) in &[
        ("annotation", 28),
        ("ornaments", 29),
        ("stylistic", 30),
        ("swash", 31),
        ("characterVariant", 32),
        ("styleset", 33),
    ] {
        def_acc(
            scope,
            global,
            "CSSFontFeatureValuesRule",
            prop,
            slot,
            op,
            None,
        );
    }
    def_acc(
        scope,
        global,
        "CSSNamespaceRule",
        "namespaceURI",
        slot,
        20,
        None,
    );
    def_acc(scope, global, "CSSNamespaceRule", "prefix", slot, 21, None);
    def_acc(scope, global, "CSSPropertyRule", "name", slot, 22, None);
    def_acc(scope, global, "CSSPropertyRule", "syntax", slot, 23, None);
    def_acc(scope, global, "CSSPropertyRule", "inherits", slot, 24, None);
    def_acc(
        scope,
        global,
        "CSSPropertyRule",
        "initialValue",
        slot,
        25,
        None,
    );

    // 4. CSSCounterStyleRule 11 rw descriptors
    if let Some(csr_proto) = prop_obj(scope, global, "CSSCounterStyleRule")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)
    {
        let cs_props: &[(&str, i32)] = &[
            ("name", 0),
            ("system", 1),
            ("symbols", 2),
            ("additiveSymbols", 3),
            ("negative", 4),
            ("prefix", 5),
            ("suffix", 6),
            ("range", 7),
            ("pad", 8),
            ("fallback", 9),
            ("speakAs", 10),
        ];
        for &(prop, op) in cs_props {
            let g = mk_fn(
                scope,
                cb_cs_get,
                &format!("get {prop}"),
                0,
                pack_data(slot, op),
            );
            let s = mk_fn(
                scope,
                cb_cs_set,
                &format!("set {prop}"),
                1,
                pack_data(slot, op),
            );
            let k = v8_str(scope, prop);
            let mut desc = v8::PropertyDescriptor::new_from_get_set(g.into(), s.into());
            desc.set_enumerable(true);
            desc.set_configurable(true);
            let _ = csr_proto.define_property(scope, k.into(), &desc);
        }
    }

    // 4b. CSSRuleList.prototype + MediaList.prototype
    if let Some(rl_proto) = prop_obj(scope, global, "CSSRuleList")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)
    {
        let g_len = mk_fn(scope, cb_list_op, "get length", 0, pack_data(slot, 1));
        let lk = v8_str(scope, "length");
        let mut d_len =
            v8::PropertyDescriptor::new_from_get_set(g_len.into(), v8::undefined(scope).into());
        d_len.set_enumerable(true);
        d_len.set_configurable(true);
        let _ = rl_proto.define_property(scope, lk.into(), &d_len);
        let f_item = mk_fn(scope, cb_list_op, "item", 1, pack_data(slot, 2));
        def_proto_fn(scope, rl_proto, "item", f_item);
    }
    if let Some(ml_proto) = prop_obj(scope, global, "MediaList")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)
    {
        let g_len = mk_fn(scope, cb_media_list_op, "get length", 0, pack_data(slot, 0));
        let lk = v8_str(scope, "length");
        let mut dl =
            v8::PropertyDescriptor::new_from_get_set(g_len.into(), v8::undefined(scope).into());
        dl.set_enumerable(true);
        dl.set_configurable(true);
        let _ = ml_proto.define_property(scope, lk.into(), &dl);

        let g_mt = mk_fn(
            scope,
            cb_media_list_op,
            "get mediaText",
            0,
            pack_data(slot, 2),
        );
        let s_mt = mk_fn(
            scope,
            cb_media_list_op,
            "set mediaText",
            1,
            pack_data(slot, 3),
        );
        let mtk = v8_str(scope, "mediaText");
        let mut dmt = v8::PropertyDescriptor::new_from_get_set(g_mt.into(), s_mt.into());
        dmt.set_enumerable(true);
        dmt.set_configurable(true);
        let _ = ml_proto.define_property(scope, mtk.into(), &dmt);

        for (name, arity, op) in [
            ("item", 1, 1),
            ("appendMedium", 1, 4),
            ("deleteMedium", 1, 5),
            ("toString", 0, 2),
        ] {
            let f = mk_fn(scope, cb_media_list_op, name, arity, pack_data(slot, op));
            def_proto_fn(scope, ml_proto, name, f);
        }
    }

    // 5. CSSStyleSheet.prototype methods + accessors
    if let Some(cs_proto) = prop_obj(scope, global, "CSSStyleSheet")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)
    {
        let sheet_methods: &[(&str, i32, i32)] = &[
            ("_cssomChanged", 0, 0),
            ("insertRule", 2, 1),
            ("deleteRule", 1, 2),
            ("addRule", 3, 3),
            ("removeRule", 1, 4),
            ("replaceSync", 1, 5),
            ("replace", 1, 6),
        ];
        for &(name, arity, op) in sheet_methods {
            let f = mk_fn(scope, cb_sheet_method, name, arity, pack_data(slot, op));
            def_proto_fn(scope, cs_proto, name, f);
        }
        let g_cr = mk_fn(
            scope,
            cb_sheet_method,
            "get cssRules",
            0,
            pack_data(slot, 7),
        );
        let k_cr = v8_str(scope, "cssRules");
        let mut d_cr =
            v8::PropertyDescriptor::new_from_get_set(g_cr.into(), v8::undefined(scope).into());
        d_cr.set_enumerable(true);
        d_cr.set_configurable(true);
        let _ = cs_proto.define_property(scope, k_cr.into(), &d_cr);

        let g_r = mk_fn(scope, cb_sheet_method, "get rules", 0, pack_data(slot, 8));
        let k_r = v8_str(scope, "rules");
        let mut d_r =
            v8::PropertyDescriptor::new_from_get_set(g_r.into(), v8::undefined(scope).into());
        d_r.set_enumerable(true);
        d_r.set_configurable(true);
        let _ = cs_proto.define_property(scope, k_r.into(), &d_r);
    }

    // 6. Global helpers
    let f_parse = mk_fn(
        scope,
        cb_global_helper,
        "__cssParseRules",
        2,
        pack_data(slot, 0),
    );
    let f_set = mk_fn(
        scope,
        cb_global_helper,
        "__cssSetRules",
        2,
        pack_data(slot, 1),
    );
    let f_ml = mk_fn(
        scope,
        cb_global_helper,
        "makeMediaList",
        1,
        pack_data(slot, 2),
    );
    set_prop(scope, global, "__cssParseRules", f_parse.into());
    set_prop(scope, global, "__cssSetRules", f_set.into());
    priv_set(scope, global, b"diting#g:makeMediaList", f_ml.into());

    // Install strict `CSS.supports` wrapper + Cluster 1 live state hooks + CSSTransition support.
    super::cssom_sheets::install_css_and_state_hooks(scope, global);
    crate::webidl::anim::anim_interp::install_css_transition_support(scope, global);
}

pub(crate) fn check_css_sheet_arity(
    scope: &mut v8::PinScope<'_, '_>,
    rv: &mut ReturnValue<'_>,
    argc: i32,
    op: i32,
) -> bool {
    match op {
        0 => crate::webidl::finalize::finalize_ladders::check_min_args(
            scope,
            argc,
            1,
            "CSSStyleSheet",
            "insertRule",
        ),
        1 => crate::webidl::finalize::finalize_ladders::check_min_args(
            scope,
            argc,
            1,
            "CSSStyleSheet",
            "deleteRule",
        ),
        2 => crate::webidl::finalize::finalize_ladders::check_min_args_promise(
            scope,
            rv,
            argc,
            1,
            "CSSStyleSheet",
            "replace",
        ),
        3 => crate::webidl::finalize::finalize_ladders::check_min_args(
            scope,
            argc,
            1,
            "CSSStyleSheet",
            "replaceSync",
        ),
        _ => true,
    }
}
