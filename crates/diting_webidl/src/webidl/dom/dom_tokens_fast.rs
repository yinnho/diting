//! Native 11-internal-field `DOMTokenList` (`ObjectTemplate` + `IndexedPropertyHandler`,
//! ZERO JS `Proxy`, ZERO `NamedPropertyHandler`) and V8 158 Fast APIs:
//! - `DOMTokenList.prototype.add(token)` (`FAST_DTL_ADD`, `Type::Void`)
//! - `DOMTokenList.prototype.remove(token)` (`FAST_DTL_REMOVE`, `Type::Void`)
//! - `DOMTokenList.prototype.length` getter (`FAST_DTL_LENGTH_GET`, `Type::Uint32` — pure-native!)
//!
//! Layout (`DTL_PACKED_FIELD_COUNT = 11`, globally disjoint from counts
//! 1, 2, 3=DOM, 4=DOMException, 5=Rect/Point/Quad, 6=Canvas2D, 7=NodeList,
//! 8=HTMLCollection, 9=CSSStyleDeclaration, 10=TreeWalker, 18=DOMMatrix):
//! - field 0: `v8::Value` owning `Element` (`el`)
//! - field 1: aligned-pointer (`DOM_PTR_TAG`) packing:
//!   - bit `0`: `0` (2-byte aligned)
//!   - bits `1..=31`: `owner_nid` (`u32`) when `is_class_attr && has_fast_nid`,
//!     or `ArenaHandle::raw()` (`u32`) when `!is_class_attr`
//!   - bit `32`: `DTL_IS_CLASS_BIT` (`1` = `attr == "class"` & `supported == None`,
//!     ZERO `NativeArena` allocation/lookup!)
//!   - bit `33`: `DTL_HAS_FAST_NID_BIT` (`1` = owner is a live native `DOM_BRAND_ELEMENT`
//!     with `nid >= 0`)
//!   - bits `45..=47`: `DTL_PACKED_MAGIC` (`0b011`)
//! - field 2: aligned-pointer (`DOM_PTR_TAG`) packing `(owner_nid as u32 as usize) << 1`
//!   when `!is_class_attr && has_fast_nid` (0 otherwise)
//! - fields 3..=10: unused (keeps count `11` globally disjoint)

use std::borrow::Cow;
use std::ffi::c_void;

use v8::{Local, MapFnTo};

use super::super::domcore_elem_attr::{
    any_surrogate_attr_ever, clear_raw_attr_surrogate, elem_doc_realm_id_fast,
    finish_class_name_write,
};
use super::super::domcore_elem_fast_api::{copy_one_byte_off_heap, fast_attr_realm_state};
use super::{DomTokenListState, for_each_unique_token, is_html_space, validate_token, with_dtl};
use crate::arena::ArenaHandle;
use crate::dom_core::mutate::{with_dom_core_tree_host_fast, with_dom_tree_fast};
use crate::dom_wrapper::{
    DOM_BRAND_ELEMENT, DOM_PTR_TAG, dom_node_nid_and_brand, dom_node_nid_and_brand_fast,
    with_fast_dom_core_tree, with_fast_dom_tree, with_fast_dom_tree_iso,
};
use crate::layout_host::DomAttrWrite;
use crate::realm_state::ensure_realm_from_scope;
use crate::webidl::core::convert::illegal_invocation;
use crate::webidl::core::dispatch::unwrap_platform_proxy;
use crate::webidl::core::v8_util::{as_obj, istr, priv_get, priv_set, prop_obj};
use crate::webidl::fetch::blob_form::{call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::{
    RawCb, SyncCFunction, SyncCFunctionInfo, push_fast_cfunc_refs,
};

pub(crate) const DTL_PACKED_FIELD_COUNT: usize = 11;
const DTL_PACKED_MAGIC: usize = 0b011;
const DTL_IS_CLASS_BIT: usize = 1 << 32;
const DTL_HAS_FAST_NID_BIT: usize = 1 << 33;
const PRIV_DTL_ALLOC_FN: &[u8] = b"diting#g:dtlAllocFn";

#[cfg(test)]
pub(crate) static DTL_FAST_HIT_COUNTS: [std::sync::atomic::AtomicUsize; 3] = [
    std::sync::atomic::AtomicUsize::new(0),
    std::sync::atomic::AtomicUsize::new(0),
    std::sync::atomic::AtomicUsize::new(0),
];

#[inline(always)]
fn bump_dtl_fast_hit(idx: usize) {
    #[cfg(test)]
    DTL_FAST_HIT_COUNTS[idx].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    #[cfg(not(test))]
    let _ = idx;
}

/// Unpacked metadata read directly from a native 11-field `DOMTokenList`.
#[derive(Clone, Copy)]
pub(crate) struct DtlFastMeta {
    pub(crate) is_class_attr: bool,
    pub(crate) handle: Option<ArenaHandle>,
    pub(crate) owner_nid: Option<i32>,
}

#[inline(always)]
fn pack_dtl_class_aligned(owner_nid: Option<i32>) -> usize {
    let (has_nid, nid_bits) = match owner_nid {
        Some(n) if n >= 0 => (DTL_HAS_FAST_NID_BIT, ((n as u32) as usize) << 1),
        _ => (0, 0),
    };
    (DTL_PACKED_MAGIC << 45) | DTL_IS_CLASS_BIT | has_nid | nid_bits
}

#[inline(always)]
fn pack_dtl_arena_aligned(handle: ArenaHandle, has_fast_nid: bool) -> usize {
    let has_bit = if has_fast_nid {
        DTL_HAS_FAST_NID_BIT
    } else {
        0
    };
    (DTL_PACKED_MAGIC << 45) | has_bit | (((handle.raw() as u32) as usize) << 1)
}

#[inline(always)]
pub(crate) fn read_dtl_meta_fast(obj: Local<'_, v8::Object>) -> Option<DtlFastMeta> {
    // fast-path: proxies / non-native objects fall back to slow unwrap / Illegal invocation.
    if obj.is_proxy() || obj.internal_field_count() != DTL_PACKED_FIELD_COUNT {
        return None;
    }
    // SAFETY: `DTL_PACKED_FIELD_COUNT` (11) is globally exclusive to native
    // `DOMTokenList` instances stamped with `DOM_PTR_TAG` in slots 1..=2.
    let packed = unsafe { obj.get_aligned_pointer_from_internal_field(1, DOM_PTR_TAG) as usize };
    if (packed >> 45) != DTL_PACKED_MAGIC {
        return None;
    }
    let is_class_attr = (packed & DTL_IS_CLASS_BIT) != 0;
    let has_fast_nid = (packed & DTL_HAS_FAST_NID_BIT) != 0;
    if is_class_attr {
        let owner_nid = has_fast_nid.then_some(((packed as u32) >> 1) as i32);
        Some(DtlFastMeta {
            is_class_attr: true,
            handle: None,
            owner_nid,
        })
    } else {
        let raw_h = ((packed as u32) >> 1) as i32;
        let handle = ArenaHandle::from_raw(raw_h)?;
        let owner_nid = if has_fast_nid {
            // SAFETY: slot 2 holds `(owner_nid as u32 as usize) << 1` under `DOM_PTR_TAG`.
            let p2 =
                unsafe { obj.get_aligned_pointer_from_internal_field(2, DOM_PTR_TAG) as usize };
            Some(((p2 as u32) >> 1) as i32)
        } else {
            None
        };
        Some(DtlFastMeta {
            is_class_attr: false,
            handle: Some(handle),
            owner_nid,
        })
    }
}

#[inline(always)]
pub(crate) fn read_dtl_owner_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    raw: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if raw.is_proxy() || raw.internal_field_count() != DTL_PACKED_FIELD_COUNT {
        return None;
    }
    let data = raw.get_internal_field(scope, 0)?;
    let val = Local::<v8::Value>::try_from(data).ok()?;
    Local::<v8::Object>::try_from(val).ok()
}

/// Resolve `DOMTokenList` metadata + unwrapped native target object.
/// Zero user JS, zero JS Proxy traps (only unwraps platform/membrane proxies).
#[inline]
pub(crate) fn resolve_dtl_meta_and_raw<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
) -> Option<(DtlFastMeta, Local<'s, v8::Object>)> {
    if let Some(meta) = read_dtl_meta_fast(this) {
        return Some((meta, Local::new(scope, this)));
    }
    if this.is_proxy()
        && let Some(raw) = unwrap_platform_proxy(scope, this)
        && let Some(meta) = read_dtl_meta_fast(raw)
    {
        return Some((meta, raw));
    }
    None
}

#[inline]
fn resolve_owner_nid(
    scope: &mut v8::PinScope<'_, '_>,
    el_val: Local<'_, v8::Value>,
) -> Option<i32> {
    let el_obj = Local::<v8::Object>::try_from(el_val).ok()?;
    // fast-path: falls back to `dom_node_nid_and_brand` which unwraps platform proxies (<form>).
    dom_node_nid_and_brand_fast(el_obj)
        .or_else(|| dom_node_nid_and_brand(scope, el_obj))
        .filter(|&(nid, brand)| nid >= 0 && (brand & DOM_BRAND_ELEMENT) != 0)
        .map(|(nid, _)| nid)
}

/// Stamp internal fields `[0..=2]` of a freshly allocated 11-field `DOMTokenList`.
/// For `attr == "class"` with `supported == None`, performs ZERO `NativeArena`
/// allocation and ZERO heap string allocation.
pub(super) fn stamp_dtl_fields(
    scope: &mut v8::PinScope<'_, '_>,
    inst: Local<'_, v8::Object>,
    el_val: Local<'_, v8::Value>,
    attr: &str,
    supported: Option<Vec<String>>,
) -> bool {
    let owner_nid = resolve_owner_nid(scope, el_val);
    inst.set_internal_field(0, el_val.into());
    if attr == "class" && supported.is_none() {
        let p1 = pack_dtl_class_aligned(owner_nid);
        inst.set_aligned_pointer_in_internal_field(1, p1 as *const c_void, DOM_PTR_TAG);
        inst.set_aligned_pointer_in_internal_field(2, std::ptr::null::<c_void>(), DOM_PTR_TAG);
        return true;
    }
    let Some(realm) = ensure_realm_from_scope(scope) else {
        return false;
    };
    let h = realm.dom_token_lists.borrow_mut().alloc(
        scope,
        inst,
        DomTokenListState {
            attr: attr.to_owned(),
            supported,
        },
    );
    let p1 = pack_dtl_arena_aligned(h, owner_nid.is_some());
    let p2 = owner_nid.map_or(0usize, |n| ((n as u32) as usize) << 1);
    inst.set_aligned_pointer_in_internal_field(1, p1 as *const c_void, DOM_PTR_TAG);
    inst.set_aligned_pointer_in_internal_field(2, p2 as *const c_void, DOM_PTR_TAG);
    true
}

// ============================================================================
// Pure-Rust DOM attribute token helpers (zero Vec<String> on hot path)
// ============================================================================

#[inline]
pub(crate) fn with_dom_raw_attr<R>(
    dom: &diting_dom::DomTree,
    nid: i32,
    attr: &str,
    f: impl FnOnce(Option<&str>) -> R,
) -> R {
    let rv = dom.read_view();
    let raw = rv
        .get(diting_dom::NodeId::new(nid as u32))
        .and_then(|n| match &n.data {
            diting_dom::NodeData::Element { attrs, .. } => attrs
                .iter()
                .find(|a| a.name.ns.is_empty() && &*a.name.local == attr)
                .map(|a| a.value.as_str()),
            _ => None,
        });
    f(raw)
}

#[inline]
pub(crate) fn raw_attr_contains_token(raw: &str, tok: &str) -> bool {
    let bytes = raw.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && is_html_space(bytes[i]) {
            i += 1;
        }
        let start = i;
        while i < bytes.len() && !is_html_space(bytes[i]) {
            i += 1;
        }
        if start < i && &raw[start..i] == tok {
            return true;
        }
    }
    false
}

#[inline]
pub(crate) fn dtl_raw_attr_contains(
    dom: &diting_dom::DomTree,
    nid: i32,
    attr: &str,
    tok: &str,
) -> bool {
    with_dom_raw_attr(dom, nid, attr, |raw_opt| {
        raw_opt.is_some_and(|raw| raw_attr_contains_token(raw, tok))
    })
}

#[inline]
pub(crate) fn dtl_count_in_dom(dom: &diting_dom::DomTree, nid: i32, attr: &str) -> u32 {
    with_dom_raw_attr(dom, nid, attr, |raw_opt| {
        let Some(raw) = raw_opt else {
            return 0;
        };
        let mut n = 0u32;
        for_each_unique_token(raw, |_| {
            n += 1;
            true
        });
        n
    })
}

#[inline]
pub(super) fn dtl_token_at_in_dom(
    dom: &diting_dom::DomTree,
    nid: i32,
    attr: &str,
    target: usize,
) -> Option<String> {
    with_dom_raw_attr(dom, nid, attr, |raw_opt| {
        let raw = raw_opt?;
        let mut idx = 0usize;
        let mut found = None;
        for_each_unique_token(raw, |t| {
            if idx == target {
                found = Some(t.to_owned());
                return false;
            }
            idx += 1;
            true
        });
        found
    })
}

/// Stack-backed token-list serializer: zero heap allocation for serialized
/// token lists up to 512 bytes (99.9%+ of real DOM `class` attributes).
pub(super) struct DtlBuf<'a> {
    stack: &'a mut [u8; 512],
    len: usize,
    heap: &'a mut String,
    on_heap: bool,
}

impl<'a> DtlBuf<'a> {
    #[inline]
    pub(super) fn new(stack: &'a mut [u8; 512], heap: &'a mut String) -> Self {
        Self {
            stack,
            len: 0,
            heap,
            on_heap: false,
        }
    }

    #[inline]
    pub(super) fn push_token(&mut self, tok: &str) {
        let tb = tok.as_bytes();
        if !self.on_heap {
            let need = self.len + usize::from(self.len > 0) + tb.len();
            if need <= self.stack.len() {
                if self.len > 0 {
                    self.stack[self.len] = b' ';
                    self.len += 1;
                }
                self.stack[self.len..self.len + tb.len()].copy_from_slice(tb);
                self.len += tb.len();
                return;
            }
            self.heap.clear();
            self.heap.reserve(need + 32);
            // SAFETY: only valid UTF-8 token slices and ASCII space were written.
            self.heap
                .push_str(unsafe { std::str::from_utf8_unchecked(&self.stack[..self.len]) });
            self.on_heap = true;
        }
        if !self.heap.is_empty() {
            self.heap.push(' ');
        }
        self.heap.push_str(tok);
    }

    #[inline]
    pub(super) fn as_str(&self) -> &str {
        if self.on_heap {
            self.heap.as_str()
        } else {
            // SAFETY: only valid UTF-8 token slices and ASCII space were written.
            unsafe { std::str::from_utf8_unchecked(&self.stack[..self.len]) }
        }
    }
}

#[inline]
fn decode_one_byte_cow(stable: &[u8]) -> Cow<'_, str> {
    if stable.is_ascii() {
        // SAFETY: ASCII is valid UTF-8.
        return Cow::Borrowed(unsafe { std::str::from_utf8_unchecked(stable) });
    }
    let mut s = String::with_capacity(stable.len() + 16);
    for &b in stable {
        s.push(b as char);
    }
    Cow::Owned(s)
}

#[inline]
fn throw_type_pure(scope: &mut v8::PinScope<'_, '_>, msg: &str) {
    let m = v8_str(scope, msg);
    let err = v8::Exception::type_error(scope, m);
    scope.throw_exception(err);
}

/// Write a serialized `"class"` string directly into `DomCore` for a known
/// native `owner_nid`, running creation-realm / reaction hooks only when needed.
#[inline]
pub(super) fn dtl_write_class_nid(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    nid: i32,
    val: &str,
) -> bool {
    if any_surrogate_attr_ever() && crate::dom_wrapper::has_surrogate_attrs(scope) {
        clear_raw_attr_surrogate(scope, el, "class");
    }
    if crate::webidl::anim::anim_transition::may_need_mutation_trans_snap_scope(scope, nid) {
        let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
        crate::webidl::anim::anim_transition::ensure_before_change_snapshot_for_mutation(
            scope, global, el,
        );
    }
    let check_realm = crate::dom_wrapper::has_creation_realms(scope);
    let existed = check_realm
        && with_dom_tree_fast(scope, |h| h.has_attribute(nid, "class")).unwrap_or(false);
    let Some(w) = with_dom_core_tree_host_fast(scope, |c, dom, h| {
        c.set_attribute(dom, h, nid, "class", val, "")
    }) else {
        return false;
    };
    if check_realm && !existed {
        let rid = elem_doc_realm_id_fast(scope, el, nid);
        crate::dom_wrapper::record_attr_creation_realm(scope, nid, "", "class", rid);
    }
    if w.has_reactions() || w.conn || w.sh {
        finish_class_name_write(scope, el, &w);
    }
    true
}

/// Zero-`Vec<String>` `classList.toggle(tok, force)` returning `Some(bool)`
/// after directly updating `DomCore`.
#[inline]
pub(super) fn dtl_class_toggle_nid(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    nid: i32,
    tok: &str,
    force: Option<bool>,
) -> Option<bool> {
    let mut stack = [0u8; 512];
    let mut heap = String::new();
    enum Outcome {
        Unchanged(bool),
        Stack(usize, bool),
        Heap(bool),
    }
    let outcome = with_dom_tree_fast(scope, |d| {
        with_dom_raw_attr(d.0, nid, "class", |raw_opt| {
            let has = raw_opt.is_some_and(|raw| raw_attr_contains_token(raw, tok));
            if has {
                if force == Some(true) {
                    return Outcome::Unchanged(true);
                }
                let mut buf = DtlBuf::new(&mut stack, &mut heap);
                if let Some(raw) = raw_opt {
                    for_each_unique_token(raw, |t| {
                        if t != tok {
                            buf.push_token(t);
                        }
                        true
                    });
                }
                if buf.on_heap {
                    Outcome::Heap(false)
                } else {
                    Outcome::Stack(buf.len, false)
                }
            } else {
                if force == Some(false) {
                    return Outcome::Unchanged(false);
                }
                let mut buf = DtlBuf::new(&mut stack, &mut heap);
                if let Some(raw) = raw_opt {
                    for_each_unique_token(raw, |t| {
                        buf.push_token(t);
                        true
                    });
                }
                buf.push_token(tok);
                if buf.on_heap {
                    Outcome::Heap(true)
                } else {
                    Outcome::Stack(buf.len, true)
                }
            }
        })
    })?;
    match outcome {
        Outcome::Unchanged(res) => Some(res),
        Outcome::Stack(len, res) => {
            // SAFETY: `DtlBuf` only writes valid UTF-8 token slices and ASCII spaces.
            let val = unsafe { std::str::from_utf8_unchecked(&stack[..len]) };
            dtl_write_class_nid(scope, el, nid, val).then_some(res)
        }
        Outcome::Heap(res) => dtl_write_class_nid(scope, el, nid, &heap).then_some(res),
    }
}

// ============================================================================
// IndexedPropertyHandler & cached snapshot-safe ObjectTemplate allocator
// ============================================================================

#[inline]
fn with_dtl_holder_realm<R>(
    scope: &mut v8::PinScope<'_, '_>,
    holder: Local<'_, v8::Object>,
    f: impl FnOnce(&mut v8::PinScope<'_, '_>) -> R,
) -> R {
    let cur_ctx = scope.get_current_context();
    if let Some(owner_ctx) = holder.get_creation_context(scope)
        && owner_ctx != cur_ctx
    {
        let cscope = &mut v8::ContextScope::new(scope, owner_ctx);
        return f(cscope);
    }
    f(scope)
}

#[inline]
fn with_dtl_idx<R>(
    scope: &mut v8::PinScope<'_, '_>,
    holder: Local<'_, v8::Object>,
    default: R,
    f: impl FnOnce(&mut v8::PinScope<'_, '_>, DtlFastMeta, Local<'_, v8::Object>, &str) -> R,
) -> R {
    with_dtl_holder_realm(scope, holder, |rscope| {
        let Some((meta, raw)) = resolve_dtl_meta_and_raw(rscope, holder) else {
            return default;
        };
        let Some(el) = read_dtl_owner_fast(rscope, raw) else {
            return default;
        };
        if meta.is_class_attr {
            return f(rscope, meta, el, "class");
        }
        let Some(h) = meta.handle else {
            return default;
        };
        let Some(attr) = with_dtl(rscope, h, |s| s.attr.clone()) else {
            return default;
        };
        f(rscope, meta, el, &attr)
    })
}

fn dtl_native_alloc_cb(
    _scope: &mut v8::PinScope<'_, '_>,
    _args: v8::FunctionCallbackArguments<'_>,
    _rv: v8::ReturnValue<'_, v8::Value>,
) {
}

fn dtl_idx_getter(
    scope: &mut v8::PinScope<'_, '_>,
    index: u32,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Value>,
) -> v8::Intercepted {
    diting_runtime::op_reg::guard_v8_boundary(v8::Intercepted::kNo, || {
        with_dtl_idx(
            scope,
            args.holder(),
            v8::Intercepted::kNo,
            |rscope, meta, el, attr| {
                let tok = if let Some(nid) = meta.owner_nid {
                    with_dom_tree_fast(rscope, |d| {
                        dtl_token_at_in_dom(d.0, nid, attr, index as usize)
                    })
                    .flatten()
                } else {
                    super::dtl_token_at_slow(rscope, el, attr, index as usize)
                };
                if let Some(tok) = tok {
                    rv.set(v8_str(rscope, &tok).into());
                    return v8::Intercepted::kYes;
                }
                v8::Intercepted::kNo
            },
        )
    })
}

fn dtl_idx_query(
    scope: &mut v8::PinScope<'_, '_>,
    index: u32,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Integer>,
) -> v8::Intercepted {
    diting_runtime::op_reg::guard_v8_boundary(v8::Intercepted::kNo, || {
        with_dtl_idx(
            scope,
            args.holder(),
            v8::Intercepted::kNo,
            |rscope, meta, el, attr| {
                let len = if let Some(nid) = meta.owner_nid {
                    with_dom_tree_fast(rscope, |d| dtl_count_in_dom(d.0, nid, attr)).unwrap_or(0)
                } else {
                    super::dtl_token_count_slow(rscope, el, attr)
                };
                if index < len {
                    // PropertyAttribute::READ_ONLY (1): writable=false, enumerable=true, configurable=true.
                    rv.set_int32(1);
                    return v8::Intercepted::kYes;
                }
                v8::Intercepted::kNo
            },
        )
    })
}

fn dtl_idx_descriptor(
    scope: &mut v8::PinScope<'_, '_>,
    index: u32,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Value>,
) -> v8::Intercepted {
    diting_runtime::op_reg::guard_v8_boundary(v8::Intercepted::kNo, || {
        with_dtl_idx(
            scope,
            args.holder(),
            v8::Intercepted::kNo,
            |rscope, meta, el, attr| {
                let tok = if let Some(nid) = meta.owner_nid {
                    with_dom_tree_fast(rscope, |d| {
                        dtl_token_at_in_dom(d.0, nid, attr, index as usize)
                    })
                    .flatten()
                } else {
                    super::dtl_token_at_slow(rscope, el, attr, index as usize)
                };
                if let Some(tok) = tok {
                    let d = v8::Object::new(rscope);
                    let val: Local<v8::Value> = v8_str(rscope, &tok).into();
                    let f = v8::Boolean::new(rscope, false);
                    let t = v8::Boolean::new(rscope, true);
                    set_prop(rscope, d, "value", val);
                    set_prop(rscope, d, "writable", f.into());
                    set_prop(rscope, d, "enumerable", t.into());
                    set_prop(rscope, d, "configurable", t.into());
                    rv.set(d.into());
                    return v8::Intercepted::kYes;
                }
                v8::Intercepted::kNo
            },
        )
    })
}

fn dtl_idx_enumerator(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Array>,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        with_dtl_idx(scope, args.holder(), (), |rscope, meta, el, attr| {
            let len = if let Some(nid) = meta.owner_nid {
                with_dom_tree_fast(rscope, |d| dtl_count_in_dom(d.0, nid, attr)).unwrap_or(0)
            } else {
                super::dtl_token_count_slow(rscope, el, attr)
            };
            let out = v8::Array::new(rscope, len as i32);
            for i in 0..len {
                let iv = v8::Integer::new_from_unsigned(rscope, i);
                out.set_index(rscope, i, iv.into());
            }
            rv.set(out);
        });
    });
}

/// Snapshot-safe per-realm allocator for native 11-field `DOMTokenList` objects.
/// Installs ONLY an `IndexedPropertyHandler` (ZERO `NamedPropertyHandler`, ZERO
/// JS `Proxy`) so V8 158 keeps `CanInlinePropertyAccess == true` and lowers
/// `el.classList.{add,remove,contains,length}` directly to `FastApiCall`.
pub(super) fn get_or_build_dtl_alloc_fn<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Function>> {
    #[cfg(test)]
    super::super::domcore_elem_fast_api::register_dtl_hit_counts(&DTL_FAST_HIT_COUNTS);
    if let Some(f) = priv_get(scope, global, PRIV_DTL_ALLOC_FN)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        return Some(f);
    }
    let dtl_proto = prop_obj(scope, global, "DOMTokenList")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)?;
    let tmpl = v8::FunctionTemplate::builder(dtl_native_alloc_cb).build(scope);
    let inst = tmpl.instance_template(scope);
    inst.set_internal_field_count(DTL_PACKED_FIELD_COUNT);
    let cfg = v8::IndexedPropertyHandlerConfiguration::new()
        .getter(dtl_idx_getter)
        .query(dtl_idx_query)
        .enumerator(dtl_idx_enumerator)
        .descriptor(dtl_idx_descriptor);
    inst.set_indexed_property_handler(cfg);
    let alloc_fn = tmpl.get_function(scope)?;
    let pk = istr(scope, b"prototype");
    let _ = alloc_fn.set(scope, pk.into(), dtl_proto.into());
    priv_set(scope, global, PRIV_DTL_ALLOC_FN, alloc_fn.into());
    Some(alloc_fn)
}

// ============================================================================
// V8 158 Fast APIs: FAST_DTL_ADD, FAST_DTL_REMOVE, FAST_DTL_LENGTH_GET
// ============================================================================

#[inline(never)]
fn finish_fast_dtl_class_write_cold(
    recv_obj: Local<v8::Object>,
    nid: i32,
    existed_or_no_cr: bool,
    w: &DomAttrWrite,
    opts: &v8::fast_api::FastApiCallbackOptions,
) {
    v8::callback_scope!(unsafe scope, opts);
    let Some(el) = read_dtl_owner_fast(scope, recv_obj) else {
        return;
    };
    if !existed_or_no_cr {
        let rid = elem_doc_realm_id_fast(scope, el, nid);
        crate::dom_wrapper::record_attr_creation_realm(scope, nid, "", "class", rid);
    }
    if w.has_reactions() || w.conn || w.sh {
        finish_class_name_write(scope, el, w);
    }
}

#[inline]
fn dtl_single_token_op_in_scope(
    scope: &mut v8::PinScope<'_, '_>,
    recv: Local<v8::Value>,
    tok: &str,
    is_add: bool,
) {
    let Ok(recv_obj) = Local::<v8::Object>::try_from(recv) else {
        illegal_invocation(scope);
        return;
    };
    let Some((meta, raw)) = resolve_dtl_meta_and_raw(scope, recv_obj) else {
        illegal_invocation(scope);
        return;
    };
    let Some(el) = read_dtl_owner_fast(scope, raw) else {
        illegal_invocation(scope);
        return;
    };
    let attr: Cow<'_, str> = if meta.is_class_attr {
        Cow::Borrowed("class")
    } else if let Some(h) = meta.handle
        && let Some(a) = with_dtl(scope, h, |s| s.attr.clone())
    {
        Cow::Owned(a)
    } else {
        illegal_invocation(scope);
        return;
    };
    if !validate_token(scope, tok) {
        return;
    }
    let mut toks = super::dtl_read_tokens_meta(scope, meta, el, &attr);
    if is_add {
        if !toks.iter().any(|t| t == tok) {
            toks.push(tok.to_owned());
        }
        super::dtl_write_tokens_meta(scope, meta, el, &attr, &toks);
    } else {
        toks.retain(|x| x != tok);
        let has_attr = if let Some(nid) = meta.owner_nid {
            with_fast_dom_tree(scope, |d| d.has_attribute(nid, &attr)).unwrap_or(true)
        } else {
            let ak = v8_str(scope, &attr);
            call_method(scope, el, "hasAttribute", &[ak.into()])
                .is_none_or(|v| v.boolean_value(scope))
        };
        if !has_attr {
            return;
        }
        super::dtl_write_tokens_meta(scope, meta, el, &attr, &toks);
    }
}

#[inline(never)]
fn fast_dtl_mut_slow(
    recv: Local<v8::Value>,
    bytes: &[u8],
    opts: &v8::fast_api::FastApiCallbackOptions,
    is_add: bool,
) {
    let mut stack = [0u8; 256];
    let mut heap = Vec::new();
    let stable = copy_one_byte_off_heap(bytes, &mut stack, &mut heap);
    let tok_cow = decode_one_byte_cow(stable);
    v8::callback_scope!(unsafe scope, opts);
    dtl_single_token_op_in_scope(scope, recv, &tok_cow, is_add);
}

unsafe extern "C" fn fast_dtl_add(
    recv: Local<v8::Value>,
    tok: *const v8::fast_api::FastApiOneByteString,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    bump_dtl_fast_hit(0);
    diting_runtime::op_reg::guard_v8_boundary((), || {
        let (bytes, opts) = unsafe { ((&*tok).as_bytes(), &*options) };
        // fast-path: non-packed / proxy / non-class / invalid token falls back to `fast_dtl_mut_slow`.
        if let Ok(recv_obj) = Local::<v8::Object>::try_from(recv)
            && let Some(meta) = read_dtl_meta_fast(recv_obj)
            && meta.is_class_attr
            && let Some(nid) = meta.owner_nid
            && !bytes.is_empty()
            && bytes.is_ascii()
            && !bytes.iter().any(|&b| is_html_space(b))
        {
            // SAFETY: checked `bytes.is_ascii()` above.
            let tok_s = unsafe { std::str::from_utf8_unchecked(bytes) };
            let isolate = unsafe { opts.isolate_unchecked() };
            if !crate::webidl::anim::anim_transition::may_need_mutation_trans_snap_iso(isolate, nid)
                && let Some(has_cr) = fast_attr_realm_state(isolate, nid)
                && let Some(res) = with_fast_dom_core_tree(isolate, |c, dom, h| {
                    let mut stack = [0u8; 512];
                    let mut heap = String::new();
                    let (existed, unchanged, on_heap, slen) =
                        with_dom_raw_attr(dom, nid, "class", |raw_opt| {
                            let existed = raw_opt.is_some();
                            let mut buf = DtlBuf::new(&mut stack, &mut heap);
                            let mut found = false;
                            if let Some(raw) = raw_opt {
                                for_each_unique_token(raw, |t| {
                                    if t == tok_s {
                                        found = true;
                                    }
                                    buf.push_token(t);
                                    true
                                });
                            }
                            if !found {
                                buf.push_token(tok_s);
                            }
                            let unchanged = matches!(raw_opt, Some(r) if r == buf.as_str());
                            (existed, unchanged, buf.on_heap, buf.len)
                        });
                    if existed
                        && unchanged
                        && !c.has_ce.get()
                        && !h.has_layout_observers()
                        && (!c.has_mo.get()
                            || !crate::dom_core::mo::mo_may_watch_node_in_dom(
                                c,
                                dom,
                                diting_dom::NodeId::new(nid as u32),
                                crate::dom_core::mo::MoKindMask::Attributes,
                            ))
                    {
                        return None;
                    }
                    let new_val = if on_heap {
                        heap.as_str()
                    } else {
                        // SAFETY: `DtlBuf` only writes valid UTF-8 token slices and ASCII space.
                        unsafe { std::str::from_utf8_unchecked(&stack[..slen]) }
                    };
                    let w = c.set_attribute(dom, Some(h), nid, "class", new_val, "");
                    Some((!has_cr || existed, w))
                })
            {
                if let Some((existed_or_no_cr, w)) = res
                    && (!existed_or_no_cr || w.has_reactions() || w.conn || w.sh)
                {
                    finish_fast_dtl_class_write_cold(recv_obj, nid, existed_or_no_cr, &w, opts);
                }
                return;
            }
        }
        fast_dtl_mut_slow(recv, bytes, opts, true);
    });
}

unsafe extern "C" fn fast_dtl_remove(
    recv: Local<v8::Value>,
    tok: *const v8::fast_api::FastApiOneByteString,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    bump_dtl_fast_hit(1);
    diting_runtime::op_reg::guard_v8_boundary((), || {
        let (bytes, opts) = unsafe { ((&*tok).as_bytes(), &*options) };
        // fast-path: non-packed / proxy / non-class / invalid token falls back to `fast_dtl_mut_slow`.
        if let Ok(recv_obj) = Local::<v8::Object>::try_from(recv)
            && let Some(meta) = read_dtl_meta_fast(recv_obj)
            && meta.is_class_attr
            && let Some(nid) = meta.owner_nid
            && !bytes.is_empty()
            && bytes.is_ascii()
            && !bytes.iter().any(|&b| is_html_space(b))
        {
            // SAFETY: checked `bytes.is_ascii()` above.
            let tok_s = unsafe { std::str::from_utf8_unchecked(bytes) };
            let isolate = unsafe { opts.isolate_unchecked() };
            if !crate::webidl::anim::anim_transition::may_need_mutation_trans_snap_iso(isolate, nid)
                && fast_attr_realm_state(isolate, nid).is_some()
                && let Some(res) = with_fast_dom_core_tree(isolate, |c, dom, h| {
                    let mut stack = [0u8; 512];
                    let mut heap = String::new();
                    let prep = with_dom_raw_attr(dom, nid, "class", |raw_opt| {
                        // DOM §4.2.1: absent attribute -> do NOT create empty `class=""`.
                        let raw = raw_opt?;
                        let mut buf = DtlBuf::new(&mut stack, &mut heap);
                        for_each_unique_token(raw, |t| {
                            if t != tok_s {
                                buf.push_token(t);
                            }
                            true
                        });
                        let unchanged = raw == buf.as_str();
                        Some((unchanged, buf.on_heap, buf.len))
                    });
                    let (unchanged, on_heap, slen) = prep?;
                    if unchanged
                        && !c.has_ce.get()
                        && !h.has_layout_observers()
                        && (!c.has_mo.get()
                            || !crate::dom_core::mo::mo_may_watch_node_in_dom(
                                c,
                                dom,
                                diting_dom::NodeId::new(nid as u32),
                                crate::dom_core::mo::MoKindMask::Attributes,
                            ))
                    {
                        return None;
                    }
                    let new_val = if on_heap {
                        heap.as_str()
                    } else {
                        // SAFETY: `DtlBuf` only writes valid UTF-8 token slices and ASCII space.
                        unsafe { std::str::from_utf8_unchecked(&stack[..slen]) }
                    };
                    Some(c.set_attribute(dom, Some(h), nid, "class", new_val, ""))
                })
            {
                if let Some(w) = res
                    && (w.has_reactions() || w.conn || w.sh)
                {
                    finish_fast_dtl_class_write_cold(recv_obj, nid, true, &w, opts);
                }
                return;
            }
        }
        fast_dtl_mut_slow(recv, bytes, opts, false);
    });
}

// ---------------------------------------------------------------------------
// DOMTokenList.prototype.length getter (`FAST_DTL_LENGTH_GET`, `Type::Uint32`)
// CRITICAL V8 158 INVARIANT: ZERO user JS on EVERY path (including slow)!
// ---------------------------------------------------------------------------

#[inline(never)]
fn fast_dtl_length_get_slow(
    recv: Local<v8::Value>,
    opts: &v8::fast_api::FastApiCallbackOptions,
) -> u32 {
    v8::callback_scope!(unsafe scope, opts);
    let Ok(recv_obj) = Local::<v8::Object>::try_from(recv) else {
        throw_type_pure(scope, "Illegal invocation");
        return 0;
    };
    let Some((meta, _raw)) = resolve_dtl_meta_and_raw(scope, recv_obj) else {
        throw_type_pure(scope, "Illegal invocation");
        return 0;
    };
    let Some(nid) = meta.owner_nid else {
        return 0;
    };
    if meta.is_class_attr {
        return with_fast_dom_tree(scope, |d| dtl_count_in_dom(d.0, nid, "class")).unwrap_or(0);
    }
    let Some(h) = meta.handle else {
        return 0;
    };
    let Some(attr) = with_dtl(scope, h, |s| s.attr.clone()) else {
        return 0;
    };
    with_fast_dom_tree(scope, |d| dtl_count_in_dom(d.0, nid, &attr)).unwrap_or(0)
}

unsafe extern "C" fn fast_dtl_length_get(
    recv: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) -> u32 {
    bump_dtl_fast_hit(2);
    diting_runtime::op_reg::guard_v8_boundary(0, || {
        let opts = unsafe { &*options };
        // fast-path: non-packed / proxy / non-class falls back to `fast_dtl_length_get_slow`.
        if let Ok(recv_obj) = Local::<v8::Object>::try_from(recv)
            && let Some(meta) = read_dtl_meta_fast(recv_obj)
            && meta.is_class_attr
            && let Some(nid) = meta.owner_nid
        {
            let isolate = unsafe { opts.isolate_unchecked() };
            if let Some(len) =
                with_fast_dom_tree_iso(isolate, |d| dtl_count_in_dom(d.0, nid, "class"))
            {
                return len;
            }
        }
        fast_dtl_length_get_slow(recv, opts)
    })
}

static FAST_DTL_ADD_INFO: SyncCFunctionInfo = SyncCFunctionInfo(v8::fast_api::CFunctionInfo::new(
    v8::fast_api::Type::Void.as_info(),
    &[
        v8::fast_api::Type::V8Value.as_info(),
        v8::fast_api::Type::SeqOneByteString.as_info(),
        v8::fast_api::Type::CallbackOptions.as_info(),
    ],
    v8::fast_api::Int64Representation::Number,
));

pub(crate) static FAST_DTL_ADD: SyncCFunction =
    SyncCFunction::new(fast_dtl_add as *const c_void, &FAST_DTL_ADD_INFO);

static FAST_DTL_REMOVE_INFO: SyncCFunctionInfo =
    SyncCFunctionInfo(v8::fast_api::CFunctionInfo::new(
        v8::fast_api::Type::Void.as_info(),
        &[
            v8::fast_api::Type::V8Value.as_info(),
            v8::fast_api::Type::SeqOneByteString.as_info(),
            v8::fast_api::Type::CallbackOptions.as_info(),
        ],
        v8::fast_api::Int64Representation::Number,
    ));

pub(crate) static FAST_DTL_REMOVE: SyncCFunction =
    SyncCFunction::new(fast_dtl_remove as *const c_void, &FAST_DTL_REMOVE_INFO);

static FAST_DTL_LENGTH_GET_INFO: SyncCFunctionInfo =
    SyncCFunctionInfo(v8::fast_api::CFunctionInfo::new(
        v8::fast_api::Type::Uint32.as_info(),
        &[
            v8::fast_api::Type::V8Value.as_info(),
            v8::fast_api::Type::CallbackOptions.as_info(),
        ],
        v8::fast_api::Int64Representation::Number,
    ));

pub(crate) static FAST_DTL_LENGTH_GET: SyncCFunction = SyncCFunction::new(
    fast_dtl_length_get as *const c_void,
    &FAST_DTL_LENGTH_GET_INFO,
);

// ============================================================================
// V8 Snapshot external-reference registration
// ============================================================================

#[inline]
fn push_ptr_ref(refs: &mut Vec<RawCb>, ptr: *const c_void) {
    // SAFETY: `v8::ExternalReference` is a pointer-sized C union overlapping
    // `function`, `indexed_getter`, `enumerator`, `pointer`, and `type_info`.
    unsafe {
        refs.push(std::mem::transmute::<*const c_void, RawCb>(ptr));
    }
}

pub(crate) fn push_dtl_fast_refs(refs: &mut Vec<RawCb>) {
    #[cfg(test)]
    super::super::domcore_elem_fast_api::register_dtl_hit_counts(&DTL_FAST_HIT_COUNTS);
    push_fast_cfunc_refs(refs, &FAST_DTL_ADD);
    push_fast_cfunc_refs(refs, &FAST_DTL_REMOVE);
    push_fast_cfunc_refs(refs, &FAST_DTL_LENGTH_GET);

    let alloc_cb: v8::FunctionCallback = dtl_native_alloc_cb.map_fn_to();
    refs.push(alloc_cb);

    let ig: v8::IndexedPropertyGetterCallback = dtl_idx_getter.map_fn_to();
    let iq: v8::IndexedPropertyQueryCallback = dtl_idx_query.map_fn_to();
    let ie: v8::IndexedPropertyEnumeratorCallback = dtl_idx_enumerator.map_fn_to();
    let id: v8::IndexedPropertyDescriptorCallback = dtl_idx_descriptor.map_fn_to();
    push_ptr_ref(refs, ig as *const c_void);
    push_ptr_ref(refs, iq as *const c_void);
    push_ptr_ref(refs, ie as *const c_void);
    push_ptr_ref(refs, id as *const c_void);
}

#[cfg(test)]
mod fast_api_wave13b_tests {
    use std::rc::Rc;

    use diting_dom::DomTree;
    use diting_runtime::vm::Vm;

    use crate::layout_host::{
        DomFallbackBoxGeom, DomFontCssRule, DomInnerTextStyle, DomIoStyleProps, DomSyncedFontFace,
        LayoutStyleHost, RegisteredPropReply, WritePlacement,
    };

    struct TestHost;

    impl LayoutStyleHost for TestHost {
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
        fn document_write(&self, _: Option<&str>) -> Vec<WritePlacement> {
            Vec::new()
        }
        fn computed_style_prop(&self, _: i32, _: &str) -> String {
            String::new()
        }
        fn computed_style_entries(&self, _: i32, _: &str) -> Option<Vec<(String, String)>> {
            None
        }
        fn io_style_props(&self, _: i32) -> Option<DomIoStyleProps> {
            None
        }
        fn dom_custom_prop_for(&self, _: i32, _: &str, _: &str) -> String {
            String::new()
        }
        fn dom_custom_props_all_for(&self, _: i32, _: &str) -> Vec<(String, String)> {
            Vec::new()
        }
        fn registered_prop_query(&self, _: Option<&str>) -> RegisteredPropReply {
            RegisteredPropReply::Entries(Vec::new())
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
        fn fallback_box_geom(&self, _: i32, _: bool) -> DomFallbackBoxGeom {
            DomFallbackBoxGeom::default()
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
        fn inner_text_style(&self, _: i32) -> Option<DomInnerTextStyle> {
            None
        }
        fn font_validate(&self, _: u64, _: &str) -> bool {
            false
        }
        fn font_sync(&self, _: u32, _: Vec<DomSyncedFontFace>) {}
        fn font_css_rules(&self, _: u32, _: &str) -> Vec<DomFontCssRule> {
            Vec::new()
        }
    }

    fn boot_vm() -> Vm {
        let mut vm = Vm::new();
        let dom = DomTree::new();
        let html = dom
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("html"), false);
        let head = dom
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("head"), false);
        let body = dom
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("body"), false);
        dom.append_child(dom.document(), html);
        dom.append_child(html, head);
        dom.append_child(html, body);
        crate::set_dom_tree(&mut vm, Some(dom));
        crate::set_dom_core(&mut vm, Rc::new(crate::DomCore::new()));
        crate::set_layout_host(&mut vm, Rc::new(TestHost));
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
    fn fast_api_wave13b_domtokenlist_native_object_template_and_turbofan() {
        for c in &super::DTL_FAST_HIT_COUNTS {
            c.store(0, std::sync::atomic::Ordering::Relaxed);
        }
        crate::webidl::dom::domcore_elem_fast_api::reset_dtl_contains_fast_hits();

        let mut vm = boot_vm();
        // Verify internal field layout & zero JS Proxy directly at the V8 C++ level!
        vm.with_scope(|scope| {
            let src = v8::String::new(
                scope,
                r#"
                (() => {
                    const d = document.createElement('div');
                    d.className = 'alpha beta';
                    const a = document.createElement('a');
                    a.setAttribute('rel', 'noopener noreferrer');
                    return [d.classList, a.relList];
                })()
                "#,
            )
            .unwrap();
            let script = v8::Script::compile(scope, src, None).unwrap();
            let arr = v8::Local::<v8::Array>::try_from(script.run(scope).unwrap()).unwrap();
            let cl = v8::Local::<v8::Object>::try_from(arr.get_index(scope, 0).unwrap()).unwrap();
            let rl = v8::Local::<v8::Object>::try_from(arr.get_index(scope, 1).unwrap()).unwrap();
            assert!(!cl.is_proxy(), "el.classList MUST NOT be a JS Proxy");
            assert!(!rl.is_proxy(), "a.relList MUST NOT be a JS Proxy");
            assert_eq!(cl.internal_field_count(), super::DTL_PACKED_FIELD_COUNT);
            assert_eq!(rl.internal_field_count(), super::DTL_PACKED_FIELD_COUNT);
            let cm = super::read_dtl_meta_fast(cl).expect("classList fast meta");
            assert!(cm.is_class_attr && cm.handle.is_none() && cm.owner_nid.is_some());
            let rm = super::read_dtl_meta_fast(rl).expect("relList fast meta");
            assert!(!rm.is_class_attr && rm.handle.is_some() && rm.owner_nid.is_some());
        });

        let res = vm.eval_string(
            r#"
            (() => {
                'use strict';
                const el = document.createElement('div');
                el.className = 'item';
                document.body.appendChild(el);
                const cl = el.classList;

                // 1. Prototype, instanceof, indexed access, enumeration, iteration
                if (!(cl instanceof DOMTokenList)) throw new Error('instanceof failed');
                if (Object.getPrototypeOf(cl) !== DOMTokenList.prototype) throw new Error('proto failed');
                if (Object.prototype.toString.call(cl) !== '[object DOMTokenList]') throw new Error('toStringTag');
                if (el.classList !== cl) throw new Error('identity caching failed');
                if (Object.getOwnPropertyNames(el).includes('_classList')) {
                    throw new Error('_classList leaked onto Element own property names');
                }

                // 2. 16,000-iter TurboFan hot loop on REAL el.classList.{add,remove,contains,length,toggle,replace}
                let lenSum = 0;
                let containsHits = 0;
                let toggleTrues = 0;
                let replaceHits = 0;
                function runHot(list) {
                    for (let i = 0; i < 16000; i++) {
                        list.add('completed');
                        if (list.contains('completed')) containsHits++;
                        lenSum += list.length;
                        list.remove('completed');
                        if (list.contains('completed')) containsHits += 100000;
                        lenSum += list.length;
                    }
                    for (let i = 0; i < 2000; i++) {
                        if (list.toggle('editing')) toggleTrues++;
                        if (list.toggle('editing')) toggleTrues += 10000;
                        if (list.toggle('pinned', true)) toggleTrues++;
                        if (list.toggle('pinned', 1)) toggleTrues++;
                        if (list.toggle('pinned', false)) toggleTrues += 10000;
                        if (list.toggle('pinned', 0)) toggleTrues += 10000;
                        if (list.replace('item', 'row')) replaceHits++;
                        if (list.replace('row', 'item')) replaceHits++;
                    }
                }
                runHot(cl);
                if (containsHits !== 16000) throw new Error('containsHits=' + containsHits);
                if (lenSum !== 16000 * 3) throw new Error('lenSum=' + lenSum);
                if (toggleTrues !== 6000) throw new Error('toggleTrues=' + toggleTrues);
                if (replaceHits !== 4000) throw new Error('replaceHits=' + replaceHits);
                if (el.className !== 'item') throw new Error('final className=' + el.className);

                // 3. Indexed access, `in`, Object.keys, spread, Array.from, for..of, item, value, String
                cl.add('active', 'selected');
                if (cl.length !== 3) throw new Error('len=' + cl.length);
                if (cl[0] !== 'item' || cl[1] !== 'active' || cl[2] !== 'selected' || cl[3] !== undefined) {
                    throw new Error('indexed getter failed');
                }
                if (!(0 in cl) || !('2' in cl) || (3 in cl)) throw new Error('in operator failed');
                if (JSON.stringify(Object.keys(cl)) !== '["0","1","2"]') {
                    throw new Error('Object.keys=' + JSON.stringify(Object.keys(cl)));
                }
                if (JSON.stringify([...cl]) !== '["item","active","selected"]') {
                    throw new Error('spread failed');
                }
                if (JSON.stringify(Array.from(cl)) !== '["item","active","selected"]') {
                    throw new Error('Array.from failed');
                }
                const iterated = [];
                for (const c of cl) iterated.push(c);
                if (iterated.join(',') !== 'item,active,selected') throw new Error('for..of failed');
                if (cl.item(1) !== 'active' || cl.item(99) !== null) throw new Error('item() failed');
                if (cl.value !== 'item active selected' || String(cl) !== 'item active selected') {
                    throw new Error('value/String failed');
                }
                cl.value = '  foo   bar  foo ';
                if (cl.length !== 2 || cl[0] !== 'foo' || cl[1] !== 'bar' || cl.value !== '  foo   bar  foo ') {
                    throw new Error('value setter / dedup failed');
                }
                const d0 = Object.getOwnPropertyDescriptor(cl, '0');
                if (!d0 || d0.value !== 'foo' || d0.writable !== false || d0.enumerable !== true || d0.configurable !== true) {
                    throw new Error('gopd failed: ' + JSON.stringify(d0));
                }

                // 4. Exact SyntaxError / InvalidCharacterError on empty / whitespace tokens
                for (const op of [
                    () => cl.add(''),
                    () => cl.remove(''),
                    () => cl.toggle(''),
                    () => cl.replace('', 'a'),
                    () => cl.replace('a', ''),
                ]) {
                    let name = '';
                    try { op(); } catch (e) { name = e && e.name; }
                    if (name !== 'SyntaxError') throw new Error('expected SyntaxError, got ' + name);
                }
                for (const op of [
                    () => cl.add('a b'),
                    () => cl.remove('a\tb'),
                    () => cl.toggle('a\nb'),
                    () => cl.replace('a b', 'c'),
                    () => cl.replace('a', 'b c'),
                ]) {
                    let name = '';
                    try { op(); } catch (e) { name = e && e.name; }
                    if (name !== 'InvalidCharacterError') {
                        throw new Error('expected InvalidCharacterError, got ' + name);
                    }
                }
                // replace empty-before-space priority
                {
                    let name = '';
                    try { cl.replace('a b', ''); } catch (e) { name = e && e.name; }
                    if (name !== 'SyntaxError') throw new Error('replace empty priority: ' + name);
                }

                // 5. Absent class attribute: remove() must NOT create class=""
                const fresh = document.createElement('span');
                fresh.classList.remove('missing');
                if (fresh.hasAttribute('class')) throw new Error('remove created class attr');
                fresh.classList.toggle('missing', false);
                if (fresh.hasAttribute('class')) throw new Error('toggle(false) created class attr');
                fresh.classList.add('created');
                if (fresh.getAttribute('class') !== 'created') throw new Error('add on absent failed');

                // 6. Non-class DOMTokenList: a.relList.supports('noopener') + <form>.classList
                const a = document.createElement('a');
                a.setAttribute('rel', 'noopener');
                if (!a.relList.supports('noopener') || a.relList.supports('bogus-rel-token')) {
                    throw new Error('a.relList.supports failed');
                }
                if (a.relList.length !== 1 || a.relList[0] !== 'noopener' || !a.relList.contains('noopener')) {
                    throw new Error('a.relList read failed');
                }
                a.relList.add('noreferrer');
                if (a.getAttribute('rel') !== 'noopener noreferrer' || a.relList.length !== 2) {
                    throw new Error('a.relList.add failed');
                }
                let clSupErr = '';
                try { cl.supports('foo'); } catch (e) { clSupErr = e && e.name; }
                if (clSupErr !== 'TypeError') throw new Error('classList.supports=' + clSupErr);

                const frm = document.createElement('form');
                frm.classList.add('my-form');
                if (!frm.classList.contains('my-form') || frm.classList.length !== 1) {
                    throw new Error('form.classList failed');
                }

                // 7. CustomElement attributeChangedCallback on add/remove/toggle/replace
                const ceLog = [];
                class XTok extends HTMLElement {
                    static get observedAttributes() { return ['class']; }
                    attributeChangedCallback(name, oldVal, newVal) {
                        ceLog.push(name + ':' + oldVal + '->' + newVal);
                    }
                }
                customElements.define('x-tok-13b', XTok);
                const ce = document.createElement('x-tok-13b');
                document.body.appendChild(ce);
                ce.classList.add('c1');
                ce.classList.toggle('c2');
                ce.classList.replace('c1', 'c3');
                ce.classList.remove('c2');
                if (ceLog.join('|') !== 'class:null->c1|class:c1->c1 c2|class:c1 c2->c3 c2|class:c3 c2->c3') {
                    throw new Error('CE log mismatch: ' + ceLog.join('|'));
                }

                // 8. Adversarial invalid receivers (including user Proxy) inside hot TurboFan loops
                let trapFired = false;
                const pxCl = new Proxy(cl, {
                    get(t, k, r) { trapFired = true; return Reflect.get(t, k, r); },
                    getPrototypeOf() { trapFired = true; return DOMTokenList.prototype; }
                });
                const addFn = DOMTokenList.prototype.add;
                const rmFn = DOMTokenList.prototype.remove;
                const containsFn = DOMTokenList.prototype.contains;
                const lenGet = Object.getOwnPropertyDescriptor(DOMTokenList.prototype, 'length').get;
                function hotAdd(r, t) { return addFn.call(r, t); }
                function hotRm(r, t) { return rmFn.call(r, t); }
                function hotHas(r, t) { return containsFn.call(r, t); }
                function hotLen(r) { return lenGet.call(r); }
                // Warm with valid receiver so TurboFan compiles Fast API call sites
                for (let i = 0; i < 6000; i++) {
                    hotAdd(cl, 'w');
                    hotHas(cl, 'w');
                    hotLen(cl);
                    hotRm(cl, 'w');
                }
                const badRecvs = [{}, null, undefined, 42, pxCl, el];
                for (let i = 0; i < 1000; i++) {
                    for (const br of badRecvs) {
                        for (const fn of [
                            () => hotAdd(br, 'x'),
                            () => hotRm(br, 'x'),
                            () => hotHas(br, 'x'),
                            () => hotLen(br),
                        ]) {
                            let errName = '';
                            try { fn(); } catch (e) { errName = e && e.name; }
                            if (errName !== 'TypeError') {
                                throw new Error('expected TypeError on invalid recv, got ' + errName);
                            }
                        }
                    }
                }
                if (trapFired) throw new Error('user Proxy trap fired on invalid receiver!');

                return 'OK';
            })()
            "#,
        );
        let add_hits = super::DTL_FAST_HIT_COUNTS[0].load(std::sync::atomic::Ordering::Relaxed);
        let rm_hits = super::DTL_FAST_HIT_COUNTS[1].load(std::sync::atomic::Ordering::Relaxed);
        let len_hits = super::DTL_FAST_HIT_COUNTS[2].load(std::sync::atomic::Ordering::Relaxed);
        let contains_hits = crate::webidl::dom::domcore_elem_fast_api::dtl_contains_fast_hits();
        eprintln!(
            "WAVE13B_DTL_FAST_HITS: add={add_hits}, remove={rm_hits}, length={len_hits}, contains={contains_hits}"
        );
        assert_eq!(res.unwrap(), "OK");
        assert!(add_hits > 0, "FAST_DTL_ADD never hit TurboFan!");
        assert!(rm_hits > 0, "FAST_DTL_REMOVE never hit TurboFan!");
        assert!(len_hits > 0, "FAST_DTL_LENGTH_GET never hit TurboFan!");
        assert!(contains_hits > 0, "FAST_DTL_CONTAINS never hit TurboFan!");
    }

    #[test]
    fn wave25cd_zero_tls_per_root_mo_bulk_frag_import_tw_and_input_parity() {
        let mut vm = boot_vm();
        let res = vm.eval_string(
            r#"
            (() => {
                'use strict';
                // 1. Active MO on outer document with subtree:true must isolate ShadowRoot
                //    mutations while still observing outer document and reparented targets.
                const outerRecords = [];
                const outerMo = new MutationObserver(recs => outerRecords.push(...recs));
                outerMo.observe(document, {
                    childList: true,
                    attributes: true,
                    characterData: true,
                    subtree: true,
                });

                const host = document.createElement('div');
                document.body.appendChild(host);
                const sr = host.attachShadow({ mode: 'open' });
                // Drain outer records from host append.
                const initialOuter = outerMo.takeRecords();
                if (initialOuter.length !== 1) {
                    throw new Error('expected 1 initial outer MO record, got ' + initialOuter.length);
                }

                // 2. importNode(template.content, true) + bulk insertBefore(frag, marker)
                //    + TreeWalker.nextNode() + textContent live-detach inside ShadowRoot.
                const tpl = document.createElement('template');
                tpl.innerHTML = '<li class="a"><span class="lbl">hello</span><input type="text"></li>';
                const marker = document.createComment('end');
                sr.appendChild(marker);
                const frag = document.importNode(tpl.content, true);
                sr.insertBefore(frag, marker);

                const tw = document.createTreeWalker(sr, NodeFilter.SHOW_ELEMENT | NodeFilter.SHOW_COMMENT);
                const walked = [];
                let cur;
                while ((cur = tw.nextNode())) walked.push(cur.nodeName);
                if (walked.join(',') !== 'LI,SPAN,INPUT,#comment') {
                    throw new Error('TreeWalker sequence mismatch: ' + walked.join(','));
                }

                const span = sr.querySelector('span');
                const oldText = span.firstChild;
                span.textContent = 'world';
                if (span.textContent !== 'world') throw new Error('textContent mismatch');
                if (oldText.parentNode !== null) throw new Error('old text should detach or update cleanly');
                span.setAttribute('data-k', 'v');
                span.classList.add('done');

                // Outer document MO must have received ZERO records from ShadowRoot mutations!
                if (outerMo.takeRecords().length !== 0) {
                    throw new Error('outer document MO leaked ShadowRoot mutations!');
                }

                // Outer document mutation still fires accurately!
                host.setAttribute('data-outer', '1');
                if (outerMo.takeRecords().length !== 1) {
                    throw new Error('outer document MO missed outer attribute mutation!');
                }

                // 3. Reparented observed detached node into ShadowRoot STILL fires its own MO.
                const detached = document.createElement('section');
                const reparentMo = new MutationObserver(() => {});
                reparentMo.observe(detached, { childList: true, attributes: true, subtree: true });
                sr.appendChild(detached);
                detached.setAttribute('data-x', '42');
                const repRecs = reparentMo.takeRecords();
                if (repRecs.length !== 1 || repRecs[0].attributeName !== 'data-x') {
                    throw new Error('reparented observed node missed mutation!');
                }

                // 4. Zero-TLS / zero-SetPrivate input.value + selection + type-change + checked + reset.
                const form = document.createElement('form');
                const inp = document.createElement('input');
                inp.setAttribute('value', 'init');
                const chk = document.createElement('input');
                chk.type = 'checkbox';
                chk.setAttribute('checked', '');
                form.appendChild(inp);
                form.appendChild(chk);
                document.body.appendChild(form);

                inp.value = 'abc';
                if (inp.value !== 'abc' || inp.selectionStart !== 3 || inp.selectionEnd !== 3) {
                    throw new Error('zero-SetPrivate value/selection mismatch: ' + inp.selectionStart + '/' + inp.selectionEnd);
                }
                inp.setSelectionRange(1, 2);
                if (inp.selectionStart !== 1 || inp.selectionEnd !== 2) {
                    throw new Error('explicit setSelectionRange mismatch');
                }
                inp.value = 'hello';
                if (inp.selectionStart !== 5 || inp.selectionEnd !== 5) {
                    throw new Error('value after explicit sel mismatch');
                }
                inp.value = '';
                if (inp.selectionStart !== 0 || inp.selectionEnd !== 0) {
                    throw new Error('empty value after explicit sel mismatch');
                }
                inp.value = 'xy';
                if (inp.selectionStart !== 2 || inp.selectionEnd !== 2) {
                    throw new Error('re-populated value sel mismatch');
                }
                if (chk.checked !== true) throw new Error('initial checked mismatch');
                chk.checked = false;
                if (chk.checked !== false) throw new Error('unchecked mismatch');
                form.reset();
                if (chk.checked !== true) throw new Error('reset checked mismatch');
                if (inp.value !== 'init') throw new Error('reset value mismatch');

                // Type change after zero-SetPrivate value write flushes selection cleanly.
                inp.value = 'a@b.c';
                inp.type = 'email';
                if (inp.value !== 'a@b.c') throw new Error('type change value mismatch');

                // Radio group exclusivity on bulk fragment insertBefore.
                const rForm = document.createElement('form');
                const r1 = document.createElement('input');
                r1.type = 'radio';
                r1.name = 'grp';
                r1.checked = true;
                rForm.appendChild(r1);
                document.body.appendChild(rForm);
                const rFrag = document.createDocumentFragment();
                const r2 = document.createElement('input');
                r2.type = 'radio';
                r2.name = 'grp';
                r2.checked = true;
                rFrag.appendChild(r2);
                rForm.insertBefore(rFrag, null);
                if (r1.checked !== false || r2.checked !== true) {
                    throw new Error('radio group exclusivity on bulk frag insert failed');
                }

                // 5. Zero-TLS geometry getters on detached & connected nodes.
                if (typeof host.offsetWidth !== 'number' || typeof host.clientHeight !== 'number') {
                    throw new Error('geom getter failed');
                }

                return 'OK';
            })()
            "#,
        );
        assert_eq!(res.unwrap(), "OK");
    }
}
