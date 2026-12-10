//! W3C Cache API query-matching helpers (`ignoreSearch`, `ignoreMethod`,
//! `ignoreVary`, `Vary` header comparison, `matchAll()` without request).
//! Split partner of `webrtc_media_d1n.rs`.

use v8::{self, Local};

use super::blob_form_d1e::{call_method, get_prop, set_prop, v8_str};

pub(super) struct CacheQueryOpts {
    pub ignore_search: bool,
    pub ignore_method: bool,
    pub ignore_vary: bool,
}

pub(super) fn parse_cache_opts(
    scope: &mut v8::PinScope<'_, '_>,
    val: Local<'_, v8::Value>,
) -> CacheQueryOpts {
    let obj = Local::<v8::Object>::try_from(val).ok();
    let mut flag = |name: &str| {
        obj.and_then(|o| get_prop(scope, o, name))
            .is_some_and(|v| v.boolean_value(scope))
    };
    CacheQueryOpts {
        ignore_search: flag("ignoreSearch"),
        ignore_method: flag("ignoreMethod"),
        ignore_vary: flag("ignoreVary"),
    }
}

pub(super) fn normalize_req<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    input: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    if let (Ok(io), Some(rc)) = (
        Local::<v8::Object>::try_from(input),
        get_prop(scope, global, "Request").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) {
        if io.instance_of(scope, rc).unwrap_or(false) {
            return Some(io);
        }
    }
    let rc =
        get_prop(scope, global, "Request").and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    v8::tc_scope!(let tc, scope);
    let r = rc.new_instance(tc, &[input]);
    if tc.has_caught() {
        tc.reset();
        return None;
    }
    r
}

fn strip_fragment(url: &str) -> &str {
    match url.find('#') {
        Some(i) => &url[..i],
        None => url,
    }
}

fn strip_query(url: &str) -> &str {
    match url.find('?') {
        Some(i) => &url[..i],
        None => url,
    }
}

fn req_url(scope: &mut v8::PinScope<'_, '_>, req: Local<'_, v8::Object>) -> String {
    get_prop(scope, req, "url")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default()
}

fn req_method(scope: &mut v8::PinScope<'_, '_>, req: Local<'_, v8::Object>) -> String {
    get_prop(scope, req, "method")
        .map(|v| v.to_rust_string_lossy(scope).to_ascii_uppercase())
        .unwrap_or_else(|| "GET".to_string())
}

fn header_get(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
) -> Option<String> {
    let hdrs =
        get_prop(scope, obj, "headers").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let nk = v8_str(scope, name);
    let val = call_method(scope, hdrs, "get", &[nk.into()])?;
    if val.is_null_or_undefined() {
        None
    } else {
        Some(val.to_rust_string_lossy(scope))
    }
}

/// Per Fetch/ServiceWorker Cache `RequestMatchesCachedItem`:
/// returns true when `query_req` matches cached `(stored_req, stored_res)` under `opts`.
pub(super) fn cache_item_matches(
    scope: &mut v8::PinScope<'_, '_>,
    query_req: Local<'_, v8::Object>,
    stored_req: Local<'_, v8::Object>,
    stored_res: Local<'_, v8::Object>,
    opts: &CacheQueryOpts,
) -> bool {
    if !opts.ignore_method {
        let qm = req_method(scope, query_req);
        if qm != "GET" {
            return false;
        }
        let sm = req_method(scope, stored_req);
        if qm != sm {
            return false;
        }
    }
    let qu = req_url(scope, query_req);
    let su = req_url(scope, stored_req);
    let qu_no_frag = strip_fragment(&qu);
    let su_no_frag = strip_fragment(&su);
    let url_ok = if opts.ignore_search {
        strip_query(qu_no_frag) == strip_query(su_no_frag)
    } else {
        qu_no_frag == su_no_frag
    };
    if !url_ok {
        return false;
    }
    if !opts.ignore_vary {
        if let Some(vary) = header_get(scope, stored_res, "vary") {
            for field in vary.split(',') {
                let f = field.trim();
                if f.is_empty() {
                    continue;
                }
                if f == "*" {
                    return false;
                }
                if header_get(scope, query_req, f) != header_get(scope, stored_req, f) {
                    return false;
                }
            }
        }
    }
    true
}

pub(super) fn make_cache_entry<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    req: Local<'_, v8::Object>,
    res: Local<'_, v8::Value>,
) -> Local<'s, v8::Object> {
    let e = v8::Object::new(scope);
    set_prop(scope, e, "req", req.into());
    set_prop(scope, e, "res", res);
    e
}

pub(super) fn entry_parts<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    entry_val: Local<'_, v8::Value>,
) -> Option<(Local<'s, v8::Object>, Local<'s, v8::Value>)> {
    let obj = Local::<v8::Object>::try_from(entry_val).ok()?;
    let req = get_prop(scope, obj, "req").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let res = get_prop(scope, obj, "res")?;
    Some((req, res))
}

pub(super) fn cache_entries_list<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    entries_arr: Local<'_, v8::Array>,
) -> Vec<(u32, Local<'s, v8::Object>, Local<'s, v8::Value>)> {
    let mut out = Vec::with_capacity(entries_arr.length() as usize);
    for i in 0..entries_arr.length() {
        if let Some(v) = entries_arr.get_index(scope, i) {
            if let Some((req, res)) = entry_parts(scope, v) {
                out.push((i, req, res));
            }
        }
    }
    out
}

pub(super) fn cache_array_retain_indices(
    scope: &mut v8::PinScope<'_, '_>,
    entries_arr: Local<'_, v8::Array>,
    keep: &[u32],
) {
    let mut vals: Vec<Local<'_, v8::Value>> = Vec::with_capacity(keep.len());
    for &i in keep {
        if let Some(v) = entries_arr.get_index(scope, i) {
            vals.push(v);
        }
    }
    for (i, v) in vals.iter().enumerate() {
        let _ = entries_arr.set_index(scope, i as u32, *v);
    }
    let len_v = v8::Integer::new_from_unsigned(scope, vals.len() as u32);
    set_prop(scope, entries_arr.into(), "length", len_v.into());
}
