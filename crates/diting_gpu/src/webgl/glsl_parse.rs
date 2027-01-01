//! GLSL ES 1.00 / 3.00 tokenizer and top-level declaration parser.
//!
//! Splits preprocessed GLSL sources into structured declarations (attributes,
//! varyings, fragment outputs, data uniforms, sampler uniforms, structs,
//! constants, and body items) for the Vulkan GLSL 460 rewriter in
//! `glsl_rewrite.rs`.

use rustc_hash::{FxHashMap, FxHashSet};

use super::glsl_preproc::preprocess_glsl;
use super::glsl_reflect::{SamplerDim, SamplerScalar, gl_type_from_glsl};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SamplerTypeMeta {
    pub tex_type: &'static str,
    pub samp_type: &'static str,
    pub ctor_name: &'static str,
    pub dim: SamplerDim,
    pub scalar: SamplerScalar,
    pub shadow: bool,
    pub gl_type: u32,
}

pub(crate) fn sampler_type_meta(ty: &str) -> Option<SamplerTypeMeta> {
    let m = match ty {
        "sampler2D" => (
            "texture2D",
            "sampler",
            "sampler2D",
            SamplerDim::D2,
            SamplerScalar::Float,
            false,
        ),
        "samplerCube" => (
            "textureCube",
            "sampler",
            "samplerCube",
            SamplerDim::Cube,
            SamplerScalar::Float,
            false,
        ),
        "sampler3D" => (
            "texture3D",
            "sampler",
            "sampler3D",
            SamplerDim::D3,
            SamplerScalar::Float,
            false,
        ),
        "sampler2DArray" => (
            "texture2DArray",
            "sampler",
            "sampler2DArray",
            SamplerDim::D2Array,
            SamplerScalar::Float,
            false,
        ),
        "sampler2DShadow" => (
            "texture2D",
            "samplerShadow",
            "sampler2DShadow",
            SamplerDim::D2,
            SamplerScalar::Float,
            true,
        ),
        "samplerCubeShadow" => (
            "textureCube",
            "samplerShadow",
            "samplerCubeShadow",
            SamplerDim::Cube,
            SamplerScalar::Float,
            true,
        ),
        "sampler2DArrayShadow" => (
            "texture2DArray",
            "samplerShadow",
            "sampler2DArrayShadow",
            SamplerDim::D2Array,
            SamplerScalar::Float,
            true,
        ),
        "isampler2D" => (
            "itexture2D",
            "sampler",
            "isampler2D",
            SamplerDim::D2,
            SamplerScalar::Sint,
            false,
        ),
        "isampler3D" => (
            "itexture3D",
            "sampler",
            "isampler3D",
            SamplerDim::D3,
            SamplerScalar::Sint,
            false,
        ),
        "isamplerCube" => (
            "itextureCube",
            "sampler",
            "isamplerCube",
            SamplerDim::Cube,
            SamplerScalar::Sint,
            false,
        ),
        "isampler2DArray" => (
            "itexture2DArray",
            "sampler",
            "isampler2DArray",
            SamplerDim::D2Array,
            SamplerScalar::Sint,
            false,
        ),
        "usampler2D" => (
            "utexture2D",
            "sampler",
            "usampler2D",
            SamplerDim::D2,
            SamplerScalar::Uint,
            false,
        ),
        "usampler3D" => (
            "utexture3D",
            "sampler",
            "usampler3D",
            SamplerDim::D3,
            SamplerScalar::Uint,
            false,
        ),
        "usamplerCube" => (
            "utextureCube",
            "sampler",
            "usamplerCube",
            SamplerDim::Cube,
            SamplerScalar::Uint,
            false,
        ),
        "usampler2DArray" => (
            "utexture2DArray",
            "sampler",
            "usampler2DArray",
            SamplerDim::D2Array,
            SamplerScalar::Uint,
            false,
        ),
        _ => return None,
    };
    Some(SamplerTypeMeta {
        tex_type: m.0,
        samp_type: m.1,
        ctor_name: m.2,
        dim: m.3,
        scalar: m.4,
        shadow: m.5,
        gl_type: gl_type_from_glsl(ty),
    })
}

pub(crate) fn is_builtin_glsl_type(s: &str) -> bool {
    matches!(
        s,
        "void"
            | "bool"
            | "int"
            | "uint"
            | "float"
            | "double"
            | "vec2"
            | "vec3"
            | "vec4"
            | "bvec2"
            | "bvec3"
            | "bvec4"
            | "ivec2"
            | "ivec3"
            | "ivec4"
            | "uvec2"
            | "uvec3"
            | "uvec4"
            | "dvec2"
            | "dvec3"
            | "dvec4"
            | "mat2"
            | "mat3"
            | "mat4"
            | "mat2x2"
            | "mat2x3"
            | "mat2x4"
            | "mat3x2"
            | "mat3x3"
            | "mat3x4"
            | "mat4x2"
            | "mat4x3"
            | "mat4x4"
    ) || sampler_type_meta(s).is_some()
}

pub(crate) fn is_integer_glsl_type(ty: &str) -> bool {
    matches!(
        ty,
        "int" | "uint" | "ivec2" | "ivec3" | "ivec4" | "uvec2" | "uvec3" | "uvec4"
    )
}

fn bool_ubo_storage_type(ty: &str) -> Option<&'static str> {
    match ty {
        "bool" => Some("uint"),
        "bvec2" => Some("uvec2"),
        "bvec3" => Some("uvec3"),
        "bvec4" => Some("uvec4"),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Lexer
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Tok {
    Ident(String),
    Num(String),
    Punct(String),
}

impl Tok {
    pub(crate) fn as_str(&self) -> &str {
        match self {
            Tok::Ident(s) | Tok::Num(s) | Tok::Punct(s) => s.as_str(),
        }
    }
    pub(crate) fn is_punct(&self, p: &str) -> bool {
        matches!(self, Tok::Punct(s) if s == p)
    }
    pub(crate) fn is_ident(&self, id: &str) -> bool {
        matches!(self, Tok::Ident(s) if s == id)
    }
}

fn tokenize(src: &str) -> Vec<Tok> {
    let bytes = src.as_bytes();
    let n = bytes.len();
    let mut out = Vec::with_capacity(n / 4);
    let mut i = 0;

    while i < n {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < n && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            out.push(Tok::Ident(src[start..i].to_string()));
            continue;
        }
        if b.is_ascii_digit() || (b == b'.' && i + 1 < n && bytes[i + 1].is_ascii_digit()) {
            let start = i;
            if b == b'0' && i + 1 < n && (bytes[i + 1] == b'x' || bytes[i + 1] == b'X') {
                i += 2;
                while i < n && bytes[i].is_ascii_hexdigit() {
                    i += 1;
                }
                if i < n && matches!(bytes[i], b'u' | b'U') {
                    i += 1;
                }
            } else {
                while i < n && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                if i < n && bytes[i] == b'.' {
                    i += 1;
                    while i < n && bytes[i].is_ascii_digit() {
                        i += 1;
                    }
                }
                if i < n && (bytes[i] == b'e' || bytes[i] == b'E') {
                    i += 1;
                    if i < n && (bytes[i] == b'+' || bytes[i] == b'-') {
                        i += 1;
                    }
                    while i < n && bytes[i].is_ascii_digit() {
                        i += 1;
                    }
                }
                if i < n && matches!(bytes[i], b'f' | b'F' | b'u' | b'U') {
                    i += 1;
                }
            }
            out.push(Tok::Num(src[start..i].to_string()));
            continue;
        }
        if i + 2 < n {
            let three = &src[i..i + 3];
            if matches!(three, "<<=" | ">>=") {
                out.push(Tok::Punct(three.to_string()));
                i += 3;
                continue;
            }
        }
        if i + 1 < n {
            let two = &src[i..i + 2];
            if matches!(
                two,
                "==" | "!="
                    | "<="
                    | ">="
                    | "&&"
                    | "||"
                    | "^^"
                    | "++"
                    | "--"
                    | "+="
                    | "-="
                    | "*="
                    | "/="
                    | "%="
                    | "&="
                    | "|="
                    | "^="
                    | "<<"
                    | ">>"
            ) {
                out.push(Tok::Punct(two.to_string()));
                i += 2;
                continue;
            }
        }
        let ch = src[i..].chars().next().unwrap();
        out.push(Tok::Punct(ch.to_string()));
        i += ch.len_utf8();
    }
    out
}

fn strip_precision_tokens(toks: Vec<Tok>) -> Vec<Tok> {
    let mut out = Vec::with_capacity(toks.len());
    let mut i = 0;
    while i < toks.len() {
        if toks[i].is_ident("precision") {
            while i < toks.len() && !toks[i].is_punct(";") {
                i += 1;
            }
            if i < toks.len() {
                i += 1;
            }
            continue;
        }
        if matches!(
            &toks[i],
            Tok::Ident(s) if matches!(s.as_str(), "highp" | "mediump" | "lowp")
        ) {
            i += 1;
            continue;
        }
        out.push(toks[i].clone());
        i += 1;
    }
    out
}

// ---------------------------------------------------------------------------
// Stage Declaration Structures
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub(crate) struct AttribDecl {
    pub name: String,
    pub glsl_type: String,
    pub explicit_loc: Option<u32>,
}

#[derive(Clone, Debug)]
pub(crate) struct VaryingDecl {
    pub name: String,
    pub glsl_type: String,
    pub array_len: Option<usize>,
    pub interp_quals: Vec<String>,
    pub explicit_loc: Option<u32>,
}

#[derive(Clone, Debug)]
pub(crate) struct FragOutDecl {
    pub name: String,
    pub glsl_type: String,
    pub explicit_loc: Option<u32>,
}

#[derive(Clone, Debug)]
pub(crate) struct DataUniformDecl {
    pub name: String,
    pub glsl_type: String,
    pub array_len: Option<usize>,
    pub bool_kind: Option<&'static str>,
}

#[derive(Clone, Debug)]
pub(crate) struct SamplerUniformDecl {
    pub name: String,
    pub meta: SamplerTypeMeta,
    pub array_len: Option<usize>,
    pub needs_sampler: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct StageParsed {
    pub is_vertex: bool,
    pub consts_and_structs: Vec<Vec<Tok>>,
    pub struct_names: FxHashSet<String>,
    pub attribs: Vec<AttribDecl>,
    pub varyings: Vec<VaryingDecl>,
    pub frag_outs: Vec<FragOutDecl>,
    pub data_uniforms: Vec<DataUniformDecl>,
    pub sampler_uniforms: Vec<SamplerUniformDecl>,
    pub body_items: Vec<Vec<Tok>>,
    pub sampler_fn_params: FxHashMap<String, Vec<(usize, SamplerTypeMeta)>>,
}

pub(crate) fn find_matching(
    toks: &[Tok],
    open_idx: usize,
    open: &str,
    close: &str,
) -> Option<usize> {
    if open_idx >= toks.len() || !toks[open_idx].is_punct(open) {
        return None;
    }
    let mut depth = 0i32;
    for (i, t) in toks.iter().enumerate().skip(open_idx) {
        if t.is_punct(open) {
            depth += 1;
        } else if t.is_punct(close) {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
        }
    }
    None
}

pub(crate) fn eval_const_int(toks: &[Tok], const_ints: &FxHashMap<String, i64>) -> Option<usize> {
    if toks.is_empty() {
        return None;
    }
    let mut vals: Vec<i64> = Vec::new();
    let mut ops: Vec<&str> = Vec::new();
    let mut expect_val = true;
    for t in toks {
        match t {
            Tok::Num(s) if expect_val => {
                let clean = s.trim_end_matches(['u', 'U']);
                let v = if let Some(hex) = clean
                    .strip_prefix("0x")
                    .or_else(|| clean.strip_prefix("0X"))
                {
                    i64::from_str_radix(hex, 16).ok()?
                } else {
                    clean.parse::<i64>().ok()?
                };
                vals.push(v);
                expect_val = false;
            }
            Tok::Ident(id) if expect_val => {
                let v = *const_ints.get(id)?;
                vals.push(v);
                expect_val = false;
            }
            Tok::Punct(p) if !expect_val && matches!(p.as_str(), "+" | "-" | "*" | "/") => {
                ops.push(p.as_str());
                expect_val = true;
            }
            _ => return None,
        }
    }
    if vals.len() != ops.len() + 1 {
        return None;
    }
    let mut acc = vals[0];
    for (op, &rhs) in ops.iter().zip(vals[1..].iter()) {
        acc = match *op {
            "+" => acc + rhs,
            "-" => acc - rhs,
            "*" => acc * rhs,
            "/" if rhs != 0 => acc / rhs,
            _ => return None,
        };
    }
    usize::try_from(acc).ok()
}

fn parse_layout_location(toks: &[Tok]) -> Option<u32> {
    for i in 0..toks.len() {
        if toks[i].is_ident("location")
            && i + 2 < toks.len()
            && toks[i + 1].is_punct("=")
            && let Tok::Num(n) = &toks[i + 2]
            && let Ok(v) = n.trim_end_matches(['u', 'U']).parse::<u32>()
        {
            return Some(v);
        }
    }
    None
}

fn split_top_level_items(toks: &[Tok]) -> Vec<Vec<Tok>> {
    let mut items = Vec::new();
    let mut i = 0;
    let n = toks.len();
    while i < n {
        if toks[i].is_punct(";") {
            i += 1;
            continue;
        }
        let start = i;
        let mut paren_depth = 0i32;
        let mut brace_depth = 0i32;
        while i < n {
            if toks[i].is_punct("(") {
                paren_depth += 1;
            } else if toks[i].is_punct(")") {
                paren_depth -= 1;
            } else if toks[i].is_punct("{") {
                brace_depth += 1;
            } else if toks[i].is_punct("}") {
                brace_depth -= 1;
                if brace_depth == 0 && paren_depth == 0 {
                    let header = &toks[start..=i];
                    let before_brace = header.iter().take_while(|t| !t.is_punct("{"));
                    let is_fn = before_brace.clone().any(|t| t.is_punct("("));
                    let is_struct_or_block = !is_fn
                        && before_brace.clone().any(|t| {
                            t.is_ident("struct")
                                || t.is_ident("uniform")
                                || t.is_ident("in")
                                || t.is_ident("out")
                                || t.is_ident("buffer")
                        });
                    if is_struct_or_block {
                        i += 1;
                        while i < n && !toks[i].is_punct(";") {
                            i += 1;
                        }
                        if i < n {
                            i += 1;
                        }
                    } else {
                        i += 1;
                    }
                    break;
                }
            } else if toks[i].is_punct(";") && brace_depth == 0 && paren_depth == 0 {
                i += 1;
                break;
            }
            i += 1;
        }
        if i > start {
            items.push(toks[start..i].to_vec());
        }
    }
    items
}

pub(crate) fn parse_stage(src: &str, is_vertex: bool) -> StageParsed {
    let pp = preprocess_glsl(src);
    let toks = strip_precision_tokens(tokenize(&pp.code));
    let items = split_top_level_items(&toks);

    let mut parsed = StageParsed {
        is_vertex,
        consts_and_structs: Vec::new(),
        struct_names: FxHashSet::default(),
        attribs: Vec::new(),
        varyings: Vec::new(),
        frag_outs: Vec::new(),
        data_uniforms: Vec::new(),
        sampler_uniforms: Vec::new(),
        body_items: Vec::new(),
        sampler_fn_params: FxHashMap::default(),
    };

    let mut const_ints: FxHashMap<String, i64> = FxHashMap::default();
    let mut seen_data_uniforms: FxHashSet<String> = FxHashSet::default();
    let mut seen_samplers: FxHashSet<String> = FxHashSet::default();

    for item in items {
        if item.is_empty() {
            continue;
        }

        // 1. Struct definition: `struct Name { ... };`
        if item[0].is_ident("struct") && item.len() >= 3 {
            if let Tok::Ident(sname) = &item[1] {
                parsed.struct_names.insert(sname.clone());
            }
            parsed.consts_and_structs.push(item);
            continue;
        }

        // 2. Top-level `const` declaration
        if item[0].is_ident("const") {
            if item.len() >= 5
                && matches!(item[1].as_str(), "int" | "uint")
                && let Tok::Ident(cname) = &item[2]
                && item[3].is_punct("=")
            {
                let end = item
                    .iter()
                    .position(|t| t.is_punct(";"))
                    .unwrap_or(item.len());
                if let Some(v) = eval_const_int(&item[4..end], &const_ints) {
                    const_ints.insert(cname.clone(), v as i64);
                }
            }
            let calls_user_fn = item.windows(2).any(|w| {
                matches!(&w[0], Tok::Ident(id) if !is_builtin_glsl_type(id) && !parsed.struct_names.contains(id) && !matches!(id.as_str(), "sin" | "cos" | "tan" | "pow" | "exp" | "log" | "sqrt" | "abs" | "min" | "max" | "clamp" | "mix"))
                    && w[1].is_punct("(")
            });
            if !calls_user_fn {
                parsed.consts_and_structs.push(item);
                continue;
            }
            parsed.body_items.push(item);
            continue;
        }

        // 3. Parse leading qualifiers
        let mut idx = 0usize;
        let mut explicit_loc: Option<u32> = None;
        let mut storage: Option<&str> = None;
        let mut interp_quals: Vec<String> = Vec::new();

        while idx < item.len() {
            if item[idx].is_ident("layout")
                && idx + 1 < item.len()
                && item[idx + 1].is_punct("(")
                && let Some(close) = find_matching(&item, idx + 1, "(", ")")
            {
                if explicit_loc.is_none() {
                    explicit_loc = parse_layout_location(&item[idx + 2..close]);
                }
                idx = close + 1;
                continue;
            }
            match item[idx].as_str() {
                "flat" | "smooth" | "noperspective" | "centroid" | "sample" => {
                    interp_quals.push(item[idx].as_str().to_string());
                    idx += 1;
                }
                "invariant" => {
                    idx += 1;
                }
                "attribute" => {
                    storage = Some("in");
                    idx += 1;
                }
                "varying" => {
                    storage = Some(if is_vertex { "out" } else { "in" });
                    idx += 1;
                }
                "in" => {
                    storage = Some("in");
                    idx += 1;
                }
                "out" => {
                    storage = Some("out");
                    idx += 1;
                }
                "uniform" => {
                    storage = Some("uniform");
                    idx += 1;
                }
                _ => break,
            }
        }

        let has_brace = item[idx..].iter().any(|t| t.is_punct("{"));
        let has_paren_before_brace = item[idx..]
            .iter()
            .take_while(|t| !t.is_punct("{"))
            .any(|t| t.is_punct("("));

        if let Some(st) = storage
            && !has_brace
            && !has_paren_before_brace
            && idx + 1 < item.len()
        {
            let glsl_type = item[idx].as_str().to_string();
            let decls = parse_var_declarators(&item[idx + 1..], &const_ints);
            if !decls.is_empty() {
                match st {
                    "uniform" => {
                        if let Some(smeta) = sampler_type_meta(&glsl_type) {
                            for (name, array_len) in decls {
                                if seen_samplers.insert(name.clone()) {
                                    parsed.sampler_uniforms.push(SamplerUniformDecl {
                                        name,
                                        meta: smeta,
                                        array_len,
                                        needs_sampler: false,
                                    });
                                }
                            }
                        } else {
                            let bool_kind = bool_ubo_storage_type(&glsl_type);
                            for (name, array_len) in decls {
                                if seen_data_uniforms.insert(name.clone()) {
                                    parsed.data_uniforms.push(DataUniformDecl {
                                        name,
                                        glsl_type: glsl_type.clone(),
                                        array_len,
                                        bool_kind,
                                    });
                                }
                            }
                        }
                        continue;
                    }
                    "in" if is_vertex => {
                        for (name, _) in decls {
                            parsed.attribs.push(AttribDecl {
                                name,
                                glsl_type: glsl_type.clone(),
                                explicit_loc,
                            });
                        }
                        continue;
                    }
                    "out" if is_vertex => {
                        for (name, array_len) in decls {
                            parsed.varyings.push(VaryingDecl {
                                name,
                                glsl_type: glsl_type.clone(),
                                array_len,
                                interp_quals: interp_quals.clone(),
                                explicit_loc,
                            });
                        }
                        continue;
                    }
                    "in" if !is_vertex => {
                        for (name, array_len) in decls {
                            parsed.varyings.push(VaryingDecl {
                                name,
                                glsl_type: glsl_type.clone(),
                                array_len,
                                interp_quals: interp_quals.clone(),
                                explicit_loc,
                            });
                        }
                        continue;
                    }
                    "out" if !is_vertex => {
                        for (name, _) in decls {
                            parsed.frag_outs.push(FragOutDecl {
                                name,
                                glsl_type: glsl_type.clone(),
                                explicit_loc,
                            });
                        }
                        continue;
                    }
                    _ => {}
                }
            }
        }

        if let Some((fn_name, sampler_params)) = detect_fn_sampler_params(&item)
            && !sampler_params.is_empty()
        {
            parsed.sampler_fn_params.insert(fn_name, sampler_params);
        }

        parsed.body_items.push(item);
    }

    mark_sampler_usage(&mut parsed);
    parsed
}

fn parse_var_declarators(
    toks: &[Tok],
    const_ints: &FxHashMap<String, i64>,
) -> Vec<(String, Option<usize>)> {
    let mut out = Vec::new();
    let mut i = 0;
    let n = toks.len();
    while i < n {
        if toks[i].is_punct(";") {
            break;
        }
        if toks[i].is_punct(",") {
            i += 1;
            continue;
        }
        let Tok::Ident(name) = &toks[i] else {
            break;
        };
        i += 1;
        let mut array_len = None;
        if i < n
            && toks[i].is_punct("[")
            && let Some(close) = find_matching(toks, i, "[", "]")
        {
            array_len = eval_const_int(&toks[i + 1..close], const_ints).or(Some(1));
            i = close + 1;
        }
        if i < n && toks[i].is_punct("=") {
            i += 1;
            let mut depth = 0i32;
            while i < n {
                if toks[i].is_punct("(") || toks[i].is_punct("[") || toks[i].is_punct("{") {
                    depth += 1;
                } else if toks[i].is_punct(")") || toks[i].is_punct("]") || toks[i].is_punct("}") {
                    depth -= 1;
                } else if depth == 0 && (toks[i].is_punct(",") || toks[i].is_punct(";")) {
                    break;
                }
                i += 1;
            }
        }
        out.push((name.clone(), array_len));
    }
    out
}

fn detect_fn_sampler_params(item: &[Tok]) -> Option<(String, Vec<(usize, SamplerTypeMeta)>)> {
    let open = item.iter().position(|t| t.is_punct("("))?;
    if open < 2 {
        return None;
    }
    let Tok::Ident(fn_name) = &item[open - 1] else {
        return None;
    };
    let close = find_matching(item, open, "(", ")")?;
    let params = split_comma_args(&item[open + 1..close]);
    let mut sampler_params = Vec::new();
    for (pidx, ptoks) in params.iter().enumerate() {
        for t in *ptoks {
            if let Some(meta) = sampler_type_meta(t.as_str()) {
                sampler_params.push((pidx, meta));
                break;
            }
        }
    }
    Some((fn_name.clone(), sampler_params))
}

pub(crate) fn split_comma_args(toks: &[Tok]) -> Vec<&[Tok]> {
    if toks.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut depth = 0i32;
    for (i, t) in toks.iter().enumerate() {
        if t.is_punct("(") || t.is_punct("[") || t.is_punct("{") {
            depth += 1;
        } else if t.is_punct(")") || t.is_punct("]") || t.is_punct("}") {
            depth -= 1;
        } else if depth == 0 && t.is_punct(",") {
            out.push(&toks[start..i]);
            start = i + 1;
        }
    }
    if start < toks.len() {
        out.push(&toks[start..]);
    }
    out
}

pub(crate) fn is_texelfetch_builtin(name: &str) -> bool {
    matches!(
        name,
        "texelFetch" | "texelFetchOffset" | "textureSize" | "textureQueryLevels"
    )
}

pub(crate) fn normalize_sampled_tex_builtin(name: &str) -> Option<&'static str> {
    match name {
        "texture" | "texture2D" | "textureCube" => Some("texture"),
        "textureLod" | "texture2DLodEXT" | "textureCubeLodEXT" => Some("textureLod"),
        "textureGrad" | "texture2DGradEXT" | "textureCubeGradEXT" => Some("textureGrad"),
        "textureProj" | "texture2DProj" => Some("textureProj"),
        "textureProjLod" | "texture2DProjLodEXT" => Some("textureProjLod"),
        "textureOffset" => Some("textureOffset"),
        "textureProjOffset" => Some("textureProjOffset"),
        "textureLodOffset" => Some("textureLodOffset"),
        "textureGradOffset" => Some("textureGradOffset"),
        "textureGather" => Some("textureGather"),
        _ => None,
    }
}

fn mark_sampler_usage(parsed: &mut StageParsed) {
    let mut sampled_names: FxHashSet<String> = FxHashSet::default();
    for item in &parsed.body_items {
        let mut i = 0;
        while i < item.len() {
            if let Tok::Ident(fname) = &item[i]
                && i + 1 < item.len()
                && item[i + 1].is_punct("(")
                && let Some(close) = find_matching(item, i + 1, "(", ")")
            {
                let args = split_comma_args(&item[i + 2..close]);
                if normalize_sampled_tex_builtin(fname).is_some()
                    && let Some(first) = args.first()
                    && let Some(Tok::Ident(sname)) = first.first()
                {
                    sampled_names.insert(sname.clone());
                } else if let Some(sp) = parsed.sampler_fn_params.get(fname) {
                    for &(pidx, _) in sp {
                        if let Some(arg) = args.get(pidx)
                            && let Some(Tok::Ident(sname)) = arg.first()
                        {
                            sampled_names.insert(sname.clone());
                        }
                    }
                }
            }
            i += 1;
        }
    }
    for s in &mut parsed.sampler_uniforms {
        if sampled_names.contains(&s.name) || s.meta.shadow {
            s.needs_sampler = true;
        }
    }
}
