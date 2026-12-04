//! Phase D1i: Data-driven native bindings for blank canvas readout face,
//! WebGL extension objects, and SVG filter animated reflectors.
//!
//! Replaces:
//! - `canvas_face.js` (and `tools/webplatform/gen/gen_canvas_face.py`)
//! - `webgl_ext.js` (and `tools/webplatform/gen/gen_webgl_ext.py`)
//! - `svg_filters.js` (and `tools/webplatform/gen/gen_svg_filters.py`)

use std::sync::OnceLock;
use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::convert::throw_type_error;
use super::dom_wrap_sel_d1h::mk_fn;
use super::finalize_window::{wm_get, wm_set, RawCb};
use super::tail_dom_canvas::{alloc_patch_slot, new_wm, read_patch_slot};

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

/// Process-static table host registered by Layer 2 (`diting_js::webapi::extras_gen`).
#[derive(Clone, Copy)]
pub struct ExtrasHost {
    pub canvas_blanks: &'static [CanvasBlankConst],
    pub webgl_exts: &'static [WebGlExtSpec],
    pub svg_filters: &'static [SvgFilterIfaceSpec],
}

static EXTRAS_HOST: OnceLock<ExtrasHost> = OnceLock::new();

pub fn register_extras_host(host: ExtrasHost) {
    let _ = EXTRAS_HOST.set(host);
}

pub(crate) fn extras_api_d1i_external_refs() -> [RawCb; 12] {
    [
        cb_canvas_to_data_url,
        cb_canvas_to_blob,
        cb_gl_ext_method,
        cb_gl_ext_get,
        cb_gl_ext_base_of,
        cb_svg_int_get,
        cb_svg_int_set,
        cb_svg_bool_get,
        cb_svg_bool_set,
        cb_svg_filter_get,
        cb_svg_filter_plain_get,
        cb_svg_filter_plain_set,
    ]
}

fn read_slot_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
) -> Option<Local<'s, v8::Object>> {
    read_patch_slot(scope, global, slot).and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

// ============================================================================
// 1. canvas_face.js
// ============================================================================

const MAX_BLANK_SCAN: usize = 8 * 1024 * 1024;

fn orig_canvas_type(scope: &mut v8::PinScope<'_, '_>, v: Local<'_, v8::Value>) -> &'static str {
    if v.is_null_or_undefined() || !v.boolean_value(scope) {
        return "png";
    }
    let s = v.to_rust_string_lossy(scope);
    let head = s.split(';').next().unwrap_or("").to_ascii_lowercase();
    match head.as_str() {
        "image/png" | "png" => "png",
        "image/jpeg" | "image/jpg" | "jpeg" | "jpg" => "jpeg",
        "image/webp" | "webp" => "webp",
        _ => "png",
    }
}

fn buf_is_blank(scope: &mut v8::PinScope<'_, '_>, canvas: Local<'_, v8::Object>) -> bool {
    v8::tc_scope!(let tc, scope);
    let ctx_v = match get_prop(tc, canvas, "_ctx") {
        Some(v) if !v.is_null_or_undefined() && v.is_object() => v,
        _ => return true,
    };
    let Ok(ctx) = Local::<v8::Object>::try_from(ctx_v) else {
        return true;
    };
    let buf_v = match get_prop(tc, ctx, "_buf") {
        Some(v) if !v.is_null_or_undefined() && v.boolean_value(tc) => v,
        _ => return true,
    };
    if let Ok(view) = Local::<v8::ArrayBufferView>::try_from(buf_v) {
        let len = view.byte_length();
        if len > MAX_BLANK_SCAN {
            return false;
        }
        let mut raw = vec![0u8; len];
        let copied = view.copy_contents(&mut raw);
        return raw[..copied].iter().all(|&b| b == 0);
    }
    if let Ok(arr) = Local::<v8::Object>::try_from(buf_v) {
        let len = get_prop(tc, arr, "length")
            .and_then(|v| v.uint32_value(tc))
            .unwrap_or(0) as usize;
        if len > MAX_BLANK_SCAN {
            return false;
        }
        for i in 0..len {
            if let Some(el) = arr.get_index(tc, i as u32) {
                if el.int32_value(tc).unwrap_or(1) != 0 {
                    return false;
                }
            }
        }
        return true;
    }
    if tc.has_caught() {
        tc.reset();
        return false;
    }
    false
}

fn lookup_blank_const(
    scope: &mut v8::PinScope<'_, '_>,
    canvas: Local<'_, v8::Object>,
    fmt: &str,
) -> Option<&'static str> {
    let host = EXTRAS_HOST.get()?;
    let w = get_prop(scope, canvas, "width")?.to_rust_string_lossy(scope);
    let h = get_prop(scope, canvas, "height")?.to_rust_string_lossy(scope);
    let dims = format!("{w}x{h}");
    host.canvas_blanks
        .iter()
        .find(|e| e.fmt == fmt && e.dims == dims)
        .map(|e| e.data_url)
}

fn decode_b64_bytes(b64: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(b64.len() * 3 / 4);
    let mut buf: u32 = 0;
    let mut bits: u8 = 0;
    for b in b64.bytes() {
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => continue,
        };
        buf = (buf << 6) | u32::from(val);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    out
}

unsafe extern "C" fn cb_canvas_to_data_url(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    {
        v8::tc_scope!(let tc, scope);
        let t = orig_canvas_type(tc, args.get(0));
        if buf_is_blank(tc, this) {
            if let Some(url) = lookup_blank_const(tc, this, t) {
                let s = v8_str(tc, url);
                ReturnValue::from_function_callback_info(info).set(s.into());
                return;
            }
        }
        if tc.has_caught() {
            tc.reset();
        }
    }
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    if let Some(prev) =
        read_patch_slot(scope, global, slot).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let mut call_args: Vec<Local<v8::Value>> = Vec::with_capacity(args.length() as usize);
        for i in 0..args.length() {
            call_args.push(args.get(i));
        }
        if let Some(res) = prev.call(scope, this.into(), &call_args) {
            ReturnValue::from_function_callback_info(info).set(res);
        }
    }
}

unsafe extern "C" fn cb_canvas_to_blob(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    {
        v8::tc_scope!(let tc, scope);
        let t = orig_canvas_type(tc, args.get(1));
        if buf_is_blank(tc, this) {
            if let Some(url) = lookup_blank_const(tc, this, t) {
                if let Some(colon) = url.find(':') {
                    if let Some(comma_rel) = url[colon..].find(',') {
                        let b64 = &url[colon + comma_rel + 1..];
                        let raw = decode_b64_bytes(b64);
                        let bs = v8::ArrayBuffer::new_backing_store_from_vec(raw).make_shared();
                        let len = bs.byte_length();
                        let ab = v8::ArrayBuffer::with_backing_store(tc, &bs);
                        if let Some(u8a) = v8::Uint8Array::new(tc, ab, 0, len) {
                            let parts_arr = v8::Array::new(tc, 1);
                            parts_arr.set_index(tc, 0, u8a.into());
                            let opts = v8::Object::new(tc);
                            let mime = v8_str(tc, &format!("image/{t}"));
                            set_prop(tc, opts, "type", mime.into());
                            if let Some(blob_ctor) = get_prop(tc, global, "Blob")
                                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                            {
                                if let Some(blob) =
                                    blob_ctor.new_instance(tc, &[parts_arr.into(), opts.into()])
                                {
                                    if let Ok(cb) = Local::<v8::Function>::try_from(args.get(0)) {
                                        let undef = v8::undefined(tc);
                                        let _ = cb.call(tc, undef.into(), &[blob.into()]);
                                        return;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        if tc.has_caught() {
            tc.reset();
        }
    }
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    if let Some(prev) =
        read_patch_slot(scope, global, slot).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let mut call_args: Vec<Local<v8::Value>> = Vec::with_capacity(args.length() as usize);
        for i in 0..args.length() {
            call_args.push(args.get(i));
        }
        if let Some(res) = prev.call(scope, this.into(), &call_args) {
            ReturnValue::from_function_callback_info(info).set(res);
        }
    }
}

pub fn install_canvas_face(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(proto) = get_prop(scope, global, "HTMLCanvasElement")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    if let Some(prev_url) = get_prop(scope, proto, "toDataURL") {
        let s = alloc_patch_slot(scope, global, prev_url);
        let sv: Local<v8::Value> = v8::Integer::new(scope, s).into();
        let f = mk_fn(scope, cb_canvas_to_data_url, "toDataURL", 2, sv);
        set_prop(scope, proto, "toDataURL", f.into());
    }
    if let Some(prev_blob) = get_prop(scope, proto, "toBlob") {
        let s = alloc_patch_slot(scope, global, prev_blob);
        let sv: Local<v8::Value> = v8::Integer::new(scope, s).into();
        let f = mk_fn(scope, cb_canvas_to_blob, "toBlob", 3, sv);
        set_prop(scope, proto, "toBlob", f.into());
    }
}

// ============================================================================
// 2. webgl_ext.js
// ============================================================================

unsafe extern "C" fn cb_gl_ext_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let ext_idx = (packed >> 10) as usize;
    let mem_idx = (packed & 0x3FF) as usize;
    let Some(host) = EXTRAS_HOST.get() else {
        return;
    };
    let Some(spec) = host.webgl_exts.get(ext_idx) else {
        return;
    };
    let Some(mem) = spec.members.get(mem_idx) else {
        return;
    };
    let arg_arr = v8::Array::new(scope, args.length());
    for i in 0..args.length() {
        arg_arr.set_index(scope, i as u32, args.get(i));
    }
    let iface_v = v8_str(scope, spec.iface_tag);
    let method_v = v8_str(scope, mem.name);
    let nreq_v = v8::Integer::new(scope, mem.nreq);
    let this_v: Local<v8::Value> = args.this().into();
    if let Some(res) = call_global(
        scope,
        global,
        "__diting_glExtCall",
        &[
            iface_v.into(),
            method_v.into(),
            nreq_v.into(),
            this_v,
            arg_arr.into(),
        ],
    ) {
        ReturnValue::from_function_callback_info(info).set(res);
    }
}

fn gl_ext_proto_for<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    protos: Local<'_, v8::Map>,
    ext_idx: usize,
    spec: &WebGlExtSpec,
) -> Local<'s, v8::Object> {
    let nk = v8_str(scope, spec.ext_name);
    if let Some(existing) = protos
        .get(scope, nk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        return existing;
    }
    let p = v8::Object::new(scope);
    for (mi, mem) in spec.members.iter().enumerate() {
        let mk = v8_str(scope, mem.name);
        if !mem.is_method {
            let num = v8::Integer::new(scope, mem.val);
            let mut d = v8::PropertyDescriptor::new_from_value_writable(num.into(), false);
            d.set_enumerable(true);
            d.set_configurable(false);
            let _ = p.define_property(scope, mk.into(), &d);
        } else {
            let packed: Local<v8::Value> =
                v8::Integer::new(scope, ((ext_idx as i32) << 10) | (mi as i32)).into();
            let f = mk_fn(scope, cb_gl_ext_method, mem.name, mem.val, packed);
            let _ = call_global(scope, global, "__diting_markNative", &[f.into()]);
            let mut d = v8::PropertyDescriptor::new_from_value_writable(f.into(), true);
            d.set_enumerable(true);
            d.set_configurable(true);
            let _ = p.define_property(scope, mk.into(), &d);
        }
    }
    let sym = v8::Symbol::get_to_string_tag(scope);
    let tag_v = v8_str(scope, spec.iface_tag);
    let mut td = v8::PropertyDescriptor::new_from_value_writable(tag_v.into(), false);
    td.set_enumerable(false);
    td.set_configurable(true);
    let _ = p.define_property(scope, sym.into(), &td);
    let _ = protos.set(scope, nk.into(), p.into());
    p
}

unsafe extern "C" fn cb_gl_ext_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(state) = read_slot_obj(scope, global, slot) else {
        ReturnValue::from_function_callback_info(info).set(v8::null(scope).into());
        return;
    };
    let Some(host) = EXTRAS_HOST.get() else {
        ReturnValue::from_function_callback_info(info).set(v8::null(scope).into());
        return;
    };
    let name_arg = args.get(0);
    let name_str = name_arg.to_rust_string_lossy(scope);
    let Some((ext_idx, spec)) = host
        .webgl_exts
        .iter()
        .enumerate()
        .find(|(_, e)| e.ext_name == name_str)
    else {
        ReturnValue::from_function_callback_info(info).set(v8::null(scope).into());
        return;
    };
    let key = args.get(1);
    let keyed = !key.is_null() && (key.is_object() || key.is_function());
    let caches =
        get_prop(scope, state, "caches").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let links = get_prop(scope, state, "links").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let mut ctx_map: Option<Local<v8::Map>> = None;
    if keyed {
        if let Some(cm) = caches
            .and_then(|c| wm_get(scope, c, key))
            .and_then(|v| Local::<v8::Map>::try_from(v).ok())
        {
            let nk = v8_str(scope, &name_str);
            if cm.has(scope, nk.into()).unwrap_or(false) {
                if let Some(hit) = cm.get(scope, nk.into()) {
                    ReturnValue::from_function_callback_info(info).set(hit);
                    return;
                }
            }
            ctx_map = Some(cm);
        }
    }
    let Some(protos) =
        get_prop(scope, state, "protos").and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
        ReturnValue::from_function_callback_info(info).set(v8::null(scope).into());
        return;
    };
    let proto = gl_ext_proto_for(scope, global, protos, ext_idx, spec);
    let ext = v8::Object::new(scope);
    let _ = ext.set_prototype(scope, proto.into());
    if keyed {
        let cm = match ctx_map {
            Some(m) => m,
            None => {
                let m = v8::Map::new(scope);
                if let Some(c) = caches {
                    wm_set(scope, c, key, m.into());
                }
                m
            }
        };
        let nk = v8_str(scope, &name_str);
        let _ = cm.set(scope, nk.into(), ext.into());
        if let Some(l) = links {
            wm_set(scope, l, ext.into(), key);
        }
    }
    ReturnValue::from_function_callback_info(info).set(ext.into());
}

unsafe extern "C" fn cb_gl_ext_base_of(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let out = read_slot_obj(scope, global, slot)
        .and_then(|st| get_prop(scope, st, "links"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|links| wm_get(scope, links, args.get(0)))
        .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
        .unwrap_or_else(|| v8::null(scope).into());
    ReturnValue::from_function_callback_info(info).set(out);
}

pub fn install_webgl_ext(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(caches) = new_wm(scope, global) else {
        return;
    };
    let Some(links) = new_wm(scope, global) else {
        return;
    };
    let protos = v8::Map::new(scope);
    let state = v8::Object::new(scope);
    set_prop(scope, state, "protos", protos.into());
    set_prop(scope, state, "caches", caches.into());
    set_prop(scope, state, "links", links.into());
    let slot = alloc_patch_slot(scope, global, state.into());
    let slot_v: Local<v8::Value> = v8::Integer::new(scope, slot).into();

    let f_ext = mk_fn(scope, cb_gl_ext_get, "__diting_glExt", 2, slot_v);
    let f_base = mk_fn(scope, cb_gl_ext_base_of, "__diting_glExtBaseOf", 1, slot_v);
    for (name, f) in [("__diting_glExt", f_ext), ("__diting_glExtBaseOf", f_base)] {
        let k = v8_str(scope, name);
        let mut d = v8::PropertyDescriptor::new_from_value_writable(f.into(), true);
        d.set_enumerable(false);
        d.set_configurable(true);
        let _ = global.define_property(scope, k.into(), &d);
    }
}

// ============================================================================
// 3. svg_filters.js
// ============================================================================

fn parse_js_int10(s: &str) -> Option<i32> {
    let t = s.trim_start();
    let bytes = t.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let mut i = 0;
    let neg = if bytes[0] == b'-' {
        i = 1;
        true
    } else if bytes[0] == b'+' {
        i = 1;
        false
    } else {
        false
    };
    let start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == start {
        return None;
    }
    let n: i64 = t[start..i].parse().ok()?;
    let signed = if neg { -n } else { n };
    Some(signed.clamp(i32::MIN as i64, i32::MAX as i64) as i32)
}

fn split_svg_list(s: &str) -> Vec<&str> {
    s.split(|c: char| c.is_ascii_whitespace() || c == ',')
        .filter(|p| !p.is_empty())
        .collect()
}

unsafe extern "C" fn cb_svg_int_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(st) = read_slot_obj(scope, global, slot)
        .and_then(|wm| wm_get(scope, wm, args.this().into()))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let def = get_prop(scope, st, "def")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let attr_val = get_prop(scope, st, "el")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|el| {
            let ak = get_prop(scope, st, "attr")?;
            call_method(scope, el, "getAttribute", &[ak])
        })
        .filter(|v| !v.is_null_or_undefined());
    let out = match attr_val {
        None => def,
        Some(av) => {
            let s = av.to_rust_string_lossy(scope);
            let parts = split_svg_list(&s);
            let pi = get_prop(scope, st, "pi")
                .filter(|v| !v.is_null_or_undefined())
                .and_then(|v| v.uint32_value(scope))
                .map(|u| u as usize);
            let tok = match pi {
                None => parts.first().copied(),
                Some(idx) => parts.get(idx).or_else(|| parts.first()).copied(),
            };
            tok.and_then(parse_js_int10).unwrap_or(def)
        }
    };
    ReturnValue::from_function_callback_info(info).set(v8::Integer::new(scope, out).into());
}

unsafe extern "C" fn cb_svg_int_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(st) = read_slot_obj(scope, global, slot)
        .and_then(|wm| wm_get(scope, wm, args.this().into()))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let n = args.get(0).number_value(scope).unwrap_or(0.0);
    let ser = if n.is_finite() {
        format!("{}", n.trunc() as i64)
    } else {
        "0".to_string()
    };
    let Some(el) = get_prop(scope, st, "el").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(ak) = get_prop(scope, st, "attr") else {
        return;
    };
    let pi = get_prop(scope, st, "pi")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| v.uint32_value(scope))
        .map(|u| u as usize);
    if let Some(idx) = pi {
        let def = get_prop(scope, st, "def")
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0)
            .to_string();
        let cur_s = call_method(scope, el, "getAttribute", &[ak])
            .filter(|v| !v.is_null_or_undefined())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let parts = split_svg_list(&cur_s);
        let p0 = parts.first().copied().unwrap_or(&def).to_string();
        let p1 = parts.get(1).copied().unwrap_or(&p0).to_string();
        let mut pair = [p0, p1];
        if idx < 2 {
            pair[idx] = ser;
        }
        let joined = v8_str(scope, &format!("{} {}", pair[0], pair[1]));
        let _ = call_method(scope, el, "setAttribute", &[ak, joined.into()]);
    } else {
        let sv = v8_str(scope, &ser);
        let _ = call_method(scope, el, "setAttribute", &[ak, sv.into()]);
    }
}

unsafe extern "C" fn cb_svg_bool_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(st) = read_slot_obj(scope, global, slot)
        .and_then(|wm| wm_get(scope, wm, args.this().into()))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let def = get_prop(scope, st, "def")
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    let attr_val = get_prop(scope, st, "el")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|el| {
            let ak = get_prop(scope, st, "attr")?;
            call_method(scope, el, "getAttribute", &[ak])
        })
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope));
    let out = match attr_val.as_deref() {
        Some("true") => true,
        Some("false") => false,
        _ => def,
    };
    ReturnValue::from_function_callback_info(info).set(v8::Boolean::new(scope, out).into());
}

unsafe extern "C" fn cb_svg_bool_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(st) = read_slot_obj(scope, global, slot)
        .and_then(|wm| wm_get(scope, wm, args.this().into()))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(el) = get_prop(scope, st, "el").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(ak) = get_prop(scope, st, "attr") else {
        return;
    };
    let ser = if args.get(0).boolean_value(scope) {
        "true"
    } else {
        "false"
    };
    let sv = v8_str(scope, ser);
    let _ = call_method(scope, el, "setAttribute", &[ak, sv.into()]);
}

fn check_svg_brand(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    iface: &str,
    this: Local<'_, v8::Object>,
) -> bool {
    let ok = get_prop(scope, global, iface)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| Local::<v8::Value>::from(this).instance_of(scope, c))
        .unwrap_or(false);
    if !ok {
        throw_type_error(scope, "Illegal invocation");
    }
    ok
}

fn svg_make_view<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    state: Local<'_, v8::Object>,
    el: Local<'s, v8::Object>,
    mem: &SvgFilterMember,
) -> Option<Local<'s, v8::Value>> {
    let ak = v8_str(scope, mem.attr);
    match mem.kind {
        SvgFilterKind::Enum { def, max, kw } => {
            let kw_obj = v8::Object::new(scope);
            for &(k, v) in kw {
                let kv = v8::Integer::new(scope, v);
                set_prop(scope, kw_obj, k, kv.into());
            }
            let dv = v8::Integer::new(scope, def);
            let nl = v8::null(scope);
            let mv = v8::Integer::new(scope, max);
            call_global(
                scope,
                global,
                "__diting_svgAnimEnum",
                &[
                    el.into(),
                    ak.into(),
                    kw_obj.into(),
                    dv.into(),
                    nl.into(),
                    mv.into(),
                ],
            )
        }
        SvgFilterKind::Str => call_global(
            scope,
            global,
            "__diting_svgAnimString",
            &[el.into(), ak.into()],
        ),
        SvgFilterKind::Num { def, pair_idx } => {
            let dv = v8::Number::new(scope, def);
            let pv: Local<v8::Value> = match pair_idx {
                Some(i) => v8::Integer::new(scope, i32::from(i)).into(),
                None => v8::Boolean::new(scope, false).into(),
            };
            call_global(
                scope,
                global,
                "__diting_svgAnimNumber",
                &[el.into(), ak.into(), dv.into(), pv],
            )
        }
        SvgFilterKind::Int { def, pair_idx } => {
            let proto = get_prop(scope, global, "SVGAnimatedInteger")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|c| get_prop(scope, c, "prototype"));
            let obj = v8::Object::new(scope);
            if let Some(p) = proto {
                let _ = obj.set_prototype(scope, p);
            }
            if let Some(wm) =
                get_prop(scope, state, "viewWm").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let vs = v8::Object::new(scope);
                let dv = v8::Integer::new(scope, def);
                let pv: Local<v8::Value> = match pair_idx {
                    Some(i) => v8::Integer::new(scope, i32::from(i)).into(),
                    None => v8::null(scope).into(),
                };
                set_prop(scope, vs, "el", el.into());
                set_prop(scope, vs, "attr", ak.into());
                set_prop(scope, vs, "def", dv.into());
                set_prop(scope, vs, "pi", pv);
                wm_set(scope, wm, obj.into(), vs.into());
            }
            Some(obj.into())
        }
        SvgFilterKind::Bool { def } => {
            let proto = get_prop(scope, global, "SVGAnimatedBoolean")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|c| get_prop(scope, c, "prototype"));
            let obj = v8::Object::new(scope);
            if let Some(p) = proto {
                let _ = obj.set_prototype(scope, p);
            }
            if let Some(wm) =
                get_prop(scope, state, "viewWm").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let vs = v8::Object::new(scope);
                let dv = v8::Boolean::new(scope, def);
                set_prop(scope, vs, "el", el.into());
                set_prop(scope, vs, "attr", ak.into());
                set_prop(scope, vs, "def", dv.into());
                wm_set(scope, wm, obj.into(), vs.into());
            }
            Some(obj.into())
        }
        SvgFilterKind::NumList => call_global(
            scope,
            global,
            "__diting_svgAnimNumberList",
            &[el.into(), ak.into()],
        ),
        SvgFilterKind::Par => call_global(scope, global, "__diting_svgAnimPAR", &[el.into()]),
        SvgFilterKind::Rect => call_global(
            scope,
            global,
            "__diting_svgAnimRect",
            &[el.into(), ak.into()],
        ),
        SvgFilterKind::StrList => call_global(
            scope,
            global,
            "__diting_svgStringList",
            &[el.into(), ak.into()],
        ),
        SvgFilterKind::Len {
            def_val,
            def_unit,
            pct_flag,
        } => {
            let pair = v8::Array::new(scope, 2);
            let v0 = v8::Number::new(scope, def_val);
            let v1 = v8::Integer::new(scope, def_unit);
            pair.set_index(scope, 0, v0.into());
            pair.set_index(scope, 1, v1.into());
            let pf = v8::Boolean::new(scope, pct_flag);
            call_global(
                scope,
                global,
                "__diting_svgAnimLength",
                &[el.into(), ak.into(), pair.into(), pf.into()],
            )
        }
        SvgFilterKind::PlainStr { .. }
        | SvgFilterKind::PlainBool { .. }
        | SvgFilterKind::PlainNum { .. } => None,
    }
}

// Packing: (state_slot << 14) | (iface_idx << 6) | member_idx
// Supports up to 256 interfaces, 64 members per interface, 131k patch slots!
unsafe extern "C" fn cb_svg_filter_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let state_slot = packed >> 14;
    let iface_idx = ((packed >> 6) & 0xFF) as usize;
    let mem_idx = (packed & 0x3F) as usize;
    let Some(host) = EXTRAS_HOST.get() else {
        return;
    };
    let Some(ispec) = host.svg_filters.get(iface_idx) else {
        return;
    };
    let Some(mem) = ispec.members.get(mem_idx) else {
        return;
    };
    let this = args.this();
    if !check_svg_brand(scope, global, ispec.iface, this) {
        return;
    }
    let Some(state) = read_slot_obj(scope, global, state_slot) else {
        return;
    };
    let Some(cache_wm) =
        get_prop(scope, state, "cacheWm").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let bag = match wm_get(scope, cache_wm, this.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        Some(b) => b,
        None => {
            let b = v8::Object::new(scope);
            wm_set(scope, cache_wm, this.into(), b.into());
            b
        }
    };
    if let Some(hit) = get_prop(scope, bag, mem.name) {
        if !hit.is_null_or_undefined() && hit.boolean_value(scope) {
            ReturnValue::from_function_callback_info(info).set(hit);
            return;
        }
    }
    if let Some(val) = svg_make_view(scope, global, state, this, mem) {
        set_prop(scope, bag, mem.name, val);
        ReturnValue::from_function_callback_info(info).set(val);
    }
}

unsafe extern "C" fn cb_svg_filter_plain_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let state_slot = packed >> 14;
    let iface_idx = ((packed >> 6) & 0xFF) as usize;
    let mem_idx = (packed & 0x3F) as usize;
    let Some(host) = EXTRAS_HOST.get() else {
        return;
    };
    let Some(ispec) = host.svg_filters.get(iface_idx) else {
        return;
    };
    let Some(mem) = ispec.members.get(mem_idx) else {
        return;
    };
    let this = args.this();
    if !check_svg_brand(scope, global, ispec.iface, this) {
        return;
    }
    if let Some(ov) = read_slot_obj(scope, global, state_slot)
        .and_then(|st| get_prop(scope, st, "plainWm"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|wm| wm_get(scope, wm, this.into()))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|bag| get_prop(scope, bag, mem.name))
    {
        if !ov.is_undefined() {
            ReturnValue::from_function_callback_info(info).set(ov);
            return;
        }
    }
    let nk = v8_str(scope, mem.name);
    let out: Local<v8::Value> = match mem.kind {
        SvgFilterKind::PlainBool { .. } => {
            let b = call_method(scope, this, "hasAttribute", &[nk.into()])
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false);
            v8::Boolean::new(scope, b).into()
        }
        SvgFilterKind::PlainStr { def } => {
            match call_method(scope, this, "getAttribute", &[nk.into()]) {
                Some(v) if !v.is_null() => v,
                _ => v8_str(scope, def).into(),
            }
        }
        SvgFilterKind::PlainNum { def } => {
            match call_method(scope, this, "getAttribute", &[nk.into()]) {
                Some(v) if !v.is_null() => {
                    let n = v.number_value(scope).unwrap_or(def);
                    v8::Number::new(scope, if n.is_finite() { n } else { def }).into()
                }
                _ => v8::Number::new(scope, def).into(),
            }
        }
        _ => v8::undefined(scope).into(),
    };
    ReturnValue::from_function_callback_info(info).set(out);
}

unsafe extern "C" fn cb_svg_filter_plain_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let state_slot = packed >> 14;
    let iface_idx = ((packed >> 6) & 0xFF) as usize;
    let mem_idx = (packed & 0x3F) as usize;
    let Some(host) = EXTRAS_HOST.get() else {
        return;
    };
    let Some(ispec) = host.svg_filters.get(iface_idx) else {
        return;
    };
    let Some(mem) = ispec.members.get(mem_idx) else {
        return;
    };
    let this = args.this();
    if !check_svg_brand(scope, global, ispec.iface, this) {
        return;
    }
    let nk = v8_str(scope, mem.name);
    let val = args.get(0);
    match mem.kind {
        SvgFilterKind::PlainBool { .. } => {
            if val.boolean_value(scope) {
                let empty = v8_str(scope, "");
                let _ = call_method(scope, this, "setAttribute", &[nk.into(), empty.into()]);
            } else {
                let _ = call_method(scope, this, "removeAttribute", &[nk.into()]);
            }
        }
        SvgFilterKind::PlainStr { .. } => {
            let s = val.to_rust_string_lossy(scope);
            let sv = v8_str(scope, &s);
            let _ = call_method(scope, this, "setAttribute", &[nk.into(), sv.into()]);
        }
        SvgFilterKind::PlainNum { .. } => {
            let n = val.number_value(scope).unwrap_or(0.0);
            let nv = v8::Number::new(scope, if n.is_finite() { n } else { 0.0 });
            if let Some(pwm) = read_slot_obj(scope, global, state_slot)
                .and_then(|st| get_prop(scope, st, "plainWm"))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let bag = match wm_get(scope, pwm, this.into())
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    Some(b) => b,
                    None => {
                        let b = v8::Object::new(scope);
                        wm_set(scope, pwm, this.into(), b.into());
                        b
                    }
                };
                set_prop(scope, bag, mem.name, nv.into());
            }
        }
        _ => {}
    }
}

fn def_marked_acc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    proto: Local<'_, v8::Object>,
    name: &str,
    get_cb: RawCb,
    set_cb: Option<RawCb>,
    data: Local<'s, v8::Value>,
) {
    let g = mk_fn(scope, get_cb, &format!("get {name}"), 0, data);
    let _ = call_global(scope, global, "__diting_markNative", &[g.into()]);
    let s_val: Local<v8::Value> = match set_cb {
        Some(scb) => {
            let s = mk_fn(scope, scb, &format!("set {name}"), 1, data);
            let _ = call_global(scope, global, "__diting_markNative", &[s.into()]);
            s.into()
        }
        None => v8::undefined(scope).into(),
    };
    let k = v8_str(scope, name);
    let mut d = v8::PropertyDescriptor::new_from_get_set(g.into(), s_val);
    d.set_enumerable(true);
    d.set_configurable(true);
    let _ = proto.define_property(scope, k.into(), &d);
}

pub fn install_svg_filters(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(host) = EXTRAS_HOST.get() else {
        return;
    };
    let Some(view_wm) = new_wm(scope, global) else {
        return;
    };
    let Some(cache_wm) = new_wm(scope, global) else {
        return;
    };
    let Some(plain_wm) = new_wm(scope, global) else {
        return;
    };

    let view_slot = alloc_patch_slot(scope, global, view_wm.into());
    let view_slot_v: Local<v8::Value> = v8::Integer::new(scope, view_slot).into();

    // Install SVGAnimatedInteger & SVGAnimatedBoolean baseVal/animVal accessors
    if let Some(ip) = get_prop(scope, global, "SVGAnimatedInteger")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        def_marked_acc(
            scope,
            global,
            ip,
            "baseVal",
            cb_svg_int_get,
            Some(cb_svg_int_set),
            view_slot_v,
        );
        def_marked_acc(
            scope,
            global,
            ip,
            "animVal",
            cb_svg_int_get,
            None,
            view_slot_v,
        );
    }
    if let Some(bp) = get_prop(scope, global, "SVGAnimatedBoolean")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        def_marked_acc(
            scope,
            global,
            bp,
            "baseVal",
            cb_svg_bool_get,
            Some(cb_svg_bool_set),
            view_slot_v,
        );
        def_marked_acc(
            scope,
            global,
            bp,
            "animVal",
            cb_svg_bool_get,
            None,
            view_slot_v,
        );
    }

    let state = v8::Object::new(scope);
    set_prop(scope, state, "viewWm", view_wm.into());
    set_prop(scope, state, "cacheWm", cache_wm.into());
    set_prop(scope, state, "plainWm", plain_wm.into());
    let state_slot = alloc_patch_slot(scope, global, state.into());

    let obj_ctor =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok());

    for (ii, ispec) in host.svg_filters.iter().enumerate() {
        let Some(proto) = get_prop(scope, global, ispec.iface)
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            .and_then(|c| get_prop(scope, c.into(), "prototype"))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        // Clear existing configurable accessor properties (except constructor)
        let own_args = v8::GetPropertyNamesArgsBuilder::new()
            .mode(v8::KeyCollectionMode::OwnOnly)
            .property_filter(v8::PropertyFilter::ALL_PROPERTIES)
            .build();
        if let (Some(keys), Some(oc)) = (proto.get_own_property_names(scope, own_args), obj_ctor) {
            for ki in 0..keys.length() {
                let Some(kv) = keys.get_index(scope, ki) else {
                    continue;
                };
                if kv.is_symbol() {
                    continue;
                }
                let ks = kv.to_rust_string_lossy(scope);
                if ks == "constructor" {
                    continue;
                }
                if let Some(desc) =
                    call_method(scope, oc, "getOwnPropertyDescriptor", &[proto.into(), kv])
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let cfg = get_prop(scope, desc, "configurable")
                        .map(|v| v.boolean_value(scope))
                        .unwrap_or(false);
                    let has_acc = get_prop(scope, desc, "get")
                        .map(|v| v.boolean_value(scope))
                        .unwrap_or(false)
                        || get_prop(scope, desc, "set")
                            .map(|v| v.boolean_value(scope))
                            .unwrap_or(false);
                    if cfg && has_acc {
                        let _ = proto.delete(scope, kv);
                    }
                }
            }
        }
        // Define reflectors in Chrome order
        for (mi, mem) in ispec.members.iter().enumerate() {
            let packed: Local<v8::Value> =
                v8::Integer::new(scope, (state_slot << 14) | ((ii as i32) << 6) | (mi as i32))
                    .into();
            match mem.kind {
                SvgFilterKind::PlainStr { .. }
                | SvgFilterKind::PlainBool { .. }
                | SvgFilterKind::PlainNum { .. } => {
                    def_marked_acc(
                        scope,
                        global,
                        proto,
                        mem.name,
                        cb_svg_filter_plain_get,
                        Some(cb_svg_filter_plain_set),
                        packed,
                    );
                }
                _ => {
                    def_marked_acc(
                        scope,
                        global,
                        proto,
                        mem.name,
                        cb_svg_filter_get,
                        None,
                        packed,
                    );
                }
            }
        }
        // Move `constructor` to the end
        if let Some(oc) = obj_ctor {
            let ck = v8_str(scope, "constructor");
            if let Some(cd) = call_method(
                scope,
                oc,
                "getOwnPropertyDescriptor",
                &[proto.into(), ck.into()],
            )
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let cfg = get_prop(scope, cd, "configurable")
                    .map(|v| v.boolean_value(scope))
                    .unwrap_or(false);
                if cfg {
                    let _ = proto.delete(scope, ck.into());
                    let _ = call_method(
                        scope,
                        oc,
                        "defineProperty",
                        &[proto.into(), ck.into(), cd.into()],
                    );
                }
            }
        }
    }
}
