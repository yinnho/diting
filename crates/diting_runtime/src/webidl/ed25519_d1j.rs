//! Phase D1j: WebCrypto SubtleCrypto Ed25519 and task-boundary sleep yield wrapper.
//!
//! Replaces: `ed25519.js`

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_method, get_prop, set_prop, v8_str};
use super::dom_wrap_sel_d1h::mk_fn;
use super::event_hooks_d1j::is_instance_of_ctor;
use super::fetch_helpers_d1j::{read_arr, read_bytes_from_val, vec_to_u8_array};
use super::finalize_window::{make_native_fn, RawCb};
use super::tail_dom_canvas::alloc_patch_slot;

pub(crate) fn ed25519_d1j_external_refs() -> [RawCb; 5] {
    [
        cb_ed25519_dispatch,
        cb_subtle_sleep_wrap,
        cb_subtle_sleep_then,
        cb_subtle_sleep_catch,
        cb_subtle_sleep_finish,
    ]
}

// =========================================================================
// ed25519.js: SubtleCrypto Ed25519 + op_sleep(0) task-boundary yield
// =========================================================================

const ED_PKCS8: &[u8] = &[
    0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20,
];
const ED_SPKI: &[u8] = &[
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
];

fn ed_is_ed(scope: &mut v8::PinScope<'_, '_>, val: Local<'_, v8::Value>) -> bool {
    let name = if val.is_string() {
        val.to_rust_string_lossy(scope)
    } else if let Ok(o) = Local::<v8::Object>::try_from(val) {
        get_prop(scope, o, "name")
            .filter(|v| v.boolean_value(scope))
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default()
    } else {
        String::new()
    };
    name.eq_ignore_ascii_case("ed25519")
}

fn ed_key_is_ed(scope: &mut v8::PinScope<'_, '_>, val: Local<'_, v8::Value>) -> bool {
    Local::<v8::Object>::try_from(val)
        .ok()
        .and_then(|k| get_prop(scope, k, "algorithm"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|a| get_prop(scope, a, "name"))
        .is_some_and(|v| v.to_rust_string_lossy(scope) == "Ed25519")
}

fn ed_err<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    msg: &str,
    name: &str,
) -> Local<'s, v8::Value> {
    if let Some(ctor) = get_prop(scope, global, "DOMException")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let mv = v8_str(scope, msg);
        let nv = v8_str(scope, name);
        if let Some(ex) = ctor.new_instance(scope, &[mv.into(), nv.into()]) {
            return ex.into();
        }
    }
    let mv = v8_str(scope, msg);
    v8::Exception::error(scope, mv)
}

fn ed_reject<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    err: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    if let Some(pctor) =
        get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(p) = call_method(scope, pctor, "reject", &[err]) {
            return p;
        }
    }
    err
}

fn ed_resolve<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    val: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    if let Some(pctor) =
        get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(p) = call_method(scope, pctor, "resolve", &[val]) {
            return p;
        }
    }
    val
}

fn ed_check_usages(
    scope: &mut v8::PinScope<'_, '_>,
    usages_val: Local<'_, v8::Value>,
    allowed: &[&str],
    need_one: bool,
) -> Result<Vec<String>, (&'static str, &'static str)> {
    let mut out = Vec::new();
    if let Ok(arr) = Local::<v8::Array>::try_from(usages_val) {
        for i in 0..arr.length() {
            if let Some(v) = arr.get_index(scope, i) {
                let s = v.to_rust_string_lossy(scope);
                if !allowed.contains(&s.as_str()) {
                    return Err(("Unsupported key usage for an Ed25519 key", "SyntaxError"));
                }
                out.push(s);
            }
        }
    }
    if need_one && out.is_empty() {
        return Err(("Unsupported key usage for an Ed25519 key", "SyntaxError"));
    }
    Ok(out)
}

fn ed_make_key<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    hooks: Local<'s, v8::Object>,
    key_type: &str,
    extractable: bool,
    usages: &[&str],
    seed: Option<Local<'s, v8::Uint8Array>>,
    pub_k: Local<'s, v8::Uint8Array>,
) -> Option<Local<'s, v8::Value>> {
    let alg = v8::Object::new(scope);
    let en = v8_str(scope, "Ed25519");
    set_prop(scope, alg, "name", en.into());
    let uarr = v8::Array::new(scope, usages.len() as i32);
    for (i, u) in usages.iter().enumerate() {
        let uv = v8_str(scope, u);
        uarr.set_index(scope, i as u32, uv.into());
    }
    let mat = v8::Object::new(scope);
    let sv: Local<v8::Value> = match seed {
        Some(s) => s.into(),
        None => v8::null(scope).into(),
    };
    set_prop(scope, mat, "seed", sv);
    set_prop(scope, mat, "pub", pub_k.into());
    let kt = v8_str(scope, key_type);
    let ext = v8::Boolean::new(scope, extractable);
    call_method(
        scope,
        hooks,
        "makeKey",
        &[kt.into(), ext.into(), alg.into(), uarr.into(), mat.into()],
    )
}

fn ed_run_op<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    op_name: &str,
    op_args: &[Local<'s, v8::Value>],
) -> Result<Local<'s, v8::Value>, Local<'s, v8::Value>> {
    let ops = get_prop(scope, global, "_OPS")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .ok_or_else(|| ed_err(scope, global, "Missing _OPS", "OperationError"))?;
    let res = {
        v8::tc_scope!(let tc, scope);
        match call_method(tc, ops, op_name, op_args) {
            Some(v) => Ok(v),
            None => {
                let msg = tc
                    .exception()
                    .and_then(|e| Local::<v8::Object>::try_from(e).ok())
                    .and_then(|o| get_prop(tc, o, "message"))
                    .map(|v| v.to_rust_string_lossy(tc))
                    .unwrap_or_else(|| "Operation failed".to_string());
                tc.reset();
                Err(msg)
            }
        }
    };
    res.map_err(|msg| ed_err(scope, global, &msg, "OperationError"))
}

// Ed25519 state slot layout (Array len 7):
// 0: hooks object, 1: subtle object, 2..7: orig [generateKey, importKey, exportKey, sign, verify]
unsafe extern "C" fn cb_ed25519_dispatch(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let (slot, kind) = (packed >> 3, packed & 7);
    let global = scope.get_current_context().global(scope);
    let Some(state) = read_arr(scope, global, slot) else {
        return;
    };
    let Some(hooks) = state
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(subtle) = state.get_index(scope, 1) else {
        return;
    };
    fn orig_call<'s>(
        scope: &mut v8::PinScope<'s, '_>,
        state: Local<'s, v8::Array>,
        subtle: Local<'s, v8::Value>,
        args: &FunctionCallbackArguments<'s>,
        idx: u32,
        n: i32,
    ) -> Option<Local<'s, v8::Value>> {
        let f = state
            .get_index(scope, idx)
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
        let mut a = Vec::with_capacity(n as usize);
        for i in 0..n {
            a.push(args.get(i));
        }
        f.call(scope, subtle, &a)
    }

    match kind {
        // 0: generateKey(algorithm, extractable, keyUsages)
        0 => {
            if !ed_is_ed(scope, args.get(0)) {
                if let Some(r) = orig_call(scope, state, subtle, &args, 2, 3) {
                    rv.set(r);
                }
                return;
            }
            let usages = match ed_check_usages(scope, args.get(2), &["sign", "verify"], true) {
                Ok(u) => u,
                Err((m, n)) => {
                    let e = ed_err(scope, global, m, n);
                    rv.set(ed_reject(scope, global, e));
                    return;
                }
            };
            let n32 = v8::Integer::new(scope, 32);
            let seed_raw = match ed_run_op(scope, global, "op_random_bytes", &[n32.into()]) {
                Ok(v) => v,
                Err(e) => {
                    rv.set(ed_reject(scope, global, e));
                    return;
                }
            };
            let seed_bytes = read_bytes_from_val(scope, seed_raw);
            let seed_u8 = vec_to_u8_array(scope, &seed_bytes);
            let pub_raw =
                match ed_run_op(scope, global, "op_subtle_ed25519_public", &[seed_u8.into()]) {
                    Ok(v) => v,
                    Err(e) => {
                        rv.set(ed_reject(scope, global, e));
                        return;
                    }
                };
            let pub_bytes = read_bytes_from_val(scope, pub_raw);
            let pub_u8 = vec_to_u8_array(scope, &pub_bytes);
            let ext = args.get(1).boolean_value(scope);
            let pub_usages: Vec<&str> = usages
                .iter()
                .filter(|u| u.as_str() == "verify")
                .map(|s| s.as_str())
                .collect();
            let priv_usages: Vec<&str> = usages
                .iter()
                .filter(|u| u.as_str() == "sign")
                .map(|s| s.as_str())
                .collect();
            let Some(pk) = ed_make_key(scope, hooks, "public", true, &pub_usages, None, pub_u8)
            else {
                return;
            };
            let Some(sk) = ed_make_key(
                scope,
                hooks,
                "private",
                ext,
                &priv_usages,
                Some(seed_u8),
                pub_u8,
            ) else {
                return;
            };
            let pair = v8::Object::new(scope);
            set_prop(scope, pair, "publicKey", pk);
            set_prop(scope, pair, "privateKey", sk);
            rv.set(ed_resolve(scope, global, pair.into()));
        }
        // 1: importKey(format, keyData, algorithm, extractable, keyUsages)
        1 => {
            if !ed_is_ed(scope, args.get(2)) {
                if let Some(r) = orig_call(scope, state, subtle, &args, 3, 5) {
                    rv.set(r);
                }
                return;
            }
            let fmt = args.get(0).to_rust_string_lossy(scope);
            let kd = args.get(1);
            let ext = args.get(3).boolean_value(scope);
            let ku = args.get(4);
            fn to_bytes<'s>(
                scope: &mut v8::PinScope<'s, '_>,
                hooks: Local<'s, v8::Object>,
                v: Local<'s, v8::Value>,
            ) -> Result<Vec<u8>, Local<'s, v8::Value>> {
                v8::tc_scope!(let tc, scope);
                match call_method(tc, hooks, "toBytes", &[v]) {
                    Some(b) => Ok(read_bytes_from_val(tc, b)),
                    None => {
                        let ex = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
                        tc.reset();
                        Err(ex)
                    }
                }
            }
            fn valid_point<'s>(
                scope: &mut v8::PinScope<'s, '_>,
                global: Local<'s, v8::Object>,
                pub_u8: Local<'s, v8::Uint8Array>,
            ) -> Result<(), Local<'s, v8::Value>> {
                let ok = ed_run_op(scope, global, "op_subtle_ed25519_check", &[pub_u8.into()])?;
                if !ok.boolean_value(scope) {
                    return Err(ed_err(
                        scope,
                        global,
                        "Invalid Ed25519 public key",
                        "DataError",
                    ));
                }
                Ok(())
            }
            let res: Result<Local<v8::Value>, Local<v8::Value>> = (|| match fmt.as_str() {
                "raw" => {
                    let b = to_bytes(scope, hooks, kd)?;
                    if b.len() != 32 {
                        return Err(ed_err(
                            scope,
                            global,
                            "Ed25519 public key must be 32 bytes",
                            "DataError",
                        ));
                    }
                    let usages = ed_check_usages(scope, ku, &["verify"], false)
                        .map_err(|(m, n)| ed_err(scope, global, m, n))?;
                    let pub_u8 = vec_to_u8_array(scope, &b);
                    valid_point(scope, global, pub_u8)?;
                    let ur: Vec<&str> = usages.iter().map(|s| s.as_str()).collect();
                    ed_make_key(scope, hooks, "public", ext, &ur, None, pub_u8)
                        .ok_or_else(|| ed_err(scope, global, "makeKey failed", "OperationError"))
                }
                "spki" => {
                    let b = to_bytes(scope, hooks, kd)?;
                    if b.len() != ED_SPKI.len() + 32 || !b.starts_with(ED_SPKI) {
                        return Err(ed_err(scope, global, "Invalid Ed25519 SPKI", "DataError"));
                    }
                    let usages = ed_check_usages(scope, ku, &["verify"], false)
                        .map_err(|(m, n)| ed_err(scope, global, m, n))?;
                    let pub_u8 = vec_to_u8_array(scope, &b[ED_SPKI.len()..]);
                    valid_point(scope, global, pub_u8)?;
                    let ur: Vec<&str> = usages.iter().map(|s| s.as_str()).collect();
                    ed_make_key(scope, hooks, "public", ext, &ur, None, pub_u8)
                        .ok_or_else(|| ed_err(scope, global, "makeKey failed", "OperationError"))
                }
                "pkcs8" => {
                    let b = to_bytes(scope, hooks, kd)?;
                    if b.len() != ED_PKCS8.len() + 32 || !b.starts_with(ED_PKCS8) {
                        return Err(ed_err(scope, global, "Invalid Ed25519 PKCS#8", "DataError"));
                    }
                    let usages = ed_check_usages(scope, ku, &["sign"], true)
                        .map_err(|(m, n)| ed_err(scope, global, m, n))?;
                    let seed_u8 = vec_to_u8_array(scope, &b[ED_PKCS8.len()..]);
                    let pub_raw =
                        ed_run_op(scope, global, "op_subtle_ed25519_public", &[seed_u8.into()])?;
                    let pb = read_bytes_from_val(scope, pub_raw);
                    let pub_u8 = vec_to_u8_array(scope, &pb);
                    let ur: Vec<&str> = usages.iter().map(|s| s.as_str()).collect();
                    ed_make_key(scope, hooks, "private", ext, &ur, Some(seed_u8), pub_u8)
                        .ok_or_else(|| ed_err(scope, global, "makeKey failed", "OperationError"))
                }
                "jwk" => {
                    let Ok(jwk) = Local::<v8::Object>::try_from(kd) else {
                        return Err(ed_err(scope, global, "Invalid Ed25519 JWK", "DataError"));
                    };
                    let kty = get_prop(scope, jwk, "kty").map(|v| v.to_rust_string_lossy(scope));
                    let crv = get_prop(scope, jwk, "crv").map(|v| v.to_rust_string_lossy(scope));
                    let x_v = get_prop(scope, jwk, "x");
                    if kty.as_deref() != Some("OKP")
                        || crv.as_deref() != Some("Ed25519")
                        || !x_v.is_some_and(|v| v.is_string())
                    {
                        return Err(ed_err(scope, global, "Invalid Ed25519 JWK", "DataError"));
                    }
                    if let Some(alg) = get_prop(scope, jwk, "alg").filter(|v| !v.is_undefined()) {
                        let a = alg.to_rust_string_lossy(scope);
                        if a != "Ed25519" && a != "EdDSA" {
                            return Err(ed_err(
                                scope,
                                global,
                                "JWK 'alg' does not match Ed25519",
                                "DataError",
                            ));
                        }
                    }
                    if get_prop(scope, jwk, "ext")
                        .is_some_and(|v| v.is_boolean() && !v.boolean_value(scope))
                        && ext
                    {
                        return Err(ed_err(
                            scope,
                            global,
                            "JWK 'ext' is false but the key is requested extractable",
                            "DataError",
                        ));
                    }
                    if let Some(kops) = get_prop(scope, jwk, "key_ops")
                        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                    {
                        let mut allowed_ops = Vec::new();
                        for i in 0..kops.length() {
                            if let Some(v) = kops.get_index(scope, i) {
                                allowed_ops.push(v.to_rust_string_lossy(scope));
                            }
                        }
                        if let Ok(req) = Local::<v8::Array>::try_from(ku) {
                            for i in 0..req.length() {
                                if let Some(v) = req.get_index(scope, i) {
                                    let s = v.to_rust_string_lossy(scope);
                                    if !allowed_ops.contains(&s) {
                                        return Err(ed_err(
                                            scope,
                                            global,
                                            "JWK 'key_ops' does not permit the requested usages",
                                            "DataError",
                                        ));
                                    }
                                }
                            }
                        }
                    }
                    if let Some(u) = get_prop(scope, jwk, "use").filter(|v| !v.is_undefined()) {
                        if u.to_rust_string_lossy(scope) != "sig" {
                            return Err(ed_err(
                                scope,
                                global,
                                "JWK 'use' is not 'sig'",
                                "DataError",
                            ));
                        }
                    }
                    let pub_b = {
                        v8::tc_scope!(let tc, scope);
                        match call_method(tc, hooks, "b64urlToBytes", &[x_v.unwrap()]) {
                            Some(v) => Ok(read_bytes_from_val(tc, v)),
                            None => {
                                let ex = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
                                tc.reset();
                                Err(ex)
                            }
                        }
                    }?;
                    if pub_b.len() != 32 {
                        return Err(ed_err(
                            scope,
                            global,
                            "Ed25519 JWK 'x' must be 32 bytes",
                            "DataError",
                        ));
                    }
                    if let Some(d_v) = get_prop(scope, jwk, "d").filter(|v| v.is_string()) {
                        let usages = ed_check_usages(scope, ku, &["sign"], true)
                            .map_err(|(m, n)| ed_err(scope, global, m, n))?;
                        let seed_b = {
                            v8::tc_scope!(let tc, scope);
                            match call_method(tc, hooks, "b64urlToBytes", &[d_v]) {
                                Some(v) => Ok(read_bytes_from_val(tc, v)),
                                None => {
                                    let ex =
                                        tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
                                    tc.reset();
                                    Err(ex)
                                }
                            }
                        }?;
                        if seed_b.len() != 32 {
                            return Err(ed_err(
                                scope,
                                global,
                                "Ed25519 JWK 'd' must be 32 bytes",
                                "DataError",
                            ));
                        }
                        let seed_u8 = vec_to_u8_array(scope, &seed_b);
                        let der_raw = ed_run_op(
                            scope,
                            global,
                            "op_subtle_ed25519_public",
                            &[seed_u8.into()],
                        )?;
                        let der_b = read_bytes_from_val(scope, der_raw);
                        if der_b != pub_b {
                            return Err(ed_err(
                                scope,
                                global,
                                "Ed25519 JWK 'x' does not match 'd'",
                                "DataError",
                            ));
                        }
                        let der_u8 = vec_to_u8_array(scope, &der_b);
                        let ur: Vec<&str> = usages.iter().map(|s| s.as_str()).collect();
                        ed_make_key(scope, hooks, "private", ext, &ur, Some(seed_u8), der_u8)
                            .ok_or_else(|| {
                                ed_err(scope, global, "makeKey failed", "OperationError")
                            })
                    } else {
                        let usages = ed_check_usages(scope, ku, &["verify"], false)
                            .map_err(|(m, n)| ed_err(scope, global, m, n))?;
                        let pub_u8 = vec_to_u8_array(scope, &pub_b);
                        valid_point(scope, global, pub_u8)?;
                        let ur: Vec<&str> = usages.iter().map(|s| s.as_str()).collect();
                        ed_make_key(scope, hooks, "public", ext, &ur, None, pub_u8).ok_or_else(
                            || ed_err(scope, global, "makeKey failed", "OperationError"),
                        )
                    }
                }
                _ => Err(ed_err(
                    scope,
                    global,
                    &format!("Unsupported key format for Ed25519 keys: {fmt}"),
                    "NotSupportedError",
                )),
            })();
            match res {
                Ok(v) => rv.set(ed_resolve(scope, global, v)),
                Err(e) => rv.set(ed_reject(scope, global, e)),
            }
        }
        // 2: exportKey(format, key)
        2 => {
            let fmt = args.get(0).to_rust_string_lossy(scope);
            let key_val = args.get(1);
            if !ed_key_is_ed(scope, key_val)
                || !matches!(fmt.as_str(), "raw" | "spki" | "pkcs8" | "jwk")
            {
                if let Some(r) = orig_call(scope, state, subtle, &args, 4, 2) {
                    rv.set(r);
                }
                return;
            }
            let Ok(key) = Local::<v8::Object>::try_from(key_val) else {
                return;
            };
            let m = {
                v8::tc_scope!(let tc, scope);
                match call_method(tc, hooks, "keyBytes", &[key.into()])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    Some(v) => Ok(v),
                    None => {
                        let ex = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
                        tc.reset();
                        Err(ex)
                    }
                }
            };
            let m = match m {
                Ok(v) => v,
                Err(e) => {
                    rv.set(ed_reject(scope, global, e));
                    return;
                }
            };
            if !get_prop(scope, key, "extractable").is_some_and(|v| v.boolean_value(scope)) {
                let e = ed_err(
                    scope,
                    global,
                    "Failed to execute 'exportKey' on 'SubtleCrypto': key is not extractable",
                    "InvalidAccessError",
                );
                rv.set(ed_reject(scope, global, e));
                return;
            }
            let kt = get_prop(scope, key, "type")
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            match fmt.as_str() {
                "raw" | "spki" => {
                    if kt != "public" {
                        let e = ed_err(
                            scope,
                            global,
                            "The key is not of the expected type",
                            "InvalidAccessError",
                        );
                        rv.set(ed_reject(scope, global, e));
                        return;
                    }
                    let pub_b = get_prop(scope, m, "pub")
                        .map(|v| read_bytes_from_val(scope, v))
                        .unwrap_or_default();
                    let out_b = if fmt == "raw" {
                        pub_b
                    } else {
                        let mut v = Vec::with_capacity(ED_SPKI.len() + pub_b.len());
                        v.extend_from_slice(ED_SPKI);
                        v.extend_from_slice(&pub_b);
                        v
                    };
                    let u8a = vec_to_u8_array(scope, &out_b);
                    let ab = call_method(scope, hooks, "bufferOf", &[u8a.into()])
                        .unwrap_or_else(|| u8a.into());
                    rv.set(ed_resolve(scope, global, ab));
                }
                "pkcs8" => {
                    if kt != "private" {
                        let e = ed_err(
                            scope,
                            global,
                            "The key is not of the expected type",
                            "InvalidAccessError",
                        );
                        rv.set(ed_reject(scope, global, e));
                        return;
                    }
                    let seed_b = get_prop(scope, m, "seed")
                        .map(|v| read_bytes_from_val(scope, v))
                        .unwrap_or_default();
                    let mut v = Vec::with_capacity(ED_PKCS8.len() + seed_b.len());
                    v.extend_from_slice(ED_PKCS8);
                    v.extend_from_slice(&seed_b);
                    let u8a = vec_to_u8_array(scope, &v);
                    let ab = call_method(scope, hooks, "bufferOf", &[u8a.into()])
                        .unwrap_or_else(|| u8a.into());
                    rv.set(ed_resolve(scope, global, ab));
                }
                "jwk" => {
                    let jwk = v8::Object::new(scope);
                    let edv = v8_str(scope, "Ed25519");
                    set_prop(scope, jwk, "crv", edv.into());
                    if kt == "private" {
                        if let Some(sv) = get_prop(scope, m, "seed") {
                            if let Some(d_s) = call_method(scope, hooks, "bytesToB64url", &[sv]) {
                                set_prop(scope, jwk, "d", d_s);
                            }
                        }
                    }
                    let extv = get_prop(scope, key, "extractable")
                        .unwrap_or_else(|| v8::Boolean::new(scope, true).into());
                    set_prop(scope, jwk, "ext", extv);
                    let ucopy = get_prop(scope, key, "usages")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        .and_then(|u| call_method(scope, u, "slice", &[]))
                        .unwrap_or_else(|| v8::Array::new(scope, 0).into());
                    set_prop(scope, jwk, "key_ops", ucopy);
                    let okp = v8_str(scope, "OKP");
                    set_prop(scope, jwk, "kty", okp.into());
                    if let Some(pv) = get_prop(scope, m, "pub") {
                        if let Some(x_s) = call_method(scope, hooks, "bytesToB64url", &[pv]) {
                            set_prop(scope, jwk, "x", x_s);
                        }
                    }
                    rv.set(ed_resolve(scope, global, jwk.into()));
                }
                _ => {}
            }
        }
        // 3: sign(algorithm, key, data)
        3 => {
            let alg = args.get(0);
            let key_val = args.get(1);
            let data_val = args.get(2);
            let is_ck = get_prop(scope, global, "CryptoKey")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .is_some_and(|ck| is_instance_of_ctor(scope, key_val, ck));
            if (!ed_is_ed(scope, alg) && !ed_key_is_ed(scope, key_val)) || !is_ck {
                if let Some(r) = orig_call(scope, state, subtle, &args, 5, 3) {
                    rv.set(r);
                }
                return;
            }
            if !ed_is_ed(scope, alg) || !ed_key_is_ed(scope, key_val) {
                let e = ed_err(
                    scope,
                    global,
                    "key.algorithm does not match that of operation",
                    "InvalidAccessError",
                );
                rv.set(ed_reject(scope, global, e));
                return;
            }
            let Ok(key) = Local::<v8::Object>::try_from(key_val) else {
                return;
            };
            let m = match call_method(scope, hooks, "keyBytes", &[key.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                Some(v) => v,
                None => return,
            };
            let has_sign = get_prop(scope, key, "usages")
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                .is_some_and(|a| {
                    (0..a.length()).any(|i| {
                        a.get_index(scope, i)
                            .is_some_and(|v| v.to_rust_string_lossy(scope) == "sign")
                    })
                });
            if !has_sign {
                let e = ed_err(
                    scope,
                    global,
                    "key.usages does not permit this operation",
                    "InvalidAccessError",
                );
                rv.set(ed_reject(scope, global, e));
                return;
            }
            if get_prop(scope, key, "type")
                .map(|v| v.to_rust_string_lossy(scope))
                .as_deref()
                != Some("private")
            {
                let e = ed_err(
                    scope,
                    global,
                    "The key is not of the expected type",
                    "InvalidAccessError",
                );
                rv.set(ed_reject(scope, global, e));
                return;
            }
            let seed = get_prop(scope, m, "seed").unwrap_or_else(|| v8::undefined(scope).into());
            let bytes = match call_method(scope, hooks, "toBytes", &[data_val]) {
                Some(b) => b,
                None => return,
            };
            match ed_run_op(scope, global, "op_subtle_ed25519_sign", &[seed, bytes]) {
                Ok(sig) => {
                    let ab = call_method(scope, hooks, "bufferOf", &[sig]).unwrap_or(sig);
                    rv.set(ed_resolve(scope, global, ab));
                }
                Err(e) => rv.set(ed_reject(scope, global, e)),
            }
        }
        // 4: verify(algorithm, key, signature, data)
        4 => {
            let alg = args.get(0);
            let key_val = args.get(1);
            let sig_val = args.get(2);
            let data_val = args.get(3);
            let is_ck = get_prop(scope, global, "CryptoKey")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .is_some_and(|ck| is_instance_of_ctor(scope, key_val, ck));
            if (!ed_is_ed(scope, alg) && !ed_key_is_ed(scope, key_val)) || !is_ck {
                if let Some(r) = orig_call(scope, state, subtle, &args, 6, 4) {
                    rv.set(r);
                }
                return;
            }
            if !ed_is_ed(scope, alg) || !ed_key_is_ed(scope, key_val) {
                let e = ed_err(
                    scope,
                    global,
                    "key.algorithm does not match that of operation",
                    "InvalidAccessError",
                );
                rv.set(ed_reject(scope, global, e));
                return;
            }
            let Ok(key) = Local::<v8::Object>::try_from(key_val) else {
                return;
            };
            let m = match call_method(scope, hooks, "keyBytes", &[key.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                Some(v) => v,
                None => return,
            };
            let has_verify = get_prop(scope, key, "usages")
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                .is_some_and(|a| {
                    (0..a.length()).any(|i| {
                        a.get_index(scope, i)
                            .is_some_and(|v| v.to_rust_string_lossy(scope) == "verify")
                    })
                });
            if !has_verify {
                let e = ed_err(
                    scope,
                    global,
                    "key.usages does not permit this operation",
                    "InvalidAccessError",
                );
                rv.set(ed_reject(scope, global, e));
                return;
            }
            if get_prop(scope, key, "type")
                .map(|v| v.to_rust_string_lossy(scope))
                .as_deref()
                != Some("public")
            {
                let e = ed_err(
                    scope,
                    global,
                    "The key is not of the expected type",
                    "InvalidAccessError",
                );
                rv.set(ed_reject(scope, global, e));
                return;
            }
            let pub_k = get_prop(scope, m, "pub").unwrap_or_else(|| v8::undefined(scope).into());
            let sb = match call_method(scope, hooks, "toBytes", &[sig_val]) {
                Some(b) => b,
                None => return,
            };
            let db = match call_method(scope, hooks, "toBytes", &[data_val]) {
                Some(b) => b,
                None => return,
            };
            match ed_run_op(scope, global, "op_subtle_ed25519_verify", &[pub_k, sb, db]) {
                Ok(ok) => rv.set(ed_resolve(scope, global, ok)),
                Err(e) => rv.set(ed_reject(scope, global, e)),
            }
        }
        _ => {}
    }
}

// op_sleep(0) task-boundary wrapper for all 12 subtle methods
unsafe extern "C" fn cb_subtle_sleep_finish(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let is_err = ctx
        .get_index(scope, 0)
        .is_some_and(|v| v.boolean_value(scope));
    let val = ctx
        .get_index(scope, 1)
        .unwrap_or_else(|| v8::undefined(scope).into());
    if is_err {
        scope.throw_exception(val);
    } else {
        rv.set(val);
    }
}

fn sleep_then_settle<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    is_err: bool,
    val: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let ops =
        get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let zero = v8::Integer::new(scope, 0);
    let sleep_p = call_method(scope, ops, "op_sleep", &[zero.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let ctx = v8::Array::new(scope, 2);
    let eb = v8::Boolean::new(scope, is_err);
    ctx.set_index(scope, 0, eb.into());
    ctx.set_index(scope, 1, val);
    let fin = mk_fn(scope, cb_subtle_sleep_finish, "", 0, ctx.into());
    call_method(scope, sleep_p, "then", &[fin.into()])
}

unsafe extern "C" fn cb_subtle_sleep_then(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if let Some(p) = sleep_then_settle(scope, global, false, args.get(0)) {
        rv.set(p);
    } else {
        rv.set(args.get(0));
    }
}

unsafe extern "C" fn cb_subtle_sleep_catch(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if let Some(p) = sleep_then_settle(scope, global, true, args.get(0)) {
        rv.set(p);
    } else {
        scope.throw_exception(args.get(0));
    }
}

unsafe extern "C" fn cb_subtle_sleep_wrap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let (slot, idx) = (packed >> 4, (packed & 15) as u32);
    let global = scope.get_current_context().global(scope);
    let Some(impl_fn) = read_arr(scope, global, slot)
        .and_then(|a| a.get_index(scope, idx))
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let mut call_args = Vec::with_capacity(args.length() as usize);
    for i in 0..args.length() {
        call_args.push(args.get(i));
    }
    let res = {
        v8::tc_scope!(let tc, scope);
        match impl_fn.call(tc, args.this().into(), &call_args) {
            Some(v) => Ok(v),
            None => {
                let ex = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
                tc.reset();
                Err(ex)
            }
        }
    };
    match res {
        Err(ex) => {
            if let Some(p) = sleep_then_settle(scope, global, true, ex) {
                rv.set(p);
            } else {
                rv.set(ed_reject(scope, global, ex));
            }
        }
        Ok(val) => {
            if let Some(pctor) = get_prop(scope, global, "Promise")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(p) = call_method(scope, pctor, "resolve", &[val])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let on_ok = make_native_fn(scope, cb_subtle_sleep_then, "", 1, None).unwrap();
                    let on_err = make_native_fn(scope, cb_subtle_sleep_catch, "", 1, None).unwrap();
                    if let Some(chained) =
                        call_method(scope, p, "then", &[on_ok.into(), on_err.into()])
                    {
                        rv.set(chained);
                        return;
                    }
                }
            }
            rv.set(val);
        }
    }
}

pub fn install_ed25519(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let Some(hooks) = get_prop(scope, global, "__diting_subtle_hooks")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(subtle) = get_prop(scope, global, "crypto")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "subtle"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let hk = v8_str(scope, "__diting_subtle_hooks");
    global.delete(scope, hk.into());

    let state = v8::Array::new(scope, 7);
    state.set_index(scope, 0, hooks.into());
    state.set_index(scope, 1, subtle.into());
    let ed_methods = [
        ("generateKey", 3, 0),
        ("importKey", 5, 1),
        ("exportKey", 2, 2),
        ("sign", 3, 3),
        ("verify", 4, 4),
    ];
    for (name, _, k) in ed_methods {
        let orig = get_prop(scope, subtle, name).unwrap_or_else(|| v8::undefined(scope).into());
        state.set_index(scope, 2 + k as u32, orig);
    }
    let slot = alloc_patch_slot(scope, global, state.into());
    for (name, len, k) in ed_methods {
        let d: Local<v8::Value> = v8::Integer::new(scope, (slot << 3) | k).into();
        let f = mk_fn(scope, cb_ed25519_dispatch, name, len, d);
        set_prop(scope, subtle, name, f.into());
    }

    let all_names = [
        "encrypt",
        "decrypt",
        "sign",
        "verify",
        "digest",
        "generateKey",
        "deriveKey",
        "deriveBits",
        "importKey",
        "exportKey",
        "wrapKey",
        "unwrapKey",
    ];
    let wrap_arr = v8::Array::new(scope, all_names.len() as i32);
    let wslot = alloc_patch_slot(scope, global, wrap_arr.into());
    for (i, name) in all_names.iter().enumerate() {
        let Some(impl_fn) =
            get_prop(scope, subtle, name).and_then(|v| Local::<v8::Function>::try_from(v).ok())
        else {
            continue;
        };
        let len = get_prop(scope, impl_fn.into(), "length")
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);
        wrap_arr.set_index(scope, i as u32, impl_fn.into());
        let d: Local<v8::Value> = v8::Integer::new(scope, (wslot << 4) | (i as i32)).into();
        let wf = mk_fn(scope, cb_subtle_sleep_wrap, name, len, d);
        set_prop(scope, subtle, name, wf.into());
    }
}
