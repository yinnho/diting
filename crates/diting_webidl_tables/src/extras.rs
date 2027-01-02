//! Pure-data Chrome-captured canvas blank, WebGL extension, and SVG filter
//! descriptor types shared across JS engine backends.

/// One Chrome-captured blank canvas data URL entry.
#[derive(Clone, Copy)]
pub struct CanvasBlankConst {
    pub fmt: &'static str,
    pub dims: &'static str,
    pub data_url: &'static str,
}

/// One member (constant or method) on a WebGL extension prototype.
#[derive(Clone, Copy)]
pub struct WebGlExtMember {
    pub name: &'static str,
    pub is_method: bool,
    pub val: i32,
    pub nreq: i32,
}

/// One WebGL extension specification.
#[derive(Clone, Copy)]
pub struct WebGlExtSpec {
    pub ext_name: &'static str,
    pub iface_tag: &'static str,
    pub members: &'static [WebGlExtMember],
}

/// Reflector kind for an SVG filter/mask/script/view attribute.
#[derive(Clone, Copy)]
pub enum SvgFilterKind {
    Enum {
        def: i32,
        max: i32,
        kw: &'static [(&'static str, i32)],
    },
    Str,
    Num {
        def: f64,
        pair_idx: Option<u8>,
    },
    Int {
        def: i32,
        pair_idx: Option<u8>,
    },
    Bool {
        def: bool,
    },
    NumList,
    Par,
    Rect,
    StrList,
    Len {
        def_val: f64,
        def_unit: i32,
        pct_flag: bool,
    },
    PlainStr {
        def: &'static str,
    },
    PlainBool {
        def: bool,
    },
    PlainNum {
        def: f64,
    },
}

/// One reflected member on an SVG interface.
#[derive(Clone, Copy)]
pub struct SvgFilterMember {
    pub name: &'static str,
    pub attr: &'static str,
    pub kind: SvgFilterKind,
}

/// One SVG interface reflector plan.
#[derive(Clone, Copy)]
pub struct SvgFilterIfaceSpec {
    pub iface: &'static str,
    pub members: &'static [SvgFilterMember],
}

/// Process-static table host holding Chrome-captured canvas/WebGL/SVG filter tables.
#[derive(Clone, Copy)]
pub struct ExtrasHost {
    pub canvas_blanks: &'static [CanvasBlankConst],
    pub webgl_exts: &'static [WebGlExtSpec],
    pub svg_filters: &'static [SvgFilterIfaceSpec],
}
