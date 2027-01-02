//! Process-static WebIDL registry segments.
//!
//! Up to 8 static registry segments can be registered — either V8-bound
//! [`WebIdlRegistry`] segments (`SEG_BUILTIN` / tests) or engine-agnostic
//! [`TableWebIdlRegistry`] segments from `diting_webidl_tables` (`SEG_EMBEDDER`):
//! - Segment 0: built-in core interfaces (`DOMRect`/`DOMPoint`/`DOMException`, etc.)
//! - Segment 1: Chrome 157 static truth table (`diting_webidl_tables::tables_gen::REGISTRY`)
//! - Segments 2..7: reserved for tests or optional feature clusters
//!
//! Callback `data` encodes `(segment << 26) | local_index` into a positive
//! 29-bit integer — always a valid V8 Smi on both 32-bit and 64-bit targets,
//! supporting up to 67M interfaces and 67M members per segment.

use super::desc::{IfaceDesc, MemberDesc, TableWebIdlRegistry, WebIdlRegistry, WindowEntry};
use std::sync::OnceLock;

pub(crate) const MAX_SEGMENTS: usize = 8;
const INDEX_BITS: u32 = 26;
const INDEX_MASK: u32 = (1 << INDEX_BITS) - 1;

/// Either a V8-bound native segment (`WebIdlRegistry`) or a zero-V8 static
/// truth-table segment (`TableWebIdlRegistry` from `diting_webidl_tables`).
#[derive(Clone, Copy)]
pub enum SegmentReg {
    Native(&'static WebIdlRegistry),
    Table(&'static TableWebIdlRegistry),
}

impl From<&'static WebIdlRegistry> for SegmentReg {
    #[inline]
    fn from(reg: &'static WebIdlRegistry) -> Self {
        Self::Native(reg)
    }
}

impl From<&'static TableWebIdlRegistry> for SegmentReg {
    #[inline]
    fn from(reg: &'static TableWebIdlRegistry) -> Self {
        Self::Table(reg)
    }
}

impl SegmentReg {
    #[inline]
    pub fn ptr_eq(self, other: Self) -> bool {
        match (self, other) {
            (Self::Native(a), Self::Native(b)) => std::ptr::eq(a, b),
            (Self::Table(a), Self::Table(b)) => std::ptr::eq(a, b),
            _ => false,
        }
    }

    #[inline]
    pub fn ifaces_len(self) -> usize {
        match self {
            Self::Native(r) => r.ifaces.len(),
            Self::Table(r) => r.ifaces.len(),
        }
    }

    #[inline]
    pub fn iface_at(self, idx: usize) -> Option<IfaceDesc> {
        match self {
            Self::Native(r) => r.ifaces.get(idx).copied(),
            Self::Table(r) => r.ifaces.get(idx).map(IfaceDesc::from_table),
        }
    }

    #[inline]
    pub fn member_at(self, idx: usize) -> Option<MemberDesc> {
        match self {
            Self::Native(r) => r.members.get(idx).copied(),
            Self::Table(r) => r.members.get(idx).map(MemberDesc::from_table),
        }
    }

    #[inline]
    pub fn native_iface_at(self, idx: usize) -> Option<&'static IfaceDesc> {
        match self {
            Self::Native(r) => r.ifaces.get(idx),
            Self::Table(_) => None,
        }
    }

    #[inline]
    pub fn native_member_at(self, idx: usize) -> Option<&'static MemberDesc> {
        match self {
            Self::Native(r) => r.members.get(idx),
            Self::Table(_) => None,
        }
    }

    #[inline]
    pub fn window_order(self) -> &'static [WindowEntry] {
        match self {
            Self::Native(r) => r.window_order,
            Self::Table(r) => r.window_order,
        }
    }
}

static SEGMENTS: [OnceLock<SegmentReg>; MAX_SEGMENTS] = [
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

/// Register a `'static` [`WebIdlRegistry`] or [`TableWebIdlRegistry`] in `segment` (`0..8`).
///
/// Idempotent if called again with the exact same pointer; panics if a
/// different registry tries to overwrite an already-registered segment.
pub fn register_segment(segment: u8, reg: impl Into<SegmentReg>) {
    let reg = reg.into();
    let idx = segment as usize;
    assert!(idx < MAX_SEGMENTS, "webidl segment {segment} out of range");
    match SEGMENTS[idx].set(reg) {
        Ok(()) => {}
        Err(_) => {
            let existing = SEGMENTS[idx].get().copied().unwrap();
            assert!(
                existing.ptr_eq(reg),
                "webidl segment {segment} already registered with a different registry"
            );
        }
    }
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
pub(crate) fn get_segment(segment: u8) -> Option<SegmentReg> {
    if segment == SEG_BUILTIN && SEGMENTS[SEG_BUILTIN as usize].get().is_none() {
        register_segment(SEG_BUILTIN, &crate::native::builtin_registry::REGISTRY);
    } else if segment == SEG_EMBEDDER && SEGMENTS[SEG_EMBEDDER as usize].get().is_none() {
        register_segment(SEG_EMBEDDER, &crate::webapi::tables_gen::REGISTRY);
    }
    SEGMENTS.get(segment as usize)?.get().copied()
}

#[inline]
pub(crate) fn resolve_iface(raw: i32) -> Option<(SegmentReg, IfaceDesc, u16)> {
    let (seg, idx) = decode_ref(raw);
    let reg = get_segment(seg)?;
    let iface = reg.iface_at(idx as usize)?;
    Some((reg, iface, idx as u16))
}

#[inline]
pub(crate) fn resolve_member(raw: i32) -> Option<(SegmentReg, IfaceDesc, MemberDesc, u32)> {
    let (seg, idx) = decode_ref(raw);
    let reg = get_segment(seg)?;
    let member = reg.member_at(idx as usize)?;
    let iface = reg.iface_at(member.iface_id as usize)?;
    Some((reg, iface, member, idx))
}

/// Iterate over all registered `(segment_id, registry)` pairs in segment order.
pub(crate) fn iter_segments() -> impl Iterator<Item = (u8, SegmentReg)> {
    SEGMENTS
        .iter()
        .enumerate()
        .filter_map(|(i, cell)| cell.get().copied().map(|r| (i as u8, r)))
}
