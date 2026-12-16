//! Phase D1p (split): Chrome 157 ML-KEM (`encapsulateBits` / `encapsulateKey` /
//! `decapsulateBits` / `decapsulateKey`) and `SubtleCrypto.prototype.getPublicKey`.

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{get_prop, set_prop, v8_str};
use super::crypto_asym_d1p::{
    ec_material, ec_usages_for, kem_ct_len, kem_pub_len, rsa_face, rsa_material,
};
use super::crypto_keys_d1p::{
    as_resolver, bytes_to_ab, call_op_raw, err_msg_string, key_material, key_usages_vec,
    known_algo_name, make_key, normalize_algo, require_crypto_key, sc_dom_err, sc_reject,
    sc_resolve, sc_type_err, set_str, to_bytes_vec, KNOWN_USAGES,
};
use super::crypto_subtle_d1p::{attach_then, call_self_method, cb_fwd_resolve};
use super::event_hooks_d1j::is_instance_of_ctor;
use super::fetch_helpers_d1j::{read_bytes_from_val, vec_to_u8_array};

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

pub(super) unsafe extern "C" fn cb_secret_shared_err(info: *const FunctionCallbackInfo) {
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
    let raw = v8_str(scope, "raw-secret");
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
        let flat_v = call_op_raw(scope, global, "op_subtle_kem_encap", &[nv.into(), pub_v])?;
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

pub(super) unsafe extern "C" fn cb_encap_key_cont(info: *const FunctionCallbackInfo) {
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
        let flat_v = call_op_raw(scope, global, "op_subtle_kem_encap", &[nv.into(), pub_v])?;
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
            "op_subtle_kem_decap",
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
            "op_subtle_kem_decap",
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
    _global: Local<'_, v8::Object>,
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
    let collected: Result<Vec<String>, Result<v8::Global<v8::Value>, ()>> = {
        v8::tc_scope!(let tc, scope);
        match super::blob_form_d1e::collect_iterable(tc, value) {
            Some(items) if !tc.has_caught() => {
                let mut out = Vec::with_capacity(items.len());
                let mut err: Option<v8::Global<v8::Value>> = None;
                for el in items {
                    if !el.is_string() {
                        let e = sc_type_err(tc, &format!("{pre}Invalid keyUsages argument"));
                        err = Some(v8::Global::new(tc, e));
                        break;
                    }
                    let s = el.to_rust_string_lossy(tc);
                    if !KNOWN_USAGES.contains(&s.as_str()) {
                        let e = sc_type_err(tc, &format!("{pre}Invalid keyUsages argument"));
                        err = Some(v8::Global::new(tc, e));
                        break;
                    }
                    out.push(s);
                }
                match err {
                    Some(g) => Err(Ok(g)),
                    None => Ok(out),
                }
            }
            _ => {
                let ex = tc.exception();
                let is_range = ex
                    .and_then(|e| Local::<v8::Object>::try_from(e).ok())
                    .and_then(|o| get_prop(tc, o, "name"))
                    .is_some_and(|n| n.to_rust_string_lossy(tc) == "RangeError");
                let g = ex.filter(|_| is_range).map(|e| v8::Global::new(tc, e));
                tc.reset();
                match g {
                    Some(rg) => Err(Ok(rg)),
                    None => Err(Err(())),
                }
            }
        }
    };
    match collected {
        Ok(out) => Ok(out),
        Err(Ok(g)) => Err(v8::Local::new(scope, g)),
        Err(Err(())) => Err(sc_type_err(
            scope,
            &format!("{pre}The object must have a callable @@iterator property."),
        )),
    }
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
        } else if super::crypto_subtle_d1p::crypto_modern_d1p::mldsa_pub_len(&name).is_some() {
            &["verify"]
        } else if name == "ECDSA" || name == "ECDH" {
            ec_usages_for(&name, "public")
        } else if matches!(name.as_str(), "RSA-OAEP" | "RSASSA-PKCS1-v1_5" | "RSA-PSS") {
            rsa_face(&name).0
        } else if name == "Ed25519" || name == "Ed448" {
            &["verify"]
        } else if name == "X25519" || name == "X448" {
            &[]
        } else {
            return Err(sc_dom_err(
                scope,
                global,
                &format!(
                    "Failed to execute 'getPublicKey' on 'SubtleCrypto': {name}: Unsupported operation: getPublicKey"
                ),
                "NotSupportedError",
            ));
        };
        if !get_prop(scope, key, "type").is_some_and(|v| v.to_rust_string_lossy(scope) == "private")
        {
            return Err(sc_dom_err(
                scope,
                global,
                "Failed to execute 'getPublicKey' on 'SubtleCrypto': getPublicKey can only be called with a private key",
                "InvalidAccessError",
            ));
        }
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
        if kem_pub_len(&name).is_some()
            || super::crypto_subtle_d1p::crypto_modern_d1p::mldsa_pub_len(&name).is_some()
            || matches!(name.as_str(), "Ed25519" | "Ed448" | "X25519" | "X448")
        {
            let mat = key_material(scope, global, key.into())?;
            let mo = Local::<v8::Object>::try_from(mat)
                .map_err(|_| sc_dom_err(scope, global, "", "InvalidAccessError"))?;
            let pub_v = get_prop(scope, mo, "pub").unwrap_or_else(|| v8::undefined(scope).into());
            let m_pub = v8::Object::new(scope);
            let nul: Local<v8::Value> = v8::null(scope).into();
            set_prop(scope, m_pub, "seed", nul);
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
