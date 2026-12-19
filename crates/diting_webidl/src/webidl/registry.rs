//! Process-static WebIDL registry segments.
//!
//! Up to 8 static [`WebIdlRegistry`] segments can be registered:
//! - Segment 0: `diting_runtime` built-in core interfaces (DOMRect/Point/DOMException, etc.)
//! - Segment 1: embedder-supplied platform interfaces (`diting_js::webapi`)
//! - Segments 2..7: reserved for tests or optional feature clusters
//!
//! Callback `data` encodes `(segment << 26) | local_index` into a positive
//! 29-bit integer — always a valid V8 Smi on both 32-bit and 64-bit targets,
//! supporting up to 67M interfaces and 67M members per segment.

use super::desc::{IfaceDesc, MemberDesc, WebIdlRegistry};
use std::sync::OnceLock;

pub(crate) const MAX_SEGMENTS: usize = 8;
const INDEX_BITS: u32 = 26;
const INDEX_MASK: u32 = (1 << INDEX_BITS) - 1;

static SEGMENTS: [OnceLock<&'static WebIdlRegistry>; MAX_SEGMENTS] = [
    OnceLock::new(),
    OnceLock::new(),
    OnceLock::new(),
    OnceLock::new(),
    OnceLock::new(),
    OnceLock::new(),
    OnceLock::new(),
    OnceLock::new(),
];

/// Well-known segment IDs.
pub const SEG_BUILTIN: u8 = 0;
pub const SEG_EMBEDDER: u8 = 1;

/// Register a `'static` [`WebIdlRegistry`] in `segment` (`0..8`).
///
/// Idempotent if called again with the exact same pointer; panics if a
/// different registry tries to overwrite an already-registered segment.
pub fn register_segment(segment: u8, reg: &'static WebIdlRegistry) {
    let idx = segment as usize;
    assert!(idx < MAX_SEGMENTS, "webidl segment {segment} out of range");
    match SEGMENTS[idx].set(reg) {
        Ok(()) => {}
        Err(_) => {
            let existing = SEGMENTS[idx].get().copied().unwrap();
            assert!(
                std::ptr::eq(existing, reg),
                "webidl segment {segment} already registered with a different registry"
            );
        }
    }
}

/// Convenience helper for embedders (`diting_js`) registering the platform table.
pub fn register_embedder_registry(reg: &'static WebIdlRegistry) {
    crate::init_runtime();
    register_segment(SEG_EMBEDDER, reg);
}

#[inline]
pub(crate) fn encode_ref(segment: u8, local_idx: u32) -> i32 {
    debug_assert!((segment as usize) < MAX_SEGMENTS);
    debug_assert!(local_idx <= INDEX_MASK);
    (((segment as u32) << INDEX_BITS) | local_idx) as i32
}

#[inline]
pub(crate) fn decode_ref(raw: i32) -> (u8, u32) {
    let u = raw as u32;
    ((u >> INDEX_BITS) as u8, u & INDEX_MASK)
}

#[inline]
pub(crate) fn get_segment(segment: u8) -> Option<&'static WebIdlRegistry> {
    if segment == SEG_BUILTIN && SEGMENTS[SEG_BUILTIN as usize].get().is_none() {
        register_segment(SEG_BUILTIN, &crate::native::builtin_registry::REGISTRY);
    }
    SEGMENTS.get(segment as usize)?.get().copied()
}

#[inline]
pub(crate) fn resolve_iface(
    raw: i32,
) -> Option<(&'static WebIdlRegistry, &'static IfaceDesc, u16)> {
    let (seg, idx) = decode_ref(raw);
    let reg = get_segment(seg)?;
    let iface = reg.ifaces.get(idx as usize)?;
    Some((reg, iface, idx as u16))
}

#[inline]
pub(crate) fn resolve_member(
    raw: i32,
) -> Option<(
    &'static WebIdlRegistry,
    &'static IfaceDesc,
    &'static MemberDesc,
)> {
    let (seg, idx) = decode_ref(raw);
    let reg = get_segment(seg)?;
    let member = reg.members.get(idx as usize)?;
    let iface = reg.ifaces.get(member.iface_id as usize)?;
    Some((reg, iface, member))
}

/// Iterate all currently registered `(segment_id, registry)` pairs in deterministic order.
pub(crate) fn iter_segments() -> impl Iterator<Item = (u8, &'static WebIdlRegistry)> {
    SEGMENTS
        .iter()
        .enumerate()
        .filter_map(|(i, cell)| cell.get().copied().map(|r| (i as u8, r)))
}
