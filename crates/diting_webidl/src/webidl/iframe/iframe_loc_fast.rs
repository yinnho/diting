//! Fast pure-Rust WHATWG URL parsing + 4-slot thread-local MRU cache for
//! iframe `location.{href,origin,protocol,host,hostname,port,pathname,search,hash}`.
//!
//! Eliminates per-read V8 `new URL(u)` (`cb_url_ctor`), `NativeArena<UrlComponents>`
//! allocation, V8 private-slot churn, `v8::Object::Get` overhead on callback data,
//! and heap `String` round-trips for repeated reads of the same iframe URL.

use std::cell::RefCell;

use v8::Local;

use super::{frame_el_of_win, is_sandboxed_opaque, page_origin};
use crate::dom_wrapper::v8_str_ascii_fast;
use crate::webidl::core::url_core::{UrlComponents, parse_url};
use crate::webidl::core::v8_util::{as_obj, priv_has, priv_key_bytes};
use crate::webidl::fetch::blob_form::{get_prop, v8_str};

const PRIV_IFRAME_URL: &[u8] = b"diting#iframeUrl";
const PRIV_IFRAME_EL: &[u8] = b"diting#iframeEl";
const PRIV_IFRAME_FRAME_EL: &[u8] = b"diting#iframeFrameEl";

/// Number of internal fields on getter callback data objects `(win, op)`.
/// Disjoint from `DOM_PACKED_FIELD_COUNT` (3), never exposed to user JS.
pub(super) const LOC_GETTER_SLOT_FIELDS: usize = 2;

use crate::realm_state::CachedParsedUrl;

thread_local! {
    static FRAME_LOC_URL_CACHE_FALLBACK: RefCell<[Option<CachedParsedUrl>; 4]> =
        const { RefCell::new([None, None, None, None]) };
}

#[inline]
fn lookup_mru_slot(
    cache: &mut [Option<CachedParsedUrl>; 4],
    raw: &str,
    op: i32,
    out_buf: &mut [u8; 512],
) -> Option<Result<usize, String>> {
    if let Some(entry) = cache[0].as_ref()
        && entry.raw == raw
    {
        let val = select_component_field(raw, entry.parsed.as_ref(), op);
        return Some(copy_field_into(val, out_buf));
    }
    for idx in 1..4 {
        let matched = cache[idx].as_ref().is_some_and(|e| e.raw == raw);
        if matched {
            let entry = cache[idx].take();
            let mut i = idx;
            while i > 0 {
                cache[i] = cache[i - 1].take();
                i -= 1;
            }
            cache[0] = entry;
            let entry_ref = cache[0].as_ref().unwrap();
            let val = select_component_field(raw, entry_ref.parsed.as_ref(), op);
            return Some(copy_field_into(val, out_buf));
        }
    }
    None
}

#[inline]
fn insert_mru_slot(
    cache: &mut [Option<CachedParsedUrl>; 4],
    raw: &str,
    parsed: Option<UrlComponents>,
) {
    cache[3] = cache[2].take();
    cache[2] = cache[1].take();
    cache[1] = cache[0].take();
    cache[0] = Some(CachedParsedUrl {
        raw: raw.to_string(),
        parsed,
    });
}

#[inline]
fn select_component_field<'a>(raw: &'a str, parsed: Option<&'a UrlComponents>, op: i32) -> &'a str {
    if let Some(c) = parsed {
        match op {
            0 => c.href.as_str(),
            1 => c.origin.as_str(),
            2 => c.protocol.as_str(),
            3 => c.host.as_str(),
            4 => c.hostname.as_str(),
            5 => c.port.as_str(),
            6 => c.pathname.as_str(),
            7 => c.search.as_str(),
            8 => c.hash.as_str(),
            _ => "",
        }
    } else {
        match op {
            0 => raw,
            6 => "/",
            _ => "",
        }
    }
}

enum StackOrHeapStr<'a> {
    Stack(&'a str),
    Heap(String),
}

impl<'a> StackOrHeapStr<'a> {
    #[inline]
    fn as_str(&self) -> &str {
        match self {
            Self::Stack(s) => s,
            Self::Heap(s) => s.as_str(),
        }
    }
}

#[inline]
fn copy_field_into(field: &str, out_buf: &mut [u8; 512]) -> Result<usize, String> {
    let bytes = field.as_bytes();
    if bytes.len() <= out_buf.len() {
        out_buf[..bytes.len()].copy_from_slice(bytes);
        Ok(bytes.len())
    } else {
        Err(field.to_string())
    }
}

#[inline]
fn finish_buf<'b>(res: Result<usize, String>, out_buf: &'b [u8; 512]) -> StackOrHeapStr<'b> {
    match res {
        Ok(len) => {
            // SAFETY: `copy_field_into` copied a valid UTF-8 `&str` of exact length `len`.
            let s = unsafe { std::str::from_utf8_unchecked(&out_buf[..len]) };
            StackOrHeapStr::Stack(s)
        }
        Err(s) => StackOrHeapStr::Heap(s),
    }
}

/// Look up (or parse & insert into the 4-slot per-realm MRU cache) `raw` and
/// extract location field `op` (`0..=8`) with ZERO TLS and ZERO heap allocation
/// when the result fits in `out_buf` (512 bytes). Never holds a `RefCell` borrow
/// across `parse_url` or any V8 call.
fn lookup_cached_url_field<'b>(
    scope_opt: Option<&v8::Isolate>,
    raw: &str,
    op: i32,
    out_buf: &'b mut [u8; 512],
) -> StackOrHeapStr<'b> {
    let hit = if let Some(iso) = scope_opt
        && let Some(r) = crate::realm_state::with_active_realm_ref(iso, |st| {
            lookup_mru_slot(&mut st.frame_loc_url_cache.borrow_mut(), raw, op, out_buf)
        }) {
        r
    } else {
        FRAME_LOC_URL_CACHE_FALLBACK
            .with(|cell| lookup_mru_slot(&mut cell.borrow_mut(), raw, op, out_buf))
    };
    if let Some(res) = hit {
        return finish_buf(res, out_buf);
    }

    // Parse outside any RefCell borrow.
    let parsed = parse_url(raw, "");
    let copied = copy_field_into(select_component_field(raw, parsed.as_ref(), op), out_buf);
    let mut slot_parsed = Some(parsed);
    if let Some(iso) = scope_opt {
        let _ = crate::realm_state::with_active_realm_ref(iso, |st| {
            if let Some(p) = slot_parsed.take() {
                insert_mru_slot(&mut st.frame_loc_url_cache.borrow_mut(), raw, p);
            }
        });
    }
    if let Some(p) = slot_parsed {
        FRAME_LOC_URL_CACHE_FALLBACK.with(|cell| {
            insert_mru_slot(&mut cell.borrow_mut(), raw, p);
        });
    }
    finish_buf(copied, out_buf)
}

/// Pure-Rust cached `new URL(raw).origin` helper for `page_origin`.
pub(super) fn parse_url_cached_origin(raw: &str) -> Option<String> {
    let hit = FRAME_LOC_URL_CACHE_FALLBACK.with(|cell| {
        let cache = cell.borrow();
        for entry in cache.iter().flatten() {
            if entry.raw == raw {
                return Some(entry.parsed.as_ref().map(|c| c.origin.clone()));
            }
        }
        None
    });
    if let Some(opt) = hit {
        return opt;
    }
    let parsed = parse_url(raw, "");
    let origin_opt = parsed.as_ref().map(|c| c.origin.clone());
    FRAME_LOC_URL_CACHE_FALLBACK.with(|cell| {
        insert_mru_slot(&mut cell.borrow_mut(), raw, parsed);
    });
    origin_opt
}

#[inline]
fn str_to_v8_fast<'s>(scope: &mut v8::PinScope<'s, '_>, s: &str) -> Local<'s, v8::String> {
    if s.is_empty() {
        return v8::String::empty(scope);
    }
    if s.is_ascii() {
        return v8::String::new_from_one_byte(scope, s.as_bytes(), v8::NewStringType::Normal)
            .unwrap();
    }
    v8_str(scope, s)
}

/// Read `win._url` with a single `priv_get` on `_IframeWindow` (avoiding
/// `get_prop`'s double `priv_has` + `priv_get` and string-key checks).
#[inline]
fn read_win_url_val<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    win: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let pk = priv_key_bytes(scope, PRIV_IFRAME_URL);
    if let Some(v) = win.get_private(scope, pk).filter(|v| !v.is_undefined()) {
        return Some(v);
    }
    if priv_has(scope, win, PRIV_IFRAME_FRAME_EL) || priv_has(scope, win, PRIV_IFRAME_EL) {
        return None;
    }
    get_prop(scope, win, "_url")
}

/// Read `win`'s raw URL string into `buf` (stack ASCII fast path) or `owned`.
#[inline]
fn read_win_url_str<'a>(
    scope: &mut v8::PinScope<'_, '_>,
    win: Local<'_, v8::Object>,
    buf: &'a mut [u8; 512],
    owned: &'a mut String,
) -> &'a str {
    let Some(val) = read_win_url_val(scope, win) else {
        return "about:blank";
    };
    if let Ok(s) = Local::<v8::String>::try_from(val) {
        if s.length() == 0 {
            return "about:blank";
        }
        if let Some(a) = v8_str_ascii_fast(scope, s, buf) {
            return a;
        }
        *owned = s.to_rust_string_lossy(scope);
        return owned.as_str();
    }
    if !val.boolean_value(scope) {
        return "about:blank";
    }
    *owned = val.to_rust_string_lossy(scope);
    owned.as_str()
}

/// Fast getter for iframe `location` fields `op` (`0..=8`):
/// `0=href, 1=origin, 2=protocol, 3=host, 4=hostname, 5=port, 6=pathname, 7=search, 8=hash`.
pub(super) fn frame_loc_field_v8<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    win: Local<'_, v8::Object>,
    op: i32,
) -> Local<'s, v8::String> {
    let mut raw_buf = [0u8; 512];
    let mut raw_owned = String::new();
    let u = read_win_url_str(scope, win, &mut raw_buf, &mut raw_owned);

    if op == 1 && frame_el_of_win(scope, win).is_some_and(|fe| is_sandboxed_opaque(scope, fe)) {
        return str_to_v8_fast(scope, "null");
    }
    if u == "about:srcdoc" {
        return match op {
            0 => str_to_v8_fast(scope, "about:srcdoc"),
            1 => {
                let global = scope.get_current_context().global(scope);
                let orig = page_origin(scope, global, "");
                str_to_v8_fast(scope, &orig)
            }
            2 => str_to_v8_fast(scope, "about:"),
            6 => str_to_v8_fast(scope, "srcdoc"),
            _ => v8::String::empty(scope),
        };
    }

    let mut out_buf = [0u8; 512];
    let res = lookup_cached_url_field(Some(scope), u, op, &mut out_buf);
    str_to_v8_fast(scope, res.as_str())
}

/// Return iframe `location.href` as a Rust `String` (used by setters & `reload`).
pub(super) fn frame_loc_href_rust(
    scope: &mut v8::PinScope<'_, '_>,
    win: Local<'_, v8::Object>,
) -> String {
    let mut raw_buf = [0u8; 512];
    let mut raw_owned = String::new();
    let u = read_win_url_str(scope, win, &mut raw_buf, &mut raw_owned);
    if u == "about:srcdoc" {
        return "about:srcdoc".to_string();
    }
    let mut out_buf = [0u8; 512];
    lookup_cached_url_field(Some(scope), u, 0, &mut out_buf)
        .as_str()
        .to_string()
}

/// Build a 2-internal-field callback data object `(win, op)` for `location`
/// getters (`0..=8`) so `cb_frame_loc_acc` reads `(win, op)` directly from
/// internal fields with ZERO `v8::Object::Get` calls.
pub(super) fn mk_loc_getter_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    tmpl: Local<'_, v8::ObjectTemplate>,
    win: Local<'_, v8::Object>,
    op: i32,
) -> Option<Local<'s, v8::Value>> {
    let obj = tmpl.new_instance(scope)?;
    obj.set_internal_field(0, win.into());
    let ov = v8::Integer::new(scope, op);
    obj.set_internal_field(1, ov.into());
    Some(obj.into())
}

/// Extract `(win, op)` from a 2-internal-field getter slot if present.
#[inline]
pub(super) fn read_loc_getter_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    data: Local<'_, v8::Value>,
) -> Option<(Local<'s, v8::Object>, i32)> {
    let d_obj = as_obj(data)?;
    if d_obj.internal_field_count() != LOC_GETTER_SLOT_FIELDS {
        return None;
    }
    let win_v: Local<v8::Value> = d_obj.get_internal_field(scope, 0)?.try_into().ok()?;
    let op_v: Local<v8::Value> = d_obj.get_internal_field(scope, 1)?.try_into().ok()?;
    let win = as_obj(win_v)?;
    let op = op_v.int32_value(scope)?;
    Some((win, op))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn frame_loc_url_cache_matches_whatwg_url_all_fields() {
        let mut vm = diting_runtime::Vm::new();
        vm.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            crate::native::install(scope, global);
            crate::webidl::perf::url_doc::install_url_face(scope, global);
        });

        let cases = [
            "http://127.0.0.1:8080/TodoMVC-Angular-Complex-DOM/dist/index.html?a=1&b=2#/active",
            "https://example.com/path/to/page.html?foo=bar#section",
            "https://example.com:8443/",
            "http://localhost/index.html#",
            "http://localhost/index.html?",
            "about:blank",
            "data:text/html,<h1>hello</h1>",
            "blob:https://example.com/550e8400-e29b-41d4-a716-446655440000",
            "file:///tmp/test/index.html?x=1#top",
            "https://example.com/caf%C3%A9/%E4%B8%AD%E6%96%87?q=1#h",
        ];
        let fields = [
            ("href", 0),
            ("origin", 1),
            ("protocol", 2),
            ("host", 3),
            ("hostname", 4),
            ("port", 5),
            ("pathname", 6),
            ("search", 7),
            ("hash", 8),
        ];

        vm.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            let url_ctor = crate::webidl::core::v8_util::prop_fn(scope, global, "URL").unwrap();
            for raw in cases {
                let rs = v8_str(scope, raw);
                let js_url = url_ctor.new_instance(scope, &[rs.into()]).unwrap();
                for &(fname, op) in &fields {
                    let expected =
                        crate::webidl::core::v8_util::prop_str_lossy(scope, js_url, fname)
                            .unwrap_or_default();
                    let mut buf = [0u8; 512];
                    let actual_1 = lookup_cached_url_field(Some(scope), raw, op, &mut buf)
                        .as_str()
                        .to_string();
                    let actual_2 = lookup_cached_url_field(Some(scope), raw, op, &mut buf)
                        .as_str()
                        .to_string();
                    assert_eq!(actual_1, expected, "cold mismatch for {raw} .{fname}");
                    assert_eq!(actual_2, expected, "warm mismatch for {raw} .{fname}");
                }
            }

            // Invalid URL fallback parity
            let mut buf = [0u8; 512];
            assert_eq!(
                lookup_cached_url_field(Some(scope), "://not-a-valid-url", 0, &mut buf).as_str(),
                "://not-a-valid-url"
            );
            assert_eq!(
                lookup_cached_url_field(Some(scope), "://not-a-valid-url", 6, &mut buf).as_str(),
                "/"
            );
            for op in [1, 2, 3, 4, 5, 7, 8] {
                assert_eq!(
                    lookup_cached_url_field(Some(scope), "://not-a-valid-url", op, &mut buf)
                        .as_str(),
                    ""
                );
            }
        });
    }

    #[test]
    fn frame_loc_srcdoc_and_sandboxed_origin_parity() {
        let mut vm = diting_runtime::Vm::new();
        vm.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            crate::native::install(scope, global);
            crate::webidl::perf::url_doc::install_url_face(scope, global);

            let win = v8::Object::new(scope);
            let fe = v8::Object::new(scope);
            crate::webidl::core::v8_util::priv_set(scope, win, PRIV_IFRAME_FRAME_EL, fe.into());

            // 1. about:srcdoc fields
            let sd = v8_str(scope, "about:srcdoc");
            crate::webidl::core::v8_util::priv_set(scope, win, PRIV_IFRAME_URL, sd.into());
            let loc = super::super::make_frame_location(scope, global, win, fe.into());
            let k_loc = v8_str(scope, "__testLoc");
            global.set(scope, k_loc.into(), loc.into());
            let k_win = v8_str(scope, "__testWin");
            global.set(scope, k_win.into(), win.into());
            let k_fe = v8_str(scope, "__testFe");
            global.set(scope, k_fe.into(), fe.into());
        });

        let out = vm
            .eval_string(
                r#"
                (() => {
                    const l = __testLoc;
                    if (l.href !== 'about:srcdoc') throw new Error('href=' + l.href);
                    if (l.protocol !== 'about:') throw new Error('protocol=' + l.protocol);
                    if (l.pathname !== 'srcdoc') throw new Error('pathname=' + l.pathname);
                    if (l.host !== '' || l.hostname !== '' || l.port !== '' || l.search !== '' || l.hash !== '') {
                        throw new Error('non-empty srcdoc part');
                    }
                    // Sandboxed opaque iframe origin must be 'null'
                    __testFe.hasAttribute = (k) => k === 'sandbox';
                    __testFe.getAttribute = (k) => k === 'sandbox' ? 'allow-scripts' : null;
                    if (l.origin !== 'null') throw new Error('sandbox origin=' + l.origin);
                    return 'ok';
                })()
                "#,
            )
            .unwrap();
        assert_eq!(out, "ok");
    }

    #[test]
    fn frame_loc_microbench_angular_hot_reads() {
        let mut vm = diting_runtime::Vm::new();
        vm.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            crate::native::install(scope, global);
            crate::webidl::perf::url_doc::install_url_face(scope, global);

            let win = v8::Object::new(scope);
            let fe = v8::Object::new(scope);
            let u = v8_str(
                scope,
                "http://127.0.0.1:45678/TodoMVC-Angular-Complex-DOM/dist/index.html#/active",
            );
            crate::webidl::core::v8_util::priv_set(scope, win, PRIV_IFRAME_FRAME_EL, fe.into());
            crate::webidl::core::v8_util::priv_set(scope, win, PRIV_IFRAME_URL, u.into());
            let loc = super::super::make_frame_location(scope, global, win, fe.into());
            let k_loc = v8_str(scope, "__benchLoc");
            global.set(scope, k_loc.into(), loc.into());
        });

        let t0 = Instant::now();
        let res = vm
            .eval_string(
                r#"
                (() => {
                    const l = __benchLoc;
                    let total = 0;
                    for (let i = 0; i < 50000; i++) {
                        total += l.pathname.length + l.search.length + l.hash.length + l.href.length;
                    }
                    return String(total);
                })()
                "#,
            )
            .unwrap();
        let dt = t0.elapsed();
        assert_eq!(
            res,
            (50000 * ("/TodoMVC-Angular-Complex-DOM/dist/index.html".len()
                + "#/active".len()
                + "http://127.0.0.1:45678/TodoMVC-Angular-Complex-DOM/dist/index.html#/active"
                    .len()))
            .to_string()
        );
        eprintln!(
            "[bench] frame_loc 200k getter reads: {:?} ({:.1} ns/read)",
            dt,
            dt.as_nanos() as f64 / 200_000.0
        );
    }

    struct NoopLayoutHost;
    impl crate::layout_host::LayoutStyleHost for NoopLayoutHost {
        fn scroll_pos(&self, _: i32, _: bool) -> (f64, f64) {
            (0.0, 0.0)
        }
        fn set_scroll_axis(&self, _: i32, _: bool, _: bool, _: f64) -> bool {
            false
        }
        fn has_layout_observers(&self) -> bool {
            false
        }
        fn invalidate_layout(&self, _: bool) {}
        fn invalidate_attr_layout(&self, _: i32, _: &str, _: Option<&str>, _: Option<&str>) {}
        fn csp_meta(&self, _: Option<&str>) -> bool {
            false
        }
        fn set_viewport(&self, _: f32, _: f32) {}
        fn set_media_env(&self, _: Vec<(String, String)>, _: bool) {}
        fn document_base_url(&self) -> String {
            "https://example.test/".to_string()
        }
        fn document_write(&self, _: Option<&str>) -> Vec<crate::layout_host::WritePlacement> {
            Vec::new()
        }
        fn computed_style_prop(&self, _: i32, _: &str) -> String {
            String::new()
        }
        fn computed_style_entries(&self, _: i32, _: &str) -> Option<Vec<(String, String)>> {
            None
        }
        fn io_style_props(&self, _: i32) -> Option<crate::layout_host::DomIoStyleProps> {
            None
        }
        fn dom_custom_prop_for(&self, _: i32, _: &str, _: &str) -> String {
            String::new()
        }
        fn dom_custom_props_all_for(&self, _: i32, _: &str) -> Vec<(String, String)> {
            Vec::new()
        }
        fn registered_prop_query(
            &self,
            _: Option<&str>,
        ) -> crate::layout_host::RegisteredPropReply {
            crate::layout_host::RegisteredPropReply::Entries(Vec::new())
        }
        fn css_zoom(&self, _: i32) -> f64 {
            1.0
        }
        fn anim_candidate_selectors(&self) -> Option<(String, String)> {
            None
        }
        fn add_css_transition(&self, _: i32, _: &str, _: &str, _: &str, _: f64, _: f64, _: &str) {}
        fn layout_rect(&self, _: i32, _: Option<(f32, f32, bool)>) -> Option<[f64; 4]> {
            None
        }
        fn local_geom(&self, _: i32, _: Option<(f32, f32, bool)>) -> Option<[f64; 10]> {
            None
        }
        fn iframe_host_geom(&self, _: i32, _: &str) -> Option<[f64; 15]> {
            None
        }
        fn client_offset_geom(&self, _: i32, _: &str) -> Option<[f64; 6]> {
            None
        }
        fn viewport_bars(&self, _: i32, _: &str) -> Option<[f64; 6]> {
            None
        }
        fn scroll_extent(&self, _: i32, _: &str) -> Option<[f64; 2]> {
            None
        }
        fn implicit_root_viewport(&self) -> Option<(f64, f64)> {
            Some((1280.0, 720.0))
        }
        fn fallback_box_geom(&self, _: i32, _: bool) -> crate::layout_host::DomFallbackBoxGeom {
            crate::layout_host::DomFallbackBoxGeom::default()
        }
        fn is_viewport_fixed(&self, _: i32) -> bool {
            false
        }
        fn is_scroll_container(&self, _: i32, _: &str) -> bool {
            false
        }
        fn scrollbar_hit(&self, _: i32, _: f32, _: f32, _: &str) -> Option<(u8, f64)> {
            None
        }
        fn text_elem_rects(&self, _: bool, _: i32, _: u32, _: u32) -> Option<Vec<[f64; 4]>> {
            None
        }
        fn paint_order(&self) -> Vec<i32> {
            Vec::new()
        }
        fn event_offset(&self, _: i32, _: f32, _: f32) -> Option<[f64; 2]> {
            None
        }
        fn observer_geom_stamp(&self) -> String {
            "0".to_string()
        }
        fn inner_text(&self, _: i32) -> Option<String> {
            None
        }
        fn inner_text_style(&self, _: i32) -> Option<crate::layout_host::DomInnerTextStyle> {
            None
        }
        fn font_validate(&self, _: u64, _: &str) -> bool {
            false
        }
        fn font_sync(&self, _: u32, _: Vec<crate::layout_host::DomSyncedFontFace>) {}
        fn font_css_rules(&self, _: u32, _: &str) -> Vec<crate::layout_host::DomFontCssRule> {
            Vec::new()
        }
    }

    fn boot_full_dom_vm() -> diting_runtime::Vm {
        use std::rc::Rc;
        let mut vm = diting_runtime::Vm::new();
        let dom = diting_dom::DomTree::new();
        let html = dom
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("html"), false);
        let head = dom
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("head"), false);
        let body = dom
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("body"), false);
        dom.append_child(dom.document(), html);
        dom.append_child(html, head);
        dom.append_child(html, body);
        let doc = crate::Document::new();
        doc.set_url("https://speedometer.test/index.html");
        crate::set_document_ref(&vm, doc);
        crate::set_dom_tree(&mut vm, Some(dom));
        crate::set_dom_core(&mut vm, Rc::new(crate::DomCore::new()));
        crate::set_layout_host(&mut vm, Rc::new(NoopLayoutHost));
        vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            crate::native::install(scope, g);
            crate::webidl::install_core_bootstrap(scope, g);
            crate::webidl::install_dom_core(scope, g);
            crate::webidl::install_html_core(scope, g);
            crate::webidl::install_streams_and_async(scope, g);
            crate::webidl::install_cssom_and_elements(scope, g);
            crate::webidl::install_fetch_and_forms_early(scope, g);
            crate::webidl::install_persona_and_timers(scope, g);
            crate::webidl::install_canvas_and_media_early(scope, g);
            crate::webidl::install_workers_iframes_storage(scope, g);
            crate::webidl::install_dom_html_apis(scope, g);
            crate::webidl::install_crypto_net_perf(scope, g);
            crate::webidl::apply_surface_stage(scope, g);
            crate::webidl::apply_interface_sweep_stage(scope, g);
            crate::webidl::install_cssom_svg_gaps(scope, g);
            crate::webidl::install_tail_and_security(scope, g);
            crate::webidl::apply_prototype_ladders_and_mixins(scope, g);
            crate::webidl::apply_final_chrome_shape(scope, g);
            crate::webidl::run_diting_init(scope, g, true);
        });
        vm
    }

    #[test]
    fn wave16a_e2e_iframe_create_ctor_reflect_and_on_handlers() {
        let mut vm = boot_full_dom_vm();
        let out = vm
            .eval_string(
                r#"
                (() => {
                    // === Target 2: iframe_doc_fast (known HTML, <template>, hyphenated Angular tags, extra plain, SVG, comment/text/frag) ===
                    const ifrA = document.createElement('iframe');
                    document.body.appendChild(ifrA);
                    const wA = ifrA.contentWindow;
                    const dA = ifrA.contentDocument;

                    // Cold + warm known HTML tags + template
                    for (let r = 0; r < 2; r++) {
                        const div = dA.createElement('div');
                        const sec = dA.createElement('section');
                        const inp = dA.createElement('input', null);
                        const tpl = dA.createElement('template');
                        if (!(div instanceof wA.HTMLDivElement) || div instanceof HTMLDivElement) {
                            throw new Error('div realm mismatch');
                        }
                        if (!(sec instanceof wA.HTMLElement) || sec instanceof HTMLElement) {
                            throw new Error('section realm mismatch');
                        }
                        if (!(inp instanceof wA.HTMLInputElement)) throw new Error('input realm mismatch');
                        if (!(tpl instanceof wA.HTMLTemplateElement)) throw new Error('template realm mismatch');
                        if (tpl.content.nodeType !== 11) throw new Error('template.content nodeType mismatch');
                        if (tpl.content.ownerDocument === dA) throw new Error('template.content must use inert template doc');
                        if (div.ownerDocument !== dA) throw new Error('div ownerDoc mismatch');

                        // Hyphenated Angular component tags (including > 32 bytes) with zero CE definitions
                        const app = dA.createElement('app-todo-item');
                        const longApp = dA.createElement('app-todo-list-item-complex-dom-wrapper-node');
                        const nsApp = dA.createElementNS('http://www.w3.org/1999/xhtml', 'app-complex-slot');
                        const ctr = dA.createElement('center');
                        for (const el of [app, longApp, nsApp, ctr]) {
                            if (!(el instanceof wA.HTMLElement) || el instanceof HTMLElement) {
                                throw new Error('plain/hyphenated realm mismatch: ' + el.tagName);
                            }
                            if (el.ownerDocument !== dA) throw new Error('ownerDoc mismatch: ' + el.tagName);
                        }
                        if (app.tagName !== 'APP-TODO-ITEM') throw new Error('app tagName=' + app.tagName);

                        // Comment / Text (empty & non-empty) / DocumentFragment / SVG
                        const c0 = dA.createComment('');
                        const c1 = dA.createComment('ng-if');
                        const t0 = dA.createTextNode('');
                        const t1 = dA.createTextNode('hello');
                        const f0 = dA.createDocumentFragment();
                        const s0 = dA.createElementNS('http://www.w3.org/2000/svg', 'path');
                        if (!(c0 instanceof wA.Comment) || c0.data !== '' || c1.data !== 'ng-if') throw new Error('comment mismatch');
                        if (!(t0 instanceof wA.Text) || t0.data !== '' || t1.data !== 'hello') throw new Error('text mismatch');
                        if (!(f0 instanceof wA.DocumentFragment) || f0.ownerDocument !== dA) throw new Error('frag mismatch');
                        if (!(s0 instanceof wA.SVGPathElement) || s0.ownerDocument !== dA) throw new Error('svg mismatch');
                    }

                    // === Target 3: WC cb_iframe_fn_construct (Event, CustomEvent, HTMLElement CE super() inside child_ctx) ===
                    const ifrWC = document.createElement('iframe');
                    document.body.appendChild(ifrWC);
                    const wWC = ifrWC.contentWindow;
                    const wcRes = wWC.eval(`(() => {
                        // Event & CustomEvent direct fast path + realm isolation + getter order + errors
                        const ev = new Event('change', { bubbles: true, cancelable: true, composed: false });
                        if (!(ev instanceof Event) || ev.type !== 'change' || !ev.bubbles || !ev.cancelable || ev.composed || ev.isTrusted !== false) {
                            throw new Error('Event mismatch');
                        }
                        if (Object.getOwnPropertyNames(ev).join(',') !== 'isTrusted') {
                            throw new Error('Event own props: ' + Object.getOwnPropertyNames(ev));
                        }
                        const ce = new CustomEvent('toggle-item', { bubbles: true, composed: true, detail: { id: 7 } });
                        if (!(ce instanceof CustomEvent) || !(ce instanceof Event) || ce.detail.id !== 7 || !ce.bubbles || !ce.composed) {
                            throw new Error('CustomEvent mismatch');
                        }
                        const order = [];
                        const ceOrd = new CustomEvent('ord', {
                            get detail() { order.push('detail'); return 99; },
                            get composed() { order.push('composed'); return true; },
                            get cancelable() { order.push('cancelable'); return false; },
                            get bubbles() { order.push('bubbles'); return true; },
                        });
                        if (order.join(',') !== 'bubbles,cancelable,composed,detail' || ceOrd.detail !== 99) {
                            throw new Error('CustomEvent dict order=' + order);
                        }
                        let threwBadInit = false;
                        try { new CustomEvent('x', 123); } catch (e) { threwBadInit = e instanceof TypeError; }
                        if (!threwBadInit) throw new Error('bad init did not throw TypeError');
                        let threwGetter = false;
                        try { new Event('x', { get bubbles() { throw new RangeError('boom'); } }); } catch (e) { threwGetter = e instanceof RangeError; }
                        if (!threwGetter) throw new Error('throwing getter lost');

                        // Custom element super() fast path inside child_ctx (both upgrade & direct new)
                        let ctorCount = 0;
                        class TodoItem extends HTMLElement {
                            constructor() {
                                super();
                                ctorCount++;
                                this.marker = 42;
                            }
                        }
                        customElements.define('todo-item', TodoItem);
                        const el1 = document.createElement('todo-item');
                        if (!(el1 instanceof TodoItem) || !(el1 instanceof HTMLElement) || el1.marker !== 42) {
                            throw new Error('CE upgrade via createElement failed');
                        }
                        const el2 = new TodoItem();
                        if (!(el2 instanceof TodoItem) || el2.marker !== 42 || el2.tagName !== 'TODO-ITEM') {
                            throw new Error('direct new TodoItem() failed');
                        }
                        if (ctorCount !== 2) throw new Error('ctorCount=' + ctorCount);
                        return 'wc-ok';
                    })()`);
                    if (wcRes !== 'wc-ok') throw new Error('wcRes=' + wcRes);
                    // Cross-realm check: CustomEvent from iframe is NOT instanceof top Event
                    const childEv = wWC.eval("new CustomEvent('x', { detail: 1 })");
                    if (childEv instanceof Event || !(childEv instanceof wWC.CustomEvent)) {
                        throw new Error('CustomEvent cross-realm instanceof broken');
                    }

                    // === Target 4: cb_reflect_set & cb_elem_reflect_set absent-attr no-op + MO parity ===
                    const btn = document.createElement('button');
                    const inp = document.createElement('input');
                    const box = document.createElement('div');
                    let moCount = 0;
                    const mo = new MutationObserver((recs) => { moCount += recs.length; });
                    mo.observe(btn, { attributes: true });
                    mo.observe(inp, { attributes: true });
                    mo.observe(box, { attributes: true });
                    // Absent boolean attributes -> setting false MUST be a complete no-op (zero MO records!)
                    btn.disabled = false;
                    inp.disabled = false;
                    inp.required = false;
                    inp.readOnly = false;
                    inp.defaultChecked = false;
                    box.hidden = false;
                    box.inert = false;
                    if (mo.takeRecords().length !== 0) throw new Error('absent reflect remove queued MO record!');
                    // Present -> true adds, false removes, second false is no-op
                    btn.disabled = true;
                    if (!btn.hasAttribute('disabled') || !btn.disabled) throw new Error('btn.disabled=true failed');
                    btn.disabled = false;
                    if (btn.hasAttribute('disabled') || btn.disabled) throw new Error('btn.disabled=false failed');
                    const recs1 = mo.takeRecords();
                    if (recs1.length !== 2) throw new Error('expected 2 MO records, got ' + recs1.length);
                    btn.disabled = false;
                    if (mo.takeRecords().length !== 0) throw new Error('second btn.disabled=false queued MO record!');
                    // Same-value string reflect MUST still queue MO record when MO is active!
                    box.title = 'hello';
                    box.title = 'hello';
                    if (mo.takeRecords().length !== 2) throw new Error('MO missed same-value title set');
                    mo.disconnect();
                    // Without MO, repeated same-value title & boolean true remain identical
                    box.title = 'hello';
                    btn.disabled = true;
                    btn.disabled = true;
                    if (box.title !== 'hello' || !btn.disabled) throw new Error('post-disconnect reflect mismatch');
                    let symThrew = false;
                    try { inp.maxLength = Symbol(); } catch (e) { symThrew = e instanceof TypeError; }
                    if (!symThrew) throw new Error('Symbol reflect did not throw TypeError');

                    // === Target 5: cb_on_set (zero-alloc ASCII, null no-op, inline shadowing, same-fn, webkit*) ===
                    const target = document.createElement('div');
                    target.onclick = null;
                    if (target.onclick !== null) throw new Error('fresh onclick=null read mismatch');
                    if (Object.prototype.hasOwnProperty.call(target, '__onHandlers')) {
                        throw new Error('fresh onclick=null should not allocate __onHandlers');
                    }
                    // Inline attribute shadowing when setting onclick = null
                    const inl = document.createElement('div');
                    inl.setAttribute('onclick', 'globalThis.__inlHit = 1');
                    inl.onclick = null;
                    if (inl.onclick !== null) throw new Error('inline onclick not shadowed by null');
                    // Ordering & same-fn & clear
                    const olog = [];
                    const fA = () => olog.push('A');
                    const f1 = () => olog.push('on1');
                    const f2 = () => olog.push('on2');
                    const fB = () => olog.push('B');
                    target.addEventListener('click', fA);
                    target.onclick = f1;
                    target.onclick = f1; // same fn no-op
                    target.addEventListener('click', fB);
                    target.onclick = f2; // replace in place
                    target.dispatchEvent(new Event('click'));
                    if (olog.join(',') !== 'A,on2,B') throw new Error('on* order=' + olog);
                    olog.length = 0;
                    target.onclick = null;
                    target.onclick = null; // redundant clear no-op
                    target.dispatchEvent(new Event('click'));
                    if (olog.join(',') !== 'A,B') throw new Error('on* after clear=' + olog);
                    // Legacy webkitAnimationEnd mapping
                    let wkHits = 0;
                    target.onwebkitanimationend = () => { wkHits++; };
                    target.dispatchEvent(new Event('webkitAnimationEnd'));
                    target.onwebkitanimationend = null;
                    target.dispatchEvent(new Event('webkitAnimationEnd'));
                    if (wkHits !== 1) throw new Error('webkitAnimationEnd hits=' + wkHits);

                    return 'ALL_OK';
                })()
                "#,
            )
            .unwrap();
        assert_eq!(out, "ALL_OK");
    }

    #[test]
    fn wave16a_microbenches_all_5_targets() {
        let mut vm = boot_full_dom_vm();
        vm.eval_string(
            r#"
            globalThis.__ifr = document.createElement('iframe');
            document.body.appendChild(globalThis.__ifr);
            globalThis.__w = globalThis.__ifr.contentWindow;
            globalThis.__d = globalThis.__ifr.contentDocument;
            globalThis.__w.eval(`
                class BenchItem extends HTMLElement { constructor() { super(); } }
                window.BenchItem = BenchItem;
                customElements.define('bench-item', BenchItem);
            `);
            globalThis.__ifrAng = document.createElement('iframe');
            document.body.appendChild(globalThis.__ifrAng);
            globalThis.__dAng = globalThis.__ifrAng.contentDocument;
            globalThis.__btn = document.createElement('button');
            globalThis.__box = document.createElement('div');
            globalThis.__onEl = document.createElement('div');
            globalThis.__onFn = () => {};
            "#,
        )
        .unwrap();

        // Target 2: iframe_doc_fast (Angular mix: div, span, app-todo-item, createComment(''), createTextNode(''))
        let t2 = Instant::now();
        vm.eval_string(
            r#"
            (() => {
                const d = globalThis.__dAng;
                let n = 0;
                for (let i = 0; i < 4000; i++) {
                    d.createElement('div');
                    d.createElement('span');
                    d.createElement('app-todo-item');
                    d.createComment('');
                    d.createTextNode('');
                    n += 5;
                }
                return String(n);
            })()
            "#,
        )
        .unwrap();
        let d2 = t2.elapsed();

        // Target 3a: WC cb_iframe_fn_construct `new CustomEvent(...)`
        let t3a = Instant::now();
        vm.eval_string(
            r#"
            globalThis.__w.eval(`(() => {
                for (let i = 0; i < 10000; i++) {
                    new CustomEvent('toggle-item', { bubbles: true, detail: i });
                }
                return 'ok';
            })()`)
            "#,
        )
        .unwrap();
        let d3a = t3a.elapsed();

        // Target 3b: WC cb_iframe_fn_construct direct `new BenchItem()` (`super()` -> HTMLElement)
        let t3b = Instant::now();
        vm.eval_string(
            r#"
            globalThis.__w.eval(`(() => {
                for (let i = 0; i < 5000; i++) {
                    new BenchItem();
                }
                return 'ok';
            })()`)
            "#,
        )
        .unwrap();
        let d3b = t3b.elapsed();

        // Target 3c: WC CE upgrade `document.createElement('bench-item')` (`super()` -> ST_UPGRADE_TARGET)
        let t3c = Instant::now();
        vm.eval_string(
            r#"
            globalThis.__w.eval(`(() => {
                for (let i = 0; i < 5000; i++) {
                    document.createElement('bench-item');
                }
                return 'ok';
            })()`)
            "#,
        )
        .unwrap();
        let d3c = t3c.elapsed();

        // Target 4: cb_reflect_set + cb_elem_reflect_set (absent boolean false)
        let t4 = Instant::now();
        vm.eval_string(
            r#"
            (() => {
                const btn = globalThis.__btn;
                const box = globalThis.__box;
                for (let i = 0; i < 50000; i++) {
                    btn.disabled = false;
                    box.hidden = false;
                }
                return 'ok';
            })()
            "#,
        )
        .unwrap();
        let d4 = t4.elapsed();

        // Target 5: cb_on_set (set + same-fn + clear + redundant clear)
        let t5 = Instant::now();
        vm.eval_string(
            r#"
            (() => {
                const el = globalThis.__onEl;
                const fn = globalThis.__onFn;
                for (let i = 0; i < 25000; i++) {
                    el.onclick = fn;
                    el.onclick = fn;
                    el.onclick = null;
                    el.onclick = null;
                }
                return 'ok';
            })()
            "#,
        )
        .unwrap();
        let d5 = t5.elapsed();

        eprintln!(
            "[bench] T2 iframe_doc_fast (20k creates: div/span/app-todo-item/comment/text): {:?} ({:.1} ns/op)",
            d2,
            d2.as_nanos() as f64 / 20_000.0
        );
        eprintln!(
            "[bench] T3a WC new CustomEvent (10k): {:?} ({:.1} ns/op)",
            d3a,
            d3a.as_nanos() as f64 / 10_000.0
        );
        eprintln!(
            "[bench] T3b WC direct new BenchItem() super() (5k): {:?} ({:.1} ns/op)",
            d3b,
            d3b.as_nanos() as f64 / 5_000.0
        );
        eprintln!(
            "[bench] T3c WC createElement('bench-item') upgrade super() (5k): {:?} ({:.1} ns/op)",
            d3c,
            d3c.as_nanos() as f64 / 5_000.0
        );
        eprintln!(
            "[bench] T4 reflect_set absent-false (100k: 50k btn.disabled=false + 50k box.hidden=false): {:?} ({:.1} ns/op)",
            d4,
            d4.as_nanos() as f64 / 100_000.0
        );
        eprintln!(
            "[bench] T5 cb_on_set (100k: set/same/clear/noop): {:?} ({:.1} ns/op)",
            d5,
            d5.as_nanos() as f64 / 100_000.0
        );
    }
}
