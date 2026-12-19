//! Classic Worker & `importScripts` top-level declaration scanner (`var`,
//! `function`, `let`, `const`, `class`) so classic worker scripts evaluated
//! under `with (__diting_wscope)` bind top-level declarations onto the
//! worker's own `WorkerGlobalScope` target instead of leaking onto `Window`.

use super::worker_module_d1m::{
    extract_var_declarator_names, find_stmt_terminator, match_kw, parse_ident,
    skip_ws_and_comments, JsScanState,
};

fn is_classic_reserved_or_param(id: &str) -> bool {
    matches!(
        id,
        "__diting_wscope"
            | "self"
            | "globalThis"
            | "window"
            | "document"
            | "navigator"
            | "location"
            | "importScripts"
            | "arguments"
            | "eval"
            | "this"
            | "undefined"
            | "var"
            | "let"
            | "const"
            | "function"
            | "class"
            | "return"
            | "throw"
            | "if"
            | "else"
            | "for"
            | "while"
            | "do"
            | "switch"
            | "case"
            | "default"
            | "break"
            | "continue"
            | "try"
            | "catch"
            | "finally"
            | "new"
            | "delete"
            | "typeof"
            | "void"
            | "in"
            | "of"
            | "instanceof"
            | "with"
            | "debugger"
            | "yield"
            | "await"
            | "null"
            | "true"
            | "false"
    )
}

fn push_unique_decl(out: &mut Vec<String>, name: String) {
    if !name.is_empty() && !is_classic_reserved_or_param(&name) && !out.contains(&name) {
        out.push(name);
    }
}

/// Scans a classic Worker / `importScripts` script for top-level declarations:
/// returns `(var_names_at_fn_depth_0, top_fn_names, top_lex_names)`.
pub(super) fn scan_classic_script_decls(src: &str) -> (Vec<String>, Vec<String>, Vec<String>) {
    let bytes = src.as_bytes();
    let mut var_names = Vec::new();
    let mut fn_names = Vec::new();
    let mut lex_names = Vec::new();
    let mut st = JsScanState::new();
    let mut fn_braces: Vec<i32> = Vec::new();
    let mut pending_fn_brace: Option<i32> = None;

    while st.i < bytes.len() {
        if st.step_trivia_or_literal(src, None) {
            continue;
        }
        let b = bytes[st.i];
        if b == b';' {
            if pending_fn_brace == Some(st.paren_depth) {
                pending_fn_brace = None;
            }
            st.set_token(st.i + 1, b';', st.at_stmt_start || st.at_top_level());
            continue;
        }
        if st.i + 1 < bytes.len() && b == b'=' && bytes[st.i + 1] == b'>' {
            let ws = skip_ws_and_comments(bytes, st.i + 2);
            if ws < bytes.len() && bytes[ws] == b'{' {
                pending_fn_brace = Some(st.paren_depth);
            }
            st.set_token(st.i + 2, b'>', false);
            continue;
        }
        if b == b'{' {
            if pending_fn_brace == Some(st.paren_depth) {
                fn_braces.push(st.brace_depth + 1);
                pending_fn_brace = None;
            }
            st.brace_depth += 1;
            st.set_token(st.i + 1, b'{', true);
            continue;
        }
        if b == b'}' {
            if fn_braces.last().copied() == Some(st.brace_depth) {
                fn_braces.pop();
            }
            st.step_close_brace(None);
            continue;
        }

        if fn_braces.is_empty() {
            if let Some(after_var) = match_kw(bytes, st.i, b"var") {
                let stmt_end = find_stmt_terminator(src, after_var);
                let mut slice = &src[after_var..stmt_end];
                if st.paren_depth > 0 {
                    if let Some(rp) = slice.find(')') {
                        slice = &slice[..rp];
                    }
                    for sep in [" in ", " of "] {
                        if let Some(sp) = slice.find(sep) {
                            slice = &slice[..sp];
                        }
                    }
                }
                for nm in extract_var_declarator_names(slice) {
                    push_unique_decl(&mut var_names, nm);
                }
            }
        }

        if st.at_stmt_start && st.at_top_level() {
            let mut fn_kw_pos = st.i;
            if let Some(after_async) = match_kw(bytes, st.i, b"async") {
                let ws = skip_ws_and_comments(bytes, after_async);
                if match_kw(bytes, ws, b"function").is_some() {
                    fn_kw_pos = ws;
                }
            }
            if let Some(after_fn) = match_kw(bytes, fn_kw_pos, b"function") {
                pending_fn_brace = Some(st.paren_depth);
                let mut name_pos = skip_ws_and_comments(bytes, after_fn);
                if name_pos < bytes.len() && bytes[name_pos] == b'*' {
                    name_pos = skip_ws_and_comments(bytes, name_pos + 1);
                }
                if let Some((id, after_id)) = parse_ident(src, name_pos) {
                    push_unique_decl(&mut fn_names, id.to_string());
                    st.set_token(after_id, b'a', false);
                    continue;
                }
            }
            if let Some(after_cls) = match_kw(bytes, st.i, b"class") {
                let name_pos = skip_ws_and_comments(bytes, after_cls);
                if let Some((id, after_id)) = parse_ident(src, name_pos) {
                    push_unique_decl(&mut lex_names, id.to_string());
                    st.set_token(after_id, b'a', false);
                    continue;
                }
            }
            for kw in [b"let".as_slice(), b"const".as_slice()] {
                if let Some(after_kw) = match_kw(bytes, st.i, kw) {
                    let stmt_end = find_stmt_terminator(src, after_kw);
                    for nm in extract_var_declarator_names(&src[after_kw..stmt_end]) {
                        push_unique_decl(&mut lex_names, nm);
                    }
                    break;
                }
            }
        }

        if let Some(after_fn) = match_kw(bytes, st.i, b"function") {
            pending_fn_brace = Some(st.paren_depth);
            st.set_token(after_fn, b'a', false);
            st.prev_ident.push_str("function");
            continue;
        }

        st.step_ident_or_char(src, None);
    }

    (var_names, fn_names, lex_names)
}

// ============================================================================
// Classic Worker execution, prototype accessors, timers & error reporting
// ============================================================================

use super::blob_form_d1e::{call_global, get_prop, set_prop, v8_str};
use super::finalize_window::make_native_fn;
use super::worker_d1m::{call_method, mk_step_fn, swap_win_slot_self, unpack_step_data};
use super::worker_scope_d1m::{is_main_only, mask_main_thread_globals};
use v8::Local;

pub(super) enum ClassicEvalResult<'s> {
    Ok,
    ParseError(Option<Local<'s, v8::Value>>),
    RuntimeError(Option<Local<'s, v8::Value>>),
}

const WNAV_PROPS: &[&str] = &[
    "appCodeName",
    "appName",
    "appVersion",
    "platform",
    "product",
    "userAgent",
    "onLine",
    "hardwareConcurrency",
    "language",
    "languages",
    "deviceMemory",
    "userAgentData",
    "webdriver",
    "storage",
    "locks",
    "permissions",
    "connection",
];

const WLOC_PROPS: &[&str] = &[
    "href", "origin", "protocol", "host", "hostname", "port", "pathname", "search", "hash",
];

use super::v8_util::{
    as_arr, as_fn, as_obj, idx_i32, idx_obj, priv_key, prop_bool, prop_fn, prop_obj, prop_str,
    webidl_cb,
};

pub(super) fn stamp_worker_priv_state(
    scope: &mut v8::PinScope<'_, '_>,
    inst: Local<'_, v8::Object>,
    tag: &str,
    bag: Local<'_, v8::Object>,
) {
    let pk = priv_key(scope, tag);
    let _ = inst.set_private(scope, pk, bag.into());
}

pub(super) fn install_worker_nav_loc_protos(
    scope: &mut v8::PinScope<'_, '_>,
    wnav_proto: Local<'_, v8::Object>,
    wloc_proto: Local<'_, v8::Object>,
) {
    let undef_v: Local<v8::Value> = v8::undefined(scope).into();
    for (idx, &prop) in WNAV_PROPS.iter().enumerate() {
        let dv = v8::Integer::new(scope, idx as i32);
        let gname = format!("get {prop}");
        if let Some(gf) = make_native_fn(scope, cb_worker_proto_get, &gname, 0, Some(dv.into())) {
            let mut desc = v8::PropertyDescriptor::new_from_get_set(gf.into(), undef_v);
            desc.set_enumerable(true);
            desc.set_configurable(true);
            let k = v8_str(scope, prop);
            let _ = wnav_proto.define_property(scope, k.into(), &desc);
        }
    }
    for (idx, &prop) in WLOC_PROPS.iter().enumerate() {
        let dv = v8::Integer::new(scope, 20 + idx as i32);
        let gname = format!("get {prop}");
        if let Some(gf) = make_native_fn(scope, cb_worker_proto_get, &gname, 0, Some(dv.into())) {
            let mut desc = v8::PropertyDescriptor::new_from_get_set(gf.into(), undef_v);
            desc.set_enumerable(true);
            desc.set_configurable(true);
            let k = v8_str(scope, prop);
            let _ = wloc_proto.define_property(scope, k.into(), &desc);
        }
    }
    let d_ts = v8::Integer::new(scope, 40);
    if let Some(tf) = make_native_fn(scope, cb_worker_proto_get, "toString", 0, Some(d_ts.into())) {
        let mut desc = v8::PropertyDescriptor::new_from_value_writable(tf.into(), true);
        desc.set_enumerable(true);
        desc.set_configurable(true);
        let k = v8_str(scope, "toString");
        let _ = wloc_proto.define_property(scope, k.into(), &desc);
    }
}

pub(super) fn define_readonly_self<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    wself_raw: Local<'_, v8::Object>,
    wself: Local<'s, v8::Object>,
) {
    let undef_v: Local<v8::Value> = v8::undefined(scope).into();
    if let Some(gf) = make_native_fn(
        scope,
        cb_worker_proto_get,
        "get self",
        0,
        Some(wself.into()),
    ) {
        let mut desc = v8::PropertyDescriptor::new_from_get_set(gf.into(), undef_v);
        desc.set_enumerable(true);
        desc.set_configurable(true);
        let k = v8_str(scope, "self");
        let _ = wself_raw.define_property(scope, k.into(), &desc);
    }
}

webidl_cb!(pub(super) fn cb_worker_proto_get(scope, args, mut rv) {
    let data = args.data();
    if data.is_object() && !data.is_number() {
        rv.set(data);
        return;
    }
    let op = data.int32_value(scope).unwrap_or(-1);
    let this = args.this();
    if (0..20).contains(&op) {
        let pk = priv_key(scope, "diting#wnav");
        let Some(bag) = this.get_private(scope, pk).and_then(as_obj) else {
            super::convert::illegal_invocation(scope);
            return;
        };
        if let Some(&prop) = WNAV_PROPS.get(op as usize) {
            if prop == "language" || prop == "languages" {
                let global = scope.get_current_context().global(scope);
                let live_raw = crate::webidl::v8_util::priv_get(scope, global, b"diting#g:locale")
                    .filter(|v| v.is_string())
                    .or_else(|| {
                        crate::webidl::v8_util::priv_get(scope, global, b"diting#g:lang")
                            .filter(|v| v.is_string())
                    })
                    .map(|v| v.to_rust_string_lossy(scope))
                    .filter(|s| !s.trim().is_empty());
                if let Some(raw) = live_raw {
                    let mut tags: Vec<String> = raw
                        .split(',')
                        .filter_map(|seg| seg.split(';').next())
                        .map(|t| t.trim().replace('_', "-"))
                        .filter(|t| !t.is_empty())
                        .collect();
                    if !tags.is_empty() {
                        if tags.len() == 1 {
                            if let Some((base, _)) = tags[0].split_once('-') {
                                if !base.is_empty() {
                                    tags.push(base.to_string());
                                }
                            }
                        }
                        if prop == "language" {
                            rv.set(v8_str(scope, &tags[0]).into());
                        } else {
                            let els: Vec<Local<v8::Value>> =
                                tags.iter().map(|t| v8_str(scope, t).into()).collect();
                            let arr = v8::Array::new_with_elements(scope, &els);
                            if let Some(oc) = prop_obj(scope, global, "Object") {
                                let _ = call_method(scope, oc, "freeze", &[arr.into()]);
                            }
                            rv.set(arr.into());
                        }
                        return;
                    }
                }
            }
            if let Some(v) = get_prop(scope, bag, prop) {
                rv.set(v);
            }
        }
        return;
    }
    if (20..=40).contains(&op) {
        let pk = priv_key(scope, "diting#wloc");
        let Some(bag) = this.get_private(scope, pk).and_then(as_obj) else {
            super::convert::illegal_invocation(scope);
            return;
        };
        let prop = if op == 40 {
            "href"
        } else {
            WLOC_PROPS
                .get((op - 20) as usize)
                .copied()
                .unwrap_or("href")
        };
        if let Some(v) = get_prop(scope, bag, prop) {
            rv.set(v);
        }
        return;
    }
    if op == 41 {
        let pk = priv_key(scope, "diting#wgs_crypto");
        let Some(c) = this.get_private(scope, pk).filter(|v| !v.is_undefined()) else {
            super::convert::illegal_invocation(scope);
            return;
        };
        rv.set(c);
        return;
    }
    if op == 42 {
        let pk = priv_key(scope, "diting#wgs_performance");
        let Some(p) = this.get_private(scope, pk).filter(|v| !v.is_undefined()) else {
            super::convert::illegal_invocation(scope);
            return;
        };
        rv.set(p);
        return;
    }
    if op == 43 {
        let pk = priv_key(scope, "diting#wgs_performance");
        if this.get_private(scope, pk).is_none_or(|v| v.is_undefined()) {
            super::convert::illegal_invocation(scope);
            return;
        }
        let k = v8_str(scope, "performance");
        let mut desc = v8::PropertyDescriptor::new_from_value_writable(args.get(0), true);
        desc.set_enumerable(true);
        desc.set_configurable(true);
        let _ = this.define_property(scope, k.into(), &desc);
    }
});

pub(super) fn extract_data_url_mime(url: &str) -> String {
    let Some(comma) = url.find(',') else {
        return String::new();
    };
    if comma < 5 || !url.as_bytes()[..5].eq_ignore_ascii_case(b"data:") {
        return String::new();
    }
    let meta = &url[5..comma];
    let essence = meta.split(';').next().unwrap_or("").trim();
    if essence.is_empty() {
        "text/plain".to_string()
    } else {
        essence.to_string()
    }
}

pub(super) fn stamp_err_loc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    err: Local<'s, v8::Value>,
    msg_opt: Option<Local<'s, v8::Message>>,
    script_url: Option<&str>,
) {
    let Some(err_obj) = as_obj(err) else {
        return;
    };
    let fk = priv_key(scope, "diting#err_file");
    if err_obj
        .get_private(scope, fk)
        .is_some_and(|v| v.is_string() && v.boolean_value(scope))
    {
        return;
    }
    let lk = priv_key(scope, "diting#err_line");
    let ck = priv_key(scope, "diting#err_col");
    let msg_resource = msg_opt
        .and_then(|m| m.get_script_resource_name(scope))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty() && s != "<anonymous>" && s != "undefined");
    let chosen_file = msg_resource
        .as_deref()
        .or_else(|| script_url.filter(|s| !s.is_empty()));
    if let Some(u) = chosen_file {
        let uv = v8_str(scope, u);
        let _ = err_obj.set_private(scope, fk, uv.into());
    }
    if let Some(m) = msg_opt {
        let raw_line = m.get_line_number(scope).unwrap_or(0) as i32;
        // `new Function(p0..p7, "with (__diting_wscope) {\n" + code + "\n}")`
        // places line 1 of `code` on V8 line 4 (`raw_line - 3`).
        let adj_line = if raw_line > 3 {
            raw_line - 3
        } else {
            raw_line.max(1)
        };
        let col = (m.get_start_column() as i32 + 1).max(1);
        let lv = v8::Integer::new(scope, adj_line);
        let cv = v8::Integer::new(scope, col);
        let _ = err_obj.set_private(scope, lk, lv.into());
        let _ = err_obj.set_private(scope, ck, cv.into());
    }
}

fn starts_with_use_strict_directive(src: &str) -> bool {
    let bytes = src.as_bytes();
    let pos = skip_ws_and_comments(bytes, 0);
    let rest = &src[pos..];
    for lit in ["\"use strict\"", "'use strict'"] {
        if let Some(after) = rest.strip_prefix(lit) {
            let trimmed = after.trim_start_matches([' ', '\t']);
            if trimmed.is_empty()
                || trimmed.starts_with(';')
                || trimmed.starts_with('\n')
                || trimmed.starts_with('\r')
                || trimmed.starts_with("//")
                || trimmed.starts_with("/*")
            {
                return true;
            }
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
pub(super) fn eval_classic_worker_script<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    slot: i32,
    wself: Local<'s, v8::Object>,
    wself_raw: Local<'s, v8::Object>,
    scope_chain: Local<'s, v8::Value>,
    code: &str,
    script_url: Option<&str>,
    rethrow_on_scope: bool,
) -> ClassicEvalResult<'s> {
    let Some(fn_ctor) = prop_fn(scope, global, "Function") else {
        return ClassicEvalResult::ParseError(None);
    };
    let params = [
        "__diting_wscope",
        "self",
        "globalThis",
        "window",
        "document",
        "navigator",
        "location",
        "importScripts",
    ];
    let strict_mode = starts_with_use_strict_directive(code);
    let source_url_comment = script_url
        .filter(|s| !s.is_empty() && !s.contains('\n') && !s.contains('\r'))
        .map(|u| format!("\n//# sourceURL={u}"))
        .unwrap_or_default();
    let raw_body = if strict_mode {
        format!("with (__diting_wscope) {{ (function() {{\n{code}\n}}).call(self); }}{source_url_comment}")
    } else {
        format!("with (__diting_wscope) {{\n{code}\n}}{source_url_comment}")
    };
    let mut raw_fn_args: Vec<Local<v8::Value>> =
        params.iter().map(|p| v8_str(scope, p).into()).collect();
    raw_fn_args.push(v8_str(scope, &raw_body).into());

    // Compile raw body first so any parse-time SyntaxError is caught before mutating wself_raw.
    let compiled_res: Result<Local<v8::Function>, Option<Local<v8::Value>>> = {
        v8::tc_scope!(let tc, scope);
        let inst = diting_runtime::vm::with_internal_codegen_allowed(tc, |s| {
            fn_ctor
                .new_instance(s, &raw_fn_args)
                .and_then(|o| as_fn(Local::<v8::Value>::from(o)))
        });
        if let Some(f) = inst.filter(|_| !tc.has_caught()) {
            Ok(f)
        } else {
            let ex = tc.exception();
            let msg = tc.message();
            if let Some(e) = ex {
                stamp_err_loc(tc, e, msg, script_url);
            }
            tc.reset();
            Err(ex)
        }
    };
    let mut func = match compiled_res {
        Ok(f) => f,
        Err(ex) => {
            if rethrow_on_scope {
                if let Some(e) = ex {
                    scope.throw_exception(e);
                }
            }
            return ClassicEvalResult::ParseError(ex);
        }
    };

    let (var_names, fn_names, lex_names) = scan_classic_script_decls(code);
    if !var_names.is_empty() {
        let obj_ctor = prop_obj(scope, global, "Object");
        let undef_v: Local<v8::Value> = v8::undefined(scope).into();
        for v in &var_names {
            let vk = v8_str(scope, v);
            if wself_raw
                .has_own_property(scope, vk.into())
                .unwrap_or(false)
            {
                continue;
            }
            let mut init_val = undef_v;
            if !is_main_only(v) && !v.starts_with("__diting") && !v.starts_with("__MT") {
                if let Some(oc) = obj_ctor {
                    if let Some(d_obj) = call_method(
                        scope,
                        oc,
                        "getOwnPropertyDescriptor",
                        &[global.into(), vk.into()],
                    )
                    .and_then(as_obj)
                    {
                        let is_enum = prop_bool(scope, d_obj, "enumerable");
                        if !is_enum {
                            if let Some(gv) = get_prop(scope, global, v) {
                                init_val = gv;
                            }
                        }
                    }
                }
            }
            set_prop(scope, wself_raw, v, init_val);
        }
    }
    if !fn_names.is_empty() || !lex_names.is_empty() {
        // Keep all `self.f = f;` bindings on line 1 of body so line numbers match `raw_body`.
        let mut inst_body = String::with_capacity(code.len() + 160);
        if strict_mode {
            inst_body.push_str("with (__diting_wscope) { (function() { \"use strict\";");
        } else {
            inst_body.push_str("with (__diting_wscope) {");
        }
        for f in &fn_names {
            inst_body.push_str(&format!(" self.{f} = {f};"));
        }
        inst_body.push('\n');
        inst_body.push_str(code);
        inst_body.push('\n');
        for l in &lex_names {
            inst_body.push_str(&format!(";try {{ self.{l} = {l}; }} catch (_) {{}}\n"));
        }
        if strict_mode {
            inst_body.push_str("}).call(self); }");
        } else {
            inst_body.push('}');
        }
        inst_body.push_str(&source_url_comment);
        let mut inst_args: Vec<Local<v8::Value>> =
            params.iter().map(|p| v8_str(scope, p).into()).collect();
        inst_args.push(v8_str(scope, &inst_body).into());
        v8::tc_scope!(let tc, scope);
        if let Some(inst_fn) = diting_runtime::vm::with_internal_codegen_allowed(tc, |s| {
            fn_ctor
                .new_instance(s, &inst_args)
                .and_then(|o| as_fn(Local::<v8::Value>::from(o)))
        }) {
            if !tc.has_caught() {
                func = inst_fn;
            }
        }
        if tc.has_caught() {
            tc.reset();
        }
    }

    let restore = if slot >= 0 {
        Some(mask_main_thread_globals(scope, global, slot))
    } else {
        call_global(scope, global, "_maskMainThreadGlobals", &[]).and_then(as_fn)
    };
    let prev_self = swap_win_slot_self(scope, global, wself.into());
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let wnav = get_prop(scope, wself_raw, "navigator").unwrap_or(undef);
    let wloc = get_prop(scope, wself_raw, "location").unwrap_or(undef);
    let imp_val = get_prop(scope, wself_raw, "importScripts").unwrap_or(undef);
    let call_args = [
        scope_chain,
        wself.into(),
        wself.into(),
        undef,
        undef,
        wnav,
        wloc,
        imp_val,
    ];
    let caught: Option<Local<v8::Value>> = {
        v8::tc_scope!(let tc, scope);
        let _ = func.call(tc, wself.into(), &call_args);
        if tc.has_caught() {
            let ex = tc.exception();
            let msg = tc.message();
            if let Some(e) = ex {
                stamp_err_loc(tc, e, msg, script_url);
            }
            tc.reset();
            ex
        } else {
            None
        }
    };
    if let Some((ws, prev)) = prev_self {
        set_prop(scope, ws, "self", prev);
    }
    if let Some(r) = restore {
        let _ = r.call(scope, global.into(), &[]);
    }
    if let Some(ex) = caught {
        if rethrow_on_scope {
            scope.throw_exception(ex);
        }
        ClassicEvalResult::RuntimeError(Some(ex))
    } else {
        ClassicEvalResult::Ok
    }
}

pub(super) fn attach_worker_timers(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    surf: Local<'_, v8::Object>,
    shim: Local<'_, v8::Object>,
    et_inst: Local<'_, v8::Object>,
    outer_worker: Option<Local<'_, v8::Object>>,
    slot: i32,
) {
    let ctx = v8::Array::new(scope, 5);
    let sv = v8::Integer::new(scope, slot);
    let ow: Local<v8::Value> = outer_worker
        .map(Into::into)
        .unwrap_or_else(|| v8::null(scope).into());
    ctx.set_index(scope, 0, sv.into());
    ctx.set_index(scope, 1, surf.into());
    ctx.set_index(scope, 2, shim.into());
    ctx.set_index(scope, 3, et_inst.into());
    ctx.set_index(scope, 4, ow);
    let run_cb = mk_step_fn(scope, cb_worker_timer_bridge, "", 2, 0, ctx.into());

    // Timer state array: [0] nextTimerId (i32), [1] timerIdMap (v8::Map), [2] runCb
    let tstate = v8::Array::new(scope, 3);
    let z = v8::Integer::new(scope, 0);
    let tmap = v8::Map::new(scope);
    let _ = tstate.set_index(scope, 0, z.into());
    let _ = tstate.set_index(scope, 1, tmap.into());
    let _ = tstate.set_index(scope, 2, run_cb.into());

    if let Some(orig_st) = prop_fn(scope, global, "setTimeout") {
        let pack = v8::Array::new(scope, 3);
        let is_iv = v8::Boolean::new(scope, false);
        let _ = pack.set_index(scope, 0, tstate.into());
        let _ = pack.set_index(scope, 1, orig_st.into());
        let _ = pack.set_index(scope, 2, is_iv.into());
        let f = super::dom_wrap_sel_d1h::mk_fn(
            scope,
            cb_worker_schedule_timer,
            "setTimeout",
            2,
            pack.into(),
        );
        set_prop(scope, surf, "setTimeout", f.into());
    }
    if let Some(orig_si) = prop_fn(scope, global, "setInterval") {
        let pack = v8::Array::new(scope, 3);
        let is_iv = v8::Boolean::new(scope, true);
        let _ = pack.set_index(scope, 0, tstate.into());
        let _ = pack.set_index(scope, 1, orig_si.into());
        let _ = pack.set_index(scope, 2, is_iv.into());
        let f = super::dom_wrap_sel_d1h::mk_fn(
            scope,
            cb_worker_schedule_timer,
            "setInterval",
            2,
            pack.into(),
        );
        set_prop(scope, surf, "setInterval", f.into());
    }
    if let Some(orig_ct) = prop_fn(scope, global, "clearTimeout") {
        let pack = v8::Array::new(scope, 2);
        let _ = pack.set_index(scope, 0, tstate.into());
        let _ = pack.set_index(scope, 1, orig_ct.into());
        let f = super::dom_wrap_sel_d1h::mk_fn(
            scope,
            cb_worker_clear_timer,
            "clearTimeout",
            1,
            pack.into(),
        );
        set_prop(scope, surf, "clearTimeout", f.into());
    }
    if let Some(orig_ci) = prop_fn(scope, global, "clearInterval") {
        let pack = v8::Array::new(scope, 2);
        let _ = pack.set_index(scope, 0, tstate.into());
        let _ = pack.set_index(scope, 1, orig_ci.into());
        let f = super::dom_wrap_sel_d1h::mk_fn(
            scope,
            cb_worker_clear_timer,
            "clearInterval",
            1,
            pack.into(),
        );
        set_prop(scope, surf, "clearInterval", f.into());
    }
}

webidl_cb!(fn cb_worker_timer_fire(scope, global, args) {
    let Some(pack) = as_arr(args.data()) else {
        return;
    };
    let Some(tstate) = pack.get_index(scope, 0).and_then(as_arr) else {
        return;
    };
    let is_interval = pack
        .get_index(scope, 1)
        .is_some_and(|v| v.boolean_value(scope));
    if !is_interval {
        if let (Some(wid_v), Some(tmap)) = (
            pack.get_index(scope, 2),
            tstate
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Map>::try_from(v).ok()),
        ) {
            let _ = tmap.delete(scope, wid_v);
        }
    }
    let Some(run_cb) = tstate.get_index(scope, 2).and_then(as_fn) else {
        return;
    };
    let target = pack
        .get_index(scope, 3)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let extra = pack
        .get_index(scope, 4)
        .unwrap_or_else(|| v8::Array::new(scope, 0).into());
    let _ = run_cb.call(scope, global.into(), &[target, extra]);
});

webidl_cb!(fn cb_worker_schedule_timer(scope, global, args, mut rv) {
    let Some(pack) = as_arr(args.data()) else {
        return;
    };
    let Some(tstate) = pack.get_index(scope, 0).and_then(as_arr) else {
        return;
    };
    let Some(orig_fn) = pack.get_index(scope, 1).and_then(as_fn) else {
        return;
    };
    let is_interval = pack
        .get_index(scope, 2)
        .is_some_and(|v| v.boolean_value(scope));
    if args.length() < 1 {
        let name = if is_interval {
            "setInterval"
        } else {
            "setTimeout"
        };
        let m = v8_str(
            scope,
            &format!(
                "Failed to execute '{name}' on 'WorkerGlobalScope': 1 argument required, but only 0 present."
            ),
        );
        let te = v8::Exception::type_error(scope, m);
        scope.throw_exception(te);
        return;
    }
    let handler = args.get(0);
    let timeout = args.get(1);
    let extra_len = (args.length() - 2).max(0);
    let extra = v8::Array::new(scope, extra_len);
    for i in 0..extra_len {
        let _ = extra.set_index(scope, i as u32, args.get(i + 2));
    }
    let target: Local<v8::Value> = if handler.is_function() {
        handler
    } else {
        match handler.to_string(scope) {
            Some(s) => s.into(),
            None => return,
        }
    };
    let wid = tstate
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0)
        + 1;
    let wid_v = v8::Integer::new(scope, wid);
    let _ = tstate.set_index(scope, 0, wid_v.into());

    let fire_pack = v8::Array::new(scope, 5);
    let iv_b = v8::Boolean::new(scope, is_interval);
    let _ = fire_pack.set_index(scope, 0, tstate.into());
    let _ = fire_pack.set_index(scope, 1, iv_b.into());
    let _ = fire_pack.set_index(scope, 2, wid_v.into());
    let _ = fire_pack.set_index(scope, 3, target);
    let _ = fire_pack.set_index(scope, 4, extra.into());
    let fire_fn = super::dom_wrap_sel_d1h::mk_fn(
        scope,
        cb_worker_timer_fire,
        "",
        0,
        fire_pack.into(),
    );
    if let Some(hid) = orig_fn.call(scope, global.into(), &[fire_fn.into(), timeout]) {
        if let Some(tmap) = tstate
            .get_index(scope, 1)
            .and_then(|v| Local::<v8::Map>::try_from(v).ok())
        {
            let _ = tmap.set(scope, wid_v.into(), hid);
        }
    }
    rv.set(wid_v.into());
});

webidl_cb!(fn cb_worker_clear_timer(scope, global, args) {
    let Some(pack) = as_arr(args.data()) else {
        return;
    };
    let Some(tstate) = pack.get_index(scope, 0).and_then(as_arr) else {
        return;
    };
    let Some(orig_clear) = pack.get_index(scope, 1).and_then(as_fn) else {
        return;
    };
    let Some(tmap) = tstate
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
        return;
    };
    let id_v = args.get(0);
    if let Some(hid) = tmap.get(scope, id_v).filter(|v| !v.is_undefined()) {
        let _ = tmap.delete(scope, id_v);
        let _ = orig_clear.call(scope, global.into(), &[hid]);
    }
});

webidl_cb!(pub(super) fn cb_worker_timer_bridge(scope, args) {
    let Some((_op, payload)) = unpack_step_data(scope, args.data()) else {
        return;
    };
    let Some(ctx) = as_arr(payload) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let slot = idx_i32(scope, ctx, 0).unwrap_or(-1);
    let (Some(orig_wself_raw), Some(shim), Some(et_inst)) = (
        idx_obj(scope, ctx, 1),
        idx_obj(scope, ctx, 2),
        idx_obj(scope, ctx, 3),
    ) else {
        return;
    };
    let wself_raw = prop_obj(scope, shim, "_workerRaw").unwrap_or(orig_wself_raw);
    let outer_worker = ctx
        .get_index(scope, 4)
        .filter(|v| v.is_object() && !v.is_null())
        .and_then(as_obj);
    if prop_bool(scope, shim, "_terminated")
        || prop_bool(scope, shim, "_closing")
        || prop_bool(scope, shim, "_closed")
        || outer_worker
            .is_some_and(|w| prop_bool(scope, w, "_terminated") || prop_bool(scope, w, "_closing"))
    {
        return;
    }
    let wself = prop_obj(scope, shim, "_workerSelf").unwrap_or(wself_raw);
    let wurl = prop_str(scope, shim, "_url").unwrap_or_default();
    let handler = args.get(0);
    if handler.is_string() {
        let code_s = handler.to_rust_string_lossy(scope);
        if let Some(mod_res) = super::worker_module_eval_d1m::try_eval_string_in_worker_mod_context(
            scope, wself_raw, &code_s, &wurl,
        ) {
            if let Err(ex) = mod_res {
                report_worker_exception(
                    scope,
                    global,
                    Some(wself_raw),
                    Some(wself),
                    Some(et_inst),
                    outer_worker,
                    ex,
                    &wurl,
                );
            }
            return;
        }
        let chain = get_prop(scope, shim, "_workerScopeChain").unwrap_or_else(|| wself_raw.into());
        match eval_classic_worker_script(
            scope,
            global,
            slot,
            wself,
            wself_raw,
            chain,
            &code_s,
            Some(&wurl),
            false,
        ) {
            ClassicEvalResult::Ok => {}
            ClassicEvalResult::ParseError(Some(ex)) | ClassicEvalResult::RuntimeError(Some(ex)) => {
                report_worker_exception(
                    scope,
                    global,
                    Some(wself_raw),
                    Some(wself),
                    Some(et_inst),
                    outer_worker,
                    ex,
                    &wurl,
                );
            }
            _ => {}
        }
        return;
    }
    let Some(fn_cb) = as_fn(handler) else {
        return;
    };
    let mut call_args = Vec::new();
    if let Some(extra_arr) = as_arr(args.get(1)) {
        for i in 0..extra_arr.length() {
            if let Some(v) = extra_arr.get_index(scope, i) {
                call_args.push(v);
            }
        }
    }
    let restore = if slot >= 0 {
        Some(mask_main_thread_globals(scope, global, slot))
    } else {
        call_global(scope, global, "_maskMainThreadGlobals", &[]).and_then(as_fn)
    };
    let prev_self = swap_win_slot_self(scope, global, wself.into());
    let caught: Option<Local<v8::Value>> = {
        v8::tc_scope!(let tc, scope);
        let _ = fn_cb.call(tc, wself.into(), &call_args);
        if tc.has_caught() {
            let ex = tc.exception();
            let msg = tc.message();
            if let Some(e) = ex {
                stamp_err_loc(tc, e, msg, Some(&wurl));
            }
            tc.reset();
            ex
        } else {
            None
        }
    };
    if let Some((ws, prev)) = prev_self {
        set_prop(scope, ws, "self", prev);
    }
    if let Some(r) = restore {
        let _ = r.call(scope, global.into(), &[]);
    }
    if let Some(ex) = caught {
        report_worker_exception(
            scope,
            global,
            Some(wself_raw),
            Some(wself),
            Some(et_inst),
            outer_worker,
            ex,
            &wurl,
        );
    }
});

fn parse_first_stack_location(stack: &str) -> Option<(String, i32, i32)> {
    for raw_line in stack.lines() {
        let trimmed = raw_line.trim();
        let Some(at_rest) = trimmed.strip_prefix("at ") else {
            continue;
        };
        let loc_token = if at_rest.ends_with(')') {
            if let Some(lp) = at_rest.find(" (") {
                &at_rest[lp + 2..at_rest.len() - 1]
            } else {
                at_rest
            }
        } else {
            at_rest
        };
        let mut rparts = loc_token.rsplitn(3, ':');
        let Some(col_s) = rparts.next() else {
            continue;
        };
        let Some(line_s) = rparts.next() else {
            continue;
        };
        let Some(file_s) = rparts.next() else {
            continue;
        };
        let (Ok(line_n), Ok(col_n)) = (line_s.parse::<i32>(), col_s.parse::<i32>()) else {
            continue;
        };
        if line_n > 0 {
            return Some((file_s.trim().to_string(), line_n, col_n.max(1)));
        }
    }
    None
}

pub(super) fn format_worker_err_details(
    scope: &mut v8::PinScope<'_, '_>,
    err: Local<'_, v8::Value>,
    fallback_url: &str,
) -> (String, String, i32, i32) {
    let mut filename = fallback_url.to_string();
    let mut lineno = 0i32;
    let mut colno = 0i32;
    let msg = if let Some(eo) = as_obj(err) {
        let fk = priv_key(scope, "diting#err_file");
        let lk = priv_key(scope, "diting#err_line");
        let ck = priv_key(scope, "diting#err_col");
        if let Some(fv) = eo.get_private(scope, fk).filter(|v| v.is_string()) {
            let s = fv.to_rust_string_lossy(scope);
            if !s.is_empty() {
                filename = s;
            }
        }
        if let Some(lv) = eo.get_private(scope, lk).and_then(|v| v.int32_value(scope)) {
            lineno = lv;
        }
        if let Some(cv) = eo.get_private(scope, ck).and_then(|v| v.int32_value(scope)) {
            colno = cv;
        }
        if lineno == 0 {
            if let Some(stack_s) = prop_str(scope, eo, "stack") {
                if let Some((sf, sl, sc)) = parse_first_stack_location(&stack_s) {
                    if !sf.is_empty() && sf != "<anonymous>" && sf != "undefined" {
                        filename = sf;
                    }
                    lineno = sl;
                    colno = sc;
                }
            }
        }
        let name = get_prop(scope, eo, "name")
            .filter(|v| !v.is_null_or_undefined())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let em = get_prop(scope, eo, "message")
            .filter(|v| !v.is_null_or_undefined())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        if !name.is_empty() && !em.is_empty() {
            if em.contains(&name) {
                format!("Uncaught {em}")
            } else {
                format!("Uncaught {name}: {em}")
            }
        } else if !em.is_empty() {
            format!("Uncaught {em}")
        } else if !name.is_empty() {
            format!("Uncaught {name}")
        } else {
            format!("Uncaught {}", err.to_rust_string_lossy(scope))
        }
    } else {
        format!("Uncaught {}", err.to_rust_string_lossy(scope))
    };
    (msg, filename, lineno, colno)
}

pub(super) fn make_error_event<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    msg: &str,
    filename: &str,
    lineno: i32,
    colno: i32,
    err_val: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    let ee_ctor = prop_fn(scope, global, "ErrorEvent")?;
    let init = v8::Object::new(scope);
    let mv = v8_str(scope, msg);
    let fv = v8_str(scope, filename);
    let lv = v8::Integer::new(scope, lineno);
    let cv = v8::Integer::new(scope, colno);
    let tr = v8::Boolean::new(scope, true);
    set_prop(scope, init, "message", mv.into());
    set_prop(scope, init, "filename", fv.into());
    set_prop(scope, init, "lineno", lv.into());
    set_prop(scope, init, "colno", cv.into());
    set_prop(scope, init, "error", err_val);
    set_prop(scope, init, "cancelable", tr.into());
    let ty = v8_str(scope, "error");
    let ev = ee_ctor.new_instance(scope, &[ty.into(), init.into()])?;
    if let Some(st) = crate::native::event::state_of(scope, ev) {
        st.set_index(scope, crate::native::event::S_TRUSTED, tr.into());
    }
    Some(ev)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn report_worker_exception(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    wself_raw: Option<Local<'_, v8::Object>>,
    wself: Option<Local<'_, v8::Object>>,
    et_inst: Option<Local<'_, v8::Object>>,
    outer_worker: Option<Local<'_, v8::Object>>,
    err: Local<'_, v8::Value>,
    fallback_url: &str,
) {
    let (msg, filename, lineno, colno) = format_worker_err_details(scope, err, fallback_url);
    let in_err_pk = priv_key(scope, "diting#in_w_onerror");

    // 1. Report inside WorkerGlobalScope (`self.onerror` 5-arg + `self` 'error' listeners).
    if let Some(ws_raw) = wself_raw {
        let already_in = ws_raw
            .get_private(scope, in_err_pk)
            .is_some_and(|v| v.boolean_value(scope));
        if !already_in {
            let t_v = v8::Boolean::new(scope, true);
            let f_v = v8::Boolean::new(scope, false);
            let _ = ws_raw.set_private(scope, in_err_pk, t_v.into());
            let ws_recv = wself.unwrap_or(ws_raw);
            let prev_self = swap_win_slot_self(scope, global, ws_recv.into());
            let mut handled = false;
            let mut nested_err: Option<Local<v8::Value>> = None;
            if let Some(inner_ev) =
                make_error_event(scope, global, &msg, &filename, lineno, colno, err)
            {
                if let Some(onerr_fn) = prop_fn(scope, ws_raw, "onerror") {
                    v8::tc_scope!(let tc, scope);
                    let mv = v8_str(tc, &msg);
                    let fv = v8_str(tc, &filename);
                    let lv = v8::Integer::new(tc, lineno);
                    let cv = v8::Integer::new(tc, colno);
                    let ret = onerr_fn.call(
                        tc,
                        ws_recv.into(),
                        &[mv.into(), fv.into(), lv.into(), cv.into(), err],
                    );
                    if ret.is_some_and(|r| r.is_true()) {
                        let _ = call_method(tc, inner_ev, "preventDefault", &[]);
                    }
                    if tc.has_caught() {
                        let ex = tc.exception();
                        let em = tc.message();
                        if let Some(e) = ex {
                            stamp_err_loc(tc, e, em, Some(&filename));
                        }
                        tc.reset();
                        nested_err = ex;
                    }
                }
                if let Some(et) = et_inst {
                    v8::tc_scope!(let tc, scope);
                    let _ = call_method(tc, et, "dispatchEvent", &[inner_ev.into()]);
                    if tc.has_caught() {
                        let ex = tc.exception();
                        let em = tc.message();
                        if let Some(e) = ex {
                            stamp_err_loc(tc, e, em, Some(&filename));
                        }
                        tc.reset();
                        if nested_err.is_none() {
                            nested_err = ex;
                        }
                    }
                }
                handled = prop_bool(scope, inner_ev, "defaultPrevented");
            }
            if let Some((ws_slot, prev)) = prev_self {
                set_prop(scope, ws_slot, "self", prev);
            }
            let _ = ws_raw.set_private(scope, in_err_pk, f_v.into());
            if !handled {
                dispatch_outer_worker_error(
                    scope,
                    global,
                    outer_worker,
                    &msg,
                    &filename,
                    lineno,
                    colno,
                );
            }
            if let Some(ne) = nested_err {
                report_worker_exception(
                    scope,
                    global,
                    None,
                    None,
                    None,
                    outer_worker,
                    ne,
                    &filename,
                );
            }
            return;
        }
    }

    // 2. Fallback / re-entrant error inside self.onerror -> report directly to outer Worker.
    dispatch_outer_worker_error(scope, global, outer_worker, &msg, &filename, lineno, colno);
}

pub(super) fn dispatch_outer_worker_error(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    outer_worker: Option<Local<'_, v8::Object>>,
    msg: &str,
    filename: &str,
    lineno: i32,
    colno: i32,
) {
    let Some(worker) = outer_worker else {
        return;
    };
    if prop_bool(scope, worker, "_terminated") {
        return;
    }
    let null_v: Local<v8::Value> = v8::null(scope).into();
    let Some(outer_ev) = make_error_event(scope, global, msg, filename, lineno, colno, null_v)
    else {
        return;
    };
    let _ = call_method(scope, worker, "dispatchEvent", &[outer_ev.into()]);
    let handled = prop_bool(scope, outer_ev, "defaultPrevented");
    if handled {
        return;
    }
    // 3. Propagate unhandled DedicatedWorker error to Window (`window.onerror` 5-arg + ErrorEvent).
    let onerr_v = {
        let hs = prop_obj(scope, global, "__windowOnHandlers");
        let onerror_k = v8_str(scope, "onerror");
        match hs {
            Some(h) if h.has_own_property(scope, onerror_k.into()) == Some(true) => {
                h.get(scope, onerror_k.into())
            }
            _ => get_prop(scope, global, "onerror"),
        }
    };
    let mut win_handled = false;
    if let Some(oe_fn) = onerr_v.and_then(as_fn) {
        v8::tc_scope!(let tc, scope);
        let mv = v8_str(tc, msg);
        let fv = v8_str(tc, filename);
        let lv = v8::Integer::new(tc, lineno);
        let cv = v8::Integer::new(tc, colno);
        let ret = oe_fn.call(
            tc,
            global.into(),
            &[mv.into(), fv.into(), lv.into(), cv.into(), null_v],
        );
        if ret.is_some_and(|r| r.is_true()) {
            win_handled = true;
        }
        if tc.has_caught() {
            tc.reset();
        }
    }
    if !win_handled {
        if let Some(win_ev) = make_error_event(scope, global, msg, filename, lineno, colno, null_v)
        {
            v8::tc_scope!(let tc, scope);
            let _ = call_method(tc, global, "dispatchEvent", &[win_ev.into()]);
            if tc.has_caught() {
                tc.reset();
            }
        }
    }
}
