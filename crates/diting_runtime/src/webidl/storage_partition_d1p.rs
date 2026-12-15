//! Web Storage origin/sandbox/opaque-URL access checks, third-party `StorageKey`
//! partitioning, UTF-16 quota measurement, and same-partition `StorageEvent`
//! fan-out across same-tab browsing contexts.
//!
//! Split out of `storage_api.rs` and shared with `BroadcastChannel` partitioning.

use super::storage_api::storage_origin;
use super::value_families::call_method;
use v8::Local;

pub(super) enum StorageAccessErr {
    Sandboxed,
    OpaqueData,
}

pub(super) fn win_raw_url(scope: &mut v8::PinScope<'_, '_>, win: Local<'_, v8::Object>) -> String {
    let uk = v8::String::new(scope, "_url").unwrap();
    if let Some(u) = win
        .has_own_property(scope, uk.into())
        .unwrap_or(false)
        .then(|| win.get(scope, uk.into()))
        .flatten()
        .filter(|v| v.is_string() && v.boolean_value(scope))
    {
        return u.to_rust_string_lossy(scope);
    }
    let lk = v8::String::new(scope, "location").unwrap();
    let hk = v8::String::new(scope, "href").unwrap();
    win.get(scope, lk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|loc| loc.get(scope, hk.into()))
        .filter(|v| !v.is_null_or_undefined())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default()
}

fn url_inherits_parent_origin(u: &str) -> bool {
    u.is_empty() || u.eq_ignore_ascii_case("about:blank") || u.eq_ignore_ascii_case("about:srcdoc")
}

fn is_data_url(u: &str) -> bool {
    u.len() >= 5 && u.as_bytes()[..5].eq_ignore_ascii_case(b"data:")
}

fn frame_el_lacks_allow_same_origin(
    scope: &mut v8::PinScope<'_, '_>,
    win: Local<'_, v8::Object>,
) -> bool {
    let f_priv = v8::String::new(scope, "_frameEl").unwrap();
    let fek = v8::String::new(scope, "frameElement").unwrap();
    let fe_opt = win
        .has_own_property(scope, f_priv.into())
        .unwrap_or(false)
        .then(|| win.get(scope, f_priv.into()))
        .flatten()
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .or_else(|| {
            win.has_own_property(scope, fek.into())
                .unwrap_or(false)
                .then(|| win.get(scope, fek.into()))
                .flatten()
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        });
    let Some(fe) = fe_opt else {
        return false;
    };
    let sb = v8::String::new(scope, "sandbox").unwrap();
    let has_sb = call_method(scope, fe, "hasAttribute", &[sb.into()])
        .is_some_and(|v| v.boolean_value(scope));
    if !has_sb {
        return false;
    }
    let raw = call_method(scope, fe, "getAttribute", &[sb.into()])
        .filter(|v| !v.is_null_or_undefined())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    !raw.split_ascii_whitespace()
        .any(|tok| tok.eq_ignore_ascii_case("allow-same-origin"))
}

pub(super) fn check_win_storage_access(
    scope: &mut v8::PinScope<'_, '_>,
    win: Local<'_, v8::Object>,
) -> Result<(), StorageAccessErr> {
    let pk = v8::String::new(scope, "parent").unwrap();
    let fek = v8::String::new(scope, "frameElement").unwrap();
    let mut cur = win;
    let mut inherits = true;
    for _ in 0..16 {
        if inherits && frame_el_lacks_allow_same_origin(scope, cur) {
            return Err(StorageAccessErr::Sandboxed);
        }
        let u = win_raw_url(scope, cur);
        let f_priv = v8::String::new(scope, "_frameEl").unwrap();
        let is_subframe = (cur.has_own_property(scope, f_priv.into()).unwrap_or(false)
            && cur
                .get(scope, f_priv.into())
                .is_some_and(|v| !v.is_null_or_undefined()))
            || (cur.has_own_property(scope, fek.into()).unwrap_or(false)
                && cur
                    .get(scope, fek.into())
                    .is_some_and(|v| !v.is_null_or_undefined()));
        if inherits && is_subframe && is_data_url(&u) {
            return Err(StorageAccessErr::OpaqueData);
        }
        if !url_inherits_parent_origin(&u) {
            inherits = false;
            break;
        }
        let Some(next) = cur
            .get(scope, pk.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            break;
        };
        if next.strict_equals(cur.into()) {
            break;
        }
        cur = next;
    }
    let _ = inherits;
    Ok(())
}

pub(super) fn schemeful_site_for_origin(origin: &str) -> String {
    let Ok(u) = url::Url::parse(origin) else {
        return origin.to_string();
    };
    let scheme = u.scheme();
    let Some(host) = u.host_str() else {
        return origin.to_string();
    };
    let host_lc = host.trim_end_matches('.').to_ascii_lowercase();
    if u.host()
        .is_some_and(|h| matches!(h, url::Host::Ipv4(_) | url::Host::Ipv6(_)))
        || !host_lc.contains('.')
    {
        return format!("{scheme}://{host_lc}");
    }
    let labels: Vec<&str> = host_lc.split('.').collect();
    const TWO_LABEL_PSL: &[&str] = &[
        "co.uk",
        "org.uk",
        "ac.uk",
        "gov.uk",
        "com.au",
        "net.au",
        "org.au",
        "co.jp",
        "ne.jp",
        "or.jp",
        "com.cn",
        "net.cn",
        "org.cn",
        "com.br",
        "com.hk",
        "com.tw",
        "co.kr",
        "co.in",
        "co.nz",
        "github.io",
    ];
    let n = labels.len();
    let tail2 = format!("{}.{}", labels[n - 2], labels[n - 1]);
    let reg = if n >= 3 && TWO_LABEL_PSL.contains(&tail2.as_str()) {
        format!("{}.{}.{}", labels[n - 3], labels[n - 2], labels[n - 1])
    } else {
        tail2
    };
    format!("{scheme}://{reg}")
}

pub(super) fn resolve_win_origin(
    scope: &mut v8::PinScope<'_, '_>,
    win: Local<'_, v8::Object>,
) -> Option<String> {
    let pk = v8::String::new(scope, "parent").unwrap();
    let mut cur = win;
    for _ in 0..16 {
        let u = win_raw_url(scope, cur);
        if !url_inherits_parent_origin(&u) {
            if let Ok(parsed) = url::Url::parse(&u) {
                let o = parsed.origin().ascii_serialization();
                if !o.is_empty() && o != "null" {
                    return Some(o);
                }
            }
            return storage_origin(scope, cur);
        }
        let Some(next) = cur
            .get(scope, pk.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            return storage_origin(scope, cur);
        };
        if next.strict_equals(cur.into()) {
            return storage_origin(scope, cur);
        }
        cur = next;
    }
    None
}

/// Returns `(serialized_origin, partitioned_storage_key)` for `win`, or `None` for
/// standalone unsandboxed `about:blank`.
pub(super) fn win_storage_identity(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
) -> Option<(String, String)> {
    let frame_origin = resolve_win_origin(scope, win)?;
    let Some(top_origin) =
        resolve_win_origin(scope, global).or_else(|| storage_origin(scope, global))
    else {
        return Some((frame_origin.clone(), frame_origin));
    };
    let top_site = schemeful_site_for_origin(&top_origin);
    let frame_site = schemeful_site_for_origin(&frame_origin);
    let mut cross_site_ancestor = false;
    let pk = v8::String::new(scope, "parent").unwrap();
    let mut cur = win;
    for _ in 0..16 {
        let Some(next) = cur
            .get(scope, pk.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            break;
        };
        if next.strict_equals(cur.into()) || next.strict_equals(global.into()) {
            break;
        }
        if let Some(anc_orig) = resolve_win_origin(scope, next) {
            if schemeful_site_for_origin(&anc_orig) != top_site {
                cross_site_ancestor = true;
                break;
            }
        }
        cur = next;
    }
    let storage_key = if frame_site != top_site {
        format!("{frame_origin}^0{top_site}")
    } else if cross_site_ancestor {
        format!("{frame_origin}^31")
    } else {
        frame_origin.clone()
    };
    Some((frame_origin, storage_key))
}

pub(super) fn storage_ctx_array<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Array>> {
    let k = v8::String::new(scope, "__diting_storageCtx").unwrap();
    global
        .get(scope, k.into())
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
}

pub(super) fn storage_backing_owner<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    backing: Local<'_, v8::Array>,
) -> Local<'s, v8::Object> {
    backing
        .get_index(scope, 2)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap_or_else(|| scope.get_current_context().global(scope))
}

fn collect_tab_windows<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    win: Local<'s, v8::Object>,
    seen: Local<'_, v8::Set>,
    out: &mut Vec<Local<'s, v8::Object>>,
) {
    if seen.has(scope, win.into()).unwrap_or(false) {
        return;
    }
    let _ = seen.add(scope, win.into());
    out.push(win);
    let dk = v8::String::new(scope, "document").unwrap();
    let Some(doc) = win
        .get(scope, dk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let q: Local<v8::Value> = v8::String::new(scope, "iframe").unwrap().into();
    let Some(frames) = call_method(scope, doc, "querySelectorAll", &[q])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let lk = v8::String::new(scope, "length").unwrap();
    let len = frames
        .get(scope, lk.into())
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let iwk = v8::String::new(scope, "_iframeWin").unwrap();
    let cwk = v8::String::new(scope, "contentWindow").unwrap();
    for i in 0..len {
        if let Some(fr) = frames
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let child = fr
                .get(scope, iwk.into())
                .filter(|v| v.is_object() && !v.is_null())
                .or_else(|| fr.get(scope, cwk.into()))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            if let Some(cw) = child {
                collect_tab_windows(scope, cw, seen, out);
            }
        }
    }
}

pub(super) fn storage_notify(
    scope: &mut v8::PinScope<'_, '_>,
    backing: Local<'_, v8::Array>,
    persistent: bool,
    key: Option<&str>,
    old_val: Option<&str>,
    new_val: Option<&str>,
) {
    let global = scope.get_current_context().global(scope);
    let source_win = storage_backing_owner(scope, backing);
    v8::tc_scope!(let tc, scope);
    if check_win_storage_access(tc, source_win).is_err() {
        return;
    }
    let source_ident = win_storage_identity(tc, global, source_win);
    let url_str = {
        let lk = v8::String::new(tc, "location").unwrap();
        source_win
            .get(tc, lk.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|loc| {
                let hk = v8::String::new(tc, "href").unwrap();
                loc.get(tc, hk.into())
            })
            .filter(|v| !v.is_null_or_undefined())
            .map(|v| v.to_rust_string_lossy(tc))
            .unwrap_or_else(|| win_raw_url(tc, source_win))
    };
    fn opt_s<'s>(sc: &mut v8::PinScope<'s, '_>, s: Option<&str>) -> Local<'s, v8::Value> {
        match s {
            Some(x) => v8::String::new(sc, x).unwrap().into(),
            None => v8::null(sc).into(),
        }
    }
    let k_val = opt_s(tc, key);
    let o_val = opt_s(tc, old_val);
    let n_val = opt_s(tc, new_val);
    let url_v: Local<v8::Value> = v8::String::new(tc, &url_str).unwrap().into();

    let cb_k = v8::String::new(tc, "__diting_onStorageMutation").unwrap();
    if let Some(cb) = global
        .get(tc, cb_k.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let origin_s = source_ident
            .as_ref()
            .map(|(orig, _)| orig.as_str())
            .unwrap_or("");
        let orig_v: Local<v8::Value> = v8::String::new(tc, origin_s).unwrap().into();
        let loc_v: Local<v8::Value> = v8::Boolean::new(tc, persistent).into();
        let _ = cb.call(tc, global.into(), &[orig_v, loc_v, k_val, o_val, n_val]);
        if tc.has_caught() {
            tc.reset();
        }
    }

    let sek = v8::String::new(tc, "StorageEvent").unwrap();
    let Some(se_ctor) = global
        .get(tc, sek.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let seen = v8::Set::new(tc);
    let mut all_wins = Vec::new();
    collect_tab_windows(tc, global, seen, &mut all_wins);

    let area_prop = if persistent {
        "localStorage"
    } else {
        "sessionStorage"
    };
    for win in all_wins {
        if win.strict_equals(source_win.into()) {
            continue;
        }
        v8::tc_scope!(let itc, tc);
        if check_win_storage_access(itc, win).is_err() {
            continue;
        }
        let cand_ident = win_storage_identity(itc, global, win);
        let same_partition = match (&source_ident, &cand_ident) {
            (Some(a), Some(b)) => a == b,
            (None, None) => true,
            _ => false,
        };
        if !same_partition {
            continue;
        }
        let ak = v8::String::new(itc, area_prop).unwrap();
        let area = win
            .get(itc, ak.into())
            .unwrap_or_else(|| v8::null(itc).into());
        if itc.has_caught() {
            itc.reset();
            continue;
        }
        let init = v8::Object::new(itc);
        for (k, v) in [
            ("key", k_val),
            ("oldValue", o_val),
            ("newValue", n_val),
            ("url", url_v),
            ("storageArea", area),
        ] {
            let ks = v8::String::new(itc, k).unwrap();
            let _ = init.set(itc, ks.into(), v);
        }
        let st_s: Local<v8::Value> = v8::String::new(itc, "storage").unwrap().into();
        if let Some(ev) = se_ctor.new_instance(itc, &[st_s, init.into()]) {
            let et = if win.strict_equals(global.into()) {
                win
            } else {
                super::iframe_proxy_d1n::event_target_for_iframe_win(itc, global, win)
            };
            // HTML §11.2.1: queue a task to dispatch the StorageEvent asynchronously.
            let pack = v8::Array::new(itc, 3);
            pack.set_index(itc, 0, et.into());
            pack.set_index(itc, 1, ev.into());
            pack.set_index(itc, 2, win.into());
            if let Some(cb) = v8::Function::builder(
                |scope: &mut v8::PinScope<'_, '_>,
                 args: v8::FunctionCallbackArguments<'_>,
                 _rv: v8::ReturnValue<'_>| {
                    let Ok(arr) = Local::<v8::Array>::try_from(args.data()) else {
                        return;
                    };
                    let (Some(et), Some(ev), Some(win)) = (
                        arr.get_index(scope, 0)
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                        arr.get_index(scope, 1),
                        arr.get_index(scope, 2)
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                    ) else {
                        return;
                    };
                    let global = scope.get_current_context().global(scope);
                    let _ = call_method(scope, et, "dispatchEvent", &[ev]);
                    // Reflect iframe `<body onstorage="...">` onto iframe window if no JS `window.onstorage` ran.
                    if !win.strict_equals(global.into()) {
                        v8::tc_scope!(let btc, scope);
                        let ok = v8::String::new(btc, "onstorage").unwrap();
                        let has_fn = win
                            .get(btc, ok.into())
                            .is_some_and(|v| v.is_function());
                        if !has_fn {
                            let dk = v8::String::new(btc, "document").unwrap();
                            let bk = v8::String::new(btc, "body").unwrap();
                            if let Some(body) = win
                                .get(btc, dk.into())
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                                .and_then(|d| d.get(btc, bk.into()))
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            {
                                let ak = v8::String::new(btc, "onstorage").unwrap();
                                if let Some(code) = call_method(btc, body, "getAttribute", &[ak.into()])
                                    .filter(|v| v.is_string())
                                    .map(|v| v.to_rust_string_lossy(btc))
                                    .filter(|s| !s.is_empty())
                                {
                                    let fk = v8::String::new(btc, "Function").unwrap();
                                    if let Some(fctor) = global
                                        .get(btc, fk.into())
                                        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                                    {
                                        let pk = v8::String::new(btc, "parent").unwrap();
                                        let par = win
                                            .get(btc, pk.into())
                                            .filter(|v| v.boolean_value(btc))
                                            .unwrap_or_else(|| global.into());
                                        let doc_v = win
                                            .get(btc, dk.into())
                                            .unwrap_or_else(|| v8::undefined(btc).into());
                                        let params: [Local<v8::Value>; 8] = [
                                            v8::String::new(btc, "window").unwrap().into(),
                                            v8::String::new(btc, "self").unwrap().into(),
                                            v8::String::new(btc, "document").unwrap().into(),
                                            v8::String::new(btc, "parent").unwrap().into(),
                                            v8::String::new(btc, "top").unwrap().into(),
                                            v8::String::new(btc, "__w").unwrap().into(),
                                            v8::String::new(btc, "__ev").unwrap().into(),
                                            v8::String::new(
                                                btc,
                                                &format!(
                                                    "with(__w){{return (function(event){{{code}}}).call(window,__ev);}}"
                                                ),
                                            )
                                            .unwrap()
                                            .into(),
                                        ];
                                        if let Some(fn_v) =
                                            crate::vm::with_internal_codegen_allowed(btc, |s| {
                                                fctor.new_instance(s, &params).and_then(|v| {
                                                    Local::<v8::Function>::try_from(v).ok()
                                                })
                                            })
                                        {
                                            let argv: [Local<v8::Value>; 7] = [
                                                et.into(),
                                                et.into(),
                                                doc_v,
                                                par,
                                                global.into(),
                                                win.into(),
                                                ev,
                                            ];
                                            let _ = fn_v.call(btc, et.into(), &argv);
                                        }
                                    }
                                }
                            }
                        }
                        if btc.has_caught() {
                            btc.reset();
                        }
                    }
                },
            )
            .data(pack.into())
            .build(itc)
            {
                let stk = v8::String::new(itc, "setTimeout").unwrap();
                if let Some(st) = global
                    .get(itc, stk.into())
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                {
                    let z = v8::Integer::new(itc, 0);
                    let _ = st.call(itc, global.into(), &[cb.into(), z.into()]);
                }
            }
        }
    }
}

pub(super) fn storage_used_bytes_excluding(
    scope: &mut v8::PinScope<'_, '_>,
    data: Local<'_, v8::Object>,
    exclude_key: Local<'_, v8::String>,
) -> usize {
    let Some(keys) = data.get_own_property_names(scope, v8::GetPropertyNamesArgs::default()) else {
        return 0;
    };
    let mut total = 0usize;
    for i in 0..keys.length() {
        let Some(kv) = keys.get_index(scope, i).and_then(|v| v.to_string(scope)) else {
            continue;
        };
        if kv.strict_equals(exclude_key.into()) {
            continue;
        }
        let k_units = kv.length();
        let v_units = data
            .get(scope, kv.into())
            .and_then(|v| v.to_string(scope))
            .map(|s| s.length())
            .unwrap_or(0);
        total = total.saturating_add(k_units.saturating_add(v_units).saturating_mul(2));
    }
    total
}
