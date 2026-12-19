//! Chrome 157 measured attribute-reflection specs for the common HTML/Media/Image
//! prototypes (`HTMLElement`, `Element`, `HTMLMediaElement`, `HTMLVideoElement`,
//! `HTMLImageElement`) — retired from `gen/htmlelement.gen.js` & `gen/htmlmedia.gen.js`.

use super::reflect::{ReflectKind, ReflectSpec};

const REFERRER_POLICY_MAP: &[(&str, &str)] = &[
    ("no-referrer", "no-referrer"),
    ("no-referrer-when-downgrade", "no-referrer-when-downgrade"),
    ("origin", "origin"),
    ("origin-when-cross-origin", "origin-when-cross-origin"),
    ("same-origin", "same-origin"),
    ("strict-origin", "strict-origin"),
    (
        "strict-origin-when-cross-origin",
        "strict-origin-when-cross-origin",
    ),
    ("unsafe-url", "unsafe-url"),
];

const fn r_str(iface: &'static str, member: &'static str, attr: &'static str) -> ReflectSpec {
    ReflectSpec {
        iface,
        member,
        attr,
        kind: ReflectKind::String,
        default: "",
        invalid: "",
        empty: None,
        map: &[],
        min: 0,
        udefault: 0,
        fallback_doc: false,
        null_removes: false,
        tags: &[],
    }
}

const fn r_str_nte(iface: &'static str, member: &'static str, attr: &'static str) -> ReflectSpec {
    ReflectSpec {
        kind: ReflectKind::StringNte,
        ..r_str(iface, member, attr)
    }
}

const fn r_bool(iface: &'static str, member: &'static str, attr: &'static str) -> ReflectSpec {
    ReflectSpec {
        kind: ReflectKind::BoolPresence,
        ..r_str(iface, member, attr)
    }
}

const fn r_bool_tf(iface: &'static str, member: &'static str, attr: &'static str) -> ReflectSpec {
    ReflectSpec {
        kind: ReflectKind::BoolTrueFalse,
        ..r_str(iface, member, attr)
    }
}

const fn r_ulong(iface: &'static str, member: &'static str, attr: &'static str) -> ReflectSpec {
    ReflectSpec {
        kind: ReflectKind::UnsignedLong,
        ..r_str(iface, member, attr)
    }
}

const fn r_ulong_dim(iface: &'static str, member: &'static str, attr: &'static str) -> ReflectSpec {
    ReflectSpec {
        kind: ReflectKind::UnsignedLongDim,
        ..r_str(iface, member, attr)
    }
}

const fn r_crossorigin(
    iface: &'static str,
    member: &'static str,
    attr: &'static str,
) -> ReflectSpec {
    ReflectSpec {
        kind: ReflectKind::Crossorigin,
        ..r_str(iface, member, attr)
    }
}

const fn r_url(iface: &'static str, member: &'static str, attr: &'static str) -> ReflectSpec {
    ReflectSpec {
        kind: ReflectKind::Url,
        ..r_str(iface, member, attr)
    }
}

const fn r_enum(
    iface: &'static str,
    member: &'static str,
    attr: &'static str,
    default: &'static str,
    invalid: &'static str,
    empty: Option<&'static str>,
    map: &'static [(&'static str, &'static str)],
) -> ReflectSpec {
    ReflectSpec {
        iface,
        member,
        attr,
        kind: ReflectKind::Enum,
        default,
        invalid,
        empty,
        map,
        min: 0,
        udefault: 0,
        fallback_doc: false,
        null_removes: false,
        tags: &[],
    }
}

pub(crate) static ELEM_REFLECT_SPECS: &[ReflectSpec] = &[
    // ---- HTMLElement (14)
    r_str("HTMLElement", "title", "title"),
    r_str("HTMLElement", "lang", "lang"),
    r_enum(
        "HTMLElement",
        "dir",
        "dir",
        "",
        "",
        None,
        &[("auto", "auto"), ("ltr", "ltr"), ("rtl", "rtl")],
    ),
    r_bool("HTMLElement", "hidden", "hidden"),
    r_bool("HTMLElement", "inert", "inert"),
    r_str("HTMLElement", "accessKey", "accesskey"),
    r_bool_tf("HTMLElement", "draggable", "draggable"),
    r_enum(
        "HTMLElement",
        "autocapitalize",
        "autocapitalize",
        "",
        "sentences",
        Some(""),
        &[
            ("characters", "characters"),
            ("none", "none"),
            ("off", "none"),
            ("words", "words"),
        ],
    ),
    r_enum(
        "HTMLElement",
        "enterKeyHint",
        "enterkeyhint",
        "",
        "",
        None,
        &[
            ("done", "done"),
            ("enter", "enter"),
            ("go", "go"),
            ("next", "next"),
            ("previous", "previous"),
            ("search", "search"),
            ("send", "send"),
        ],
    ),
    r_enum(
        "HTMLElement",
        "inputMode",
        "inputmode",
        "",
        "",
        None,
        &[
            ("decimal", "decimal"),
            ("email", "email"),
            ("none", "none"),
            ("numeric", "numeric"),
            ("search", "search"),
            ("tel", "tel"),
            ("text", "text"),
            ("url", "url"),
        ],
    ),
    r_enum(
        "HTMLElement",
        "virtualKeyboardPolicy",
        "virtualkeyboardpolicy",
        "",
        "",
        None,
        &[("auto", "auto"), ("manual", "manual")],
    ),
    r_enum(
        "HTMLElement",
        "writingSuggestions",
        "writingsuggestions",
        "true",
        "true",
        None,
        &[("false", "false")],
    ),
    r_bool("HTMLElement", "autofocus", "autofocus"),
    r_bool("HTMLElement", "focusGroupStart", "focusgroupstart"),
    // ---- Element (1)
    r_str("Element", "elementTiming", "elementtiming"),
    // ---- HTMLMediaElement (7)
    r_crossorigin("HTMLMediaElement", "crossOrigin", "crossorigin"),
    r_enum(
        "HTMLMediaElement",
        "preload",
        "preload",
        "metadata",
        "metadata",
        Some("auto"),
        &[("auto", "auto"), ("none", "none")],
    ),
    r_bool("HTMLMediaElement", "autoplay", "autoplay"),
    r_bool("HTMLMediaElement", "loop", "loop"),
    r_bool("HTMLMediaElement", "controls", "controls"),
    r_bool("HTMLMediaElement", "defaultMuted", "muted"),
    r_bool(
        "HTMLMediaElement",
        "disableRemotePlayback",
        "disableremoteplayback",
    ),
    // ---- HTMLVideoElement (5)
    r_ulong("HTMLVideoElement", "width", "width"),
    r_ulong("HTMLVideoElement", "height", "height"),
    r_url("HTMLVideoElement", "poster", "poster"),
    r_bool("HTMLVideoElement", "playsInline", "playsinline"),
    r_bool(
        "HTMLVideoElement",
        "disablePictureInPicture",
        "disablepictureinpicture",
    ),
    // ---- HTMLImageElement (18)
    r_str("HTMLImageElement", "alt", "alt"),
    r_str("HTMLImageElement", "srcset", "srcset"),
    r_str("HTMLImageElement", "sizes", "sizes"),
    r_crossorigin("HTMLImageElement", "crossOrigin", "crossorigin"),
    r_str("HTMLImageElement", "useMap", "usemap"),
    r_bool("HTMLImageElement", "isMap", "ismap"),
    r_ulong_dim("HTMLImageElement", "width", "width"),
    r_ulong_dim("HTMLImageElement", "height", "height"),
    r_enum(
        "HTMLImageElement",
        "referrerPolicy",
        "referrerpolicy",
        "",
        "",
        None,
        REFERRER_POLICY_MAP,
    ),
    r_enum(
        "HTMLImageElement",
        "decoding",
        "decoding",
        "auto",
        "auto",
        None,
        &[("async", "async"), ("sync", "sync")],
    ),
    r_enum(
        "HTMLImageElement",
        "fetchPriority",
        "fetchpriority",
        "auto",
        "auto",
        None,
        &[("high", "high"), ("low", "low")],
    ),
    r_enum(
        "HTMLImageElement",
        "loading",
        "loading",
        "auto",
        "auto",
        None,
        &[("eager", "eager"), ("lazy", "lazy")],
    ),
    r_url("HTMLImageElement", "lowsrc", "lowsrc"),
    r_str("HTMLImageElement", "align", "align"),
    r_ulong("HTMLImageElement", "hspace", "hspace"),
    r_ulong("HTMLImageElement", "vspace", "vspace"),
    r_url("HTMLImageElement", "longDesc", "longdesc"),
    r_str_nte("HTMLImageElement", "border", "border"),
    r_bool("HTMLImageElement", "browsingTopics", "browsingtopics"),
    r_str("HTMLImageElement", "attributionSrc", "attributionsrc"),
];

pub(crate) fn find_elem_spec(iface: &str, member: &str) -> Option<usize> {
    ELEM_REFLECT_SPECS
        .iter()
        .position(|s| s.iface == iface && s.member == member)
}
