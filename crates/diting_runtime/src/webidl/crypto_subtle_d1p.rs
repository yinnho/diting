//! Phase D1p: Native `SubtleCrypto` `deriveBits` / `deriveKey`, `wrapKey` / `unwrapKey`,
//! Chrome 157 ML-KEM & `getPublicKey`, `SubtleCrypto` constructor + `supports`, and `crypto.subtle`.

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute, ReturnValue};

use super::blob_form_d1e::{call_method, get_prop, set_prop, v8_str};
use super::crypto_asym_d1p::{
    ec_material, ec_usages_for, install_crypto_key_and_hooks, kem_ct_len, kem_pub_len, rsa_face,
    rsa_material,
};
use super::crypto_cipher_kdf_d1p::{
    cb_sc_digest, cb_sc_export_key, cb_sc_import_key, ecdh_derive_bits, hash_block_size, is_kdf,
    kdf_derive_bits, kdf_params, subtle_cipher, SyncOrAsync,
};
use super::crypto_keys_d1p::{
    as_resolver, bytes_to_ab, call_op_raw, canon_algo_name, check_usage_strings,
    enforce_int_member, err_msg_string, key_material, key_usages_vec, known_algo_name, make_key,
    normalize_algo, normalize_for, normalize_hash, read_usages_arg, require_base_key,
    require_crypto_key, require_format, sc_dom_err, sc_reject, sc_resolve, sc_type_err, set_str,
    to_bytes_vec, IMPORT_ALGS, KNOWN_USAGES, ULONG, USHORT, WRAP_ALGS,
};
use super::crypto_sign_gen_d1p::{
    cb_sc_decrypt, cb_sc_encrypt, cb_sc_generate_key, cb_sc_sign, cb_sc_verify,
};
use super::event_hooks_d1j::is_instance_of_ctor;
use super::fetch_helpers_d1j::{read_bytes_from_val, vec_to_u8_array};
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

unsafe extern "C" fn cb_fwd_resolve(info: *const FunctionCallbackInfo) {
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

fn attach_then<'s>(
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

fn call_self_method<'s>(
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
// Chrome 157 ML-KEM (`encapsulate*`, `decapsulate*`) & `getPublicKey`
// ============================================================================

fn check_sc_brand_and_argc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this_val: Local<'_, v8::Value>,
    argc: i32,
    need: i32,
    method: &str,
) -> Result<(), Local<'s, v8::Value>> {
    let is_sc = get_prop(scope, global, "SubtleCrypto")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .is_some_and(|ctor| is_instance_of_ctor(scope, this_val, ctor));
    if !is_sc {
        return Err(sc_type_err(
            scope,
            &format!("Failed to execute '{method}' on 'SubtleCrypto': Illegal invocation"),
        ));
    }
    if argc < need {
        return Err(sc_type_err(
            scope,
            &format!(
                "Failed to execute '{method}' on 'SubtleCrypto': {need} arguments required, but only {argc} present."
            ),
        ));
    }
    Ok(())
}

fn kem_resolve<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    algorithm: Local<'_, v8::Value>,
    method: &str,
) -> Result<String, Local<'s, v8::Value>> {
    let (aname, _) = normalize_algo(scope, global, algorithm)?;
    let pre = format!("Failed to execute '{method}' on 'SubtleCrypto': ");
    let known = if kem_pub_len(&aname).is_some() {
        Some(aname)
    } else {
        known_algo_name(&aname.to_ascii_uppercase()).map(|s| s.to_string())
    };
    let Some(kn) = known else {
        return Err(sc_dom_err(
            scope,
            global,
            &format!("{pre}Algorithm: Unrecognized name"),
            "NotSupportedError",
        ));
    };
    if kem_pub_len(&kn).is_none() {
        let op = if method.starts_with("decapsulate") {
            "decapsulate"
        } else {
            "encapsulate"
        };
        return Err(sc_dom_err(
            scope,
            global,
            &format!("{pre}{kn}: Unsupported operation: {op}"),
            "NotSupportedError",
        ));
    }
    Ok(kn)
}

fn kem_derived<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    derived: Local<'_, v8::Value>,
    method: &str,
) -> Result<(), Local<'s, v8::Value>> {
    let (dname, _) = normalize_algo(scope, global, derived)?;
    let ok =
        kem_pub_len(&dname).is_some() || known_algo_name(&dname.to_ascii_uppercase()).is_some();
    if !ok {
        return Err(sc_dom_err(
            scope,
            global,
            &format!(
                "Failed to execute '{method}' on 'SubtleCrypto': Algorithm: Unrecognized name"
            ),
            "NotSupportedError",
        ));
    }
    Ok(())
}

fn kem_use<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    alg_name: &str,
    key: Local<'_, v8::Object>,
    usage: &str,
) -> Result<Local<'s, v8::Object>, Local<'s, v8::Value>> {
    let k_alg = get_prop(scope, key, "algorithm")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|a| get_prop(scope, a, "name"))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if k_alg != alg_name {
        return Err(sc_dom_err(
            scope,
            global,
            "key.algorithm does not match that of operation",
            "InvalidAccessError",
        ));
    }
    if !key_usages_vec(scope, key).iter().any(|u| u == usage) {
        return Err(sc_dom_err(
            scope,
            global,
            "key.usages does not permit this operation",
            "InvalidAccessError",
        ));
    }
    let mat = key_material(scope, global, key.into())?;
    let Ok(mo) = Local::<v8::Object>::try_from(mat) else {
        return Err(sc_dom_err(
            scope,
            global,
            "Argument is not a valid CryptoKey",
            "InvalidAccessError",
        ));
    };
    if !get_prop(scope, mo, "pub").is_some_and(|v| v.boolean_value(scope)) {
        return Err(sc_dom_err(
            scope,
            global,
            "Argument is not a valid CryptoKey",
            "InvalidAccessError",
        ));
    }
    Ok(mo)
}

fn kem_bytes<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    method: &str,
    data: Local<'_, v8::Value>,
) -> Result<Vec<u8>, Local<'s, v8::Value>> {
    if !data.is_array_buffer() && !data.is_array_buffer_view() {
        return Err(sc_type_err(
            scope,
            &format!(
                "Failed to execute '{method}' on 'SubtleCrypto': parameter 3 is not of type 'ArrayBuffer'."
            ),
        ));
    }
    Ok(to_bytes_vec(scope, data))
}

unsafe extern "C" fn cb_secret_shared_err(info: *const FunctionCallbackInfo) {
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
    let method = ctx
        .get_index(scope, 1)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let global = scope.get_current_context().global(scope);
    let e = args.get(0);
    let msg = err_msg_string(scope, e).replace("importKey", &method);
    let is_te = get_prop(scope, global, "TypeError")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .is_some_and(|ctor| is_instance_of_ctor(scope, e, ctor));
    let out_err = if is_te {
        sc_type_err(scope, &msg)
    } else {
        let ename = Local::<v8::Object>::try_from(e)
            .ok()
            .and_then(|o| get_prop(scope, o, "name"))
            .filter(|v| v.boolean_value(scope))
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_else(|| "OperationError".to_string());
        sc_dom_err(scope, global, &msg, &ename)
    };
    resolver.reject(scope, out_err);
}

fn secret_from_shared<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    method: &str,
    bytes: &[u8],
    derived: Local<'_, v8::Value>,
    extractable: Local<'_, v8::Value>,
    usages: Local<'_, v8::Value>,
) -> Local<'s, v8::Value> {
    let Some(resolver) = v8::PromiseResolver::new(scope) else {
        return v8::undefined(scope).into();
    };
    let out_p = resolver.get_promise(scope);
    let Some(subtle) = get_prop(scope, global, "crypto")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "subtle"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return out_p.into();
    };
    let raw = v8_str(scope, "raw");
    let bu = vec_to_u8_array(scope, bytes);
    let imp_res = call_self_method(
        scope,
        subtle,
        "importKey",
        &[raw.into(), bu.into(), derived, extractable, usages],
    );
    let ctx = v8::Array::new(scope, 2);
    ctx.set_index(scope, 0, resolver.into());
    let mv = v8_str(scope, method);
    ctx.set_index(scope, 1, mv.into());
    match imp_res {
        Ok(pv) => {
            if let Ok(p) = Local::<v8::Promise>::try_from(pv) {
                if let (Some(ok), Some(err)) = (
                    v8::Function::builder_raw(cb_fwd_resolve)
                        .data(resolver.into())
                        .constructor_behavior(v8::ConstructorBehavior::Throw)
                        .build(scope),
                    v8::Function::builder_raw(cb_secret_shared_err)
                        .data(ctx.into())
                        .constructor_behavior(v8::ConstructorBehavior::Throw)
                        .build(scope),
                ) {
                    let _ = p.then2(scope, ok, err);
                }
            } else {
                resolver.resolve(scope, pv);
            }
        }
        Err(ex) => {
            if let Some(err_fn) = v8::Function::builder_raw(cb_secret_shared_err)
                .data(ctx.into())
                .constructor_behavior(v8::ConstructorBehavior::Throw)
                .build(scope)
            {
                let undef = v8::undefined(scope);
                let _ = err_fn.call(scope, undef.into(), &[ex]);
            }
        }
    }
    out_p.into()
}

pub(super) unsafe extern "C" fn cb_sc_encapsulate_bits(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let res = (|| -> Result<Local<v8::Value>, Local<v8::Value>> {
        check_sc_brand_and_argc(
            scope,
            global,
            args.this().into(),
            args.length(),
            2,
            "encapsulateBits",
        )?;
        let alg_name = kem_resolve(scope, global, args.get(0), "encapsulateBits")?;
        let key = require_crypto_key(scope, global, args.get(1), "encapsulateBits", 2)?;
        let m = kem_use(scope, global, &alg_name, key, "encapsulateBits")?;
        let pub_v = get_prop(scope, m, "pub").unwrap_or_else(|| v8::undefined(scope).into());
        let nv = v8_str(scope, &alg_name);
        let flat_v = call_op_raw(scope, global, "op_subtle_mlkem_encap", &[nv.into(), pub_v])?;
        let flat = read_bytes_from_val(scope, flat_v);
        let n = kem_ct_len(&alg_name).unwrap_or(1088);
        let out = v8::Object::new(scope);
        let ct_ab = bytes_to_ab(scope, flat.get(..n).unwrap_or(&[]));
        let sk_ab = bytes_to_ab(scope, flat.get(n..).unwrap_or(&[]));
        set_prop(scope, out, "ciphertext", ct_ab.into());
        set_prop(scope, out, "sharedKey", sk_ab.into());
        Ok(out.into())
    })();
    match res {
        Ok(v) => rv.set(sc_resolve(scope, v)),
        Err(e) => rv.set(sc_reject(scope, e)),
    }
}

unsafe extern "C" fn cb_encap_key_cont(info: *const FunctionCallbackInfo) {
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
    let ct_ab = ctx
        .get_index(scope, 1)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let out = v8::Object::new(scope);
    set_prop(scope, out, "sharedKey", args.get(0));
    set_prop(scope, out, "ciphertext", ct_ab);
    resolver.resolve(scope, out.into());
}

pub(super) unsafe extern "C" fn cb_sc_encapsulate_key(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let res = (|| -> Result<Local<v8::Value>, Local<v8::Value>> {
        check_sc_brand_and_argc(
            scope,
            global,
            args.this().into(),
            args.length(),
            5,
            "encapsulateKey",
        )?;
        let alg_name = kem_resolve(scope, global, args.get(0), "encapsulateKey")?;
        kem_derived(scope, global, args.get(2), "encapsulateKey")?;
        let key = require_crypto_key(scope, global, args.get(1), "encapsulateKey", 2)?;
        let m = kem_use(scope, global, &alg_name, key, "encapsulateKey")?;
        let pub_v = get_prop(scope, m, "pub").unwrap_or_else(|| v8::undefined(scope).into());
        let nv = v8_str(scope, &alg_name);
        let flat_v = call_op_raw(scope, global, "op_subtle_mlkem_encap", &[nv.into(), pub_v])?;
        let flat = read_bytes_from_val(scope, flat_v);
        let n = kem_ct_len(&alg_name).unwrap_or(1088);
        let sk_prom_v = secret_from_shared(
            scope,
            global,
            "encapsulateKey",
            flat.get(n..).unwrap_or(&[]),
            args.get(2),
            args.get(3),
            args.get(4),
        );
        let Ok(sk_prom) = Local::<v8::Promise>::try_from(sk_prom_v) else {
            return Err(sc_dom_err(scope, global, "", "OperationError"));
        };
        let ct_ab = bytes_to_ab(scope, flat.get(..n).unwrap_or(&[]));
        let ctx = v8::Array::new(scope, 2);
        ctx.set_index(scope, 1, ct_ab.into());
        Ok(attach_then(scope, sk_prom, ctx, cb_encap_key_cont))
    })();
    match res {
        Ok(v) => rv.set(v),
        Err(e) => rv.set(sc_reject(scope, e)),
    }
}

pub(super) unsafe extern "C" fn cb_sc_decapsulate_bits(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let res = (|| -> Result<Local<v8::Value>, Local<v8::Value>> {
        check_sc_brand_and_argc(
            scope,
            global,
            args.this().into(),
            args.length(),
            3,
            "decapsulateBits",
        )?;
        let ct = kem_bytes(scope, "decapsulateBits", args.get(2))?;
        let alg_name = kem_resolve(scope, global, args.get(0), "decapsulateBits")?;
        let key = require_crypto_key(scope, global, args.get(1), "decapsulateBits", 2)?;
        let m = kem_use(scope, global, &alg_name, key, "decapsulateBits")?;
        if Some(ct.len()) != kem_ct_len(&alg_name) {
            return Err(sc_dom_err(scope, global, "", "DataError"));
        }
        let nv = v8_str(scope, &alg_name);
        let seed_v = get_prop(scope, m, "seed").unwrap_or_else(|| v8::undefined(scope).into());
        let ctb = vec_to_u8_array(scope, &ct);
        let out = call_op_raw(
            scope,
            global,
            "op_subtle_mlkem_decap",
            &[nv.into(), seed_v, ctb.into()],
        )?;
        let rb = read_bytes_from_val(scope, out);
        Ok(bytes_to_ab(scope, &rb).into())
    })();
    match res {
        Ok(v) => rv.set(sc_resolve(scope, v)),
        Err(e) => rv.set(sc_reject(scope, e)),
    }
}

pub(super) unsafe extern "C" fn cb_sc_decapsulate_key(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let res = (|| -> Result<Local<v8::Value>, Local<v8::Value>> {
        check_sc_brand_and_argc(
            scope,
            global,
            args.this().into(),
            args.length(),
            6,
            "decapsulateKey",
        )?;
        let ct = kem_bytes(scope, "decapsulateKey", args.get(2))?;
        let alg_name = kem_resolve(scope, global, args.get(0), "decapsulateKey")?;
        kem_derived(scope, global, args.get(3), "decapsulateKey")?;
        let key = require_crypto_key(scope, global, args.get(1), "decapsulateKey", 2)?;
        let m = kem_use(scope, global, &alg_name, key, "decapsulateKey")?;
        if Some(ct.len()) != kem_ct_len(&alg_name) {
            return Err(sc_dom_err(scope, global, "", "DataError"));
        }
        let nv = v8_str(scope, &alg_name);
        let seed_v = get_prop(scope, m, "seed").unwrap_or_else(|| v8::undefined(scope).into());
        let ctb = vec_to_u8_array(scope, &ct);
        let shared_v = call_op_raw(
            scope,
            global,
            "op_subtle_mlkem_decap",
            &[nv.into(), seed_v, ctb.into()],
        )?;
        let shared = read_bytes_from_val(scope, shared_v);
        Ok(secret_from_shared(
            scope,
            global,
            "decapsulateKey",
            &shared,
            args.get(3),
            args.get(4),
            args.get(5),
        ))
    })();
    match res {
        Ok(v) => rv.set(v),
        Err(e) => rv.set(sc_reject(scope, e)),
    }
}

fn read_usage_sequence<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    method: &str,
    value: Local<'_, v8::Value>,
) -> Result<Vec<String>, Local<'s, v8::Value>> {
    let pre = format!("Failed to execute '{method}' on 'SubtleCrypto': ");
    if value.is_null_or_undefined() || !value.is_object() || value.is_function() {
        return Err(sc_type_err(
            scope,
            &format!("{pre}The provided value cannot be converted to a sequence."),
        ));
    }
    let Some(ac) =
        get_prop(scope, global, "Array").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return Ok(Vec::new());
    };
    let seq_v = {
        v8::tc_scope!(let tc, scope);
        match call_method(tc, ac, "from", &[value]) {
            Some(v) if !tc.has_caught() => Ok(v),
            _ => {
                tc.reset();
                Err(())
            }
        }
    }
    .map_err(|()| {
        sc_type_err(
            scope,
            &format!("{pre}The object must have a callable @@iterator property."),
        )
    })?;
    let mut out = Vec::new();
    if let Ok(arr) = Local::<v8::Array>::try_from(seq_v) {
        for i in 0..arr.length() {
            let el = arr
                .get_index(scope, i)
                .unwrap_or_else(|| v8::undefined(scope).into());
            if !el.is_string() {
                return Err(sc_type_err(
                    scope,
                    &format!("{pre}Invalid keyUsages argument"),
                ));
            }
            let s = el.to_rust_string_lossy(scope);
            if !KNOWN_USAGES.contains(&s.as_str()) {
                return Err(sc_type_err(
                    scope,
                    &format!("{pre}Invalid keyUsages argument"),
                ));
            }
            out.push(s);
        }
    }
    Ok(out)
}

pub(super) unsafe extern "C" fn cb_sc_get_public_key(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let res = (|| -> Result<Local<v8::Value>, Local<v8::Value>> {
        check_sc_brand_and_argc(
            scope,
            global,
            args.this().into(),
            args.length(),
            2,
            "getPublicKey",
        )?;
        let key = require_crypto_key(scope, global, args.get(0), "getPublicKey", 1)?;
        let seq = read_usage_sequence(scope, global, "getPublicKey", args.get(1))?;
        let k_alg_o =
            get_prop(scope, key, "algorithm").and_then(|v| Local::<v8::Object>::try_from(v).ok());
        let name = k_alg_o
            .and_then(|a| get_prop(scope, a, "name"))
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let allowed: &[&str] = if kem_pub_len(&name).is_some() {
            &["encapsulateBits", "encapsulateKey"]
        } else if name == "ECDSA" || name == "ECDH" {
            ec_usages_for(&name, "public")
        } else if matches!(name.as_str(), "RSA-OAEP" | "RSASSA-PKCS1-v1_5" | "RSA-PSS") {
            rsa_face(&name).0
        } else {
            &[]
        };
        for u in &seq {
            if !allowed.contains(&u.as_str()) {
                return Err(sc_dom_err(
                    scope,
                    global,
                    "Cannot create a key using the specified key usages.",
                    "SyntaxError",
                ));
            }
        }
        if !get_prop(scope, key, "type").is_some_and(|v| v.to_rust_string_lossy(scope) == "private")
        {
            return Err(sc_dom_err(
                scope,
                global,
                "Failed to execute 'getPublicKey' on 'SubtleCrypto': getPublicKey can only be called with a private key",
                "InvalidAccessError",
            ));
        }
        if kem_pub_len(&name).is_some() {
            let mat = key_material(scope, global, key.into())?;
            let mo = Local::<v8::Object>::try_from(mat)
                .map_err(|_| sc_dom_err(scope, global, "", "InvalidAccessError"))?;
            let pub_v = get_prop(scope, mo, "pub").unwrap_or_else(|| v8::undefined(scope).into());
            let m_pub = v8::Object::new(scope);
            set_prop(scope, m_pub, "pub", pub_v);
            let alg_o = v8::Object::new(scope);
            set_str(scope, alg_o, "name", &name);
            let pk = make_key(
                scope,
                global,
                "public",
                true,
                alg_o.into(),
                &seq,
                m_pub.into(),
            )
            .ok_or_else(|| sc_dom_err(scope, global, "", "OperationError"))?;
            return Ok(pk.into());
        }
        if name == "ECDSA" || name == "ECDH" {
            let m = ec_material(scope, global, key.into())?;
            let crv = k_alg_o
                .and_then(|a| get_prop(scope, a, "namedCurve"))
                .unwrap_or_else(|| v8_str(scope, "").into());
            let alg_o = v8::Object::new(scope);
            set_str(scope, alg_o, "name", &name);
            set_prop(scope, alg_o, "namedCurve", crv);
            let pk = make_key(scope, global, "public", true, alg_o.into(), &seq, m.into())
                .ok_or_else(|| sc_dom_err(scope, global, "", "OperationError"))?;
            return Ok(pk.into());
        }
        if matches!(name.as_str(), "RSA-OAEP" | "RSASSA-PKCS1-v1_5" | "RSA-PSS") {
            let m = rsa_material(scope, global, key.into())?;
            let alg_v =
                get_prop(scope, key, "algorithm").unwrap_or_else(|| v8::undefined(scope).into());
            let pk = make_key(scope, global, "public", true, alg_v, &seq, m.into())
                .ok_or_else(|| sc_dom_err(scope, global, "", "OperationError"))?;
            return Ok(pk.into());
        }
        Err(sc_dom_err(
            scope,
            global,
            "Failed to execute 'getPublicKey' on 'SubtleCrypto': getPublicKey can only be called with a private key",
            "InvalidAccessError",
        ))
    })();
    match res {
        Ok(v) => rv.set(sc_resolve(scope, v)),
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
