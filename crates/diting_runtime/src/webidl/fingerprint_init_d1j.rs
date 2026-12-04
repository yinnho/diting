//! Phase D1j: Persona fingerprint generator and per-realm `__diting_init` initializer.
//!
//! Replaces:
//! - `fingerprint.js`
//! - `diting_init.js`

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::dom_shims_d1c::install_hidden_val;
use super::dom_wrap_sel_d1h::mk_fn;
use super::finalize_window::{make_native_fn, RawCb};
use super::tail_dom_canvas::{alloc_patch_slot, read_patch_slot};

pub(crate) fn fingerprint_init_d1j_external_refs() -> [RawCb; 12] {
    [
        cb_fp_seed_get,
        cb_fp_seed_set,
        cb_fp_cache_get,
        cb_fp_cache_set,
        cb_fp_rand,
        cb_fp_platform,
        cb_get_fp,
        cb_fp,
        cb_diting_init,
        cb_gopn_wrap,
        cb_keys_wrap,
        cb_gopds_wrap,
    ]
}

// =========================================================================
// Static persona pools in .rodata (zero snapshot heap bloat)
// =========================================================================

struct PersonaPool {
    gpu: &'static [&'static str],
    hw: &'static [(&'static str, i32)],
    mem: &'static [&'static [i32]],
    vendor: &'static [&'static str],
    platform_version: &'static str,
    screens: &'static [(i32, i32)],
    dprs: &'static [f64],
}

const WIN_POOL: PersonaPool = PersonaPool {
    gpu: &[
        "ANGLE (NVIDIA, NVIDIA GeForce RTX 3060 Direct3D11 vs_5_0 ps_5_0, D3D11)",
        "ANGLE (NVIDIA, NVIDIA GeForce GTX 1660 SUPER Direct3D11 vs_5_0 ps_5_0, D3D11)",
        "ANGLE (NVIDIA, NVIDIA GeForce RTX 2070 SUPER Direct3D11 vs_5_0 ps_5_0, D3D11)",
        "ANGLE (Intel, Intel(R) UHD Graphics 630 Direct3D11 vs_5_0 ps_5_0, D3D11)",
        "ANGLE (Intel, Intel(R) Iris(R) Xe Graphics Direct3D11 vs_5_0 ps_5_0, D3D11)",
        "ANGLE (AMD, AMD Radeon RX 580 Direct3D11 vs_5_0 ps_5_0, D3D11)",
        "ANGLE (AMD, AMD Radeon RX 6700 XT Direct3D11 vs_5_0 ps_5_0, D3D11)",
        "ANGLE (NVIDIA, NVIDIA GeForce RTX 4070 Direct3D11 vs_5_0 ps_5_0, D3D11)",
        "ANGLE (NVIDIA, NVIDIA GeForce GTX 1080 Ti Direct3D11 vs_5_0 ps_5_0, D3D11)",
        "ANGLE (Intel, Intel(R) UHD Graphics 770 Direct3D11 vs_5_0 ps_5_0, D3D11)",
        "ANGLE (AMD, AMD Radeon RX 5700 XT Direct3D11 vs_5_0 ps_5_0, D3D11)",
        "ANGLE (NVIDIA, NVIDIA GeForce RTX 3080 Direct3D11 vs_5_0 ps_5_0, D3D11)",
    ],
    hw: &[
        ("x86", 12),
        ("x86", 12),
        ("x86", 16),
        ("x86", 8),
        ("x86", 8),
        ("x86", 16),
        ("x86", 12),
        ("x86", 16),
        ("x86", 16),
        ("x86", 12),
        ("x86", 16),
        ("x86", 16),
    ],
    mem: &[
        &[16, 32],
        &[16, 32],
        &[16, 32],
        &[8, 16],
        &[8, 16],
        &[8, 16],
        &[16, 32],
        &[16, 32],
        &[16, 32],
        &[16, 32],
        &[16, 32],
        &[16, 32],
    ],
    vendor: &[
        "Google Inc. (NVIDIA)",
        "Google Inc. (NVIDIA)",
        "Google Inc. (NVIDIA)",
        "Google Inc. (Intel)",
        "Google Inc. (Intel)",
        "Google Inc. (AMD)",
        "Google Inc. (AMD)",
        "Google Inc. (NVIDIA)",
        "Google Inc. (NVIDIA)",
        "Google Inc. (Intel)",
        "Google Inc. (AMD)",
        "Google Inc. (NVIDIA)",
    ],
    platform_version: "15.0.0",
    screens: &[
        (1920, 1080),
        (2560, 1440),
        (1366, 768),
        (1536, 864),
        (1440, 900),
        (1680, 1050),
        (1280, 720),
        (3840, 2160),
    ],
    dprs: &[1.0, 1.0, 1.0, 1.25, 1.0, 1.0, 1.0, 1.0],
};

const MAC_POOL: PersonaPool = PersonaPool {
    gpu: &[
        "ANGLE (Apple, ANGLE Metal Renderer: Apple M1, Unspecified Version)",
        "ANGLE (Apple, ANGLE Metal Renderer: Apple M2, Unspecified Version)",
        "ANGLE (Apple, ANGLE Metal Renderer: Apple M2 Pro, Unspecified Version)",
        "ANGLE (Apple, ANGLE Metal Renderer: Apple M3, Unspecified Version)",
        "ANGLE (Apple, ANGLE Metal Renderer: Apple M3 Pro, Unspecified Version)",
        "ANGLE (Apple, ANGLE Metal Renderer: Apple M4, Unspecified Version)",
        "ANGLE (Intel, Intel(R) Iris(TM) Plus Graphics 645, OpenGL 4.1)",
    ],
    hw: &[
        ("arm", 8),
        ("arm", 8),
        ("arm", 10),
        ("arm", 8),
        ("arm", 12),
        ("arm", 10),
        ("x86", 4),
    ],
    mem: &[
        &[8, 16],
        &[8, 16],
        &[16, 32],
        &[8, 16],
        &[16, 32],
        &[16, 32],
        &[8, 16],
    ],
    vendor: &[
        "Google Inc. (Apple)",
        "Google Inc. (Apple)",
        "Google Inc. (Apple)",
        "Google Inc. (Apple)",
        "Google Inc. (Apple)",
        "Google Inc. (Apple)",
        "Google Inc. (Intel)",
    ],
    platform_version: "15.2.0",
    screens: &[
        (1512, 982),
        (1728, 1117),
        (1440, 900),
        (1920, 1080),
        (2560, 1440),
    ],
    dprs: &[2.0, 2.0, 2.0, 1.0, 1.0],
};

const LINUX_POOL: PersonaPool = PersonaPool {
    gpu: &[
        "ANGLE (Intel, Mesa Intel(R) UHD Graphics 630 (CML GT2), OpenGL 4.6 (Core Profile) Mesa 23.2.1)",
        "ANGLE (Intel, Mesa Intel(R) Iris(R) Xe Graphics (TGL GT2), OpenGL 4.6 (Core Profile) Mesa 23.2.1)",
        "ANGLE (AMD, AMD Radeon RX 6700 XT (navi22, LLVM 15.0.7, DRM 3.54, LLVM 15.0.7), OpenGL 4.6 (Core Profile) Mesa 23.2.1)",
        "ANGLE (NVIDIA, NVIDIA GeForce RTX 3060/PCIe/SSE2, OpenGL 4.6.0 NVIDIA 535.183.01)",
    ],
    hw: &[("x86", 12), ("x86", 8), ("x86", 16), ("x86", 12)],
    mem: &[&[8, 16], &[8, 16], &[16, 32], &[16, 32]],
    vendor: &[
        "Google Inc. (Intel)",
        "Google Inc. (Intel)",
        "Google Inc. (AMD)",
        "Google Inc. (NVIDIA)",
    ],
    platform_version: "6.8.0",
    screens: &[
        (1920, 1080),
        (2560, 1440),
        (1366, 768),
        (3840, 2160),
        (1680, 1050),
    ],
    dprs: &[1.0, 1.0, 1.0, 1.0, 1.0],
};

const EXTRA_HIDE: &[&str] = &[
    "makeKey",
    "keyBytes",
    "ecdsaUnflat",
    "ecMaterial",
    "requireEcdsaUsages",
    "ecUsagesFor",
    "normalizeAlgo",
    "normalizeHash",
    "b64urlToBytes",
    "bytesToB64url",
    "runOp",
    "keyAlgorithmFor",
    "checkUsageStrings",
    "checkKeyUsages",
    "jwkRequire",
    "jwkMemberBytes",
    "jwkValidateCommon",
    "requireHashParam",
    "rsaFace",
    "rsaUnflat",
    "rsaMaterial",
    "rsaImportKey",
    "rsaGenerateKey",
    "subtleCipher",
    "checkUsages",
];

const JS_BUILTINS: &[&str] = &[
    "Object",
    "Function",
    "Array",
    "String",
    "Number",
    "Boolean",
    "Symbol",
    "BigInt",
    "Date",
    "RegExp",
    "Promise",
    "Proxy",
    "Map",
    "Set",
    "WeakMap",
    "WeakSet",
    "WeakRef",
    "FinalizationRegistry",
    "ArrayBuffer",
    "SharedArrayBuffer",
    "DataView",
    "Atomics",
    "Intl",
    "WebAssembly",
    "Error",
    "EvalError",
    "RangeError",
    "ReferenceError",
    "SyntaxError",
    "TypeError",
    "URIError",
    "AggregateError",
    "Int8Array",
    "Uint8Array",
    "Uint8ClampedArray",
    "Int16Array",
    "Uint16Array",
    "Int32Array",
    "Uint32Array",
    "Float16Array",
    "Float32Array",
    "Float64Array",
    "BigInt64Array",
    "BigUint64Array",
    "Iterator",
];

fn fp_rand_pure(seed: i32, salt: i32) -> f64 {
    let mut h = seed ^ salt;
    h = (h ^ ((h as u32) >> 16) as i32).wrapping_mul(0x45d9f3b);
    h = (h ^ ((h as u32) >> 13) as i32).wrapping_mul(0x45d9f3b);
    let u = (h ^ ((h as u32) >> 16) as i32) as u32;
    (u as f64) / (0xFFFF_FFFFu32 as f64)
}

fn fp_platform_str(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> &'static str {
    let ua = get_prop(scope, global, "__diting_ua")
        .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if ua.contains("Windows") {
        "win"
    } else if ua.contains("Macintosh") || ua.contains("Mac OS X") {
        "mac"
    } else {
        "linux"
    }
}

fn fp_state_arr<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
) -> Option<Local<'s, v8::Array>> {
    read_patch_slot(scope, global, slot).and_then(|v| Local::<v8::Array>::try_from(v).ok())
}

fn read_seed(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>, slot: i32) -> i32 {
    fp_state_arr(scope, global, slot)
        .and_then(|a| a.get_index(scope, 0))
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0)
}

fn get_or_build_fp<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
) -> Local<'s, v8::Object> {
    let plat = fp_platform_str(scope, global);
    if let Some(arr) = fp_state_arr(scope, global, slot) {
        if let Some(cached) = arr
            .get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let cp = get_prop(scope, cached, "platform")
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if cp == plat {
                return cached;
            }
        }
    }
    let seed = read_seed(scope, global, slot);
    let pool = match plat {
        "win" => &WIN_POOL,
        "mac" => &MAC_POOL,
        _ => &LINUX_POOL,
    };
    let idx =
        ((fp_rand_pure(seed, 42) * pool.gpu.len() as f64).floor() as usize).min(pool.gpu.len() - 1);
    let s_idx = ((fp_rand_pure(seed, 300) * pool.screens.len() as f64).floor() as usize)
        .min(pool.screens.len() - 1);
    let chars = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut cfp = String::from("data:image/png;base64,iVBORw0KGgoAAAANSUhEUg");
    for i in 0..40 {
        let ci = ((fp_rand_pure(seed, 500 + i) * 64.0).floor() as usize).min(63);
        cfp.push(chars[ci] as char);
    }
    cfp.push_str("==");
    let mem_opts = pool.mem[idx];
    let mem_idx = ((fp_rand_pure(seed, 401) * mem_opts.len() as f64).floor() as usize)
        .min(mem_opts.len() - 1);

    let obj = v8::Object::new(scope);
    let v_plat = v8_str(scope, plat);
    set_prop(scope, obj, "platform", v_plat.into());
    let v_gpu = v8_str(scope, pool.gpu[idx]);
    set_prop(scope, obj, "gpu", v_gpu.into());
    let v_vendor = v8_str(scope, pool.vendor[idx]);
    set_prop(scope, obj, "gpuVendor", v_vendor.into());
    let v_arch = v8_str(scope, pool.hw[idx].0);
    set_prop(scope, obj, "arch", v_arch.into());
    let v_hw = v8::Integer::new(scope, pool.hw[idx].1);
    set_prop(scope, obj, "hw", v_hw.into());
    let v_bit = v8_str(scope, "64");
    set_prop(scope, obj, "bitness", v_bit.into());
    let v_mem = v8::Integer::new(scope, mem_opts[mem_idx]);
    set_prop(scope, obj, "mem", v_mem.into());
    let v_pv = v8_str(scope, pool.platform_version);
    set_prop(scope, obj, "platformVersion", v_pv.into());
    let scr = v8::Array::new(scope, 2);
    let sw = v8::Integer::new(scope, pool.screens[s_idx].0);
    let sh = v8::Integer::new(scope, pool.screens[s_idx].1);
    scr.set_index(scope, 0, sw.into());
    scr.set_index(scope, 1, sh.into());
    set_prop(scope, obj, "screen", scr.into());
    let v_dpr = v8::Number::new(scope, pool.dprs[s_idx]);
    set_prop(scope, obj, "dpr", v_dpr.into());
    let v_lat = v8::Number::new(scope, 0.002 + fp_rand_pure(seed, 100) * 0.008);
    set_prop(scope, obj, "audioBaseLatency", v_lat.into());
    let sr = if (fp_rand_pure(seed, 101) * 2.0).floor() as i32 == 0 {
        44100
    } else {
        48000
    };
    let v_sr = v8::Integer::new(scope, sr);
    set_prop(scope, obj, "audioSampleRate", v_sr.into());
    let v_ct = v8::Number::new(scope, -24.0 + (fp_rand_pure(seed, 102) - 0.5) * 4.0);
    set_prop(scope, obj, "compThreshold", v_ct.into());
    let v_ck = v8::Number::new(scope, 30.0 + (fp_rand_pure(seed, 103) - 0.5) * 4.0);
    set_prop(scope, obj, "compKnee", v_ck.into());
    let v_cr = v8::Number::new(scope, 12.0 + (fp_rand_pure(seed, 104) - 0.5) * 4.0);
    set_prop(scope, obj, "compRatio", v_cr.into());
    let v_bl = v8::Number::new(scope, 0.5 + fp_rand_pure(seed, 200) * 0.5);
    set_prop(scope, obj, "batteryLevel", v_bl.into());
    let v_bc = v8::Boolean::new(scope, fp_rand_pure(seed, 201) > 0.3);
    set_prop(scope, obj, "batteryCharging", v_bc.into());
    let v_cfp = v8_str(scope, &cfp);
    set_prop(scope, obj, "canvasFingerprint", v_cfp.into());

    if let Some(arr) = fp_state_arr(scope, global, slot) {
        arr.set_index(scope, 1, obj.into());
    }
    obj
}

// =========================================================================
// Fingerprint callbacks
// =========================================================================

unsafe extern "C" fn cb_fp_seed_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    if let Some(val) = fp_state_arr(scope, global, slot).and_then(|a| a.get_index(scope, 0)) {
        rv.set(val);
    } else {
        rv.set(v8::Integer::new(scope, 0).into());
    }
}

unsafe extern "C" fn cb_fp_seed_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    if let Some(arr) = fp_state_arr(scope, global, slot) {
        arr.set_index(scope, 0, args.get(0));
    }
}

unsafe extern "C" fn cb_fp_cache_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    if let Some(val) = fp_state_arr(scope, global, slot).and_then(|a| a.get_index(scope, 1)) {
        rv.set(val);
    } else {
        rv.set(v8::null(scope).into());
    }
}

unsafe extern "C" fn cb_fp_cache_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    if let Some(arr) = fp_state_arr(scope, global, slot) {
        arr.set_index(scope, 1, args.get(0));
    }
}

unsafe extern "C" fn cb_fp_rand(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let seed = read_seed(scope, global, slot);
    let salt_v = args.get(0);
    let salt = if salt_v.boolean_value(scope) {
        salt_v.int32_value(scope).unwrap_or(0)
    } else {
        0
    };
    rv.set(v8::Number::new(scope, fp_rand_pure(seed, salt)).into());
}

unsafe extern "C" fn cb_fp_platform(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let p = fp_platform_str(scope, global);
    rv.set(v8_str(scope, p).into());
}

unsafe extern "C" fn cb_get_fp(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let obj = get_or_build_fp(scope, global, slot);
    rv.set(obj.into());
}

unsafe extern "C" fn cb_fp(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let obj = get_or_build_fp(scope, global, slot);
    let key = args.get(0);
    if let Some(val) = obj.get(scope, key) {
        rv.set(val);
    } else {
        rv.set(v8::undefined(scope).into());
    }
}

fn def_hidden_live_acc(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
    getter: RawCb,
    setter: RawCb,
    slot: i32,
) {
    let k = v8_str(scope, name);
    if global.has_own_property(scope, k.into()).unwrap_or(false) {
        return;
    }
    let data: Local<v8::Value> = v8::Integer::new(scope, slot).into();
    let g = mk_fn(scope, getter, "", 0, data);
    let s = mk_fn(scope, setter, "", 1, data);
    let desc = v8::Object::new(scope);
    set_prop(scope, desc, "get", g.into());
    set_prop(scope, desc, "set", s.into());
    let f = v8::Boolean::new(scope, false);
    let t = v8::Boolean::new(scope, true);
    set_prop(scope, desc, "enumerable", f.into());
    set_prop(scope, desc, "configurable", t.into());
    if let Some(oc) =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let _ = call_method(
            scope,
            oc,
            "defineProperty",
            &[global.into(), k.into(), desc.into()],
        );
    }
    if let Some(hl) = get_prop(scope, global, "__diting_hide_list")
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        let len = hl.length();
        hl.set_index(scope, len, k.into());
    }
}

pub fn install_fingerprint(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let state = v8::Array::new(scope, 2);
    let zero = v8::Integer::new(scope, 0);
    let null_v = v8::null(scope);
    state.set_index(scope, 0, zero.into());
    state.set_index(scope, 1, null_v.into());
    let slot = alloc_patch_slot(scope, global, state.into());
    let data: Local<v8::Value> = v8::Integer::new(scope, slot).into();

    let fn_fp = mk_fn(scope, cb_fp, "_fp", 1, data);
    let fn_plat = mk_fn(scope, cb_fp_platform, "_fpPlatform", 0, data);
    let fn_rand = mk_fn(scope, cb_fp_rand, "_fpRand", 1, data);
    let fn_get = mk_fn(scope, cb_get_fp, "_getFp", 0, data);

    install_hidden_val(scope, global, "_fp", fn_fp.into());
    def_hidden_live_acc(
        scope,
        global,
        "_fpCache",
        cb_fp_cache_get,
        cb_fp_cache_set,
        slot,
    );
    install_hidden_val(scope, global, "_fpPlatform", fn_plat.into());
    install_hidden_val(scope, global, "_fpRand", fn_rand.into());
    def_hidden_live_acc(
        scope,
        global,
        "_fpSeed",
        cb_fp_seed_get,
        cb_fp_seed_set,
        slot,
    );
    install_hidden_val(scope, global, "_getFp", fn_get.into());
}

// =========================================================================
// diting_init.js: __diting_init + enumeration-boundary hide belt
// =========================================================================

fn is_internal_name(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    state: Local<'_, v8::Array>,
    val: Local<'_, v8::Value>,
) -> bool {
    if !val.is_string() {
        return false;
    }
    let s = val.to_rust_string_lossy(scope);
    if EXTRA_HIDE.contains(&s.as_str()) {
        return true;
    }
    if s.contains("diting") || s.contains("Diting") || s == "__bootstrap" {
        return true;
    }
    if s.starts_with("__") {
        return true;
    }
    let hide_set = match state
        .get_index(scope, 5)
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    {
        Some(hs) => hs,
        None => {
            let hs = v8::Set::new(scope);
            if let Some(list) = get_prop(scope, global, "__diting_hide_list")
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                let len = list.length();
                for i in 0..len {
                    if let Some(item) = list.get_index(scope, i) {
                        let _ = hs.add(scope, item);
                    }
                }
            }
            state.set_index(scope, 5, hs.into());
            hs
        }
    };
    hide_set.has(scope, val).unwrap_or(false)
}

fn is_on_priv_name(s: &str) -> bool {
    let Some(rest) = s.strip_prefix("_on") else {
        return false;
    };
    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_lowercase())
}

fn hide_underscore<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    arr: Local<'s, v8::Array>,
) -> Local<'s, v8::Array> {
    let len = arr.length();
    let out = v8::Array::new(scope, 0);
    let mut oi = 0u32;
    for i in 0..len {
        let Some(v) = arr.get_index(scope, i) else {
            continue;
        };
        if v.is_string() {
            let s = v.to_rust_string_lossy(scope);
            if s.starts_with('_') {
                continue;
            }
        }
        out.set_index(scope, oi, v);
        oi += 1;
    }
    out
}

fn should_hide_instance_name(
    scope: &mut v8::PinScope<'_, '_>,
    int_set: Option<Local<'_, v8::Set>>,
    acc_privs: Option<Local<'_, v8::Set>>,
    v: Local<'_, v8::Value>,
) -> bool {
    if !v.is_string() {
        return false;
    }
    let Some(set) = int_set else {
        return false;
    };
    if set.has(scope, v).unwrap_or(false) {
        return true;
    }
    if let Some(ap) = acc_privs {
        if ap.has(scope, v).unwrap_or(false) {
            return true;
        }
    }
    let s = v.to_rust_string_lossy(scope);
    is_on_priv_name(&s)
}

fn hide_internal_on_instance<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    arr: Local<'s, v8::Array>,
) -> Local<'s, v8::Array> {
    let int_set = get_prop(scope, global, "__diting_internal_names")
        .and_then(|v| Local::<v8::Set>::try_from(v).ok());
    if int_set.is_none() {
        return arr;
    }
    let acc_privs = get_prop(scope, global, "__diting_accPrivs")
        .and_then(|v| Local::<v8::Set>::try_from(v).ok());
    let len = arr.length();
    let out = v8::Array::new(scope, 0);
    let mut oi = 0u32;
    for i in 0..len {
        let Some(v) = arr.get_index(scope, i) else {
            continue;
        };
        if !should_hide_instance_name(scope, int_set, acc_privs, v) {
            out.set_index(scope, oi, v);
            oi += 1;
        }
    }
    out
}

fn weakset_has(
    scope: &mut v8::PinScope<'_, '_>,
    ws: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
) -> bool {
    call_method(scope, ws, "has", &[val])
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
}

fn hide_on<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    state: Local<'s, v8::Array>,
    target: Local<'s, v8::Value>,
    names: Local<'s, v8::Array>,
) -> Local<'s, v8::Array> {
    if target.strict_equals(global.into()) {
        let len = names.length();
        let out = v8::Array::new(scope, 0);
        let mut oi = 0u32;
        for i in 0..len {
            let Some(v) = names.get_index(scope, i) else {
                continue;
            };
            if !is_internal_name(scope, global, state, v) {
                out.set_index(scope, oi, v);
                oi += 1;
            }
        }
        return out;
    }
    if target.is_null() || (!target.is_object() && !target.is_function()) {
        return names;
    }
    let Some(ws) = state
        .get_index(scope, 4)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return names;
    };
    if weakset_has(scope, ws, target) {
        return hide_underscore(scope, names);
    }
    if target.is_object() && !target.is_function() {
        if let Some(oc) =
            get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let pr = {
                v8::tc_scope!(let tc, scope);
                call_method(tc, oc, "getPrototypeOf", &[target])
            };
            if let Some(p) = pr {
                if !p.is_null() && weakset_has(scope, ws, p) {
                    return hide_internal_on_instance(scope, global, names);
                }
            }
        }
    }
    names
}

fn unpack_wrap_slot(data: i32) -> (i32, u32) {
    (data >> 3, (data & 7) as u32)
}

unsafe extern "C" fn cb_gopn_wrap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let (slot, orig_idx) = unpack_wrap_slot(args.data().int32_value(scope).unwrap_or(0));
    let global = scope.get_current_context().global(scope);
    let Some(state) = fp_state_arr(scope, global, slot) else {
        return;
    };
    let Some(orig) = state
        .get_index(scope, orig_idx)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let target = args.get(0);
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let Some(res) = orig.call(scope, undef, &[target]) else {
        return;
    };
    if let Ok(arr) = Local::<v8::Array>::try_from(res) {
        rv.set(hide_on(scope, global, state, target, arr).into());
    } else {
        rv.set(res);
    }
}

unsafe extern "C" fn cb_keys_wrap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some(state) = fp_state_arr(scope, global, slot) else {
        return;
    };
    let Some(orig) = state
        .get_index(scope, 2)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let target = args.get(0);
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let Some(res) = orig.call(scope, undef, &[target]) else {
        return;
    };
    if let Ok(arr) = Local::<v8::Array>::try_from(res) {
        rv.set(hide_on(scope, global, state, target, arr).into());
    } else {
        rv.set(res);
    }
}

unsafe extern "C" fn cb_gopds_wrap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some(state) = fp_state_arr(scope, global, slot) else {
        return;
    };
    let Some(orig_gopds) = state
        .get_index(scope, 3)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let Some(orig_gopn) = state
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let target = args.get(0);
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let Some(all_val) = orig_gopds.call(scope, undef, &[target]) else {
        return;
    };
    let Ok(all_obj) = Local::<v8::Object>::try_from(all_val) else {
        rv.set(all_val);
        return;
    };
    let Some(all_names) = orig_gopn
        .call(scope, undef, &[all_obj.into()])
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        rv.set(all_val);
        return;
    };
    let nlen = all_names.length();
    if target.strict_equals(global.into()) {
        for i in 0..nlen {
            if let Some(k) = all_names.get_index(scope, i) {
                if is_internal_name(scope, global, state, k) {
                    all_obj.delete(scope, k);
                }
            }
        }
    } else if (!target.is_null() && target.is_object()) || target.is_function() {
        if let Some(ws) = state
            .get_index(scope, 4)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let is_iface = weakset_has(scope, ws, target);
            let mut is_inst = false;
            if !is_iface && target.is_object() && !target.is_function() {
                if let Some(oc) = get_prop(scope, global, "Object")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let pr = {
                        v8::tc_scope!(let tc, scope);
                        call_method(tc, oc, "getPrototypeOf", &[target])
                    };
                    if let Some(p) = pr {
                        if !p.is_null() && weakset_has(scope, ws, p) {
                            is_inst = true;
                        }
                    }
                }
            }
            if is_iface {
                for i in 0..nlen {
                    if let Some(k) = all_names.get_index(scope, i) {
                        if k.is_string() && k.to_rust_string_lossy(scope).starts_with('_') {
                            all_obj.delete(scope, k);
                        }
                    }
                }
            } else if is_inst {
                let int_set = get_prop(scope, global, "__diting_internal_names")
                    .and_then(|v| Local::<v8::Set>::try_from(v).ok());
                let acc_privs = get_prop(scope, global, "__diting_accPrivs")
                    .and_then(|v| Local::<v8::Set>::try_from(v).ok());
                for i in 0..nlen {
                    if let Some(k) = all_names.get_index(scope, i) {
                        if should_hide_instance_name(scope, int_set, acc_privs, k) {
                            all_obj.delete(scope, k);
                        }
                    }
                }
            }
        }
    }
    rv.set(all_val);
}

fn patch_enum_fn(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target_obj: Local<'_, v8::Object>,
    key: &str,
    cb: RawCb,
    data_i32: i32,
) {
    let data: Local<v8::Value> = v8::Integer::new(scope, data_i32).into();
    let f = mk_fn(scope, cb, key, 1, data);
    let _ = call_global(scope, global, "_markNative", &[f.into()]);
    let desc = v8::Object::new(scope);
    set_prop(scope, desc, "value", f.into());
    let t = v8::Boolean::new(scope, true);
    let fl = v8::Boolean::new(scope, false);
    set_prop(scope, desc, "writable", t.into());
    set_prop(scope, desc, "enumerable", fl.into());
    set_prop(scope, desc, "configurable", t.into());
    if let Some(oc) =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let k = v8_str(scope, key);
        v8::tc_scope!(let tc, scope);
        let _ = call_method(
            tc,
            oc,
            "defineProperty",
            &[target_obj.into(), k.into(), desc.into()],
        );
    }
}

fn js_math_random(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> f64 {
    get_prop(scope, global, "Math")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|m| call_method(scope, m, "random", &[]))
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.5)
}

fn js_date_now(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> f64 {
    get_prop(scope, global, "Date")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| call_method(scope, d, "now", &[]))
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0)
}

fn call_fp_rand(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>, salt: i32) -> f64 {
    let s = v8::Integer::new(scope, salt);
    call_global(scope, global, "_fpRand", &[s.into()])
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.5)
}

unsafe extern "C" fn cb_diting_init(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);

    // 1. Re-seed fingerprint and clear cache
    let now = js_date_now(scope, global);
    let rand_u32 = (js_math_random(scope, global) * 4_294_967_295.0) as u32;
    let seed = ((now as i64) as i32) ^ (rand_u32 as i32);
    let sv = v8::Integer::new(scope, seed);
    let null_v = v8::null(scope);
    set_prop(scope, global, "_fpSeed", sv.into());
    set_prop(scope, global, "_fpCache", null_v.into());

    // 2. Clear __virtualUrl, install fallbacks/accessors/persona
    set_prop(scope, global, "__virtualUrl", null_v.into());
    let _ = call_global(scope, global, "_installWasmStreamingFallback", &[]);
    let _ = call_global(scope, global, "__diting_installWindowOnHandlers", &[]);
    let _ = call_global(scope, global, "__diting_installViewportAccessors", &[]);
    let _ = call_global(scope, global, "__diting_setPersona", &[]);

    // 3. Per-realm performance._noise
    if let Some(perf) =
        get_prop(scope, global, "performance").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let r_noise = js_math_random(scope, global) * 0.1;
        let noise = v8::Number::new(scope, r_noise);
        let desc = v8::Object::new(scope);
        set_prop(scope, desc, "value", noise.into());
        let t = v8::Boolean::new(scope, true);
        set_prop(scope, desc, "writable", t.into());
        set_prop(scope, desc, "configurable", t.into());
        if let Some(oc) =
            get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let nk = v8_str(scope, "_noise");
            v8::tc_scope!(let tc, scope);
            let _ = call_method(
                tc,
                oc,
                "defineProperty",
                &[perf.into(), nk.into(), desc.into()],
            );
        }
    }

    // 4. Delete SharedArrayBuffer post-restore
    {
        let k = v8_str(scope, "SharedArrayBuffer");
        v8::tc_scope!(let tc, scope);
        global.delete(tc, k.into());
    }

    // 5. NavigationTiming & memory seeding
    let t0 = js_date_now(scope, global) + (call_fp_rand(scope, global, 641) * 100.0).floor() - 50.0;
    let dcl = 60.0 + (call_fp_rand(scope, global, 642) * 540.0).floor();
    let load = dcl + 40.0 + (call_fp_rand(scope, global, 643) * 760.0).floor();
    if let Some(perf) =
        get_prop(scope, global, "performance").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let to_num = t0 + call_fp_rand(scope, global, 644) * 0.9;
        let to_v = v8::Number::new(scope, to_num);
        set_prop(scope, perf, "_timeOrigin", to_v.into());
        let timing = v8::Object::new(scope);
        let entries = [
            ("navigationStart", t0),
            ("fetchStart", t0 + 1.0),
            ("domainLookupStart", t0 + 2.0),
            ("domainLookupEnd", t0 + 12.0),
            ("connectStart", t0 + 12.0),
            ("connectEnd", t0 + 48.0),
            ("secureConnectionStart", t0 + 18.0),
            ("requestStart", t0 + 50.0),
            ("responseStart", t0 + 85.0),
            ("responseEnd", t0 + 130.0),
            ("domInteractive", t0 + (dcl * 0.8).floor()),
            ("domContentLoadedEventStart", t0 + dcl - 4.0),
            ("domContentLoadedEventEnd", t0 + dcl),
            ("domComplete", t0 + load),
            ("loadEventStart", t0 + load),
            ("loadEventEnd", t0 + load),
        ];
        for (k, v) in entries {
            let nv = v8::Number::new(scope, v);
            set_prop(scope, timing, k, nv.into());
        }
        set_prop(scope, perf, "_timing", timing.into());
        if get_prop(scope, perf, "_resetDerived").is_some_and(|v| v.is_function()) {
            let _ = call_method(scope, perf, "_resetDerived", &[]);
        }
        let mem = v8::Object::new(scope);
        let lim = v8::Number::new(scope, 2172649472.0);
        let tot_n = 15000000.0 + (call_fp_rand(scope, global, 620) * 85000000.0).floor();
        let tot = v8::Number::new(scope, tot_n);
        let used_n = 8000000.0 + (call_fp_rand(scope, global, 621) * 42000000.0).floor();
        let used = v8::Number::new(scope, used_n);
        set_prop(scope, mem, "jsHeapSizeLimit", lim.into());
        set_prop(scope, mem, "totalJSHeapSize", tot.into());
        set_prop(scope, mem, "usedJSHeapSize", used.into());
        set_prop(scope, perf, "_memory", mem.into());
    }

    // 6. Hide __diting_hide_list enumerable:false
    if let (Some(list), Some(oc)) = (
        get_prop(scope, global, "__diting_hide_list")
            .and_then(|v| Local::<v8::Array>::try_from(v).ok()),
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) {
        let desc = v8::Object::new(scope);
        let fl = v8::Boolean::new(scope, false);
        set_prop(scope, desc, "enumerable", fl.into());
        let len = list.length();
        for i in 0..len {
            if let Some(k) = list.get_index(scope, i) {
                v8::tc_scope!(let tc, scope);
                let _ = call_method(tc, oc, "defineProperty", &[global.into(), k, desc.into()]);
            }
        }
    }

    // 7. Delete Deno / __bootstrap
    for name in ["Deno", "__bootstrap"] {
        let k = v8_str(scope, name);
        v8::tc_scope!(let tc, scope);
        global.delete(tc, k.into());
    }

    // 8. Patch Object.getOwnPropertyNames / Reflect.ownKeys / Object.keys / Object.getOwnPropertyDescriptors
    let already =
        get_prop(scope, global, "__diting_gopn_patched").is_some_and(|v| v.boolean_value(scope));
    if !already {
        if let (Some(oc), Some(refl)) = (
            get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
            get_prop(scope, global, "Reflect").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ) {
            let orig_gopn = get_prop(scope, oc, "getOwnPropertyNames")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok());
            let orig_own_keys = get_prop(scope, refl, "ownKeys")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok());
            let orig_keys =
                get_prop(scope, oc, "keys").and_then(|v| Local::<v8::Function>::try_from(v).ok());
            let orig_gopds = get_prop(scope, oc, "getOwnPropertyDescriptors")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok());
            if let (Some(g), Some(ok), Some(k), Some(gd)) =
                (orig_gopn, orig_own_keys, orig_keys, orig_gopds)
            {
                let ws_ctor = get_prop(scope, global, "WeakSet")
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok());
                if let Some(ws) = ws_ctor.and_then(|c| c.new_instance(scope, &[])) {
                    let undef: Local<v8::Value> = v8::undefined(scope).into();
                    if let Some(gnames) = g
                        .call(scope, undef, &[global.into()])
                        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                    {
                        let glen = gnames.length();
                        for i in 0..glen {
                            let Some(nv) = gnames.get_index(scope, i) else {
                                continue;
                            };
                            let ns = nv.to_rust_string_lossy(scope);
                            if !ns
                                .as_bytes()
                                .first()
                                .is_some_and(|b| b.is_ascii_uppercase())
                                || JS_BUILTINS.contains(&ns.as_str())
                            {
                                continue;
                            }
                            let desc = {
                                v8::tc_scope!(let tc, scope);
                                call_method(
                                    tc,
                                    oc,
                                    "getOwnPropertyDescriptor",
                                    &[global.into(), nv],
                                )
                            };
                            let Some(ctor) = desc
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                                .and_then(|d| get_prop(scope, d, "value"))
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            else {
                                continue;
                            };
                            if !ctor.is_function() {
                                continue;
                            }
                            let _ = call_method(scope, ws, "add", &[ctor.into()]);
                            if let Some(proto) = get_prop(scope, ctor, "prototype") {
                                if proto.is_object() && !proto.is_null() {
                                    let _ = call_method(scope, ws, "add", &[proto]);
                                }
                            }
                        }
                    }

                    let state = v8::Array::new(scope, 6);
                    state.set_index(scope, 0, g.into());
                    state.set_index(scope, 1, ok.into());
                    state.set_index(scope, 2, k.into());
                    state.set_index(scope, 3, gd.into());
                    state.set_index(scope, 4, ws.into());
                    let nv = v8::null(scope);
                    state.set_index(scope, 5, nv.into());
                    let slot = alloc_patch_slot(scope, global, state.into());

                    patch_enum_fn(
                        scope,
                        global,
                        oc,
                        "getOwnPropertyNames",
                        cb_gopn_wrap,
                        slot << 3,
                    );
                    patch_enum_fn(
                        scope,
                        global,
                        refl,
                        "ownKeys",
                        cb_gopn_wrap,
                        (slot << 3) | 1,
                    );
                    patch_enum_fn(scope, global, oc, "keys", cb_keys_wrap, slot);
                    patch_enum_fn(
                        scope,
                        global,
                        oc,
                        "getOwnPropertyDescriptors",
                        cb_gopds_wrap,
                        slot,
                    );
                    let tv = v8::Boolean::new(scope, true);
                    set_prop(scope, global, "__diting_gopn_patched", tv.into());
                }
            }
        }
    }

    // 9. Post-init finalize hooks + self-delete
    for name in ["__diting_demote_own", "__diting_window_accessors"] {
        if get_prop(scope, global, name).is_some_and(|v| v.is_function()) {
            v8::tc_scope!(let tc, scope);
            let _ = call_global(tc, global, name, &[]);
        }
    }
    if get_prop(scope, global, "__diting_reorder_window").is_some_and(|v| v.is_function()) {
        let tv = v8::Boolean::new(scope, true);
        v8::tc_scope!(let tc, scope);
        let _ = call_global(tc, global, "__diting_reorder_window", &[tv.into()]);
    }
    let init_k = v8_str(scope, "__diting_init");
    global.delete(scope, init_k.into());
}

pub fn install_diting_init(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let f = make_native_fn(scope, cb_diting_init, "", 0, None).unwrap();
    set_prop(scope, global, "__diting_init", f.into());
}
