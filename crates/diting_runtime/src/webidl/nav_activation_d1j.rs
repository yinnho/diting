//! Navigation API activation, same-origin entry visibility, and async history
//! traversal helpers extracted from `nav_core_d1j.rs` and `history_mo_d1i.rs`.

use v8::{self, Local};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::dom_wrap_sel_d1h::mk_fn;
use super::nav_core_d1j::{
    cb_nav_runtime_helper, nav_current_entry, nav_entry_change, nav_loc_href, nav_state_for_global,
    nav_uuid,
};

/// Returns true if a session-history stack entry should be visible in
/// `navigation.entries()`, `canGoBack`, and `canGoForward`: either it belongs
/// to the current document (`!cross`) or it is a same-origin cross-document entry.
pub(super) fn nav_entry_visible(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    entry: Local<'_, v8::Object>,
) -> bool {
    let is_cross = get_prop(scope, entry, "cross").is_some_and(|v| v.boolean_value(scope));
    if !is_cross {
        return true;
    }
    let Some(u_str) = get_prop(scope, entry, "url")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty())
    else {
        return false;
    };
    let cur_href = nav_loc_href(scope, global);
    let (Ok(eu), Ok(cu)) = (url::Url::parse(&u_str), url::Url::parse(&cur_href)) else {
        return false;
    };
    eu.origin() == cu.origin()
}

pub(super) fn hist_read_seed_urls(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> Vec<String> {
    v8::tc_scope!(let tc, scope);
    let k = v8_str(tc, "history_urls");
    let val = call_global(tc, global, "_domParse", &[k.into()]);
    let mut out = Vec::new();
    if let Some(v) = val.filter(|v| !v.is_null_or_undefined()) {
        let arr_opt = Local::<v8::Array>::try_from(v).ok().or_else(|| {
            v.is_string()
                .then(|| v.to_string(tc))
                .flatten()
                .and_then(|s| v8::json::parse(tc, s))
                .and_then(|p| Local::<v8::Array>::try_from(p).ok())
        });
        if let Some(arr) = arr_opt {
            for i in 0..arr.length() {
                let s = arr
                    .get_index(tc, i)
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(tc))
                    .unwrap_or_default();
                out.push(s);
            }
        }
    }
    if tc.has_caught() {
        tc.reset();
        return Vec::new();
    }
    out
}

pub(super) fn hist_dispatch_hashchange_raw(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    prev_url: &str,
    next_url: &str,
) {
    v8::tc_scope!(let tc, scope);
    let ctor = get_prop(tc, global, "HashChangeEvent")
        .or_else(|| get_prop(tc, global, "Event"))
        .and_then(|v| Local::<v8::Function>::try_from(v).ok());
    if let Some(ev_ctor) = ctor {
        let hk = v8_str(tc, "hashchange");
        let pv = v8_str(tc, prev_url);
        let nv = v8_str(tc, next_url);
        let init = v8::Object::new(tc);
        set_prop(tc, init, "oldURL", pv.into());
        set_prop(tc, init, "newURL", nv.into());
        if let Some(ev) = ev_ctor.new_instance(tc, &[hk.into(), init.into()]) {
            set_prop(tc, ev, "oldURL", pv.into());
            set_prop(tc, ev, "newURL", nv.into());
            let _ = call_method(tc, global, "dispatchEvent", &[ev.into()]);
        }
    }
    if tc.has_caught() {
        tc.reset();
    }
}

pub(super) fn hist_urls_hash_changed(prev_url: &str, next_url: &str) -> bool {
    let (Ok(ua), Ok(ub)) = (url::Url::parse(prev_url), url::Url::parse(next_url)) else {
        return false;
    };
    ua.origin() == ub.origin()
        && ua.path() == ub.path()
        && ua.query() == ub.query()
        && ua.fragment().unwrap_or("") != ub.fragment().unwrap_or("")
}

#[allow(clippy::too_many_arguments)]
fn nav_mk_snapshot_entry<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    state: Local<'s, v8::Array>,
    url: &str,
    key: Option<&str>,
    id: Option<&str>,
    index: i32,
    same_document: bool,
) -> Local<'s, v8::Value> {
    let et_ctor = state
        .get_index(scope, 15)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .or_else(|| {
            get_prop(scope, global, "EventTarget")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        });
    let w = et_ctor
        .and_then(|c| c.new_instance(scope, &[]))
        .unwrap_or_else(|| v8::Object::new(scope));
    let proto = get_prop(scope, global, "NavigationHistoryEntry")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .or_else(|| state.get_index(scope, 16).filter(|v| v.is_object()));
    if let Some(p) = proto {
        w.set_prototype(scope, p);
    }
    let uv = v8_str(scope, url);
    let kv_s = key
        .map(str::to_string)
        .unwrap_or_else(|| nav_uuid(scope, global));
    let id_s = id
        .map(str::to_string)
        .unwrap_or_else(|| nav_uuid(scope, global));
    let kv = v8_str(scope, &kv_s);
    let iv = v8_str(scope, &id_s);
    let idx_v = v8::Integer::new(scope, index);
    let sd_v = v8::Boolean::new(scope, same_document);
    let gs_ctx = v8::Array::new(scope, 2);
    gs_ctx.set_index(scope, 0, v8::Integer::new(scope, 0).into());
    gs_ctx.set_index(scope, 1, v8::undefined(scope).into());
    let gs_fn = mk_fn(scope, cb_nav_runtime_helper, "getState", 0, gs_ctx.into());
    for (k, v) in [
        ("url", uv.into()),
        ("key", kv.into()),
        ("id", iv.into()),
        ("index", idx_v.into()),
        ("sameDocument", sd_v.into()),
        ("getState", gs_fn.into()),
    ] {
        let ks = v8_str(scope, k);
        let _ = w.define_own_property(scope, ks.into(), v, v8::PropertyAttribute::READ_ONLY);
    }
    w.into()
}

pub(super) fn nav_ensure_activation<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    state: Local<'s, v8::Array>,
) -> Local<'s, v8::Value> {
    if let Some(existing) = state.get_index(scope, 18) {
        if existing.is_object() {
            return existing;
        }
    }
    let mut nav_type = "push".to_string();
    let mut from_url: Option<String> = None;
    let mut from_key: Option<String> = None;
    let mut from_index: i32 = -1;
    {
        v8::tc_scope!(let tc, scope);
        let k = v8_str(tc, "nav_activation");
        if let Some(v) = call_global(tc, global, "_domParse", &[k.into()])
            .filter(|v| !v.is_null_or_undefined())
        {
            let parsed_opt = Local::<v8::Object>::try_from(v).ok().or_else(|| {
                v.is_string()
                    .then(|| v.to_string(tc))
                    .flatten()
                    .and_then(|s| v8::json::parse(tc, s))
                    .and_then(|p| Local::<v8::Object>::try_from(p).ok())
            });
            if let Some(parsed) = parsed_opt {
                if let Some(nt) = get_prop(tc, parsed, "navigationType")
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(tc))
                {
                    if !nt.is_empty() {
                        nav_type = nt;
                    }
                }
                if let Some(fu) = get_prop(tc, parsed, "fromUrl")
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(tc))
                {
                    if !fu.is_empty() {
                        from_url = Some(fu);
                    }
                }
                if let Some(fk) = get_prop(tc, parsed, "fromKey")
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(tc))
                {
                    if !fk.is_empty() {
                        from_key = Some(fk);
                    }
                }
                if let Some(fi) = get_prop(tc, parsed, "fromIndex").and_then(|v| v.int32_value(tc))
                {
                    from_index = fi;
                }
            }
        }
        if tc.has_caught() {
            tc.reset();
        }
    }
    let entry_v = nav_current_entry(scope, global, slot, state);
    let from_v: Local<v8::Value> = if let Some(ref fu) = from_url {
        nav_mk_snapshot_entry(
            scope,
            global,
            state,
            fu,
            from_key.as_deref(),
            None,
            from_index,
            false,
        )
    } else {
        v8::null(scope).into()
    };
    let act = v8::Object::new(scope);
    if let Some(p) = get_prop(scope, global, "NavigationActivation")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
    {
        act.set_prototype(scope, p);
    }
    let ntv = v8_str(scope, &nav_type);
    if let Some(oc) =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let tv = v8::Boolean::new(scope, true);
        for (k, v) in [
            ("entry", entry_v),
            ("from", from_v),
            ("navigationType", ntv.into()),
        ] {
            let desc = v8::Object::new(scope);
            set_prop(scope, desc, "value", v);
            set_prop(scope, desc, "enumerable", tv.into());
            set_prop(scope, desc, "configurable", tv.into());
            let ks = v8_str(scope, k);
            let _ = call_method(
                scope,
                oc,
                "defineProperty",
                &[act.into(), ks.into(), desc.into()],
            );
        }
    } else {
        set_prop(scope, act, "entry", entry_v);
        set_prop(scope, act, "from", from_v);
        set_prop(scope, act, "navigationType", ntv.into());
    }
    state.set_index(scope, 18, act.into());
    act.into()
}

pub(crate) fn nav_async_hist_traverse(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    hst: Local<'_, v8::Object>,
    target_idx: i32,
) {
    let Some(stack) =
        get_prop(scope, hst, "stack").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let len = stack.length() as i32;
    if target_idx < 0 || target_idx >= len {
        return;
    }
    let nav_pair = nav_state_for_global(scope, global);
    let from = nav_pair.map(|(slot, state)| {
        let _ = nav_ensure_activation(scope, global, slot, state);
        nav_current_entry(scope, global, slot, state)
    });
    let prev_url = nav_loc_href(scope, global);
    let nv = v8::Integer::new(scope, target_idx);
    set_prop(scope, hst, "idx", nv.into());
    let url_v = stack
        .get_index(scope, target_idx as u32)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|e| get_prop(scope, e, "url"))
        .filter(|v| !v.is_null_or_undefined())
        .unwrap_or_else(|| v8::null(scope).into());
    set_prop(scope, global, "__virtualUrl", url_v);
    let next_url = nav_loc_href(scope, global);
    let st_v = stack
        .get_index(scope, target_idx as u32)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|e| get_prop(scope, e, "state"))
        .unwrap_or_else(|| v8::null(scope).into());
    if let (Some((_, state)), Some(from_entry)) = (nav_pair, from) {
        if let Some(nav) = state
            .get_index(scope, 3)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            nav_entry_change(scope, global, nav, Some("traverse"), from_entry);
        }
    }
    super::history_mo_d1i::hist_queue_popstate_and_hashchange(
        scope, global, st_v, &prev_url, &next_url,
    );
}
