//! Compile-time zero-loop 512-byte perfect hash for `KNOWN_HTML_TAGS` (`1..=111`)
//! and realm-cached tagName / nodeName V8 string lookup helpers.

use std::cell::RefCell;

use v8::Local;

use super::table::{DomWrapperTable, with_fast_dom_tree, with_fast_realm, with_wrappers_ref_mut};
use super::{KNOWN_HTML_TAGS, html_tag_pair, istr};

const PHF_MULT: u64 = 0x6685_518f_08ff_8d3f;

#[inline(always)]
const fn phf_slot(b: &[u8]) -> usize {
    let n = b.len();
    let mut v =
        (n as u64) | ((b[0] as u64) << 8) | ((b[n - 1] as u64) << 16) | ((b[n >> 1] as u64) << 24);
    if n >= 4 {
        v |= ((b[1] as u64) << 32) | ((b[n - 2] as u64) << 40) | ((b[2] as u64) << 48);
    }
    if n >= 6 {
        v ^= (b[3] as u64) << 20;
    }
    (v.wrapping_mul(PHF_MULT) >> 55) as usize
}

const TAG_PHF: [u8; 512] = {
    let mut table = [0u8; 512];
    let mut i = 0usize;
    while i < KNOWN_HTML_TAGS.len() {
        let b = KNOWN_HTML_TAGS[i].0.as_bytes();
        assert!(!b.is_empty() && b.len() <= 10);
        let slot = phf_slot(b);
        assert!(table[slot] == 0, "KNOWN_HTML_TAGS perfect hash collision");
        table[slot] = (i + 1) as u8;
        i += 1;
    }
    table
};

/// Map an exact lowercase ASCII HTML element local name (no prefix) to its
/// 1-based `KNOWN_HTML_TAG_ID` (`0` if unknown / uppercase / prefixed).
#[inline(always)]
pub(super) fn lookup(lower: &str) -> u8 {
    let b = lower.as_bytes();
    let n = b.len();
    if n == 0 || n > 10 {
        return 0;
    }
    let id = TAG_PHF[phf_slot(b)];
    if id != 0 && KNOWN_HTML_TAGS[(id - 1) as usize].0.as_bytes() == b {
        id
    } else {
        0
    }
}

#[inline]
fn get_or_init_tag_str<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    tbl: &RefCell<DomWrapperTable>,
    idx: usize,
    raw: &str,
    upper: bool,
) -> Local<'s, v8::String> {
    let hit = {
        let t = tbl.borrow();
        let vec = if upper {
            &t.upper_tag_strings
        } else {
            &t.lower_tag_strings
        };
        vec.get(idx)
            .and_then(|o| o.as_ref())
            .map(|g| Local::new(scope, g))
    };
    if let Some(s) = hit {
        return s;
    }
    let s = istr(scope, raw.as_bytes());
    let mut t = tbl.borrow_mut();
    let vec = if upper {
        &mut t.upper_tag_strings
    } else {
        &mut t.lower_tag_strings
    };
    if vec.len() <= idx {
        vec.resize_with(KNOWN_HTML_TAGS.len(), || None);
    }
    vec[idx] = Some(v8::Global::new(scope, s));
    s
}

#[inline]
pub(crate) fn cached_html_tag_str<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    tag_id: u8,
    upper: bool,
) -> Option<Local<'s, v8::String>> {
    let (lower_s, upper_s) = html_tag_pair(tag_id)?;
    let raw = if upper { upper_s } else { lower_s };
    let idx = (tag_id - 1) as usize;
    let cached = with_wrappers_ref_mut(scope, |scope, tbl| {
        get_or_init_tag_str(scope, tbl, idx, raw, upper)
    });
    Some(cached.unwrap_or_else(|| istr(scope, raw.as_bytes())))
}

/// Merged single-hop fast path for `Element.prototype.tagName` / `nodeName` on
/// known HTML tags: hits in ONE `DomWrapperTable` borrow on both main documents
/// (`foreign_doc_state == 0`) AND HTML-only iframe realms (`foreign_doc_state == 1`
/// with no XML documents present).
#[inline]
pub(crate) fn cached_html_tag_str_if_main<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    tag_id: u8,
) -> Option<Local<'s, v8::String>> {
    let (lower_s, upper_s) = html_tag_pair(tag_id)?;
    let idx = (tag_id - 1) as usize;
    let res = with_wrappers_ref_mut(scope, |scope, tbl| {
        let t = tbl.borrow();
        let (upper, check_xml) = if t.foreign_doc_state == 0 && t.main_doc_is_html >= 0 {
            (t.main_doc_is_html != 0, false)
        } else if !t.has_non_html_doc {
            if t.main_doc_is_html == 1 {
                (true, true)
            } else if t.main_doc_is_html < 0 {
                return Err(1u8);
            } else {
                return Err(0u8);
            }
        } else {
            return Err(0u8);
        };
        if check_xml && super::any_detached_xml_on_thread() {
            return Err(2u8);
        }
        let vec = if upper {
            &t.upper_tag_strings
        } else {
            &t.lower_tag_strings
        };
        if let Some(Some(g)) = vec.get(idx) {
            return Ok(Local::new(scope, g));
        }
        drop(t);
        let raw = if upper { upper_s } else { lower_s };
        Ok(get_or_init_tag_str(scope, tbl, idx, raw, upper))
    })?;
    match res {
        Ok(s) => Some(s),
        Err(0) => None,
        Err(code) => cached_html_tag_str_if_main_slow(scope, idx, upper_s, code),
    }
}

#[inline(never)]
fn cached_html_tag_str_if_main_slow<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    idx: usize,
    upper_s: &str,
    code: u8,
) -> Option<Local<'s, v8::String>> {
    if super::any_detached_xml_on_thread()
        && with_fast_dom_tree(scope, |h| super::tree_has_detached_xml(h.0.tree_id()))
            .unwrap_or(true)
    {
        return None;
    }
    if code == 1 {
        if with_fast_realm(scope, |st| st.layout_host.borrow().is_some()) != Some(true) {
            return None;
        }
        let g = scope.get_current_context().global(scope);
        let top_g = crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, g)
            .unwrap_or(g);
        if !crate::webidl::dom::domcore_node::main_doc_is_html_fast(scope, top_g) {
            return None;
        }
    }
    with_wrappers_ref_mut(scope, |scope, tbl| {
        get_or_init_tag_str(scope, tbl, idx, upper_s, true)
    })
}

const NODE_NAME_SLOT_BYTES: [&[u8]; 5] = [
    b"#text",
    b"#comment",
    b"#document",
    b"#document-fragment",
    b"#cdata-section",
];

#[inline]
pub(crate) fn cached_node_name_str<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    slot: usize,
) -> Local<'s, v8::String> {
    let bytes = NODE_NAME_SLOT_BYTES[slot];
    if let Some(s) = with_wrappers_ref_mut(scope, |scope, tbl| {
        if let Some(g) = tbl.borrow().node_name_strings[slot].as_ref() {
            return Local::new(scope, g);
        }
        let s = super::istr(scope, bytes);
        tbl.borrow_mut().node_name_strings[slot] = Some(v8::Global::new(scope, s));
        s
    }) {
        return s;
    }
    super::istr(scope, bytes)
}
