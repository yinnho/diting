//! GLSL ES 1.00 / 3.00 → Vulkan GLSL 460 body rewriter and `naga` compiler.
//!
//! Takes parsed stages from `glsl_parse.rs`, rewrites uniforms, samplers,
//! matrix attributes, array varyings, and GL builtins into valid Vulkan
//! GLSL 460, compiles both stages via `naga::front::glsl::Frontend`, and
//! extracts exact std140 uniform & attribute reflection.

use rustc_hash::{FxHashMap, FxHashSet};

use super::glsl_parse::{
    AttribDecl, SamplerTypeMeta, SamplerUniformDecl, StageParsed, Tok, VaryingDecl, eval_const_int,
    find_matching, is_builtin_glsl_type, is_integer_glsl_type, is_texelfetch_builtin,
    normalize_sampled_tex_builtin, parse_stage, sampler_type_meta, split_comma_args,
};
use super::glsl_reflect::{
    AttribSlotInfo, ProgramReflection, ReflectedUboLeaf, SamplerBindingSpec, UniformTarget,
    WebGlActiveInfo, attrib_location_size, attrib_scalar_and_comps, gl_type_from_glsl,
    reflect_stage_ubo,
};

// ---------------------------------------------------------------------------
// Body Rewriter
// ---------------------------------------------------------------------------

struct StageRewriteCtx<'a> {
    is_vertex: bool,
    struct_names: &'a FxHashSet<String>,
    data_uniforms: &'a FxHashMap<String, Option<&'static str>>,
    sampler_uniforms: &'a FxHashMap<String, (SamplerTypeMeta, Option<usize>)>,
    sampler_fn_params: &'a FxHashMap<String, Vec<(usize, SamplerTypeMeta)>>,
    matrix_attribs: &'a FxHashMap<String, String>,
    array_varyings: &'a FxHashMap<String, usize>,
    synth_frag_color: bool,
    vs_synth_inits: &'a [String],
}

fn emit_tok(out: &mut String, prev_was_word: &mut bool, s: &str) {
    let starts_word = s
        .as_bytes()
        .first()
        .is_some_and(|&b| b.is_ascii_alphanumeric() || b == b'_');
    let ends_word = s
        .as_bytes()
        .last()
        .is_some_and(|&b| b.is_ascii_alphanumeric() || b == b'_');
    if *prev_was_word && starts_word {
        out.push(' ');
    }
    out.push_str(s);
    *prev_was_word = ends_word;
}

fn resolve_sampler_arg(
    arg: &[Tok],
    local_samplers: &FxHashMap<String, SamplerTypeMeta>,
    ctx: &StageRewriteCtx<'_>,
) -> Option<(String, SamplerTypeMeta)> {
    let Tok::Ident(name) = arg.first()? else {
        return None;
    };
    if let Some(&meta) = local_samplers.get(name) {
        return Some((name.clone(), meta));
    }
    let &(meta, arr_len) = ctx.sampler_uniforms.get(name)?;
    if arr_len.is_some()
        && arg.len() >= 4
        && arg[1].is_punct("[")
        && let Some(close) = find_matching(arg, 1, "[", "]")
    {
        let idx = eval_const_int(&arg[2..close], &FxHashMap::default()).unwrap_or(0);
        return Some((format!("{name}_{idx}"), meta));
    }
    Some((name.clone(), meta))
}

fn is_shadowed(scopes: &[FxHashSet<String>], name: &str) -> bool {
    scopes.iter().rev().any(|s| s.contains(name))
}

fn rewrite_body_item(item: &[Tok], ctx: &StageRewriteCtx<'_>) -> String {
    let mut out = String::new();
    let mut prev_word = false;

    // Detect if this top-level item is a function definition or prototype.
    let fn_info = item.iter().position(|t| t.is_punct("(")).and_then(|open| {
        if open < 2 {
            return None;
        }
        let Tok::Ident(fname) = &item[open - 1] else {
            return None;
        };
        let close = find_matching(item, open, "(", ")")?;
        let has_body = close + 1 < item.len() && item[close + 1].is_punct("{");
        let is_proto = close + 1 < item.len() && item[close + 1].is_punct(";");
        (has_body || is_proto).then_some((fname.clone(), open, close, has_body))
    });

    if let Some((fname, open, close, has_body)) = fn_info {
        // Emit return type + function name
        for t in &item[..open] {
            emit_tok(&mut out, &mut prev_word, t.as_str());
        }
        emit_tok(&mut out, &mut prev_word, "(");

        let mut local_samplers: FxHashMap<String, SamplerTypeMeta> = FxHashMap::default();
        let mut param_names: FxHashSet<String> = FxHashSet::default();
        let params = split_comma_args(&item[open + 1..close]);

        for (pi, ptoks) in params.iter().enumerate() {
            if pi > 0 {
                emit_tok(&mut out, &mut prev_word, ",");
            }
            // Check if parameter has a sampler type
            if let Some((stype_idx, smeta)) = ptoks
                .iter()
                .enumerate()
                .find_map(|(k, t)| sampler_type_meta(t.as_str()).map(|m| (k, m)))
            {
                let pname = ptoks
                    .get(stype_idx + 1)
                    .and_then(|t| match t {
                        Tok::Ident(s) => Some(s.clone()),
                        _ => None,
                    })
                    .unwrap_or_else(|| format!("_sp{pi}"));
                local_samplers.insert(pname.clone(), smeta);
                emit_tok(&mut out, &mut prev_word, smeta.tex_type);
                emit_tok(&mut out, &mut prev_word, &format!("_t_{pname}"));
                emit_tok(&mut out, &mut prev_word, ",");
                emit_tok(&mut out, &mut prev_word, smeta.samp_type);
                emit_tok(&mut out, &mut prev_word, &format!("_s_{pname}"));
            } else {
                // Find parameter identifier (last ident before optional `[`) and collapse `const in` -> `const`
                // because naga's GLSL parser accepts only a single parameter qualifier.
                let has_const = ptoks.iter().any(|t| t.is_ident("const"));
                for (k, t) in ptoks.iter().enumerate() {
                    if has_const && t.is_ident("in") {
                        continue;
                    }
                    if let Tok::Ident(id) = t
                        && k > 0
                        && !is_builtin_glsl_type(id)
                        && !ctx.struct_names.contains(id)
                        && !matches!(id.as_str(), "in" | "out" | "inout" | "const")
                        && ptoks.get(k + 1).is_none_or(|nxt| nxt.is_punct("["))
                    {
                        param_names.insert(id.clone());
                    }
                    emit_tok(&mut out, &mut prev_word, t.as_str());
                }
            }
        }
        emit_tok(&mut out, &mut prev_word, ")");

        if !has_body {
            emit_tok(&mut out, &mut prev_word, ";");
            out.push('\n');
            return out;
        }

        let body_open = close + 1;
        let body_close = find_matching(item, body_open, "{", "}").unwrap_or(item.len() - 1);
        let is_vs_main = ctx.is_vertex && fname == "main";

        let mut scopes = vec![param_names];
        out.push_str(" {\n");
        prev_word = false;
        if is_vs_main {
            for init in ctx.vs_synth_inits {
                out.push_str(init);
                out.push('\n');
            }
        }
        rewrite_token_slice(
            &item[body_open + 1..body_close],
            ctx,
            &local_samplers,
            &mut scopes,
            is_vs_main,
            &mut out,
            &mut prev_word,
        );
        if is_vs_main {
            out.push_str(
                "\ngl_Position.y = gl_Position.y * _u._glSysParams.x;\ngl_Position.z = (gl_Position.z + gl_Position.w) * 0.5;\n",
            );
        }
        out.push_str("}\n");
        return out;
    }

    // Non-function top-level item (e.g. global private variable or UBO)
    let mut scopes = vec![FxHashSet::default()];
    let empty_samplers = FxHashMap::default();
    rewrite_token_slice(
        item,
        ctx,
        &empty_samplers,
        &mut scopes,
        false,
        &mut out,
        &mut prev_word,
    );
    out.push('\n');
    out
}

fn rewrite_token_slice(
    toks: &[Tok],
    ctx: &StageRewriteCtx<'_>,
    local_samplers: &FxHashMap<String, SamplerTypeMeta>,
    scopes: &mut Vec<FxHashSet<String>>,
    is_vs_main: bool,
    out: &mut String,
    prev_word: &mut bool,
) {
    let mut i = 0usize;
    let n = toks.len();
    let mut at_stmt_start = true;

    while i < n {
        let t = &toks[i];

        if t.is_punct("{") {
            scopes.push(FxHashSet::default());
            emit_tok(out, prev_word, "{");
            out.push('\n');
            *prev_word = false;
            at_stmt_start = true;
            i += 1;
            continue;
        }
        if t.is_punct("}") {
            if scopes.len() > 1 {
                scopes.pop();
            }
            emit_tok(out, prev_word, "}");
            out.push('\n');
            *prev_word = false;
            at_stmt_start = true;
            i += 1;
            continue;
        }
        if t.is_punct(";") {
            emit_tok(out, prev_word, ";");
            out.push('\n');
            *prev_word = false;
            at_stmt_start = true;
            i += 1;
            continue;
        }

        // Inject VS gl_Position fixup before `return;` in `main()`.
        if is_vs_main && t.is_ident("return") {
            out.push_str(
                "{ gl_Position.y = gl_Position.y * _u._glSysParams.x; gl_Position.z = (gl_Position.z + gl_Position.w) * 0.5; return; }\n",
            );
            *prev_word = false;
            i += 1;
            if i < n && toks[i].is_punct(";") {
                i += 1;
            }
            at_stmt_start = true;
            continue;
        }

        // Detect local variable declaration so locals shadow uniforms cleanly.
        if at_stmt_start {
            let mut k = i;
            while k < n && matches!(toks[k].as_str(), "const" | "flat" | "smooth") {
                k += 1;
            }
            if k + 1 < n
                && let Tok::Ident(ty_name) = &toks[k]
                && (is_builtin_glsl_type(ty_name) || ctx.struct_names.contains(ty_name))
                && let Tok::Ident(var_name) = &toks[k + 1]
                && !toks.get(k + 2).is_some_and(|nt| nt.is_punct("("))
            {
                // Record declared variable name(s) in current scope.
                if let Some(sc) = scopes.last_mut() {
                    sc.insert(var_name.clone());
                    // Scan ahead on the same statement for comma-separated declarators.
                    let mut m = k + 2;
                    let mut depth = 0i32;
                    while m < n {
                        if toks[m].is_punct("(") || toks[m].is_punct("[") || toks[m].is_punct("{") {
                            depth += 1;
                        } else if toks[m].is_punct(")")
                            || toks[m].is_punct("]")
                            || toks[m].is_punct("}")
                        {
                            depth -= 1;
                        } else if depth == 0 && toks[m].is_punct(";") {
                            break;
                        } else if depth == 0
                            && toks[m].is_punct(",")
                            && let Some(Tok::Ident(next_var)) = toks.get(m + 1)
                        {
                            sc.insert(next_var.clone());
                        }
                        m += 1;
                    }
                }
                // Emit qualifiers + type + first var name untouched, then continue normally
                for tok in &toks[i..=k + 1] {
                    emit_tok(out, prev_word, tok.as_str());
                }
                i = k + 2;
                at_stmt_start = false;
                continue;
            }
        }

        // Handle `for ( int i = ...` so loop variable shadows uniforms too.
        if t.is_ident("for")
            && i + 1 < n
            && toks[i + 1].is_punct("(")
            && let Some(close) = find_matching(toks, i + 1, "(", ")")
        {
            scopes.push(FxHashSet::default());
            emit_tok(out, prev_word, "for");
            emit_tok(out, prev_word, "(");
            rewrite_token_slice(
                &toks[i + 2..close],
                ctx,
                local_samplers,
                scopes,
                false,
                out,
                prev_word,
            );
            emit_tok(out, prev_word, ")");
            // Note: scope stays pushed through the loop body if braced, or pop right after if single stmt.
            // To avoid unbalanced pop on brace-less `for (...) stmt;`, pop immediately if next is not `{`.
            if close + 1 < n && !toks[close + 1].is_punct("{") {
                // Rewrite single statement inside this loop scope
                let mut stmt_end = close + 1;
                let mut d = 0i32;
                while stmt_end < n {
                    if toks[stmt_end].is_punct("(") || toks[stmt_end].is_punct("[") {
                        d += 1;
                    } else if toks[stmt_end].is_punct(")") || toks[stmt_end].is_punct("]") {
                        d -= 1;
                    } else if d == 0 && toks[stmt_end].is_punct(";") {
                        stmt_end += 1;
                        break;
                    }
                    stmt_end += 1;
                }
                rewrite_token_slice(
                    &toks[close + 1..stmt_end],
                    ctx,
                    local_samplers,
                    scopes,
                    is_vs_main,
                    out,
                    prev_word,
                );
                scopes.pop();
                i = stmt_end;
                at_stmt_start = true;
                continue;
            } else if close + 1 < n && toks[close + 1].is_punct("{") {
                let bclose = find_matching(toks, close + 1, "{", "}").unwrap_or(n - 1);
                emit_tok(out, prev_word, "{");
                out.push('\n');
                *prev_word = false;
                rewrite_token_slice(
                    &toks[close + 2..bclose],
                    ctx,
                    local_samplers,
                    scopes,
                    is_vs_main,
                    out,
                    prev_word,
                );
                emit_tok(out, prev_word, "}");
                out.push('\n');
                *prev_word = false;
                scopes.pop();
                i = bclose + 1;
                at_stmt_start = true;
                continue;
            }
            scopes.pop();
            i = close + 1;
            at_stmt_start = false;
            continue;
        }

        let prev_is_dot = i > 0 && toks[i - 1].is_punct(".");

        if let Tok::Ident(ident) = t
            && !prev_is_dot
        {
            // Function call handling: builtin texture functions & user functions taking samplers
            if i + 1 < n
                && toks[i + 1].is_punct("(")
                && let Some(close) = find_matching(toks, i + 1, "(", ")")
            {
                let args = split_comma_args(&toks[i + 2..close]);

                // 1. `texelFetch` / `textureSize` / `textureQueryLevels`
                if is_texelfetch_builtin(ident)
                    && let Some(first) = args.first()
                    && let Some((res_name, _)) = resolve_sampler_arg(first, local_samplers, ctx)
                {
                    emit_tok(out, prev_word, ident);
                    emit_tok(out, prev_word, "(");
                    emit_tok(out, prev_word, &format!("_t_{res_name}"));
                    for a in &args[1..] {
                        emit_tok(out, prev_word, ",");
                        rewrite_token_slice(a, ctx, local_samplers, scopes, false, out, prev_word);
                    }
                    emit_tok(out, prev_word, ")");
                    i = close + 1;
                    at_stmt_start = false;
                    continue;
                }

                // 2. `texture` / `texture2D` / `textureLod` / `textureGrad` / `textureProj` / ...
                if let Some(vk_fn) = normalize_sampled_tex_builtin(ident)
                    && let Some(first) = args.first()
                    && let Some((res_name, smeta)) = resolve_sampler_arg(first, local_samplers, ctx)
                {
                    emit_tok(out, prev_word, vk_fn);
                    emit_tok(out, prev_word, "(");
                    emit_tok(out, prev_word, smeta.ctor_name);
                    emit_tok(out, prev_word, "(");
                    emit_tok(out, prev_word, &format!("_t_{res_name}"));
                    emit_tok(out, prev_word, ",");
                    emit_tok(out, prev_word, &format!("_s_{res_name}"));
                    emit_tok(out, prev_word, ")");
                    for a in &args[1..] {
                        emit_tok(out, prev_word, ",");
                        rewrite_token_slice(a, ctx, local_samplers, scopes, false, out, prev_word);
                    }
                    emit_tok(out, prev_word, ")");
                    i = close + 1;
                    at_stmt_start = false;
                    continue;
                }

                // 3. User function taking sampler parameter(s)
                if let Some(sp) = ctx.sampler_fn_params.get(ident) {
                    let sp_set: FxHashSet<usize> = sp.iter().map(|&(idx, _)| idx).collect();
                    emit_tok(out, prev_word, ident);
                    emit_tok(out, prev_word, "(");
                    for (ai, a) in args.iter().enumerate() {
                        if ai > 0 {
                            emit_tok(out, prev_word, ",");
                        }
                        if sp_set.contains(&ai)
                            && let Some((res_name, _)) = resolve_sampler_arg(a, local_samplers, ctx)
                        {
                            emit_tok(out, prev_word, &format!("_t_{res_name}"));
                            emit_tok(out, prev_word, ",");
                            emit_tok(out, prev_word, &format!("_s_{res_name}"));
                        } else {
                            rewrite_token_slice(
                                a,
                                ctx,
                                local_samplers,
                                scopes,
                                false,
                                out,
                                prev_word,
                            );
                        }
                    }
                    emit_tok(out, prev_word, ")");
                    i = close + 1;
                    at_stmt_start = false;
                    continue;
                }

                // 4. OpenGL bottom-up vs WebGPU top-down Y-derivative sign correction
                // (`flatShading` `cross(dFdx, dFdy)` and tangent-space `normalMap`).
                if !ctx.is_vertex
                    && matches!(ident.as_str(), "dFdy" | "dFdyFine" | "dFdyCoarse")
                    && args.len() == 1
                {
                    emit_tok(out, prev_word, "(");
                    emit_tok(out, prev_word, "-_u._glSysParams.x");
                    emit_tok(out, prev_word, "*");
                    emit_tok(out, prev_word, ident);
                    emit_tok(out, prev_word, "(");
                    rewrite_token_slice(
                        args[0],
                        ctx,
                        local_samplers,
                        scopes,
                        false,
                        out,
                        prev_word,
                    );
                    emit_tok(out, prev_word, ")");
                    emit_tok(out, prev_word, ")");
                    i = close + 1;
                    at_stmt_start = false;
                    continue;
                }
            }

            // Builtin identifier rewrites
            match ident.as_str() {
                "gl_VertexID" => {
                    emit_tok(out, prev_word, "int(gl_VertexIndex)");
                    i += 1;
                    at_stmt_start = false;
                    continue;
                }
                "gl_InstanceID" => {
                    emit_tok(out, prev_word, "int(gl_InstanceIndex)");
                    i += 1;
                    at_stmt_start = false;
                    continue;
                }
                "gl_FragColor" if ctx.synth_frag_color => {
                    emit_tok(out, prev_word, "_gl_FragColor");
                    i += 1;
                    at_stmt_start = false;
                    continue;
                }
                "gl_FrontFacing" if !ctx.is_vertex => {
                    emit_tok(
                        out,
                        prev_word,
                        "(_u._glSysParams.x < 0.0 ? !gl_FrontFacing : gl_FrontFacing)",
                    );
                    i += 1;
                    at_stmt_start = false;
                    continue;
                }
                "gl_FragCoord" if !ctx.is_vertex => {
                    emit_tok(
                        out,
                        prev_word,
                        "vec4(gl_FragCoord.x, _u._glSysParams.x > 0.0 ? (_u._glSysParams.y - gl_FragCoord.y) : gl_FragCoord.y, gl_FragCoord.z, gl_FragCoord.w)",
                    );
                    i += 1;
                    at_stmt_start = false;
                    continue;
                }
                _ => {}
            }

            // Matrix vertex attribute reconstruction (`instanceMatrix` -> `mat4(_m_..., ...)`)
            if ctx.is_vertex
                && !is_shadowed(scopes, ident)
                && let Some(mty) = ctx.matrix_attribs.get(ident)
            {
                let cols = attrib_location_size(mty);
                let mut expr = format!("{mty}(");
                for c in 0..cols {
                    if c > 0 {
                        expr.push_str(", ");
                    }
                    expr.push_str(&format!("_m_{ident}_{c}"));
                }
                expr.push(')');
                emit_tok(out, prev_word, &expr);
                i += 1;
                at_stmt_start = false;
                continue;
            }

            // Expanded array varying element access (`vDirectionalShadowCoord[0]` -> `_v_vDirectionalShadowCoord_0`)
            if !is_shadowed(scopes, ident)
                && ctx.array_varyings.contains_key(ident)
                && i + 1 < n
                && toks[i + 1].is_punct("[")
                && let Some(close) = find_matching(toks, i + 1, "[", "]")
                && let Some(arr_idx) = eval_const_int(&toks[i + 2..close], &FxHashMap::default())
            {
                emit_tok(out, prev_word, &format!("_v_{ident}_{arr_idx}"));
                i = close + 1;
                at_stmt_start = false;
                continue;
            }

            // Data uniform reference rewrite (`foo` -> `_u.foo`, or bool `(_u.foo != 0u)`)
            if !is_shadowed(scopes, ident)
                && let Some(bool_kind) = ctx.data_uniforms.get(ident)
            {
                match *bool_kind {
                    Some("uint") => emit_tok(out, prev_word, &format!("(_u.{ident} != 0u)")),
                    Some("uvec2") => {
                        emit_tok(out, prev_word, &format!("notEqual(_u.{ident}, uvec2(0u))"))
                    }
                    Some("uvec3") => {
                        emit_tok(out, prev_word, &format!("notEqual(_u.{ident}, uvec3(0u))"))
                    }
                    Some("uvec4") => {
                        emit_tok(out, prev_word, &format!("notEqual(_u.{ident}, uvec4(0u))"))
                    }
                    _ => emit_tok(out, prev_word, &format!("_u.{ident}")),
                }
                i += 1;
                at_stmt_start = false;
                continue;
            }
        }

        emit_tok(out, prev_word, t.as_str());
        if !matches!(t.as_str(), "else" | "do") {
            at_stmt_start = false;
        }
        i += 1;
    }
}

// ---------------------------------------------------------------------------
// Whole-Program Rewrite + Naga Compilation + Reflection
// ---------------------------------------------------------------------------

pub(crate) struct CompiledGlslProgram {
    #[allow(dead_code)]
    pub vs_glsl460: String,
    #[allow(dead_code)]
    pub fs_glsl460: String,
    pub vs_module: naga::Module,
    pub fs_module: naga::Module,
    pub reflection: ProgramReflection,
}

fn format_toks(toks: &[Tok]) -> String {
    let mut s = String::new();
    let mut prev_word = false;
    for t in toks {
        emit_tok(&mut s, &mut prev_word, t.as_str());
    }
    s
}

fn glsl_zero_literal(ty: &str) -> String {
    match ty {
        "float" => "0.0".to_string(),
        "int" => "0".to_string(),
        "uint" => "0u".to_string(),
        "bool" => "false".to_string(),
        "ivec2" | "ivec3" | "ivec4" => format!("{ty}(0)"),
        "uvec2" | "uvec3" | "uvec4" => format!("{ty}(0u)"),
        _ => format!("{ty}(0.0)"),
    }
}

/// Rewrite WebGL1/WebGL2 GLSL vertex & fragment sources to Vulkan GLSL 460,
/// compile both via `naga::front::glsl::Frontend`, and build exact reflection.
pub(crate) fn compile_webgl_program(
    vs_src: &str,
    fs_src: &str,
    bound_attribs: &FxHashMap<String, u32>,
) -> Result<CompiledGlslProgram, String> {
    let mut vs = parse_stage(vs_src, true);
    let fs = parse_stage(fs_src, false);

    // WebGL allows a fragment shader to declare a `varying` that the vertex shader
    // omits (e.g. Three.js `MeshBasicMaterial` declares `varying vec3 vNormal;` only
    // in FS). WebGPU requires every FS input location to be exported by the VS.
    let mut vs_synth_inits: Vec<String> = Vec::new();
    let vs_varying_names: FxHashSet<String> = vs.varyings.iter().map(|v| v.name.clone()).collect();
    for fv in &fs.varyings {
        if !vs_varying_names.contains(&fv.name) {
            vs.varyings.push(fv.clone());
            let z = glsl_zero_literal(&fv.glsl_type);
            if let Some(len) = fv.array_len {
                for k in 0..len {
                    vs_synth_inits.push(format!("_v_{}_{k} = {z};", fv.name));
                }
            } else {
                vs_synth_inits.push(format!("{} = {z};", fv.name));
            }
        }
    }

    // 1. Assign vertex attribute locations (honoring explicit layout + bindAttribLocation)
    let mut used_attr_locs: FxHashSet<u32> = FxHashSet::default();
    let mut assigned_attribs: Vec<(AttribDecl, u32)> = Vec::with_capacity(vs.attribs.len());
    let mut pending_attribs: Vec<AttribDecl> = Vec::new();
    for a in &vs.attribs {
        let loc_opt = a
            .explicit_loc
            .or_else(|| bound_attribs.get(&a.name).copied());
        if let Some(loc) = loc_opt {
            let span = attrib_location_size(&a.glsl_type);
            for k in 0..span {
                used_attr_locs.insert(loc + k);
            }
            assigned_attribs.push((a.clone(), loc));
        } else {
            pending_attribs.push(a.clone());
        }
    }
    for a in pending_attribs {
        let span = attrib_location_size(&a.glsl_type);
        let mut loc = 0u32;
        while (0..span).any(|k| used_attr_locs.contains(&(loc + k))) {
            loc += 1;
        }
        for k in 0..span {
            used_attr_locs.insert(loc + k);
        }
        assigned_attribs.push((a, loc));
    }

    // 2. Match VS out varyings ↔ FS in varyings by name
    let mut varying_locs: FxHashMap<String, u32> = FxHashMap::default();
    let mut next_varying_loc = 0u32;
    let assign_varying =
        |v: &VaryingDecl, map: &mut FxHashMap<String, u32>, next: &mut u32| -> u32 {
            if let Some(&loc) = map.get(&v.name) {
                return loc;
            }
            let loc = v.explicit_loc.unwrap_or(*next);
            let base_span = attrib_location_size(&v.glsl_type);
            let count = v.array_len.unwrap_or(1) as u32;
            let span = base_span * count.max(1);
            *next = (*next).max(loc + span);
            map.insert(v.name.clone(), loc);
            loc
        };
    for v in &vs.varyings {
        assign_varying(v, &mut varying_locs, &mut next_varying_loc);
    }
    for v in &fs.varyings {
        assign_varying(v, &mut varying_locs, &mut next_varying_loc);
    }

    // 3. Assign shared Set 1 sampler bindings across VS + FS
    let mut samplers: Vec<SamplerBindingSpec> = Vec::new();
    // Map uniform sampler name -> list of indices into `samplers`
    let mut sampler_uniform_slots: FxHashMap<String, (Vec<usize>, u32, Option<usize>)> =
        FxHashMap::default();
    let mut sampler_slot_by_elem_name: FxHashMap<String, usize> = FxHashMap::default();
    let mut next_set1_binding = 0u32;

    let mut register_stage_samplers =
        |stage_samplers: &[SamplerUniformDecl], stage: wgpu::ShaderStages| {
            for sd in stage_samplers {
                let count = sd.array_len.unwrap_or(1).max(1);
                let mut indices = Vec::with_capacity(count);
                for elem_i in 0..count {
                    let elem_name = if sd.array_len.is_some() {
                        format!("{}_{elem_i}", sd.name)
                    } else {
                        sd.name.clone()
                    };
                    if let Some(&existing_idx) = sampler_slot_by_elem_name.get(&elem_name) {
                        samplers[existing_idx].stages |= stage;
                        if sd.needs_sampler && samplers[existing_idx].samp_binding.is_none() {
                            samplers[existing_idx].samp_binding = Some(next_set1_binding);
                            next_set1_binding += 1;
                        }
                        indices.push(existing_idx);
                    } else {
                        let tex_binding = next_set1_binding;
                        next_set1_binding += 1;
                        let samp_binding = if sd.needs_sampler {
                            let sb = next_set1_binding;
                            next_set1_binding += 1;
                            Some(sb)
                        } else {
                            None
                        };
                        let idx = samplers.len();
                        samplers.push(SamplerBindingSpec {
                            name: elem_name.clone(),
                            tex_binding,
                            samp_binding,
                            dim: sd.meta.dim,
                            scalar: sd.meta.scalar,
                            shadow: sd.meta.shadow,
                            stages: stage,
                        });
                        sampler_slot_by_elem_name.insert(elem_name, idx);
                        indices.push(idx);
                    }
                }
                sampler_uniform_slots.entry(sd.name.clone()).or_insert((
                    indices,
                    sd.meta.gl_type,
                    sd.array_len,
                ));
            }
        };
    register_stage_samplers(&vs.sampler_uniforms, wgpu::ShaderStages::VERTEX);
    register_stage_samplers(&fs.sampler_uniforms, wgpu::ShaderStages::FRAGMENT);

    // 4. Emit Vulkan GLSL 460 for VS and FS
    let emit_stage_glsl = |stage: &StageParsed,
                           ubo_binding: u32,
                           assigned_attribs: Option<&[(AttribDecl, u32)]>,
                           samplers: &[SamplerBindingSpec],
                           sampler_slot_by_elem_name: &FxHashMap<String, usize>|
     -> String {
        let mut glsl = String::with_capacity(4096);
        glsl.push_str("#version 460 core\n");

        // Polyfill GLSL ES 3.00 `modf` (not built into naga::front::glsl).
        let uses_modf = stage
            .body_items
            .iter()
            .any(|it| it.iter().any(|t| t.is_ident("modf")));
        if uses_modf {
            glsl.push_str(
                "float modf(float _x, out float _i) { _i = trunc(_x); return _x - _i; }\n\
                 vec2 modf(vec2 _x, out vec2 _i) { _i = trunc(_x); return _x - _i; }\n\
                 vec3 modf(vec3 _x, out vec3 _i) { _i = trunc(_x); return _x - _i; }\n\
                 vec4 modf(vec4 _x, out vec4 _i) { _i = trunc(_x); return _x - _i; }\n",
            );
        }

        // Constants & structs first so `_GlUniforms` can reference them.
        for cs in &stage.consts_and_structs {
            glsl.push_str(&format_toks(cs));
            glsl.push('\n');
        }

        // Default-block uniform buffer (always present at set=0, binding=0/1).
        let block_name = if stage.is_vertex {
            "_GlVsUniforms"
        } else {
            "_GlFsUniforms"
        };
        glsl.push_str(&format!(
            "layout(set = 0, binding = {ubo_binding}, std140) uniform {block_name} {{\n"
        ));
        glsl.push_str("    vec4 _glSysParams;\n");
        for u in &stage.data_uniforms {
            let ty = u.bool_kind.unwrap_or(u.glsl_type.as_str());
            if let Some(len) = u.array_len {
                glsl.push_str(&format!("    {ty} {}[{len}];\n", u.name));
            } else {
                glsl.push_str(&format!("    {ty} {};\n", u.name));
            }
        }
        glsl.push_str("} _u;\n");

        // Set 1 textures & samplers used in this stage.
        for sd in &stage.sampler_uniforms {
            let count = sd.array_len.unwrap_or(1).max(1);
            for elem_i in 0..count {
                let elem_name = if sd.array_len.is_some() {
                    format!("{}_{elem_i}", sd.name)
                } else {
                    sd.name.clone()
                };
                if let Some(&sidx) = sampler_slot_by_elem_name.get(&elem_name) {
                    let spec = &samplers[sidx];
                    glsl.push_str(&format!(
                        "layout(set = 1, binding = {}) uniform {} _t_{};\n",
                        spec.tex_binding, sd.meta.tex_type, elem_name
                    ));
                    if let Some(sb) = spec.samp_binding {
                        glsl.push_str(&format!(
                            "layout(set = 1, binding = {sb}) uniform {} _s_{};\n",
                            sd.meta.samp_type, elem_name
                        ));
                    }
                }
            }
        }

        // Vertex inputs (expand matrix attributes like `mat4 instanceMatrix` into column `vecN`s
        // because WebGPU/wgpu entry-point vertex inputs must be scalars or vectors).
        let mut matrix_attribs: FxHashMap<String, String> = FxHashMap::default();
        if let Some(attrs) = assigned_attribs {
            for (a, loc) in attrs {
                let cols = attrib_location_size(&a.glsl_type);
                if cols > 1 {
                    let col_ty = match a.glsl_type.as_str() {
                        "mat2" | "mat3x2" | "mat4x2" => "vec2",
                        "mat3" | "mat2x3" | "mat4x3" => "vec3",
                        _ => "vec4",
                    };
                    for c in 0..cols {
                        glsl.push_str(&format!(
                            "layout(location = {}) in {col_ty} _m_{}_{c};\n",
                            loc + c,
                            a.name
                        ));
                    }
                    matrix_attribs.insert(a.name.clone(), a.glsl_type.clone());
                } else {
                    glsl.push_str(&format!(
                        "layout(location = {loc}) in {} {};\n",
                        a.glsl_type, a.name
                    ));
                }
            }
        }

        // Varyings (VS out / FS in); expand array varyings into individual locations for WebGPU compat.
        let dir = if stage.is_vertex { "out" } else { "in" };
        let mut array_varyings: FxHashMap<String, usize> = FxHashMap::default();
        for v in &stage.varyings {
            let loc = varying_locs[&v.name];
            let mut quals = v.interp_quals.join(" ");
            if is_integer_glsl_type(&v.glsl_type) && !v.interp_quals.iter().any(|q| q == "flat") {
                if !quals.is_empty() {
                    quals.push(' ');
                }
                quals.push_str("flat");
            }
            let qsp = if quals.is_empty() { "" } else { " " };
            if let Some(len) = v.array_len {
                for k in 0..len {
                    glsl.push_str(&format!(
                        "layout(location = {}) {quals}{qsp}{dir} {} _v_{}_{k};\n",
                        loc + k as u32,
                        v.glsl_type,
                        v.name
                    ));
                }
                array_varyings.insert(v.name.clone(), len);
            } else {
                glsl.push_str(&format!(
                    "layout(location = {loc}) {quals}{qsp}{dir} {} {};\n",
                    v.glsl_type, v.name
                ));
            }
        }

        // Fragment outputs
        let synth_frag_color = !stage.is_vertex && stage.frag_outs.is_empty();
        if !stage.is_vertex {
            if synth_frag_color {
                glsl.push_str("layout(location = 0) out vec4 _gl_FragColor;\n");
            } else {
                for (oi, fo) in stage.frag_outs.iter().enumerate() {
                    let loc = fo.explicit_loc.unwrap_or(oi as u32);
                    glsl.push_str(&format!(
                        "layout(location = {loc}) out {} {};\n",
                        fo.glsl_type, fo.name
                    ));
                }
            }
        }

        // Rewrite function bodies & globals
        let data_u_map: FxHashMap<String, Option<&'static str>> = stage
            .data_uniforms
            .iter()
            .map(|u| (u.name.clone(), u.bool_kind))
            .collect();
        let samp_u_map: FxHashMap<String, (SamplerTypeMeta, Option<usize>)> = stage
            .sampler_uniforms
            .iter()
            .map(|s| (s.name.clone(), (s.meta, s.array_len)))
            .collect();
        let rctx = StageRewriteCtx {
            is_vertex: stage.is_vertex,
            struct_names: &stage.struct_names,
            data_uniforms: &data_u_map,
            sampler_uniforms: &samp_u_map,
            sampler_fn_params: &stage.sampler_fn_params,
            matrix_attribs: &matrix_attribs,
            array_varyings: &array_varyings,
            synth_frag_color,
            vs_synth_inits: if stage.is_vertex {
                &vs_synth_inits
            } else {
                &[]
            },
        };
        for item in &stage.body_items {
            glsl.push_str(&rewrite_body_item(item, &rctx));
        }

        glsl
    };

    let vs_glsl460 = emit_stage_glsl(
        &vs,
        0,
        Some(&assigned_attribs),
        &samplers,
        &sampler_slot_by_elem_name,
    );
    let fs_glsl460 = emit_stage_glsl(&fs, 1, None, &samplers, &sampler_slot_by_elem_name);

    // 5. Compile both stages with `naga::front::glsl::Frontend`
    let mut frontend = naga::front::glsl::Frontend::default();
    let vs_module = frontend
        .parse(
            &naga::front::glsl::Options::from(naga::ShaderStage::Vertex),
            &vs_glsl460,
        )
        .map_err(|e| format!("VS GLSL parse error: {e:?}"))?;
    let fs_module = frontend
        .parse(
            &naga::front::glsl::Options::from(naga::ShaderStage::Fragment),
            &fs_glsl460,
        )
        .map_err(|e| format!("FS GLSL parse error: {e:?}"))?;

    // 6. Extract exact std140 UBO layouts from compiled naga modules
    let vs_bools: FxHashSet<String> = vs
        .data_uniforms
        .iter()
        .filter(|u| u.bool_kind.is_some())
        .map(|u| u.name.clone())
        .collect();
    let fs_bools: FxHashSet<String> = fs
        .data_uniforms
        .iter()
        .filter(|u| u.bool_kind.is_some())
        .map(|u| u.name.clone())
        .collect();

    let (vs_ubo_size, vs_leaves) = reflect_stage_ubo(&vs_module, &vs_bools);
    let (fs_ubo_size, fs_leaves) = reflect_stage_ubo(&fs_module, &fs_bools);

    // 7. Merge VS & FS uniform reflection into WebGL active uniforms + lookup slots
    let mut active_uniforms: Vec<WebGlActiveInfo> = Vec::new();
    let mut uniform_slots: Vec<UniformTarget> = Vec::new();
    let mut uniform_lookup: FxHashMap<String, u32> = FxHashMap::default();
    let mut merged_ubo: FxHashMap<String, (Option<ReflectedUboLeaf>, Option<ReflectedUboLeaf>)> =
        FxHashMap::default();
    let mut merged_order: Vec<String> = Vec::new();

    for leaf in vs_leaves {
        let key = leaf.active_name.clone();
        if !merged_ubo.contains_key(&key) {
            merged_order.push(key.clone());
        }
        merged_ubo.entry(key).or_default().0 = Some(leaf);
    }
    for leaf in fs_leaves {
        let key = leaf.active_name.clone();
        if !merged_ubo.contains_key(&key) {
            merged_order.push(key.clone());
        }
        merged_ubo.entry(key).or_default().1 = Some(leaf);
    }

    for active_name in merged_order {
        let (vs_l, fs_l) = merged_ubo.remove(&active_name).unwrap();
        let primary = vs_l.as_ref().or(fs_l.as_ref()).unwrap();
        active_uniforms.push(WebGlActiveInfo {
            name: active_name.clone(),
            size: primary.array_len as i32,
            gl_type: primary.gl_type,
        });

        // Register each lookup alias (whole uniform, `[0]`, and individual array elements `[k]`)
        let alias_count = primary.aliases.len();
        for ai in 0..alias_count {
            let alias_name = primary.aliases[ai].0.clone();
            let remaining = primary.aliases[ai].2;
            let vs_off = vs_l.as_ref().and_then(|l| l.aliases.get(ai)).map(|a| a.1);
            let fs_off = fs_l.as_ref().and_then(|l| l.aliases.get(ai)).map(|a| a.1);
            let slot_id = uniform_slots.len() as u32;
            uniform_slots.push(UniformTarget::Ubo {
                vs_offset: vs_off,
                fs_offset: fs_off,
                gl_type: primary.gl_type,
                array_len: remaining,
                array_stride: primary.array_stride,
                matrix_stride: primary.matrix_stride,
                is_bool: primary.is_bool,
            });
            uniform_lookup.insert(alias_name, slot_id);
        }
    }

    // Add sampler uniforms to active_uniforms & uniform_lookup
    for (uname, (indices, gl_type, arr_len)) in sampler_uniform_slots {
        let active_name = if arr_len.is_some() {
            format!("{uname}[0]")
        } else {
            uname.clone()
        };
        active_uniforms.push(WebGlActiveInfo {
            name: active_name.clone(),
            size: indices.len() as i32,
            gl_type,
        });
        let base_slot = uniform_slots.len() as u32;
        uniform_slots.push(UniformTarget::Sampler {
            sampler_indices: indices.clone(),
            gl_type,
        });
        uniform_lookup.insert(uname.clone(), base_slot);
        if arr_len.is_some() {
            uniform_lookup.insert(active_name, base_slot);
            for (k, &sidx) in indices.iter().enumerate() {
                if k == 0 {
                    continue;
                }
                let elem_slot = uniform_slots.len() as u32;
                uniform_slots.push(UniformTarget::Sampler {
                    sampler_indices: vec![sidx],
                    gl_type,
                });
                uniform_lookup.insert(format!("{uname}[{k}]"), elem_slot);
            }
        }
    }

    // 8. Build vertex attribute reflection
    let mut active_attribs = Vec::with_capacity(assigned_attribs.len());
    let mut attrib_locations = FxHashMap::default();
    let mut attrib_slots = Vec::with_capacity(assigned_attribs.len());
    for (a, loc) in assigned_attribs {
        let (scalar, comps) = attrib_scalar_and_comps(&a.glsl_type);
        let loc_size = attrib_location_size(&a.glsl_type) as u8;
        active_attribs.push(WebGlActiveInfo {
            name: a.name.clone(),
            size: 1,
            gl_type: gl_type_from_glsl(&a.glsl_type),
        });
        attrib_locations.insert(a.name, loc as i32);
        for k in 0..u32::from(loc_size) {
            attrib_slots.push(AttribSlotInfo {
                location: loc + k,
                scalar,
                components: comps,
                location_size: loc_size,
            });
        }
    }

    Ok(CompiledGlslProgram {
        vs_glsl460,
        fs_glsl460,
        vs_module,
        fs_module,
        reflection: ProgramReflection {
            active_attribs,
            attrib_locations,
            attrib_slots,
            active_uniforms,
            uniform_slots,
            uniform_lookup,
            samplers,
            vs_ubo_size,
            fs_ubo_size,
        },
    })
}
