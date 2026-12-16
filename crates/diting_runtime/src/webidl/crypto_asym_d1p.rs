//! Phase D1p: Native EC / RSA / ML-KEM key material, import & keygen, `CryptoKey` constructor,
//! `__diting_subtle_hooks` (for `ed25519_d1j`), and structuredClone `CryptoKey` hook.

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute, ReturnValue};

use super::blob_form_d1e::call_method;
use super::blob_form_d1e::{call_global, get_prop, set_prop, v8_str};
use super::canvas2d_elem_d1o::get_ops_obj;
use super::crypto_keys_d1p::{
    bytes_to_ab, bytes_to_b64url_str, call_op_raw, check_key_usages, check_usage_strings,
    enforce_int_member, err_msg_string, is_dom_exception, jwk_member_bytes, jwk_require,
    jwk_validate_common, key_material, key_usages_vec, make_key, off_thread_promise,
    read_usages_arg, require_buf_arg, require_hash_param, sc_dom_err, sc_type_err, set_str,
    set_u8a, to_bytes_vec, val_to_str, ULONG,
};
use super::dom_shims_d1c::install_hidden_val;
use super::fetch_helpers_d1j::{read_bytes_from_val, vec_to_u8_array};
use super::finalize_window::{make_native_fn, new_weak_map, RawCb};
use super::value_families::{build_iface, seal_iface};

pub(crate) fn crypto_asym_external_refs() -> [RawCb; 10] {
    [
        cb_ck_illegal_ctor,
        cb_hook_make_key,
        cb_hook_key_bytes,
        cb_hook_to_bytes,
        cb_hook_buffer_of,
        cb_hook_b64url_to_bytes,
        cb_hook_bytes_to_b64url,
        cb_hook_run_op,
        cb_ck_clone_hook,
        cb_rsa_gen_done,
    ]
}

// ============================================================================
// EC, RSA & ML-KEM material helpers
// ============================================================================

pub(super) fn ecdsa_coord_len(crv: &str) -> Option<usize> {
    match crv {
        "P-256" => Some(32),
        "P-384" => Some(48),
        "P-521" => Some(66),
        _ => None,
    }
}

pub(super) fn ecdsa_jwk_alg(crv: &str) -> Option<&'static str> {
    match crv {
        "P-256" => Some("ES256"),
        "P-384" => Some("ES384"),
        "P-521" => Some("ES512"),
        _ => None,
    }
}

pub(super) fn ec_usages_for(alg_name: &str, key_type: &str) -> &'static [&'static str] {
    if alg_name == "ECDH" {
        if key_type == "private" {
            &["deriveKey", "deriveBits"]
        } else {
            &[]
        }
    } else if key_type == "private" {
        &["sign"]
    } else {
        &["verify"]
    }
}

pub(super) fn ecdsa_unflat(buf: &[u8]) -> [Vec<u8>; 4] {
    let mut parts: [Vec<u8>; 4] = Default::default();
    let mut off = 0usize;
    for slot in &mut parts {
        if off + 2 > buf.len() {
            break;
        }
        let len = ((buf[off] as usize) << 8) | (buf[off + 1] as usize);
        off += 2;
        let end = (off + len).min(buf.len());
        *slot = buf[off..end].to_vec();
        off = end;
    }
    parts
}

pub(super) fn make_ec_mat<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    curve: &str,
    pkcs8: Option<&[u8]>,
    sec1: &[u8],
    scalar: Option<&[u8]>,
    spki: &[u8],
) -> Local<'s, v8::Object> {
    let m = v8::Object::new(scope);
    let nul: Local<v8::Value> = v8::null(scope).into();
    set_str(scope, m, "curve", curve);
    let pkcs8_v = pkcs8
        .map(|b| vec_to_u8_array(scope, b).into())
        .unwrap_or(nul);
    set_prop(scope, m, "pkcs8", pkcs8_v);
    set_u8a(scope, m, "sec1", sec1);
    let scalar_v = scalar
        .map(|b| vec_to_u8_array(scope, b).into())
        .unwrap_or(nul);
    set_prop(scope, m, "scalar", scalar_v);
    set_u8a(scope, m, "spki", spki);
    m
}

pub(super) fn ec_material<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    key: Local<'_, v8::Value>,
) -> Result<Local<'s, v8::Object>, Local<'s, v8::Value>> {
    let mat = key_material(scope, global, key)?;
    let Ok(mo) = Local::<v8::Object>::try_from(mat) else {
        return Err(sc_dom_err(
            scope,
            global,
            "Argument is not a valid CryptoKey",
            "InvalidAccessError",
        ));
    };
    if !get_prop(scope, mo, "curve").is_some_and(|v| v.boolean_value(scope)) {
        return Err(sc_dom_err(
            scope,
            global,
            "Argument is not a valid CryptoKey",
            "InvalidAccessError",
        ));
    }
    Ok(mo)
}

pub(super) fn call_ec_import_op<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    op_name: &str,
    op_args: &[Local<'_, v8::Value>],
) -> Result<Vec<u8>, Local<'s, v8::Value>> {
    let Some(ops) = get_ops_obj(scope, global) else {
        return Err(sc_dom_err(scope, global, "", "DataError"));
    };
    let res = {
        v8::tc_scope!(let tc, scope);
        match call_method(tc, ops, op_name, op_args) {
            Some(v) if !tc.has_caught() => Ok(v),
            _ => {
                let ex = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
                tc.reset();
                Err(ex)
            }
        }
    };
    match res {
        Ok(v) => Ok(read_bytes_from_val(scope, v)),
        Err(ex) => {
            if is_dom_exception(scope, global, ex) {
                return Err(ex);
            }
            let msg = err_msg_string(scope, ex);
            let (text, ename) = match msg.as_str() {
                "EC key data invalid" => ("", "DataError"),
                "EC curve mismatch" => (
                    "The imported EC key specifies a different curve than requested",
                    "DataError",
                ),
                "EC scalar invalid" => ("", "OperationError"),
                "EC pair mismatch" => ("The imported EC key is invalid", "DataError"),
                _ => ("", "DataError"),
            };
            Err(sc_dom_err(scope, global, text, ename))
        }
    }
}

pub(super) type RsaFaceSpec = (
    &'static [&'static str],
    &'static [&'static str],
    fn(&str) -> Option<&'static str>,
);

pub(super) fn rsa_face(alg_name: &str) -> RsaFaceSpec {
    fn oaep_alg(h: &str) -> Option<&'static str> {
        match h {
            "SHA-1" => Some("RSA-OAEP"),
            "SHA-256" => Some("RSA-OAEP-256"),
            "SHA-384" => Some("RSA-OAEP-384"),
            "SHA-512" => Some("RSA-OAEP-512"),
            _ => None,
        }
    }
    fn rsassa_alg(h: &str) -> Option<&'static str> {
        match h {
            "SHA-1" => Some("RS1"),
            "SHA-256" => Some("RS256"),
            "SHA-384" => Some("RS384"),
            "SHA-512" => Some("RS512"),
            _ => None,
        }
    }
    fn pss_alg(h: &str) -> Option<&'static str> {
        match h {
            "SHA-1" => Some("PS1"),
            "SHA-256" => Some("PS256"),
            "SHA-384" => Some("PS384"),
            "SHA-512" => Some("PS512"),
            _ => None,
        }
    }
    if alg_name == "RSASSA-PKCS1-v1_5" {
        (&["verify"], &["sign"], rsassa_alg)
    } else if alg_name == "RSA-PSS" {
        (&["verify"], &["sign"], pss_alg)
    } else {
        (&["encrypt", "wrapKey"], &["decrypt", "unwrapKey"], oaep_alg)
    }
}

pub(super) fn rsa_unflat_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    buf: &[u8],
) -> Local<'s, v8::Object> {
    const NAMES: [&str; 10] = ["pkcs8", "spki", "n", "e", "d", "p", "q", "dp", "dq", "qi"];
    let m = v8::Object::new(scope);
    let nul: Local<v8::Value> = v8::null(scope).into();
    let mut off = 0usize;
    for &nm in &NAMES {
        if off + 2 > buf.len() {
            set_prop(scope, m, nm, nul);
            continue;
        }
        let len = ((buf[off] as usize) << 8) | (buf[off + 1] as usize);
        off += 2;
        if len == 0 {
            set_prop(scope, m, nm, nul);
        } else {
            let end = (off + len).min(buf.len());
            let u8a = vec_to_u8_array(scope, &buf[off..end]);
            set_prop(scope, m, nm, u8a.into());
            off = end;
        }
    }
    m
}

pub(super) fn rsa_material<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    key: Local<'_, v8::Value>,
) -> Result<Local<'s, v8::Object>, Local<'s, v8::Value>> {
    let mat = key_material(scope, global, key)?;
    let Ok(mo) = Local::<v8::Object>::try_from(mat) else {
        return Err(sc_dom_err(
            scope,
            global,
            "Argument is not a valid CryptoKey",
            "InvalidAccessError",
        ));
    };
    if get_prop(scope, mo, "spki").is_none_or(|v| v.is_null_or_undefined()) {
        return Err(sc_dom_err(
            scope,
            global,
            "Argument is not a valid CryptoKey",
            "InvalidAccessError",
        ));
    }
    Ok(mo)
}

fn call_rsa_import_op<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    op_name: &str,
    op_args: &[Local<'_, v8::Value>],
    small_face: &str,
) -> Result<Vec<u8>, Local<'s, v8::Value>> {
    let Some(ops) = get_ops_obj(scope, global) else {
        return Err(sc_dom_err(scope, global, "", "OperationError"));
    };
    let res = {
        v8::tc_scope!(let tc, scope);
        match call_method(tc, ops, op_name, op_args) {
            Some(v) if !tc.has_caught() => Ok(v),
            _ => {
                let ex = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
                tc.reset();
                Err(ex)
            }
        }
    };
    match res {
        Ok(v) => Ok(read_bytes_from_val(scope, v)),
        Err(ex) => {
            if is_dom_exception(scope, global, ex) {
                return Err(ex);
            }
            let msg = err_msg_string(scope, ex);
            if msg == "RSA modulus too small" {
                return Err(sc_dom_err(scope, global, "", small_face));
            }
            if msg == "RSA key data invalid" {
                return Err(sc_dom_err(scope, global, "", "DataError"));
            }
            Err(sc_dom_err(scope, global, &msg, "OperationError"))
        }
    }
}

fn rsa_jwk_uint<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    jwk: Local<'_, v8::Object>,
    mem: &str,
) -> Result<Vec<u8>, Local<'s, v8::Value>> {
    if get_prop(scope, jwk, mem)
        .is_some_and(|v| v.is_string() && v.to_rust_string_lossy(scope).is_empty())
    {
        return Err(sc_dom_err(
            scope,
            global,
            &format!("The JWK \"{mem}\" member was empty."),
            "DataError",
        ));
    }
    let b = jwk_member_bytes(scope, global, jwk, mem)?;
    if b.is_empty() {
        return Err(sc_dom_err(
            scope,
            global,
            &format!("The JWK \"{mem}\" member was empty."),
            "DataError",
        ));
    }
    if b.len() > 1 && b[0] == 0 {
        return Err(sc_dom_err(
            scope,
            global,
            &format!("The JWK \"{mem}\" member contained a leading zero."),
            "DataError",
        ));
    }
    Ok(b)
}

fn same_uint(a: &[u8], b: &[u8]) -> bool {
    let sa = a.iter().position(|&x| x != 0).map_or(&[][..], |i| &a[i..]);
    let sb = b.iter().position(|&x| x != 0).map_or(&[][..], |i| &b[i..]);
    sa == sb
}

#[allow(clippy::too_many_arguments)] // WebIDL importKey RSA dispatcher passes V8 scope + 5 spec args
pub(super) fn rsa_import_key<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    format: &str,
    key_data: Local<'_, v8::Value>,
    alg_name: &str,
    alg_obj: Local<'_, v8::Object>,
    extractable: bool,
    usages: &[String],
) -> Result<Local<'s, v8::Object>, Local<'s, v8::Value>> {
    check_usage_strings(scope, "importKey", usages)?;
    let hash = require_hash_param(scope, global, alg_obj, "importKey", "RsaHashedImportParams")?;
    let (pub_u, priv_u, alg_fn) = rsa_face(alg_name);
    let (m, ktype) = match format {
        "spki" => {
            let kb = require_buf_arg(scope, key_data, "importKey", 2)?;
            check_key_usages(scope, global, usages, pub_u, true)?;
            let kd = vec_to_u8_array(scope, &kb);
            let flat = call_rsa_import_op(
                scope,
                global,
                "op_subtle_rsa_import_spki",
                &[kd.into()],
                "DataError",
            )?;
            (rsa_unflat_obj(scope, &flat), "public")
        }
        "pkcs8" => {
            let kb = require_buf_arg(scope, key_data, "importKey", 2)?;
            check_key_usages(scope, global, usages, priv_u, false)?;
            let kd = vec_to_u8_array(scope, &kb);
            let flat = call_rsa_import_op(
                scope,
                global,
                "op_subtle_rsa_import_pkcs8",
                &[kd.into()],
                "DataError",
            )?;
            (rsa_unflat_obj(scope, &flat), "private")
        }
        "jwk" => {
            let Ok(jwk) = Local::<v8::Object>::try_from(key_data)
                .ok()
                .filter(|_| !key_data.is_null_or_undefined())
                .ok_or(())
            else {
                return Err(sc_dom_err(
                    scope,
                    global,
                    "The JWK \"kty\" member was not \"RSA\"",
                    "DataError",
                ));
            };
            let kty_ok = get_prop(scope, jwk, "kty")
                .is_some_and(|v| v.is_string() && v.to_rust_string_lossy(scope) == "RSA");
            if !kty_ok {
                return Err(sc_dom_err(
                    scope,
                    global,
                    "The JWK \"kty\" member was not \"RSA\"",
                    "DataError",
                ));
            }
            let is_priv = get_prop(scope, jwk, "d").is_some_and(|v| v.is_string());
            check_key_usages(
                scope,
                global,
                usages,
                if is_priv { priv_u } else { pub_u },
                !is_priv,
            )?;
            jwk_require(scope, global, jwk, "n")?;
            jwk_require(scope, global, jwk, "e")?;
            let n = rsa_jwk_uint(scope, global, jwk, "n")?;
            let e = rsa_jwk_uint(scope, global, jwk, "e")?;
            let expected = alg_fn(hash);
            if is_priv {
                for mem in ["d", "p", "q", "dp", "dq", "qi"] {
                    jwk_require(scope, global, jwk, mem)?;
                }
                let d = rsa_jwk_uint(scope, global, jwk, "d")?;
                let p = rsa_jwk_uint(scope, global, jwk, "p")?;
                let q = rsa_jwk_uint(scope, global, jwk, "q")?;
                let dp = rsa_jwk_uint(scope, global, jwk, "dp")?;
                let dq = rsa_jwk_uint(scope, global, jwk, "dq")?;
                let qi = rsa_jwk_uint(scope, global, jwk, "qi")?;
                jwk_validate_common(scope, global, jwk, extractable, usages, expected)?;
                let nu = vec_to_u8_array(scope, &n);
                let eu = vec_to_u8_array(scope, &e);
                let du = vec_to_u8_array(scope, &d);
                let pu = vec_to_u8_array(scope, &p);
                let qu = vec_to_u8_array(scope, &q);
                let flat = call_rsa_import_op(
                    scope,
                    global,
                    "op_subtle_rsa_import_private",
                    &[nu.into(), eu.into(), du.into(), pu.into(), qu.into()],
                    "DataError",
                )?;
                let mo = rsa_unflat_obj(scope, &flat);
                for (mem, got_c) in [("dp", &dp), ("dq", &dq), ("qi", &qi)] {
                    let built = get_prop(scope, mo, mem)
                        .map(|v| read_bytes_from_val(scope, v))
                        .unwrap_or_default();
                    if !same_uint(got_c, &built) {
                        return Err(sc_dom_err(scope, global, "", "DataError"));
                    }
                }
                (mo, "private")
            } else {
                jwk_validate_common(scope, global, jwk, extractable, usages, expected)?;
                let nu = vec_to_u8_array(scope, &n);
                let eu = vec_to_u8_array(scope, &e);
                let flat = call_rsa_import_op(
                    scope,
                    global,
                    "op_subtle_rsa_import_public",
                    &[nu.into(), eu.into()],
                    "OperationError",
                )?;
                (rsa_unflat_obj(scope, &flat), "public")
            }
        }
        _ => {
            return Err(sc_dom_err(
                scope,
                global,
                &format!("Unsupported key format for RSA keys: {format}"),
                "NotSupportedError",
            ));
        }
    };

    let n_bytes = get_prop(scope, m, "n")
        .map(|v| read_bytes_from_val(scope, v))
        .unwrap_or_default();
    let e_bytes = get_prop(scope, m, "e")
        .map(|v| read_bytes_from_val(scope, v))
        .unwrap_or_default();
    let algorithm = v8::Object::new(scope);
    let h_obj = v8::Object::new(scope);
    set_str(scope, h_obj, "name", hash);
    set_str(scope, algorithm, "name", alg_name);
    let mod_v = v8::Integer::new_from_unsigned(scope, (n_bytes.len() * 8) as u32);
    set_prop(scope, algorithm, "modulusLength", mod_v.into());
    set_u8a(scope, algorithm, "publicExponent", &e_bytes);
    set_prop(scope, algorithm, "hash", h_obj.into());

    make_key(
        scope,
        global,
        ktype,
        extractable,
        algorithm.into(),
        usages,
        m.into(),
    )
    .ok_or_else(|| sc_dom_err(scope, global, "", "OperationError"))
}

unsafe extern "C" fn cb_rsa_gen_done(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let alg_name = ctx
        .get_index(scope, 0)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let made = ctx
        .get_index(scope, 1)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(2048);
    let hash = ctx
        .get_index(scope, 2)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let extractable = ctx
        .get_index(scope, 3)
        .is_some_and(|v| v.boolean_value(scope));
    let mut usages = Vec::new();
    if let Some(ua) = ctx
        .get_index(scope, 4)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        for i in 0..ua.length() {
            if let Some(u) = ua.get_index(scope, i) {
                usages.push(u.to_rust_string_lossy(scope));
            }
        }
    }
    let global = scope.get_current_context().global(scope);
    let flat = read_bytes_from_val(scope, args.get(0));
    let m = rsa_unflat_obj(scope, &flat);
    let e_bytes = get_prop(scope, m, "e")
        .map(|v| read_bytes_from_val(scope, v))
        .unwrap_or_default();

    let algorithm = v8::Object::new(scope);
    let h_obj = v8::Object::new(scope);
    set_str(scope, h_obj, "name", &hash);
    set_str(scope, algorithm, "name", &alg_name);
    let mod_v = v8::Integer::new_from_unsigned(scope, made);
    set_prop(scope, algorithm, "modulusLength", mod_v.into());
    set_u8a(scope, algorithm, "publicExponent", &e_bytes);
    set_prop(scope, algorithm, "hash", h_obj.into());

    let (pub_u, priv_u, _) = rsa_face(&alg_name);
    let pub_usages: Vec<String> = usages
        .iter()
        .filter(|u| pub_u.contains(&u.as_str()))
        .cloned()
        .collect();
    let priv_usages: Vec<String> = usages
        .iter()
        .filter(|u| priv_u.contains(&u.as_str()))
        .cloned()
        .collect();

    if let (Some(pub_k), Some(priv_k)) = (
        make_key(
            scope,
            global,
            "public",
            true,
            algorithm.into(),
            &pub_usages,
            m.into(),
        ),
        make_key(
            scope,
            global,
            "private",
            extractable,
            algorithm.into(),
            &priv_usages,
            m.into(),
        ),
    ) {
        let pair = v8::Object::new(scope);
        set_prop(scope, pair, "publicKey", pub_k.into());
        set_prop(scope, pair, "privateKey", priv_k.into());
        rv.set(pair.into());
    }
}

pub(super) fn rsa_generate_key<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    alg_name: &str,
    alg_obj: Local<'_, v8::Object>,
    extractable: bool,
    usages: &[String],
) -> Result<Local<'s, v8::Value>, Local<'s, v8::Value>> {
    check_usage_strings(scope, "generateKey", usages)?;
    let bits = enforce_int_member(
        scope,
        alg_obj,
        "modulusLength",
        "generateKey",
        "RsaHashedKeyGenParams",
        ULONG,
        false,
    )?
    .unwrap_or(0);
    let Some(e_val) = get_prop(scope, alg_obj, "publicExponent").filter(|v| !v.is_undefined())
    else {
        return Err(sc_type_err(
            scope,
            "Failed to execute 'generateKey' on 'SubtleCrypto': RsaKeyGenParams: publicExponent: Missing required property",
        ));
    };
    if !e_val.is_uint8_array() {
        return Err(sc_type_err(
            scope,
            "Failed to execute 'generateKey' on 'SubtleCrypto': RsaKeyGenParams: publicExponent: Must be a Uint8Array",
        ));
    }
    let hash = require_hash_param(
        scope,
        global,
        alg_obj,
        "generateKey",
        "RsaHashedKeyGenParams",
    )?;
    let (pub_u, priv_u, _) = rsa_face(alg_name);
    let mut combined: Vec<&str> = pub_u.to_vec();
    combined.extend_from_slice(priv_u);
    for u in usages {
        if !combined.contains(&u.as_str()) {
            return Err(sc_dom_err(
                scope,
                global,
                "Cannot create a key using the specified key usages.",
                "SyntaxError",
            ));
        }
    }
    if !(256..=8192).contains(&bits) || bits % 8 != 0 {
        return Err(sc_dom_err(
            scope,
            global,
            "The modulus length must be a multiple of 8 bits and >= 256 and <= 8192",
            "OperationError",
        ));
    }
    let e_bytes = to_bytes_vec(scope, e_val);
    let mut ev: u128 = 0;
    for &b in &e_bytes {
        ev = ev.checked_shl(8).unwrap_or(u128::MAX) | u128::from(b);
    }
    if ev != 3 && ev != 65537 {
        return Err(sc_dom_err(
            scope,
            global,
            "The \"publicExponent\" must be either 3 or 65537",
            "OperationError",
        ));
    }
    let made = (bits / 128) * 128;
    if made < 512 {
        return Err(sc_dom_err(scope, global, "", "OperationError"));
    }
    if !usages.iter().any(|u| priv_u.contains(&u.as_str())) {
        return Err(sc_dom_err(
            scope,
            global,
            "Usages cannot be empty when creating a key.",
            "SyntaxError",
        ));
    }
    let ctx = v8::Array::new(scope, 5);
    let av = v8_str(scope, alg_name);
    ctx.set_index(scope, 0, av.into());
    let mv = v8::Integer::new_from_unsigned(scope, made as u32);
    ctx.set_index(scope, 1, mv.into());
    let hv = v8_str(scope, hash);
    ctx.set_index(scope, 2, hv.into());
    let ev_b = v8::Boolean::new(scope, extractable);
    ctx.set_index(scope, 3, ev_b.into());
    let ua = v8::Array::new(scope, usages.len() as i32);
    for (i, u) in usages.iter().enumerate() {
        let uv = v8_str(scope, u);
        ua.set_index(scope, i as u32, uv.into());
    }
    ctx.set_index(scope, 4, ua.into());

    let post_fn = v8::Function::builder_raw(cb_rsa_gen_done)
        .data(ctx.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope);
    Ok(off_thread_promise(
        scope,
        global,
        "rsa_generate",
        "",
        made as f64,
        ev as f64,
        &[],
        post_fn,
        true,
    ))
}

// ML-KEM & Hybrid-KEM helpers
pub(super) fn kem_pub_len(name: &str) -> Option<usize> {
    match name {
        "ML-KEM-512" => Some(800),
        "ML-KEM-768" => Some(1184),
        "ML-KEM-1024" => Some(1568),
        "MLKEM768-P256" => Some(1249),
        "MLKEM768-X25519" => Some(1216),
        "MLKEM1024-P384" => Some(1665),
        _ => None,
    }
}

pub(super) fn kem_ct_len(name: &str) -> Option<usize> {
    match name {
        "ML-KEM-512" => Some(768),
        "ML-KEM-768" => Some(1088),
        "ML-KEM-1024" => Some(1568),
        "MLKEM768-P256" => Some(1153),
        "MLKEM768-X25519" => Some(1120),
        "MLKEM1024-P384" => Some(1665),
        _ => None,
    }
}

pub(super) fn kem_seed_len(name: &str) -> usize {
    if name.starts_with("ML-KEM-") {
        64
    } else {
        32
    }
}

pub(super) fn kem_supports_der(name: &str) -> bool {
    name.starts_with("ML-KEM-")
}

fn kem_oid(name: &str) -> [u8; 9] {
    [
        0x60,
        0x86,
        0x48,
        0x01,
        0x65,
        0x03,
        0x04,
        0x04,
        match name {
            "ML-KEM-512" => 1,
            "ML-KEM-768" => 2,
            _ => 3,
        },
    ]
}

pub(super) fn kem_spki(name: &str, pub_b: &[u8]) -> Vec<u8> {
    let oid = kem_oid(name);
    let bit_len = pub_b.len() + 1;
    let seq_len = 13 + 4 + bit_len;
    let mut out = vec![0u8; 4 + seq_len];
    out[0] = 0x30;
    out[1] = 0x82;
    out[2] = (seq_len >> 8) as u8;
    out[3] = (seq_len & 255) as u8;
    out[4..8].copy_from_slice(&[0x30, 0x0b, 0x06, 0x09]);
    out[8..17].copy_from_slice(&oid);
    out[17] = 0x03;
    out[18] = 0x82;
    out[19] = (bit_len >> 8) as u8;
    out[20] = (bit_len & 255) as u8;
    out[21] = 0x00;
    out[22..22 + pub_b.len()].copy_from_slice(pub_b);
    out
}

pub(super) fn kem_pkcs8(name: &str, seed: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; 86];
    out[0..9].copy_from_slice(&[0x30, 0x54, 0x02, 0x01, 0x00, 0x30, 0x0b, 0x06, 0x09]);
    out[9..18].copy_from_slice(&kem_oid(name));
    out[18..22].copy_from_slice(&[0x04, 0x42, 0x80, 0x40]);
    let copy_n = seed.len().min(64);
    out[22..22 + copy_n].copy_from_slice(&seed[..copy_n]);
    out
}

pub(super) fn kem_import<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    format: &str,
    key_data: Local<'_, v8::Value>,
    name: &str,
    extractable: bool,
    usages: &[String],
) -> Result<Local<'s, v8::Object>, Local<'s, v8::Value>> {
    check_usage_strings(scope, "importKey", usages)?;
    let pub_len = kem_pub_len(name).unwrap_or(1184);
    let seed_len = kem_seed_len(name);
    let (pub_b, seed_opt, ktype) = match format {
        "raw" | "raw-secret" => {
            return Err(sc_dom_err(
                scope,
                global,
                "Unsupported import key format for algorithm",
                "NotSupportedError",
            ));
        }
        "raw-public" => {
            let bytes = require_buf_arg(scope, key_data, "importKey", 2)?;
            if bytes.len() != pub_len {
                return Err(sc_dom_err(scope, global, "", "DataError"));
            }
            (bytes, None, "public")
        }
        "raw-seed" => {
            let seed = require_buf_arg(scope, key_data, "importKey", 2)?;
            if seed.len() != seed_len {
                return Err(sc_dom_err(scope, global, "", "DataError"));
            }
            let nv = v8_str(scope, name);
            let su = vec_to_u8_array(scope, &seed);
            let pv = call_op_raw(
                scope,
                global,
                "op_subtle_kem_public",
                &[nv.into(), su.into()],
            )?;
            (read_bytes_from_val(scope, pv), Some(seed), "private")
        }
        "spki" => {
            if !kem_supports_der(name) {
                return Err(sc_dom_err(
                    scope,
                    global,
                    "Unsupported import key format for algorithm",
                    "NotSupportedError",
                ));
            }
            let bytes = require_buf_arg(scope, key_data, "importKey", 2)?;
            let hdr = &kem_spki(name, &vec![0u8; pub_len])[..22];
            if bytes.len() != 22 + pub_len || &bytes[..22] != hdr {
                return Err(sc_dom_err(scope, global, "", "DataError"));
            }
            (bytes[22..].to_vec(), None, "public")
        }
        "pkcs8" => {
            if !kem_supports_der(name) {
                return Err(sc_dom_err(
                    scope,
                    global,
                    "Unsupported import key format for algorithm",
                    "NotSupportedError",
                ));
            }
            let bytes = require_buf_arg(scope, key_data, "importKey", 2)?;
            let hdr = &kem_pkcs8(name, &[0u8; 64])[..22];
            if bytes.len() != 86 || &bytes[..22] != hdr {
                return Err(sc_dom_err(scope, global, "", "DataError"));
            }
            let seed = bytes[22..].to_vec();
            let nv = v8_str(scope, name);
            let su = vec_to_u8_array(scope, &seed);
            let pv = call_op_raw(
                scope,
                global,
                "op_subtle_kem_public",
                &[nv.into(), su.into()],
            )?;
            (read_bytes_from_val(scope, pv), Some(seed), "private")
        }
        "jwk" => {
            let Ok(jwk) = Local::<v8::Object>::try_from(key_data)
                .ok()
                .filter(|_| !key_data.is_null_or_undefined())
                .ok_or(())
            else {
                return Err(sc_dom_err(
                    scope,
                    global,
                    "The JWK \"kty\" member was not \"AKP\"",
                    "DataError",
                ));
            };
            let kty_ok = get_prop(scope, jwk, "kty")
                .is_some_and(|v| v.is_string() && v.to_rust_string_lossy(scope) == "AKP");
            if !kty_ok {
                return Err(sc_dom_err(
                    scope,
                    global,
                    "The JWK \"kty\" member was not \"AKP\"",
                    "DataError",
                ));
            }
            jwk_validate_common(scope, global, jwk, extractable, usages, Some(name))?;
            jwk_require(scope, global, jwk, "pub")?;
            let pb = if get_prop(scope, jwk, "pub")
                .is_some_and(|v| v.is_string() && v.to_rust_string_lossy(scope).is_empty())
            {
                Vec::new()
            } else {
                jwk_member_bytes(scope, global, jwk, "pub")?
            };
            if pb.len() != pub_len {
                return Err(sc_dom_err(scope, global, "", "DataError"));
            }
            if let Some(priv_v) = get_prop(scope, jwk, "priv").filter(|v| !v.is_undefined()) {
                let raw = if priv_v.is_string() && priv_v.to_rust_string_lossy(scope).is_empty() {
                    Vec::new()
                } else {
                    jwk_member_bytes(scope, global, jwk, "priv")?
                };
                if raw.len() != seed_len {
                    return Err(sc_dom_err(scope, global, "", "DataError"));
                }
                let nv = v8_str(scope, name);
                let su = vec_to_u8_array(scope, &raw);
                let pv = call_op_raw(
                    scope,
                    global,
                    "op_subtle_kem_public",
                    &[nv.into(), su.into()],
                )?;
                let got = read_bytes_from_val(scope, pv);
                if got != pb {
                    return Err(sc_dom_err(scope, global, "", "DataError"));
                }
                (pb, Some(raw), "private")
            } else {
                (pb, None, "public")
            }
        }
        _ => {
            return Err(sc_dom_err(
                scope,
                global,
                "Unsupported import key format for algorithm",
                "NotSupportedError",
            ));
        }
    };

    let allowed: &[&str] = if ktype == "private" {
        &["decapsulateBits", "decapsulateKey"]
    } else {
        &["encapsulateBits", "encapsulateKey"]
    };
    check_key_usages(scope, global, usages, allowed, ktype == "public")?;

    let m = v8::Object::new(scope);
    set_u8a(scope, m, "pub", &pub_b);
    if let Some(s) = seed_opt {
        set_u8a(scope, m, "seed", &s);
    }
    let alg_o = v8::Object::new(scope);
    set_str(scope, alg_o, "name", name);
    make_key(
        scope,
        global,
        ktype,
        extractable,
        alg_o.into(),
        usages,
        m.into(),
    )
    .ok_or_else(|| sc_dom_err(scope, global, "", "OperationError"))
}

// ============================================================================
// `CryptoKey` ctor, `__diting_subtle_hooks` (for `ed25519_d1j`), & clone hook
// ============================================================================

unsafe extern "C" fn cb_ck_illegal_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !args.is_construct_call() {
        let s = v8_str(
            scope,
            "Class constructor CryptoKey cannot be invoked without 'new'",
        );
        let e = v8::Exception::type_error(scope, s);
        scope.throw_exception(e);
        return;
    }
    let nm = Local::<v8::Object>::try_from(args.new_target())
        .ok()
        .and_then(|o| get_prop(scope, o, "name"))
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "?".to_string());
    let e = sc_type_err(
        scope,
        &format!("Failed to construct '{nm}': Illegal constructor"),
    );
    scope.throw_exception(e);
}

unsafe extern "C" fn cb_hook_make_key(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let ktype = args.get(0).to_rust_string_lossy(scope);
    let ext = args.get(1).boolean_value(scope);
    let alg = args.get(2);
    let usages = match read_usages_arg(scope, args.get(3)) {
        Ok(u) => u,
        Err(e) => {
            scope.throw_exception(e);
            return;
        }
    };
    if let Some(k) = make_key(scope, global, &ktype, ext, alg, &usages, args.get(4)) {
        rv.set(k.into());
    }
}

unsafe extern "C" fn cb_hook_key_bytes(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    match key_material(scope, global, args.get(0)) {
        Ok(m) => rv.set(m),
        Err(e) => {
            scope.throw_exception(e);
        }
    }
}

unsafe extern "C" fn cb_hook_to_bytes(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let bs = to_bytes_vec(scope, args.get(0));
    rv.set(vec_to_u8_array(scope, &bs).into());
}

unsafe extern "C" fn cb_hook_buffer_of(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let bs = to_bytes_vec(scope, args.get(0));
    rv.set(bytes_to_ab(scope, &bs).into());
}

unsafe extern "C" fn cb_hook_b64url_to_bytes(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(s) = val_to_str(scope, args.get(0)) else {
        return;
    };
    let mut std_s: String = s
        .chars()
        .map(|c| match c {
            '-' => '+',
            '_' => '/',
            _ => c,
        })
        .collect();
    while !std_s.len().is_multiple_of(4) {
        std_s.push('=');
    }
    let sv = v8_str(scope, &std_s);
    let Some(bin_v) = call_global(scope, global, "atob", &[sv.into()]) else {
        return;
    };
    let bin = bin_v.to_rust_string_lossy(scope);
    let out: Vec<u8> = bin.chars().map(|c| (c as u32 & 0xFF) as u8).collect();
    rv.set(vec_to_u8_array(scope, &out).into());
}

unsafe extern "C" fn cb_hook_bytes_to_b64url(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let bs = to_bytes_vec(scope, args.get(0));
    rv.set(v8_str(scope, &bytes_to_b64url_str(&bs)).into());
}

unsafe extern "C" fn cb_hook_run_op(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(fn_arg) = Local::<v8::Function>::try_from(args.get(0)) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let undef = v8::undefined(scope);
    let res = {
        v8::tc_scope!(let tc, scope);
        match fn_arg.call(tc, undef.into(), &[]) {
            Some(v) if !tc.has_caught() => Ok(v),
            _ => {
                let ex = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
                tc.reset();
                Err(ex)
            }
        }
    };
    match res {
        Ok(v) => rv.set(v),
        Err(ex) => {
            if is_dom_exception(scope, global, ex) {
                scope.throw_exception(ex);
            } else {
                let msg = err_msg_string(scope, ex);
                let de = sc_dom_err(scope, global, &msg, "OperationError");
                scope.throw_exception(de);
            }
        }
    }
}

unsafe extern "C" fn cb_ck_clone_hook(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let src = args.get(0);
    let seen = Local::<v8::Map>::try_from(args.get(1)).ok();
    if let Some(sm) = seen {
        if sm.has(scope, src).unwrap_or(false) {
            if let Some(hit) = sm.get(scope, src) {
                rv.set(hit);
                return;
            }
        }
    }
    let Ok(so) = Local::<v8::Object>::try_from(src) else {
        return;
    };
    let mat = match key_material(scope, global, src) {
        Ok(m) => m,
        Err(e) => {
            scope.throw_exception(e);
            return;
        }
    };
    let ktype = get_prop(scope, so, "type")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let ext = get_prop(scope, so, "extractable").is_some_and(|v| v.boolean_value(scope));
    let alg = get_prop(scope, so, "algorithm").unwrap_or_else(|| v8::undefined(scope).into());
    let usages = key_usages_vec(scope, so);
    if let Some(copy) = make_key(scope, global, &ktype, ext, alg, &usages, mat) {
        if let Some(sm) = seen {
            let _ = sm.set(scope, src, copy.into());
        }
        rv.set(copy.into());
    }
}

pub(super) fn install_crypto_key_and_hooks(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    if let Some(km) = new_weak_map(scope, global) {
        install_hidden_val(scope, global, "__diting_subtle_km", km.into());
    }

    if let Some((ck_ctor, ck_p)) =
        build_iface(scope, global, "CryptoKey", 0, cb_ck_illegal_ctor, None)
    {
        let sym = v8::Symbol::get_to_string_tag(scope);
        let tv = v8_str(scope, "CryptoKey");
        let _ = ck_p.define_own_property(
            scope,
            sym.into(),
            tv.into(),
            PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
        );
        seal_iface(scope, ck_ctor, ck_p);
    }

    let hooks = v8::Object::new(scope);
    for (nm, len, cb) in [
        ("makeKey", 5, cb_hook_make_key as RawCb),
        ("keyBytes", 1, cb_hook_key_bytes as RawCb),
        ("toBytes", 1, cb_hook_to_bytes as RawCb),
        ("bufferOf", 1, cb_hook_buffer_of as RawCb),
        ("b64urlToBytes", 1, cb_hook_b64url_to_bytes as RawCb),
        ("bytesToB64url", 1, cb_hook_bytes_to_b64url as RawCb),
        ("runOp", 1, cb_hook_run_op as RawCb),
    ] {
        if let Some(f) = make_native_fn(scope, cb, nm, len, None) {
            set_prop(scope, hooks, nm, f.into());
        }
    }
    set_prop(scope, global, "__diting_subtle_hooks", hooks.into());

    let clone_hooks = match get_prop(scope, global, "__diting_clone_hooks")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        Some(o) => o,
        None => {
            let o = v8::Object::new(scope);
            install_hidden_val(scope, global, "__diting_clone_hooks", o.into());
            o
        }
    };
    if let Some(ch_fn) = make_native_fn(scope, cb_ck_clone_hook, "", 2, None) {
        set_prop(scope, clone_hooks, "CryptoKey", ch_fn.into());
    }
}
