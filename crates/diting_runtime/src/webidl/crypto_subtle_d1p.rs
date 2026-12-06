//! Phase D1p: Native `SubtleCrypto` `deriveBits` / `deriveKey`, `wrapKey` / `unwrapKey`,
//! `SubtleCrypto` constructor + `supports`, and `crypto.subtle`.

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute, ReturnValue};

use super::blob_form_d1e::{call_method, get_prop, set_prop, v8_str};
use super::crypto_asym_d1p::install_crypto_key_and_hooks;
use super::crypto_cipher_kdf_d1p::{
    cb_sc_digest, cb_sc_export_key, cb_sc_import_key, ecdh_derive_bits, hash_block_size, is_kdf,
    kdf_derive_bits, kdf_params, subtle_cipher, SyncOrAsync,
};
use super::crypto_kem_d1p::{
    cb_encap_key_cont, cb_sc_decapsulate_bits, cb_sc_decapsulate_key, cb_sc_encapsulate_bits,
    cb_sc_encapsulate_key, cb_sc_get_public_key, cb_secret_shared_err,
};
use super::crypto_keys_d1p::{
    as_resolver, canon_algo_name, check_usage_strings, enforce_int_member, key_material,
    known_algo_name, normalize_algo, normalize_for, normalize_hash, read_usages_arg,
    require_base_key, require_crypto_key, require_format, sc_dom_err, sc_reject, sc_type_err,
    to_bytes_vec, IMPORT_ALGS, ULONG, USHORT, WRAP_ALGS,
};
use super::crypto_sign_gen_d1p::{
    cb_sc_decrypt, cb_sc_encrypt, cb_sc_generate_key, cb_sc_sign, cb_sc_verify,
};
use super::finalize_window::{make_native_fn, RawCb};
use super::value_families::{build_iface, seal_iface};

pub(crate) fn crypto_subtle_external_refs() -> [RawCb; 18] {
    [
        cb_sc_illegal_ctor,
        cb_sc_supports,
        cb_sc_derive_bits,
        cb_sc_derive_key,
        cb_sc_wrap_key,
        cb_sc_unwrap_key,
        cb_sc_encapsulate_bits,
        cb_sc_encapsulate_key,
        cb_sc_decapsulate_bits,
        cb_sc_decapsulate_key,
        cb_sc_get_public_key,
        cb_fwd_resolve,
        cb_fwd_reject,
        cb_derive_key_cont,
        cb_wrap_key_cont,
        cb_unwrap_key_cont,
        cb_secret_shared_err,
        cb_encap_key_cont,
    ]
}

// ============================================================================
// Monkeypatch-safe Promise continuation helpers (`Promise::then2`)
// ============================================================================

pub(super) unsafe extern "C" fn cb_fwd_resolve(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if let Some(res) = as_resolver(args.data()) {
        res.resolve(scope, args.get(0));
    }
}

unsafe extern "C" fn cb_fwd_reject(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if let Some(res) = as_resolver(args.data()) {
        res.reject(scope, args.get(0));
    }
}

fn pipe_into_resolver(
    scope: &mut v8::PinScope<'_, '_>,
    resolver: Local<'_, v8::PromiseResolver>,
    val: Local<'_, v8::Value>,
) {
    if let Ok(p) = Local::<v8::Promise>::try_from(val) {
        if let (Some(ok), Some(err)) = (
            v8::Function::builder_raw(cb_fwd_resolve)
                .data(resolver.into())
                .constructor_behavior(v8::ConstructorBehavior::Throw)
                .build(scope),
            v8::Function::builder_raw(cb_fwd_reject)
                .data(resolver.into())
                .constructor_behavior(v8::ConstructorBehavior::Throw)
                .build(scope),
        ) {
            let _ = p.then2(scope, ok, err);
        }
    } else {
        resolver.resolve(scope, val);
    }
}

pub(super) fn attach_then<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    prom: Local<'_, v8::Promise>,
    ctx: Local<'_, v8::Array>,
    on_ok_cb: RawCb,
) -> Local<'s, v8::Value> {
    let Some(resolver) = v8::PromiseResolver::new(scope) else {
        return v8::undefined(scope).into();
    };
    let out_p = resolver.get_promise(scope);
    ctx.set_index(scope, 0, resolver.into());
    if let (Some(ok), Some(err)) = (
        v8::Function::builder_raw(on_ok_cb)
            .data(ctx.into())
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope),
        v8::Function::builder_raw(cb_fwd_reject)
            .data(resolver.into())
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope),
    ) {
        let _ = prom.then2(scope, ok, err);
    }
    out_p.into()
}

pub(super) fn call_self_method<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    self_obj: Local<'_, v8::Object>,
    name: &str,
    m_args: &[Local<'_, v8::Value>],
) -> Result<Local<'s, v8::Value>, Local<'s, v8::Value>> {
    v8::tc_scope!(let tc, scope);
    match call_method(tc, self_obj, name, m_args) {
        Some(v) if !tc.has_caught() => Ok(v),
        _ => {
            let ex = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
            tc.reset();
            Err(ex)
        }
    }
}

// ============================================================================
// deriveBits, deriveKey, wrapKey, unwrapKey
// ============================================================================

pub(super) unsafe extern "C" fn cb_sc_derive_bits(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let res = (|| -> Result<SyncOrAsync, Local<v8::Value>> {
        let base_key = require_crypto_key(scope, global, args.get(1), "deriveBits", 2)?;
        let (alg_name, alg) = normalize_algo(scope, global, args.get(0))?;
        let len_opt = if args.length() > 2 {
            Some(args.get(2))
        } else {
            None
        };
        if is_kdf(&alg_name) {
            let p = kdf_params(scope, global, &alg_name, alg, "deriveBits")?;
            return kdf_derive_bits(
                scope,
                global,
                &alg_name,
                &p,
                base_key,
                len_opt,
                "deriveBits",
            );
        }
        if alg_name == "ECDH" {
            let ab = ecdh_derive_bits(scope, global, alg, base_key, len_opt, "deriveBits")?;
            return Ok(SyncOrAsync::Sync(ab));
        }
        let _ = key_material(scope, global, base_key.into())?;
        Err(sc_dom_err(
            scope,
            global,
            &format!("deriveBits does not support {alg_name}"),
            "NotSupportedError",
        ))
    })();
    match res {
        Ok(sa) => rv.set(sa.into_promise(scope)),
        Err(e) => rv.set(sc_reject(scope, e)),
    }
}

unsafe extern "C" fn cb_derive_key_cont(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(resolver) = ctx.get_index(scope, 0).and_then(as_resolver) else {
        return;
    };
    let Some(self_obj) = ctx
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let raw = v8_str(scope, "raw");
    let d_alg = ctx
        .get_index(scope, 2)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let ext = ctx
        .get_index(scope, 3)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let usages = ctx
        .get_index(scope, 4)
        .unwrap_or_else(|| v8::undefined(scope).into());
    match call_self_method(
        scope,
        self_obj,
        "importKey",
        &[raw.into(), args.get(0), d_alg, ext, usages],
    ) {
        Ok(v) => pipe_into_resolver(scope, resolver, v),
        Err(e) => {
            resolver.reject(scope, e);
        }
    }
}

pub(super) unsafe extern "C" fn cb_sc_derive_key(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let res = (|| -> Result<Local<v8::Value>, Local<v8::Value>> {
        let base_key = require_crypto_key(scope, global, args.get(1), "deriveKey", 2)?;
        let (p_name, p_alg) = normalize_algo(scope, global, args.get(0))?;
        let kdf_opt = if is_kdf(&p_name) {
            Some(kdf_params(scope, global, &p_name, p_alg, "deriveKey")?)
        } else {
            None
        };
        let derived_arg = args.get(2);
        let (d_name, d_alg) = normalize_algo(scope, global, derived_arg)?;
        let bits_opt: Option<Local<v8::Value>> = if d_name == "HMAC" {
            let l_opt = enforce_int_member(
                scope,
                d_alg,
                "length",
                "deriveKey",
                "HmacImportParams",
                ULONG,
                true,
            )?;
            if l_opt == Some(0) {
                return Err(sc_type_err(scope, "HMAC key length must not be zero"));
            }
            let b = match l_opt {
                Some(l) => l,
                None => {
                    let hv = get_prop(scope, d_alg, "hash")
                        .unwrap_or_else(|| v8::undefined(scope).into());
                    let h = normalize_hash(scope, global, hv)?;
                    (hash_block_size(h) * 8) as u64
                }
            };
            Some(v8::Number::new(scope, b as f64).into())
        } else if matches!(
            d_name.as_str(),
            "AES-CTR" | "AES-CBC" | "AES-GCM" | "AES-KW"
        ) {
            let b = enforce_int_member(
                scope,
                d_alg,
                "length",
                "deriveKey",
                "AesDerivedKeyParams",
                USHORT,
                false,
            )?
            .unwrap_or(0);
            if b == 192 {
                return Err(sc_dom_err(
                    scope,
                    global,
                    "192-bit AES keys are not supported",
                    "OperationError",
                ));
            }
            if b != 128 && b != 256 {
                return Err(sc_dom_err(
                    scope,
                    global,
                    "AES key length must be 128 or 256 bits",
                    "OperationError",
                ));
            }
            Some(v8::Number::new(scope, b as f64).into())
        } else if is_kdf(&d_name) {
            Some(v8::null(scope).into())
        } else if canon_algo_name(&d_name.to_ascii_uppercase()).is_some() {
            return Err(sc_dom_err(
                scope,
                global,
                &format!(
                    "Failed to execute 'deriveKey' on 'SubtleCrypto': {d_name}: Unsupported operation: get key length"
                ),
                "NotSupportedError",
            ));
        } else {
            return Err(sc_dom_err(
                scope,
                global,
                &format!("deriveKey does not support deriving {d_name}"),
                "NotSupportedError",
            ));
        };

        let sa = if let Some(ref kdf) = kdf_opt {
            kdf_derive_bits(scope, global, &p_name, kdf, base_key, bits_opt, "deriveKey")?
        } else if p_name == "ECDH" {
            SyncOrAsync::Sync(ecdh_derive_bits(
                scope,
                global,
                p_alg,
                base_key,
                bits_opt,
                "deriveKey",
            )?)
        } else {
            let _ = key_material(scope, global, base_key.into())?;
            return Err(sc_dom_err(
                scope,
                global,
                &format!("deriveKey does not support {p_name}"),
                "NotSupportedError",
            ));
        };

        let self_obj = args.this();
        match sa {
            SyncOrAsync::Sync(ab) => {
                let raw = v8_str(scope, "raw");
                call_self_method(
                    scope,
                    self_obj,
                    "importKey",
                    &[raw.into(), ab.into(), derived_arg, args.get(3), args.get(4)],
                )
            }
            SyncOrAsync::Async(prom_v) => {
                let Ok(prom) = Local::<v8::Promise>::try_from(prom_v) else {
                    return Err(sc_dom_err(scope, global, "", "OperationError"));
                };
                let ctx = v8::Array::new(scope, 5);
                ctx.set_index(scope, 1, self_obj.into());
                ctx.set_index(scope, 2, derived_arg);
                ctx.set_index(scope, 3, args.get(3));
                ctx.set_index(scope, 4, args.get(4));
                Ok(attach_then(scope, prom, ctx, cb_derive_key_cont))
            }
        }
    })();
    match res {
        Ok(v) => rv.set(v),
        Err(e) => rv.set(sc_reject(scope, e)),
    }
}

unsafe extern "C" fn cb_wrap_key_cont(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(resolver) = ctx.get_index(scope, 0).and_then(as_resolver) else {
        return;
    };
    let fmt = ctx
        .get_index(scope, 1)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let alg = ctx
        .get_index(scope, 2)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let Some(wkey) = ctx
        .get_index(scope, 3)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let exported = args.get(0);
    let bytes = if fmt == "jwk" {
        let Some(js) = v8::json::stringify(scope, exported) else {
            let err = sc_dom_err(scope, global, "", "OperationError");
            resolver.reject(scope, err);
            return;
        };
        js.to_rust_string_lossy(scope).into_bytes()
    } else {
        to_bytes_vec(scope, exported)
    };
    match subtle_cipher(scope, global, true, alg, wkey, &bytes, true) {
        Ok(sa) => {
            let pv = sa.into_promise(scope);
            pipe_into_resolver(scope, resolver, pv);
        }
        Err(e) => {
            resolver.reject(scope, e);
        }
    }
}

pub(super) unsafe extern "C" fn cb_sc_wrap_key(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let res = (|| -> Result<Local<v8::Value>, Local<v8::Value>> {
        let key = require_crypto_key(scope, global, args.get(1), "wrapKey", 2)?;
        let wrapping_key = require_crypto_key(scope, global, args.get(2), "wrapKey", 3)?;
        let format = require_format(scope, args.get(0), "wrapKey")?;
        let (alg_name, alg) = normalize_for(scope, global, args.get(3), "wrapKey", &WRAP_ALGS)?;
        require_base_key(scope, global, wrapping_key, &alg_name, "wrapKey")?;
        let _ = key_material(scope, global, key.into())?;
        let k_alg_name = get_prop(scope, key, "algorithm")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|a| get_prop(scope, a, "name"))
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        if is_kdf(&k_alg_name) {
            return Err(sc_dom_err(
                scope,
                global,
                &format!("{k_alg_name}: Unsupported operation: exportKey"),
                "NotSupportedError",
            ));
        }
        if !get_prop(scope, key, "extractable").is_some_and(|v| v.boolean_value(scope)) {
            return Err(sc_dom_err(
                scope,
                global,
                "key is not extractable",
                "InvalidAccessError",
            ));
        }
        let fv = v8_str(scope, &format);
        let exp_p = call_self_method(scope, args.this(), "exportKey", &[fv.into(), key.into()])?;
        let Ok(prom) = Local::<v8::Promise>::try_from(exp_p) else {
            return Err(sc_dom_err(scope, global, "", "OperationError"));
        };
        let ctx = v8::Array::new(scope, 4);
        ctx.set_index(scope, 1, fv.into());
        ctx.set_index(scope, 2, alg.into());
        ctx.set_index(scope, 3, wrapping_key.into());
        Ok(attach_then(scope, prom, ctx, cb_wrap_key_cont))
    })();
    match res {
        Ok(v) => rv.set(v),
        Err(e) => rv.set(sc_reject(scope, e)),
    }
}

#[allow(clippy::too_many_arguments)] // WebIDL unwrapKey continuation marshals V8 scope + 5 spec args
fn finish_unwrap<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    self_obj: Local<'_, v8::Object>,
    format: &str,
    decrypted: Local<'s, v8::Value>,
    unwrapped_alg: Local<'_, v8::Value>,
    extractable: Local<'_, v8::Value>,
    usages: Local<'_, v8::Value>,
) -> Result<Local<'s, v8::Value>, Local<'s, v8::Value>> {
    let key_data: Local<v8::Value> = if format == "jwk" {
        let bytes = to_bytes_vec(scope, decrypted);
        let Ok(utf8) = std::str::from_utf8(&bytes) else {
            return Err(sc_dom_err(
                scope,
                global,
                "JWK input could not be parsed to a JSON dictionary",
                "DataError",
            ));
        };
        let clean = utf8.strip_prefix('\u{feff}').unwrap_or(utf8);
        let js_s = v8_str(scope, clean);
        let parsed = {
            v8::tc_scope!(let tc, scope);
            let p = v8::json::parse(tc, js_s);
            if tc.has_caught() {
                tc.reset();
                None
            } else {
                p
            }
        };
        let Some(pv) = parsed.filter(|v| !v.is_null() && v.is_object() && !v.is_array()) else {
            return Err(sc_dom_err(
                scope,
                global,
                "JWK input could not be parsed to a JSON dictionary",
                "DataError",
            ));
        };
        pv
    } else {
        decrypted
    };
    let fv = v8_str(scope, format);
    call_self_method(
        scope,
        self_obj,
        "importKey",
        &[fv.into(), key_data, unwrapped_alg, extractable, usages],
    )
}

unsafe extern "C" fn cb_unwrap_key_cont(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(resolver) = ctx.get_index(scope, 0).and_then(as_resolver) else {
        return;
    };
    let Some(self_obj) = ctx
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let fmt = ctx
        .get_index(scope, 2)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let u_alg = ctx
        .get_index(scope, 3)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let ext = ctx
        .get_index(scope, 4)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let usages = ctx
        .get_index(scope, 5)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let global = scope.get_current_context().global(scope);
    match finish_unwrap(
        scope,
        global,
        self_obj,
        &fmt,
        args.get(0),
        u_alg,
        ext,
        usages,
    ) {
        Ok(v) => pipe_into_resolver(scope, resolver, v),
        Err(e) => {
            resolver.reject(scope, e);
        }
    }
}

pub(super) unsafe extern "C" fn cb_sc_unwrap_key(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let res = (|| -> Result<Local<v8::Value>, Local<v8::Value>> {
        let unwrapping_key = require_crypto_key(scope, global, args.get(2), "unwrapKey", 3)?;
        let format = require_format(scope, args.get(0), "unwrapKey")?;
        let (alg_name, alg) = normalize_for(scope, global, args.get(3), "unwrapKey", &WRAP_ALGS)?;
        let _ = normalize_for(scope, global, args.get(4), "unwrapKey", &IMPORT_ALGS)?;
        let usages = read_usages_arg(scope, args.get(6))?;
        check_usage_strings(scope, "unwrapKey", &usages)?;
        require_base_key(scope, global, unwrapping_key, &alg_name, "unwrapKey")?;
        let wrapped = to_bytes_vec(scope, args.get(1));
        let sa = subtle_cipher(
            scope,
            global,
            false,
            alg.into(),
            unwrapping_key,
            &wrapped,
            true,
        )?;
        let self_obj = args.this();
        match sa {
            SyncOrAsync::Sync(ab) => finish_unwrap(
                scope,
                global,
                self_obj,
                &format,
                ab.into(),
                args.get(4),
                args.get(5),
                args.get(6),
            ),
            SyncOrAsync::Async(prom_v) => {
                let Ok(prom) = Local::<v8::Promise>::try_from(prom_v) else {
                    return Err(sc_dom_err(scope, global, "", "OperationError"));
                };
                let ctx = v8::Array::new(scope, 6);
                ctx.set_index(scope, 1, self_obj.into());
                let fv = v8_str(scope, &format);
                ctx.set_index(scope, 2, fv.into());
                ctx.set_index(scope, 3, args.get(4));
                ctx.set_index(scope, 4, args.get(5));
                ctx.set_index(scope, 5, args.get(6));
                Ok(attach_then(scope, prom, ctx, cb_unwrap_key_cont))
            }
        }
    })();
    match res {
        Ok(v) => rv.set(v),
        Err(e) => rv.set(sc_reject(scope, e)),
    }
}

// ============================================================================
// SubtleCrypto constructor, `SubtleCrypto.supports`, & `crypto.subtle`
// ============================================================================

unsafe extern "C" fn cb_sc_illegal_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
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

fn supports_list(op: &str) -> Option<&'static [&'static str]> {
    match op {
        "digest" => Some(&["SHA-1", "SHA-256", "SHA-384", "SHA-512"]),
        "generateKey" => Some(&["Ed25519", "X25519", "ML-KEM-768", "ML-KEM-1024"]),
        "sign" | "verify" => Some(&["Ed25519", "HMAC", "RSASSA-PKCS1-v1_5"]),
        "encrypt" | "decrypt" => Some(&["RSA-OAEP"]),
        "wrapKey" | "unwrapKey" => Some(&["AES-KW", "RSA-OAEP"]),
        "importKey" => Some(&[
            "AES-CBC",
            "AES-CTR",
            "AES-GCM",
            "AES-KW",
            "Ed25519",
            "HKDF",
            "ML-KEM-768",
            "ML-KEM-1024",
            "PBKDF2",
            "X25519",
        ]),
        "exportKey" => Some(&[
            "AES-CBC",
            "AES-CTR",
            "AES-GCM",
            "AES-KW",
            "ECDH",
            "ECDSA",
            "Ed25519",
            "HMAC",
            "ML-KEM-768",
            "ML-KEM-1024",
            "RSA-OAEP",
            "RSA-PSS",
            "RSASSA-PKCS1-v1_5",
            "X25519",
        ]),
        "getPublicKey" => Some(&[
            "ECDH",
            "ECDSA",
            "Ed25519",
            "ML-KEM-768",
            "ML-KEM-1024",
            "RSA-OAEP",
            "RSA-PSS",
            "RSASSA-PKCS1-v1_5",
            "X25519",
        ]),
        "encapsulateBits" | "encapsulateKey" | "decapsulateBits" | "decapsulateKey" => {
            Some(&["ML-KEM-768", "ML-KEM-1024"])
        }
        _ => None,
    }
}

unsafe extern "C" fn cb_sc_supports(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if args.length() < 2 {
        let e = sc_type_err(
            scope,
            &format!(
                "Failed to execute 'supports' on 'SubtleCrypto': 2 arguments required, but only {} present.",
                args.length()
            ),
        );
        scope.throw_exception(e);
        return;
    }
    let op = match args.get(0).to_string(scope) {
        Some(s) => s.to_rust_string_lossy(scope),
        None => return,
    };
    let Some(ok_list) = supports_list(&op) else {
        rv.set_bool(false);
        return;
    };
    let alg = args.get(1);
    let dict_opt = if !alg.is_null_or_undefined() && alg.is_object() && !alg.is_function() {
        Local::<v8::Object>::try_from(alg).ok()
    } else {
        None
    };
    let raw = if alg.is_string() {
        alg.to_rust_string_lossy(scope)
    } else if let Some(d) = dict_opt {
        match get_prop(scope, d, "name").filter(|v| v.is_string()) {
            Some(nv) => nv.to_rust_string_lossy(scope),
            None => String::new(),
        }
    } else {
        String::new()
    };
    if raw.is_empty() {
        rv.set_bool(false);
        return;
    }
    let upper = raw.to_ascii_uppercase();
    let name = known_algo_name(&upper)
        .map(|s| s.to_string())
        .unwrap_or(upper);
    if ok_list.contains(&name.as_str()) {
        rv.set_bool(true);
        return;
    }
    let Some(d) = dict_opt else {
        rv.set_bool(false);
        return;
    };
    let truthy = |s: &mut v8::PinScope<'_, '_>, prop: &str| {
        get_prop(s, d, prop).is_some_and(|v| v.boolean_value(s))
    };
    let ok = if op == "generateKey" && name.starts_with("AES-") {
        get_prop(scope, d, "length")
            .and_then(|v| v.is_number().then(|| v.number_value(scope)).flatten())
            .is_some_and(|n| n == 128.0 || n == 256.0)
    } else if op == "generateKey" && name == "HMAC" {
        get_prop(scope, d, "hash").is_some_and(|v| !v.is_null_or_undefined())
    } else if op == "generateKey" && (name == "ECDSA" || name == "ECDH") {
        truthy(scope, "namedCurve")
    } else if op == "generateKey"
        && matches!(name.as_str(), "RSA-OAEP" | "RSA-PSS" | "RSASSA-PKCS1-v1_5")
    {
        truthy(scope, "modulusLength") && truthy(scope, "publicExponent") && truthy(scope, "hash")
    } else if (op == "sign" || op == "verify") && name == "ECDSA" {
        truthy(scope, "hash")
    } else if op == "importKey" && (name == "ECDSA" || name == "ECDH") {
        truthy(scope, "namedCurve")
    } else {
        false
    };
    rv.set_bool(ok);
}

pub fn install_crypto_subtle(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let crypto_obj = match get_prop(scope, global, "crypto")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        Some(c) => c,
        None => {
            let c = v8::Object::new(scope);
            set_prop(scope, global, "crypto", c.into());
            c
        }
    };
    if get_prop(scope, crypto_obj, "subtle").is_some_and(|v| v.boolean_value(scope)) {
        return;
    }

    install_crypto_key_and_hooks(scope, global);

    let Some((sc_ctor, sc_p)) =
        build_iface(scope, global, "SubtleCrypto", 0, cb_sc_illegal_ctor, None)
    else {
        return;
    };
    let sym = v8::Symbol::get_to_string_tag(scope);
    let tv = v8_str(scope, "SubtleCrypto");
    let _ = sc_p.define_own_property(
        scope,
        sym.into(),
        tv.into(),
        PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
    );
    seal_iface(scope, sc_ctor, sc_p);

    if let Some(sup_fn) = make_native_fn(scope, cb_sc_supports, "supports", 2, None) {
        let sk = v8_str(scope, "supports");
        let _ =
            sc_ctor.define_own_property(scope, sk.into(), sup_fn.into(), PropertyAttribute::NONE);
    }

    let subtle = v8::Object::new(scope);
    let _ = subtle.set_prototype(scope, sc_p.into());
    for (mname, mlen, mcb) in [
        ("digest", 2, cb_sc_digest as RawCb),
        ("importKey", 5, cb_sc_import_key as RawCb),
        ("exportKey", 2, cb_sc_export_key as RawCb),
        ("generateKey", 3, cb_sc_generate_key as RawCb),
        ("sign", 3, cb_sc_sign as RawCb),
        ("verify", 4, cb_sc_verify as RawCb),
        ("encrypt", 3, cb_sc_encrypt as RawCb),
        ("decrypt", 3, cb_sc_decrypt as RawCb),
        ("deriveBits", 3, cb_sc_derive_bits as RawCb),
        ("deriveKey", 5, cb_sc_derive_key as RawCb),
        ("wrapKey", 4, cb_sc_wrap_key as RawCb),
        ("unwrapKey", 7, cb_sc_unwrap_key as RawCb),
        ("encapsulateBits", 2, cb_sc_encapsulate_bits as RawCb),
        ("encapsulateKey", 5, cb_sc_encapsulate_key as RawCb),
        ("decapsulateBits", 3, cb_sc_decapsulate_bits as RawCb),
        ("decapsulateKey", 6, cb_sc_decapsulate_key as RawCb),
        ("getPublicKey", 2, cb_sc_get_public_key as RawCb),
    ] {
        if let Some(f) = make_native_fn(scope, mcb, mname, mlen, None) {
            set_prop(scope, subtle, mname, f.into());
        }
    }
    set_prop(scope, crypto_obj, "subtle", subtle.into());
}
