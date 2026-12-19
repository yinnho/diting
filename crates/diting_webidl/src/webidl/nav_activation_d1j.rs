//! Navigation API activation, same-origin entry visibility, and async history
//! traversal helpers extracted from `nav_core_d1j.rs` and `history_mo_d1i.rs`.

use v8::{self, Local};

use super::blob_form_d1e::{call_method, get_prop, set_prop, v8_str};
use super::dom_wrap_sel_d1h::mk_fn;
use super::nav_core_d1j::{
    cb_nav_runtime_helper, nav_current_entry, nav_entry_change, nav_loc_href, nav_state_for_global,
    nav_uuid,
};
use super::v8_util::{
    as_arr, as_fn, as_obj, idx_fn, idx_obj, idx_str, prop_arr, prop_bool, prop_fn, prop_i32,
    prop_obj, prop_str, set_prop_i32,
};

/// Returns true if a session-history stack entry should be visible in
/// `navigation.entries()`, `canGoBack`, and `canGoForward`: either it belongs
/// to the current document (`!cross`) or it is a same-origin cross-document entry.
pub(super) fn nav_entry_visible(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    entry: Local<'_, v8::Object>,
) -> bool {
    let is_cross = prop_bool(scope, entry, "cross");
    if !is_cross {
        return true;
    }
    let Some(u_str) = prop_str(scope, entry, "url").filter(|s| !s.is_empty()) else {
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
    _global: Local<'_, v8::Object>,
) -> Vec<String> {
    let raw =
        crate::dom_host::with_dom_host_ref(scope, |h| h.history_urls_json()).unwrap_or_default();
    if raw.is_empty() {
        return Vec::new();
    }
    v8::tc_scope!(let tc, scope);
    let raw_v8 = v8_str(tc, &raw);
    let val = v8::json::parse(tc, raw_v8);
    let mut out = Vec::new();
    if let Some(v) = val.filter(|v| !v.is_null_or_undefined()) {
        let arr_opt = as_arr(v).or_else(|| {
            v.is_string()
                .then(|| v.to_string(tc))
                .flatten()
                .and_then(|s| v8::json::parse(tc, s))
                .and_then(as_arr)
        });
        if let Some(arr) = arr_opt {
            for i in 0..arr.length() {
                let s = idx_str(tc, arr, i).unwrap_or_default();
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
        .and_then(as_fn);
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
    let et_ctor = idx_fn(scope, state, 15).or_else(|| prop_fn(scope, global, "EventTarget"));
    let w = et_ctor
        .and_then(|c| c.new_instance(scope, &[]))
        .unwrap_or_else(|| v8::Object::new(scope));
    let proto = prop_obj(scope, global, "NavigationHistoryEntry")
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
        let raw = crate::dom_host::with_dom_host_ref(scope, |h| h.nav_activation_json())
            .unwrap_or_default();
        v8::tc_scope!(let tc, scope);
        let parsed_val = (!raw.is_empty())
            .then(|| {
                let s = v8_str(tc, &raw);
                v8::json::parse(tc, s)
            })
            .flatten();
        if let Some(v) = parsed_val.filter(|v| !v.is_null_or_undefined()) {
            let parsed_opt = as_obj(v).or_else(|| {
                v.is_string()
                    .then(|| v.to_string(tc))
                    .flatten()
                    .and_then(|s| v8::json::parse(tc, s))
                    .and_then(as_obj)
            });
            if let Some(parsed) = parsed_opt {
                if let Some(nt) = prop_str(tc, parsed, "navigationType") {
                    if !nt.is_empty() {
                        nav_type = nt;
                    }
                }
                if let Some(fu) = prop_str(tc, parsed, "fromUrl") {
                    if !fu.is_empty() {
                        from_url = Some(fu);
                    }
                }
                if let Some(fk) = prop_str(tc, parsed, "fromKey") {
                    if !fk.is_empty() {
                        from_key = Some(fk);
                    }
                }
                if let Some(fi) = prop_i32(tc, parsed, "fromIndex") {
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
    if let Some(p) = prop_obj(scope, global, "NavigationActivation")
        .and_then(|c| get_prop(scope, c, "prototype"))
    {
        act.set_prototype(scope, p);
    }
    let ntv = v8_str(scope, &nav_type);
    if let Some(oc) = prop_obj(scope, global, "Object") {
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
    let Some(stack) = prop_arr(scope, hst, "stack") else {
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
    set_prop_i32(scope, hst, "idx", target_idx);
    let url_v = idx_obj(scope, stack, target_idx as u32)
        .and_then(|e| get_prop(scope, e, "url"))
        .filter(|v| !v.is_null_or_undefined())
        .unwrap_or_else(|| v8::null(scope).into());
    set_prop(scope, global, "__virtualUrl", url_v);
    let next_url = nav_loc_href(scope, global);
    let st_v = idx_obj(scope, stack, target_idx as u32)
        .and_then(|e| get_prop(scope, e, "state"))
        .unwrap_or_else(|| v8::null(scope).into());
    if let (Some((_, state)), Some(from_entry)) = (nav_pair, from) {
        if let Some(nav) = idx_obj(scope, state, 3) {
            nav_entry_change(scope, global, nav, Some("traverse"), from_entry);
        }
    }
    super::history_mo_d1i::hist_queue_popstate_and_hashchange(
        scope, global, st_v, &prev_url, &next_url,
    );
}
