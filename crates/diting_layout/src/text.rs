//! Real glyph measurement (render claim batch 3a).
//!
//! The word-leaf model (batch 2b) measured text with a deterministic
//! approximation (0.55em per ASCII char, 1.0em per CJK char, bold ×1.08).
//! This module replaces that with real advances read from actual font bytes
//! through `swash` — the same stack upstream obscura-render builds its text
//! engine on (cosmic-text fork + swash 0.2) — so text-derived rects become a
//! function of the fixture glyphs, not a guess. (The blitz cross-check this
//! paragraph used to justify — same fixture bytes on both engines, shaping
//! as the only delta — retired with the reference pipeline 2026-11-06.)
//!
//! Regenerate the fixtures with `scripts/make_font_fixture.py`.
//!
//! Batch 3b adds the paint half: [`FontBook::rasterize`] turns a run into an
//! RGBA tile (swash outline raster) with the baseline placed per parley 0.10's
//! quantized Chrome-style metrics — see [`baseline_offset`].
//!
//! Batch 4a adds the wrapped painter: [`FontBook::rasterize_wrapped`] reuses
//! the SAME greedy line breaker as the measure path ([`greedy_wrap`]) and
//! composes the lines into one tile whose box is exactly the box the measure
//! function reported — measure and paint share one wrap truth.

use rustc_hash::FxHashMap;
use std::cell::RefCell;
#[cfg(test)]
use std::sync::{Arc, Mutex, atomic::Ordering};

use super::face_bytes::FaceBytes;
use diting_swash::FontRef;
use diting_swash::proxy::MetricsProxy;
use diting_swash::shape::ShapeContext;

/// Which face a text segment shapes in: the primary bundle pair (weight
/// selected by `bold`), the bundled monospace face (single-weight, like the
/// emoji fallback), or one of the fallback tails — single-weight faces
/// where bold is the same face (as in browsers).
#[derive(Clone, Copy, PartialEq, Debug)]
enum FaceSel {
    Primary,
    Mono,
    Fallback(usize),
}

/// The embedded PDF face a shaped glyph belongs to (vector-text batch): the
/// primary pair by weight plus the monospace face. Fallback faces (emoji
/// color bitmaps) never get one — a run visiting a fallback stays raster.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Hash)]
pub enum PdfFace {
    Regular,
    Bold,
    Mono,
}

/// One shaped glyph positioned for the PDF text layer: glyph id in the
/// embedded face's own space (the writer embeds the exact same face bytes,
/// so ids need no remap), absolute x / baseline-relative y in px, the
/// shaped advance in px (feeds the CIDFont /W table), and the cluster's
/// source text on the cluster's first glyph only (ToUnicode CMap).
#[derive(Clone, Debug)]
pub struct PdfGlyph {
    pub gid: u16,
    pub x: f32,
    pub y: f32,
    pub advance: f32,
    pub face: PdfFace,
    pub unicode: String,
}

type AsciiMasks = ([u64; 2], [u64; 2], Option<[u64; 2]>);
type AdvanceCache = FxHashMap<(u64, u32, u8), FxHashMap<Box<str>, f32>>;

const ASCII_FLAG_UNSAFE: u8 = 1 << 0;
const ASCII_FLAG_LIG_FIRST: u8 = 1 << 1;
const ASCII_FLAG_LIG_SECOND: u8 = 1 << 2;

/// Precomputed bit-exact ASCII shaping table for one SFNT face (`0x20..=0x7E`):
/// captures post-GSUB (`SingleSubst`) unscaled advances, conservative ligature
/// pair triggers (`LigatureSubst`), and optional `95×95` GPOS `PairPos`
/// horizontal kerning adjustments (`vf1=X_ADVANCE, vf2=0`). Any face with AAT
/// shaping (`morx`/`kerx`/`kern`), variable axes (`fvar`), FeatureVariations,
/// or unsupported ASCII lookups safely returns `None` and falls back to swash.
pub(crate) struct AsciiFastTable {
    upem: u16,
    has_lig: bool,
    flags: [u8; 256],
    adv: [f32; 256],
    kern: Option<Box<[i16; 95 * 95]>>,
}

#[inline]
fn ot_u16(d: &[u8], off: usize) -> Option<u16> {
    let b = d.get(off..off.checked_add(2)?)?;
    Some(u16::from_be_bytes([b[0], b[1]]))
}

#[inline]
fn ot_u32(d: &[u8], off: usize) -> Option<u32> {
    let b = d.get(off..off.checked_add(4)?)?;
    Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

fn ot_coverage_index(data: &[u8], cov_off: usize, gid: u16) -> Option<u16> {
    let fmt = ot_u16(data, cov_off)?;
    let count = ot_u16(data, cov_off.checked_add(2)?)? as usize;
    let (mut lo, mut hi) = (0usize, count);
    while lo < hi {
        let mid = (lo + hi) / 2;
        if fmt == 1 {
            let g = ot_u16(data, cov_off.checked_add(4 + mid * 2)?)?;
            match gid.cmp(&g) {
                std::cmp::Ordering::Less => hi = mid,
                std::cmp::Ordering::Greater => lo = mid + 1,
                std::cmp::Ordering::Equal => return Some(mid as u16),
            }
        } else if fmt == 2 {
            let rec = cov_off.checked_add(4 + mid * 6)?;
            let (start, end) = (ot_u16(data, rec)?, ot_u16(data, rec + 2)?);
            if gid < start {
                hi = mid;
            } else if gid > end {
                lo = mid + 1;
            } else {
                return Some(ot_u16(data, rec + 4)?.wrapping_add(gid - start));
            }
        } else {
            return None;
        }
    }
    None
}

fn ot_class_def(data: &[u8], cd_off: usize, gid: u16) -> u16 {
    match ot_u16(data, cd_off).unwrap_or(0) {
        1 => {
            let (Some(start), Some(count)) = (ot_u16(data, cd_off + 2), ot_u16(data, cd_off + 4))
            else {
                return 0;
            };
            if gid >= start && (gid - start) < count {
                ot_u16(data, cd_off + 6 + (gid - start) as usize * 2).unwrap_or(0)
            } else {
                0
            }
        }
        2 => {
            let (mut lo, mut hi) = (0usize, ot_u16(data, cd_off + 2).unwrap_or(0) as usize);
            while lo < hi {
                let mid = (lo + hi) / 2;
                let rec = cd_off + 4 + mid * 6;
                let (Some(start), Some(end)) = (ot_u16(data, rec), ot_u16(data, rec + 2)) else {
                    return 0;
                };
                if gid < start {
                    hi = mid;
                } else if gid > end {
                    lo = mid + 1;
                } else {
                    return ot_u16(data, rec + 4).unwrap_or(0);
                }
            }
            0
        }
        _ => 0,
    }
}

/// Collect sorted unique lookup indices for `latn` (fallback `DFLT`) default
/// LangSys matching `active_tags` (plus requiredFeatureIndex), mirroring
/// `diting_swash`'s `Script::Latin`, `lang = None` feature selection.
fn ot_collect_lookups(table: &[u8], active_tags: &[[u8; 4]]) -> Option<(Vec<u16>, usize, bool)> {
    let (major, minor) = (ot_u16(table, 0)?, ot_u16(table, 2)?);
    if (major > 1 || minor >= 1) && ot_u32(table, 10)? != 0 {
        return None;
    }
    let (sl, fl, ll) = (
        ot_u16(table, 4)? as usize,
        ot_u16(table, 6)? as usize,
        ot_u16(table, 8)? as usize,
    );
    let sc = ot_u16(table, sl)? as usize;
    let mut script_off = None;
    'find_script: for want in [*b"latn", *b"DFLT"] {
        for i in 0..sc {
            let rec = sl.checked_add(2 + i * 6)?;
            if table.get(rec..rec + 4)? == want {
                script_off = Some(sl.checked_add(ot_u16(table, rec + 4)? as usize)?);
                break 'find_script;
            }
        }
    }
    let Some(soff) = script_off else {
        return Some((Vec::new(), ll, false));
    };
    let def_lang = ot_u16(table, soff)? as usize;
    if def_lang == 0 {
        return Some((Vec::new(), ll, false));
    }
    let ls = soff.checked_add(def_lang)?;
    let (req, fc, fcount) = (
        ot_u16(table, ls + 2)?,
        ot_u16(table, ls + 4)? as usize,
        ot_u16(table, fl)? as usize,
    );
    let mut lookups = Vec::new();
    let mut has_vrt2 = false;
    let mut visit_feat = |fi: u16, forced: bool| -> Option<()> {
        let fi = fi as usize;
        if fi >= fcount {
            return None;
        }
        let rec = fl.checked_add(2 + fi * 6)?;
        let tag = table.get(rec..rec + 4)?;
        if tag == b"vrt2" {
            has_vrt2 = true;
        }
        if forced || active_tags.iter().any(|t| t == tag) {
            let foff = fl.checked_add(ot_u16(table, rec + 4)? as usize)?;
            let lc = ot_u16(table, foff + 2)? as usize;
            for j in 0..lc {
                lookups.push(ot_u16(table, foff.checked_add(4 + j * 2)?)?);
            }
        }
        Some(())
    };
    if req != 0xFFFF {
        visit_feat(req, true)?;
    }
    for i in 0..fc {
        visit_feat(ot_u16(table, ls.checked_add(6 + i * 2)?)?, false)?;
    }
    lookups.sort_unstable();
    lookups.dedup();
    Some((lookups, ll, has_vrt2))
}

fn ot_record_kern(
    kern: &mut Option<Box<[i16; 95 * 95]>>,
    matched_pair: &mut Option<Box<[bool; 95 * 95]>>,
    slot: usize,
    xadv: Option<i16>,
) -> Option<()> {
    if let Some(mp) = matched_pair.as_deref_mut() {
        if mp[slot] {
            return Some(());
        }
        mp[slot] = true;
    }
    if let Some(dx) = xadv
        && dx != 0
    {
        let kt = kern.get_or_insert_with(|| Box::new([0i16; 95 * 95]));
        kt[slot] = kt[slot].checked_add(dx)?;
    }
    Some(())
}

impl AsciiFastTable {
    fn build(font: FontRef<'_>) -> Option<Self> {
        use diting_swash::tag_from_bytes as tag;
        // Reject AAT shaping, legacy `kern`, or variable fonts — fall back to swash.
        if font.table(tag(b"morx")).is_some()
            || font.table(tag(b"kerx")).is_some()
            || font.table(tag(b"kern")).is_some()
            || font.table(tag(b"fvar")).is_some()
        {
            return None;
        }
        let gm = font.glyph_metrics(&[]);
        let upem = gm.units_per_em();
        if upem == 0 {
            return None;
        }
        let cmap = font.charmap();
        let mut gids = [0u16; 95];
        let mut flags = [ASCII_FLAG_UNSAFE; 256];
        let mut has_lig = false;
        for (i, slot) in gids.iter_mut().enumerate() {
            let b = 0x20 + i;
            let gid = cmap.map(b as u8 as char);
            *slot = gid;
            if gid != 0 {
                flags[b] = 0;
            }
        }
        let gdef = font.table(tag(b"GDEF"));
        let mark_gdef_marks = |gids: &[u16; 95], flags: &mut [u8; 256]| {
            if let Some(gd) = gdef
                && let Some(classes) = ot_u16(gd, 4).map(usize::from)
                && classes != 0
            {
                for (i, &gid) in gids.iter().enumerate() {
                    if gid != 0 && ot_class_def(gd, classes, gid) == 3 {
                        flags[0x20 + i] |= ASCII_FLAG_UNSAFE;
                    }
                }
            }
        };
        mark_gdef_marks(&gids, &mut flags);

        let mut gsub_has_vrt2 = false;
        if let Some(gsub) = font.table(tag(b"GSUB")) {
            const GSUB_TAGS: [[u8; 4]; 11] = [
                *b"calt", *b"ccmp", *b"clig", *b"liga", *b"locl", *b"rvrn", *b"curs", *b"dist",
                *b"kern", *b"mark", *b"mkmk",
            ];
            let (lookups, ll, has_vrt2) = ot_collect_lookups(gsub, &GSUB_TAGS)?;
            gsub_has_vrt2 = has_vrt2;
            let lcount = ot_u16(gsub, ll)? as usize;
            for li in lookups {
                if (li as usize) >= lcount {
                    return None;
                }
                let loff = ll.checked_add(ot_u16(gsub, ll + 2 + li as usize * 2)? as usize)?;
                let (ltype, sub_count) = (ot_u16(gsub, loff)?, ot_u16(gsub, loff + 4)? as usize);
                let mut applied = [false; 95];
                for s in 0..sub_count {
                    let mut soff = loff.checked_add(ot_u16(gsub, loff + 6 + s * 2)? as usize)?;
                    let mut stype = ltype;
                    if stype == 7 {
                        if ot_u16(gsub, soff)? != 1 {
                            return None;
                        }
                        stype = ot_u16(gsub, soff + 2)?;
                        soff = soff.checked_add(ot_u32(gsub, soff + 4)? as usize)?;
                    }
                    let cov = soff.checked_add(ot_u16(gsub, soff + 2)? as usize)?;
                    match stype {
                        1 => {
                            let fmt = ot_u16(gsub, soff)?;
                            for (gid, done) in gids.iter_mut().zip(&mut applied) {
                                if *gid == 0 || *done {
                                    continue;
                                }
                                let Some(ci) = ot_coverage_index(gsub, cov, *gid) else {
                                    continue;
                                };
                                match fmt {
                                    1 => {
                                        *gid =
                                            gid.wrapping_add_signed(ot_u16(gsub, soff + 4)? as i16);
                                        *done = true;
                                    }
                                    2 if ci < ot_u16(gsub, soff + 4)? => {
                                        *gid = ot_u16(gsub, soff + 6 + ci as usize * 2)?;
                                        *done = true;
                                    }
                                    2 => {}
                                    _ => return None,
                                }
                            }
                        }
                        4 => {
                            if ot_u16(gsub, soff)? != 1 {
                                return None;
                            }
                            let set_count = ot_u16(gsub, soff + 4)?;
                            for (i, &g1) in gids.iter().enumerate() {
                                let Some(ci) = (g1 != 0)
                                    .then(|| ot_coverage_index(gsub, cov, g1))
                                    .flatten()
                                else {
                                    continue;
                                };
                                if ci >= set_count {
                                    return None;
                                }
                                let lset =
                                    soff.checked_add(
                                        ot_u16(gsub, soff + 6 + ci as usize * 2)? as usize
                                    )?;
                                for k in 0..ot_u16(gsub, lset)? as usize {
                                    let lig =
                                        lset.checked_add(ot_u16(gsub, lset + 2 + k * 2)? as usize)?;
                                    if ot_u16(gsub, lig + 2)? < 2 {
                                        flags[0x20 + i] |= ASCII_FLAG_UNSAFE;
                                    } else {
                                        let comp0 = ot_u16(gsub, lig + 4)?;
                                        for (j, &g2) in gids.iter().enumerate() {
                                            if g2 == comp0 {
                                                flags[0x20 + i] |= ASCII_FLAG_LIG_FIRST;
                                                flags[0x20 + j] |= ASCII_FLAG_LIG_SECOND;
                                                has_lig = true;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        2 | 3 => {
                            for (i, &gid) in gids.iter().enumerate() {
                                if gid != 0 && ot_coverage_index(gsub, cov, gid).is_some() {
                                    flags[0x20 + i] |= ASCII_FLAG_UNSAFE;
                                }
                            }
                        }
                        _ => return None,
                    }
                }
            }
            mark_gdef_marks(&gids, &mut flags);
        }

        let mut adv = [0.0f32; 256];
        for (i, &g) in gids.iter().enumerate() {
            if g != 0 {
                adv[0x20 + i] = gm.advance_width(g);
            }
        }

        let mut kern: Option<Box<[i16; 95 * 95]>> = None;
        if let Some(gpos) = font.table(tag(b"GPOS")) {
            const GPOS_TAGS: [[u8; 4]; 14] = [
                *b"calt", *b"ccmp", *b"clig", *b"liga", *b"locl", *b"rvrn", *b"curs", *b"dist",
                *b"kern", *b"mark", *b"mkmk", *b"vrt2", *b"rtlm", *b"vert",
            ];
            let tags = if gsub_has_vrt2 {
                &GPOS_TAGS[..13]
            } else {
                &GPOS_TAGS[..]
            };
            let (lookups, ll, _) = ot_collect_lookups(gpos, tags)?;
            let lcount = ot_u16(gpos, ll)? as usize;
            for li in lookups {
                if (li as usize) >= lcount {
                    return None;
                }
                let loff = ll.checked_add(ot_u16(gpos, ll + 2 + li as usize * 2)? as usize)?;
                let (ltype, sub_count) = (ot_u16(gpos, loff)?, ot_u16(gpos, loff + 4)? as usize);
                let mut matched_pair: Option<Box<[bool; 95 * 95]>> = None;
                for s in 0..sub_count {
                    let mut soff = loff.checked_add(ot_u16(gpos, loff + 6 + s * 2)? as usize)?;
                    let mut stype = ltype;
                    if stype == 9 {
                        if ot_u16(gpos, soff)? != 1 {
                            return None;
                        }
                        stype = ot_u16(gpos, soff + 2)?;
                        soff = soff.checked_add(ot_u32(gpos, soff + 4)? as usize)?;
                    }
                    let cov = soff.checked_add(ot_u16(gpos, soff + 2)? as usize)?;
                    match stype {
                        2 => {
                            let (fmt, vf1, vf2) = (
                                ot_u16(gpos, soff)?,
                                ot_u16(gpos, soff + 4)?,
                                ot_u16(gpos, soff + 6)?,
                            );
                            if (vf1 & !0x0004) != 0 || vf2 != 0 {
                                if gids
                                    .iter()
                                    .any(|&g| g != 0 && ot_coverage_index(gpos, cov, g).is_some())
                                {
                                    return None;
                                }
                                continue;
                            }
                            let has_xadv = (vf1 & 0x0004) != 0;
                            let vsize = (vf1.count_ones() as usize + vf2.count_ones() as usize) * 2;
                            if sub_count > 1 && matched_pair.is_none() {
                                matched_pair = Some(Box::new([false; 95 * 95]));
                            }
                            match fmt {
                                1 => {
                                    let pset_count = ot_u16(gpos, soff + 8)?;
                                    let rec_size = 2 + vsize;
                                    for (i, &g1) in gids.iter().enumerate() {
                                        let Some(ci) = (g1 != 0)
                                            .then(|| ot_coverage_index(gpos, cov, g1))
                                            .flatten()
                                        else {
                                            continue;
                                        };
                                        if ci >= pset_count {
                                            return None;
                                        }
                                        let pset = soff.checked_add(ot_u16(
                                            gpos,
                                            soff + 10 + ci as usize * 2,
                                        )?
                                            as usize)?;
                                        let pv_count = ot_u16(gpos, pset)? as usize;
                                        for (j, &g2) in gids.iter().enumerate() {
                                            if g2 == 0 {
                                                continue;
                                            }
                                            let (mut lo, mut hi, mut found) = (0, pv_count, None);
                                            while lo < hi {
                                                let mid = (lo + hi) / 2;
                                                let roff = pset.checked_add(2 + mid * rec_size)?;
                                                match g2.cmp(&ot_u16(gpos, roff)?) {
                                                    std::cmp::Ordering::Less => hi = mid,
                                                    std::cmp::Ordering::Greater => lo = mid + 1,
                                                    std::cmp::Ordering::Equal => {
                                                        found = Some(roff);
                                                        break;
                                                    }
                                                }
                                            }
                                            if let Some(roff) = found {
                                                let dx = if has_xadv {
                                                    Some(ot_u16(gpos, roff + 2)? as i16)
                                                } else {
                                                    None
                                                };
                                                ot_record_kern(
                                                    &mut kern,
                                                    &mut matched_pair,
                                                    i * 95 + j,
                                                    dx,
                                                )?;
                                            }
                                        }
                                    }
                                }
                                2 => {
                                    let cd1 = soff.checked_add(ot_u16(gpos, soff + 8)? as usize)?;
                                    let cd2 = soff.checked_add(ot_u16(gpos, soff + 10)? as usize)?;
                                    let c1_count = ot_u16(gpos, soff + 12)? as usize;
                                    let c2_count = ot_u16(gpos, soff + 14)? as usize;
                                    let mut c2_of = [0usize; 95];
                                    for (slot, &g) in c2_of.iter_mut().zip(&gids) {
                                        if g != 0 {
                                            *slot = ot_class_def(gpos, cd2, g) as usize;
                                        }
                                    }
                                    for (i, &g1) in gids.iter().enumerate() {
                                        if g1 == 0 || ot_coverage_index(gpos, cov, g1).is_none() {
                                            continue;
                                        }
                                        let c1 = ot_class_def(gpos, cd1, g1) as usize;
                                        if c1 >= c1_count {
                                            continue;
                                        }
                                        for (j, (&g2, &c2)) in gids.iter().zip(&c2_of).enumerate() {
                                            if g2 == 0 || c2 >= c2_count {
                                                continue;
                                            }
                                            let dx = if has_xadv {
                                                let roff = soff.checked_add(
                                                    16 + (c1 * c2_count + c2) * vsize,
                                                )?;
                                                Some(ot_u16(gpos, roff)? as i16)
                                            } else {
                                                None
                                            };
                                            ot_record_kern(
                                                &mut kern,
                                                &mut matched_pair,
                                                i * 95 + j,
                                                dx,
                                            )?;
                                        }
                                    }
                                }
                                _ => return None,
                            }
                        }
                        1 | 3 | 4 | 5 | 6 => {
                            for (i, &gid) in gids.iter().enumerate() {
                                if gid != 0 && ot_coverage_index(gpos, cov, gid).is_some() {
                                    flags[0x20 + i] |= ASCII_FLAG_UNSAFE;
                                }
                            }
                        }
                        _ => return None,
                    }
                }
            }
        }

        Some(Self {
            upem,
            has_lig,
            flags,
            adv,
            kern,
        })
    }

    /// Single-pass bit-exact ASCII shaping width using fused `[u8; 256]` flags
    /// and `[f32; 256]` advance LUTs (zero range/bounds checks, exact per-glyph
    /// IEEE-754 accumulation order matching `diting_swash`).
    #[inline]
    pub(crate) fn advance_width(&self, bytes: &[u8], font_size: f32) -> Option<f32> {
        let len = bytes.len();
        if len == 0 {
            return Some(0.0);
        }
        let b0 = bytes[0];
        let f0 = self.flags[b0 as usize];
        if (f0 & ASCII_FLAG_UNSAFE) != 0 {
            return None;
        }
        let scale = font_size / self.upem as f32;
        if len == 1 {
            return Some(self.adv[b0 as usize] * scale);
        }
        if let Some(kern) = self.kern.as_deref() {
            let mut total = 0.0f32;
            let mut prev_b = b0;
            let mut prev_lig = (f0 & ASCII_FLAG_LIG_FIRST) != 0;
            for &b in &bytes[1..] {
                let f = self.flags[b as usize];
                if (f & ASCII_FLAG_UNSAFE) != 0 || (prev_lig && (f & ASCII_FLAG_LIG_SECOND) != 0) {
                    return None;
                }
                prev_lig = (f & ASCII_FLAG_LIG_FIRST) != 0;
                let p = (prev_b - 0x20) as usize;
                let c = (b - 0x20) as usize;
                total += (kern[p * 95 + c] as f32 + self.adv[prev_b as usize]) * scale;
                prev_b = b;
            }
            total += self.adv[prev_b as usize] * scale;
            return Some(total);
        }
        let mut total = self.adv[b0 as usize] * scale;
        if !self.has_lig {
            for &b in &bytes[1..] {
                if (self.flags[b as usize] & ASCII_FLAG_UNSAFE) != 0 {
                    return None;
                }
                total += self.adv[b as usize] * scale;
            }
        } else {
            let mut prev_lig = (f0 & ASCII_FLAG_LIG_FIRST) != 0;
            for &b in &bytes[1..] {
                let f = self.flags[b as usize];
                if (f & ASCII_FLAG_UNSAFE) != 0 || (prev_lig && (f & ASCII_FLAG_LIG_SECOND) != 0) {
                    return None;
                }
                prev_lig = (f & ASCII_FLAG_LIG_FIRST) != 0;
                total += self.adv[b as usize] * scale;
            }
        }
        Some(total)
    }
}

/// A regular/bold face pair loaded from raw TTF/OTF bytes.
///
/// Deliberately minimal: one family, two weights, index-0 face. Weight
/// matching beyond the pair (500, 800, …) snaps to the nearer face, which is
/// also all the cross-check fixtures exercise. The optional monospace face
/// serves `font-family: monospace` runs (see [`FontBook::with_mono`]);
/// fallback faces (emoji batch) carry codepoints the pair lacks — see
/// [`FaceSel`].
pub struct FontBook {
    regular: FaceBytes,
    bold: FaceBytes,
    mono: Option<FaceBytes>,
    fallbacks: Vec<FaceBytes>,
    /// Han-slot classification of the faces (#139): the primary pair's and,
    /// parallel to `fallbacks`, each tail's. Pure functions of the bytes, so
    /// they ride construction like the fingerprint. `None` = the face claims
    /// no slot and never outranks the plain per-char cascade.
    primary_slot: Option<han::HanSlot>,
    fallback_slots: Vec<Option<han::HanSlot>>,
    /// Content hash of all face bytes — the raster cache's book identity.
    /// Rasters are pure functions of (faces, text, size, bold, color, wrap,
    /// line height), so two books with identical bytes may share cache
    /// entries and books with different bytes must not; the hash is computed
    /// once at construction, which is once per process for the production
    /// book ([`crate::diting_fonts::font_book`] caches its instance).
    fingerprint: u64,
    /// swash cache identity of each face, made once (see `font_ref`).
    keys: std::sync::OnceLock<Vec<(usize, usize, u32, diting_swash::CacheKey)>>,
    /// 128-bit ASCII coverage bitmasks `[regular, bold, mono]` computed once
    /// so pure-ASCII runs bypass `segments()` cmap walks and heap Vecs.
    ascii_caps: std::sync::OnceLock<AsciiMasks>,
    /// Cached unscaled vertical metrics `[regular, bold]` as
    /// `(ascent/upem, descent.abs()/upem, leading.abs()/upem)` so
    /// `FontBook::metrics` avoids re-parsing TTF tables on every text leaf.
    primary_metrics_norm: std::sync::OnceLock<[Option<(f32, f32, f32)>; 2]>,
    /// Cached normal line-height ratios `[regular, bold]` directly on `FontBook`
    /// (1 atomic load vs TLS `RefCell<FxHashMap>` lookup per `normal_line_height`).
    normal_lh_ratios: std::sync::OnceLock<[f64; 2]>,
    /// Precomputed bit-exact ASCII shaping tables `[regular, bold, mono]`
    /// avoiding `diting_swash` + TLS cache overhead on printable ASCII words.
    ascii_fast: std::sync::OnceLock<[Option<AsciiFastTable>; 3]>,
}

/// Hash a book's whole face set into the cache identity (see
/// [`FontBook::fingerprint`]).
fn face_fingerprint(
    regular: &[u8],
    bold: &[u8],
    mono: Option<&[u8]>,
    fallbacks: &[FaceBytes],
) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    regular.hash(&mut h);
    bold.hash(&mut h);
    mono.hash(&mut h);
    for f in fallbacks {
        f.hash(&mut h);
    }
    h.finish()
}

thread_local! {
    /// Reused across calls as swash's docs recommend; shaping state is not
    /// thread-safe so it lives in a thread-local.
    static SHAPE_CTX: RefCell<ShapeContext> = RefCell::new(ShapeContext::new());
    /// Bounded thread-local shaped-advance cache for short repeated tokens
    /// (UI labels, spaces, CJK glyphs, digits), bucketed by
    /// `(book_fingerprint, font_size_bits, flags)` so lookups take `&str`
    /// with zero allocation.
    static ADVANCE_CACHE: RefCell<AdvanceCache> = RefCell::new(FxHashMap::default());
}

const ADVANCE_CACHE_BUCKET_MAX: usize = 16_384;
const ADVANCE_CACHE_BUCKETS_MAX: usize = 128;

/// Reset thread-local text shaping, outline scaling, web-font, text-source,
/// grid-track expression, and scrollbar scratch caches on the current thread
/// so exited/idle session threads release their heap buffers before memory
/// reclamation runs.
pub fn clear_thread_text_caches() {
    SHAPE_CTX.with(|ctx| {
        *ctx.borrow_mut() = ShapeContext::new();
    });
    ADVANCE_CACHE.with(|cache| {
        let mut m = cache.borrow_mut();
        m.clear();
        m.shrink_to_fit();
    });
    wrap::clear_run_tokens_cache();
    raster::clear_scale_ctx();
    crate::web_fonts::clear_thread_caches();
    crate::text_src::clear_thread_caches();
    crate::style_map::clear_thread_caches();
    crate::scrollbars::reset();
}

/// Thresholded cross-suite trim of thread-local text shaping/token caches and
/// global text raster cache on iframe teardown: keeps small single-suite
/// working sets warm while preventing multi-suite RSS growth.
pub fn trim_thread_text_caches() {
    const ADVANCE_TRIM_BUCKETS: usize = 32;
    const ADVANCE_TRIM_ENTRIES: usize = 24_576;
    const RASTER_TRIM_BYTES: usize = 4 * 1024 * 1024;
    ADVANCE_CACHE.with(|cache| {
        let should_clear = {
            let m = cache.borrow();
            m.len() > ADVANCE_TRIM_BUCKETS
                || m.values().map(FxHashMap::len).sum::<usize>() > ADVANCE_TRIM_ENTRIES
        };
        if should_clear {
            let mut m = cache.borrow_mut();
            m.clear();
            m.shrink_to_fit();
        }
    });
    wrap::trim_run_tokens_cache();
    crate::web_fonts::trim_thread_caches();
    raster::trim_raster_cache_if_above(RASTER_TRIM_BYTES);
}

impl FontBook {
    /// Load a book from TTF/OTF bytes. Returns `None` if either face fails
    /// to parse (truncated file, wrong magic, …).
    pub fn from_pairs(regular: impl Into<FaceBytes>, bold: impl Into<FaceBytes>) -> Option<Self> {
        let regular = regular.into();
        let bold = bold.into();
        if FontRef::from_index(&regular, 0).is_none() || FontRef::from_index(&bold, 0).is_none() {
            return None;
        }
        let fingerprint = face_fingerprint(&regular, &bold, None, &[]);
        let primary_slot = han::face_han_slot(&regular);
        Some(Self {
            regular,
            bold,
            mono: None,
            fallbacks: Vec::new(),
            primary_slot,
            fallback_slots: Vec::new(),
            fingerprint,
            keys: std::sync::OnceLock::new(),
            ascii_caps: std::sync::OnceLock::new(),
            primary_metrics_norm: std::sync::OnceLock::new(),
            normal_lh_ratios: std::sync::OnceLock::new(),
            ascii_fast: std::sync::OnceLock::new(),
        })
    }

    /// Content fingerprint over all installed faces (used to key caches).
    #[inline]
    pub(crate) fn fingerprint(&self) -> u64 {
        self.fingerprint
    }

    /// Append single-weight fallback faces (emoji batch): unparseable bytes
    /// drop silently, parseable ones join the tail in order. A char the
    /// primary pair doesn't map resolves through the first fallback that
    /// covers it; measure and paint segment identically, so a mixed
    /// "text 🚀 text" run advances the same bytes it rasterizes.
    pub fn with_fallbacks(self, faces: Vec<Vec<u8>>) -> Self {
        self.with_fallback_faces(faces.into_iter().map(FaceBytes::from).collect())
    }

    /// [`Self::with_fallbacks`] over faces that may be memory-mapped.
    pub fn with_fallback_faces(mut self, faces: Vec<FaceBytes>) -> Self {
        let kept: Vec<FaceBytes> = faces
            .into_iter()
            .filter(|b| FontRef::from_index(b, 0).is_some())
            .collect();
        // Slots stay parallel to the faces (#139) — classify exactly the
        // bytes that joined.
        self.fallback_slots
            .extend(kept.iter().map(|b| han::face_han_slot(b)));
        self.fallbacks.extend(kept);
        self.fingerprint = face_fingerprint(
            &self.regular,
            &self.bold,
            self.mono.as_deref(),
            &self.fallbacks,
        );
        self.keys = std::sync::OnceLock::new();
        self.ascii_caps = std::sync::OnceLock::new();
        self.primary_metrics_norm = std::sync::OnceLock::new();
        self.normal_lh_ratios = std::sync::OnceLock::new();
        self.ascii_fast = std::sync::OnceLock::new();
        self
    }

    /// Install the bundled monospace face (mono batch): single-weight, like
    /// the fallbacks — a `bold: true` mono run shapes the same face. Books
    /// without a usable mono face (cross-check fixture books; unparseable
    /// bytes drop silently, the `with_fallbacks` posture) render `monospace`
    /// runs with the primary pair: the exact pre-batch behavior, so the
    /// routing is invisible wherever no mono face is loaded.
    pub fn with_mono(mut self, bytes: impl Into<FaceBytes>) -> Self {
        let bytes = bytes.into();
        if FontRef::from_index(&bytes, 0).is_some() {
            self.mono = Some(bytes);
        }
        self.fingerprint = face_fingerprint(
            &self.regular,
            &self.bold,
            self.mono.as_deref(),
            &self.fallbacks,
        );
        self.keys = std::sync::OnceLock::new();
        self.ascii_caps = std::sync::OnceLock::new();
        self.primary_metrics_norm = std::sync::OnceLock::new();
        self.normal_lh_ratios = std::sync::OnceLock::new();
        self.ascii_fast = std::sync::OnceLock::new();
        self
    }

    fn ascii_masks(&self) -> &AsciiMasks {
        self.ascii_caps.get_or_init(|| {
            let build = |bytes: &[u8]| -> [u64; 2] {
                let mut mask = [0u64; 2];
                if let Some(font) = self.font_ref(bytes) {
                    let cmap = font.charmap();
                    for b in 0u8..128u8 {
                        if cmap.map(b as char) != 0 {
                            mask[(b >> 6) as usize] |= 1u64 << (b & 63);
                        }
                    }
                }
                mask
            };
            (
                build(&self.regular),
                build(&self.bold),
                self.mono.as_deref().map(build),
            )
        })
    }

    #[inline]
    fn ascii_single_face(&self, text: &str, bold: bool, mono: bool) -> Option<&[u8]> {
        if !text.is_ascii() {
            return None;
        }
        let (reg_m, bold_m, mono_m) = self.ascii_masks();
        if mono
            && let Some(mm) = mono_m
            && text
                .as_bytes()
                .iter()
                .all(|&b| (mm[(b >> 6) as usize] & (1u64 << (b & 63))) != 0)
        {
            return self.mono.as_deref();
        }
        let pm = if bold { bold_m } else { reg_m };
        if text
            .as_bytes()
            .iter()
            .all(|&b| (pm[(b >> 6) as usize] & (1u64 << (b & 63))) != 0)
        {
            return Some(self.face(bold));
        }
        None
    }

    /// Whether any fallback face is loaded (the rasterizers' color-layer
    /// allocation gate — empty books keep the pre-emoji allocation profile).
    pub fn has_fallbacks(&self) -> bool {
        !self.fallbacks.is_empty()
    }

    /// The swash font for one of this book's faces. swash keys its shaping
    /// caches (the OpenType feature tables, by far the costliest part of
    /// shaping a word) on `FontRef::key`, and `FontRef::from_index` mints a
    /// fresh key on every call - so a ref made per word never hit and the
    /// tables were rebuilt per word (~60% of a full layout, #308). One key per
    /// face, made once.
    fn font_ref<'a>(&'a self, bytes: &'a [u8]) -> Option<FontRef<'a>> {
        let table = self.keys.get_or_init(|| {
            let faces = [
                Some(&self.regular[..]),
                Some(&self.bold[..]),
                self.mono.as_deref(),
            ];
            faces
                .into_iter()
                .flatten()
                .chain(self.fallbacks.iter().map(|f| &f[..]))
                .filter_map(|b| {
                    FontRef::from_index(b, 0)
                        .map(|f| (b.as_ptr() as usize, b.len(), f.offset, f.key))
                })
                .collect()
        });
        let at = bytes.as_ptr() as usize;
        match table
            .iter()
            .find(|(p, l, ..)| *p == at && *l == bytes.len())
        {
            Some(&(_, _, offset, key)) => Some(FontRef {
                data: bytes,
                offset,
                key,
            }),
            None => FontRef::from_index(bytes, 0),
        }
    }

    fn face(&self, bold: bool) -> &[u8] {
        if bold { &self.bold } else { &self.regular }
    }

    fn face_bytes(&self, sel: FaceSel, bold: bool) -> &[u8] {
        match sel {
            FaceSel::Primary => self.face(bold),
            // Minted only when the mono face parsed (see `segments`); bold
            // resolves to the same single-weight face.
            FaceSel::Mono => self.mono.as_deref().expect("mono sel without a mono face"),
            FaceSel::Fallback(i) => &self.fallbacks[i],
        }
    }

    /// Split `text` into consecutive same-face segments (emoji batch): a
    /// char maps to the mono face first when the run is mono and it's
    /// covered, then to the primary pair when its cmap covers it, else to
    /// the first fallback that does, else back to primary (.notdef — exactly
    /// the pre-fallback behavior for still-uncovered chars). Boundary
    /// kerning between segments is lost, but a fallback boundary only ever
    /// separates scripts — never a kerned pair.
    ///
    /// #139 (Han unification): with `han`, unified ideographs route to the
    /// first same-slot face that covers them BEFORE the plain cascade — the
    /// primary pair counts as the SC slot it is. No slot preference, no
    /// matching face, or a non-ideograph char: the order below is exactly
    /// the pre-#139 cascade, so zh pages and lang-less runs are unchanged
    /// glyph-for-glyph.
    fn segments<'a>(
        &self,
        text: &'a str,
        bold: bool,
        mono: bool,
        han: Option<han::HanSlot>,
    ) -> Vec<(FaceSel, &'a str)> {
        // Parse each candidate face once per call — the cmap probes below run
        // per char, and re-parsing a face (table-directory walk) per char
        // would dominate measurement on long pages.
        let primary = self.font_ref(self.face(bold));
        let mono_face = if mono {
            self.mono.as_deref().and_then(|b| self.font_ref(b))
        } else {
            None
        };
        let mut fallbacks: Option<Vec<Option<FontRef<'_>>>> = None;
        let covers = |f: Option<FontRef<'_>>, ch: char| -> bool {
            // GlyphId is a plain u16 alias; 0 is .notdef.
            f.map(|f| f.charmap().map(ch) != 0).unwrap_or(false)
        };
        let mut out: Vec<(FaceSel, &str)> = Vec::new();
        let mut start = 0usize;
        let mut cur: Option<FaceSel> = None;
        for (i, ch) in text.char_indices() {
            // A variation selector (U+FE00..=U+FE0F) is default-ignorable:
            // it only modifies the presentation of the base before it. It
            // rides that base's face when the face maps it — a covered VS
            // is conventionally zero-width and can drive GSUB presentation
            // choice (Mongolian FVS). Otherwise it is dropped: picked on
            // its own it fell to another face's .notdef and measured a
            // full em of phantom advance (archify #91, the engine twin),
            // and even riding, an unmapped selector shapes as .notdef.
            if matches!(ch, '\u{FE00}'..='\u{FE0F}') {
                if let Some(sel) = cur {
                    let covered = match sel {
                        FaceSel::Primary => covers(primary, ch),
                        FaceSel::Mono => covers(mono_face, ch),
                        FaceSel::Fallback(idx) => {
                            let fbs = fallbacks.get_or_insert_with(|| {
                                self.fallbacks.iter().map(|b| self.font_ref(b)).collect()
                            });
                            covers(fbs[idx], ch)
                        }
                    };
                    if covered {
                        continue;
                    }
                    out.push((sel, &text[start..i]));
                }
                start = i + ch.len_utf8();
                cur = None;
                continue;
            }
            let sel = if covers(mono_face, ch) {
                FaceSel::Mono
            } else {
                let mut picked = None;
                if let Some(slot) = han
                    && han::is_han_ideograph(ch)
                {
                    if self.primary_slot == Some(slot) && covers(primary, ch) {
                        picked = Some(FaceSel::Primary);
                    } else {
                        let fbs = fallbacks.get_or_insert_with(|| {
                            self.fallbacks.iter().map(|b| self.font_ref(b)).collect()
                        });
                        for (fi, f) in fbs.iter().enumerate() {
                            if self.fallback_slots.get(fi) == Some(&Some(slot)) && covers(*f, ch) {
                                picked = Some(FaceSel::Fallback(fi));
                                break;
                            }
                        }
                    }
                }
                if let Some(sel) = picked {
                    sel
                } else if covers(primary, ch) {
                    FaceSel::Primary
                } else {
                    let fbs = fallbacks.get_or_insert_with(|| {
                        self.fallbacks.iter().map(|b| self.font_ref(b)).collect()
                    });
                    fbs.iter()
                        .enumerate()
                        .find_map(|(fi, f)| covers(*f, ch).then_some(FaceSel::Fallback(fi)))
                        .unwrap_or(FaceSel::Primary)
                }
            };
            match cur {
                Some(prev) if prev == sel => continue,
                Some(prev) => {
                    out.push((prev, &text[start..i]));
                    start = i;
                    cur = Some(sel);
                }
                None => cur = Some(sel),
            }
        }
        if let Some(prev) = cur {
            out.push((prev, &text[start..]));
        }
        out
    }

    #[inline]
    fn ascii_fast_tables(&self) -> &[Option<AsciiFastTable>; 3] {
        self.ascii_fast.get_or_init(|| {
            [
                self.font_ref(&self.regular).and_then(AsciiFastTable::build),
                self.font_ref(&self.bold).and_then(AsciiFastTable::build),
                self.mono
                    .as_deref()
                    .and_then(|b| self.font_ref(b))
                    .and_then(AsciiFastTable::build),
            ]
        })
    }

    #[inline]
    pub(crate) fn ascii_fast_table(&self, bold: bool, mono: bool) -> Option<&AsciiFastTable> {
        let tables = self.ascii_fast_tables();
        let slot = if mono && self.mono.is_some() {
            2
        } else {
            usize::from(bold)
        };
        tables[slot].as_ref()
    }

    #[inline]
    fn ascii_fast_advance(
        &self,
        text: &str,
        font_size: f32,
        bold: bool,
        mono: bool,
    ) -> Option<f32> {
        self.ascii_fast_table(bold, mono)
            .and_then(|t| t.advance_width(text.as_bytes(), font_size))
    }

    /// Shaped advance of `text` at `font_size`, in px. Kerning (GPOS) and
    /// ligatures apply; CJK comes out at one full-width advance per glyph.
    /// `han` is the run's Han slot from its lang (#139) — `None` shapes the
    /// plain cascade.
    pub fn advance_width(
        &self,
        text: &str,
        font_size: f32,
        bold: bool,
        mono: bool,
        han: Option<han::HanSlot>,
    ) -> f32 {
        // #120: font-size 0 is the whitespace-killing idiom (Fusion sets it
        // on `.next-input` and its icon `<i>`s inherit) and must measure
        // nothing. rustybuzz treats size 0 as "unset" and shapes at the raw
        // upem scale instead, so a single 'x' came back ~500 px and PUA
        // icon glyphs ~1000+ — every select arrow on the Tmall publish page
        // blew its 1px table-cell trick out to 2178 px. Same guard in
        // `pdf_shape` and `blit_line`.
        if font_size <= 0.0 || text.is_empty() {
            return 0.0;
        }
        if let Some(w) = crate::web_fonts::try_advance_width(text, font_size) {
            return w;
        }
        // Ultra-fast bit-exact ASCII shaping path: handles printable ASCII
        // without touching `ADVANCE_CACHE` or `diting_swash::ShapeContext`.
        if let Some(w) = self.ascii_fast_advance(text, font_size, bold, mono) {
            return w;
        }
        // `try_advance_width` already returned `None`, so this run shapes purely
        // in `FontBook` and is unaffected by unrelated `@font-face` entries.
        let cacheable = text.len() <= 64;
        let flags: u8 =
            u8::from(bold) | (u8::from(mono) << 1) | (han.map_or(0, |h| (h as u8 + 1) << 2));
        let fs_bits = font_size.to_bits();
        if cacheable
            && let Some(hit) = ADVANCE_CACHE.with(|c| {
                c.borrow()
                    .get(&(self.fingerprint, fs_bits, flags))
                    .and_then(|bucket| bucket.get(text))
                    .copied()
            })
        {
            return hit;
        }
        let mut total = 0.0f32;
        if let Some(bytes) = self.ascii_single_face(text, bold, mono) {
            if let Some(font) = self.font_ref(bytes) {
                SHAPE_CTX.with_borrow_mut(|ctx| {
                    let mut shaper = ctx.builder(font).size(font_size).build();
                    shaper.add_str(text);
                    shaper.shape_with(|cluster| total += cluster.advance());
                });
            }
        } else if !mono
            && han.is_none()
            && let Some(primary) = self.font_ref(self.face(bold))
            && {
                let cmap = primary.charmap();
                text.chars()
                    .all(|ch| !matches!(ch, '\u{FE00}'..='\u{FE0F}') && cmap.map(ch) != 0)
            }
        {
            SHAPE_CTX.with_borrow_mut(|ctx| {
                let mut shaper = ctx.builder(primary).size(font_size).build();
                shaper.add_str(text);
                shaper.shape_with(|cluster| total += cluster.advance());
            });
        } else {
            for (sel, seg) in self.segments(text, bold, mono, han) {
                let bytes = self.face_bytes(sel, bold);
                let Some(font) = self.font_ref(bytes) else {
                    continue;
                };
                SHAPE_CTX.with_borrow_mut(|ctx| {
                    let mut shaper = ctx.builder(font).size(font_size).build();
                    shaper.add_str(seg);
                    shaper.shape_with(|cluster| total += cluster.advance());
                });
            }
        }
        if cacheable {
            ADVANCE_CACHE.with(|c| {
                let mut outer = c.borrow_mut();
                if outer.len() >= ADVANCE_CACHE_BUCKETS_MAX
                    && !outer.contains_key(&(self.fingerprint, fs_bits, flags))
                {
                    outer.clear();
                }
                let bucket = outer.entry((self.fingerprint, fs_bits, flags)).or_default();
                if bucket.len() >= ADVANCE_CACHE_BUCKET_MAX {
                    bucket.clear();
                }
                bucket.insert(Box::from(text), total);
            });
        }
        total
    }

    /// Shape `text` into per-glyph records for the PDF text layer
    /// (vector-text batch) — the SAME face segmentation and swash shaping
    /// `blit_line` runs, so glyph ids and pen positions match the raster
    /// bit-for-bit. Returns `None` when any segment routes to a fallback
    /// face: those glyphs (emoji color bitmaps) have no outline in the
    /// embedded faces and stay in the raster; the caller keeps the whole
    /// item raster-only.
    pub(crate) fn pdf_shape(
        &self,
        text: &str,
        font_size: f32,
        bold: bool,
        mono: bool,
        han: Option<han::HanSlot>,
    ) -> Option<Vec<PdfGlyph>> {
        // #120 companion guard: zero-size text embeds no glyphs.
        if font_size <= 0.0 {
            return Some(Vec::new());
        }
        let mut out: Vec<PdfGlyph> = Vec::new();
        let mut pen = 0.0f32;
        for (sel, seg) in self.segments(text, bold, mono, han) {
            let face = match sel {
                FaceSel::Primary if bold => PdfFace::Bold,
                FaceSel::Primary => PdfFace::Regular,
                FaceSel::Mono => PdfFace::Mono,
                FaceSel::Fallback(_) => return None,
            };
            let bytes = self.face_bytes(sel, bold);
            let Some(font) = self.font_ref(bytes) else {
                continue;
            };
            SHAPE_CTX.with_borrow_mut(|ctx| {
                let mut shaper = ctx.builder(font).size(font_size).build();
                shaper.add_str(seg);
                shaper.shape_with(|cluster| {
                    // Cluster source offsets are byte indices into the
                    // segment (add_str feeds char_indices offsets).
                    let cluster_text = &seg[cluster.source.to_range()];
                    for (gi, g) in cluster.glyphs.iter().enumerate() {
                        out.push(PdfGlyph {
                            gid: g.id,
                            x: pen + g.x,
                            y: g.y,
                            advance: g.advance,
                            face,
                            // Ligature/mark clusters: the first glyph
                            // carries the cluster's text for ToUnicode;
                            // the rest map to nothing.
                            unicode: if gi == 0 {
                                cluster_text.to_string()
                            } else {
                                String::new()
                            },
                        });
                        pen += g.advance;
                    }
                });
            });
        }
        Some(out)
    }

    /// Vertical metrics of a [`PdfFace`] in FONT UNITS (the
    /// FontDescriptor coordinate space — not the px-scaled `metrics`).
    /// `(ascent, descent, units_per_em)` with descent negative per PDF.
    pub fn pdf_face_metrics(&self, face: PdfFace) -> Option<(f32, f32, f32)> {
        let sel = match face {
            PdfFace::Regular => FaceSel::Primary,
            PdfFace::Bold => FaceSel::Primary,
            PdfFace::Mono => FaceSel::Mono,
        };
        let bytes = self.face_bytes(sel, face == PdfFace::Bold);
        let font = self.font_ref(bytes)?;
        let m = MetricsProxy::from_font(&font).materialize_metrics(&font, &[]);
        // swash reports the descender as a positive magnitude (see
        // `metrics`); PDF /Descent is negative below the baseline.
        Some((m.ascent, -m.descent.abs(), m.units_per_em as f32))
    }

    /// Raw TTF bytes of a [`PdfFace`] — the FontFile2 payload for the PDF
    /// text layer. `PdfFace::Mono` only ever appears when the mono face
    /// parsed (see `pdf_shape`), so the fallback arm is unreachable.
    pub fn pdf_face_bytes(&self, face: PdfFace) -> &[u8] {
        match face {
            PdfFace::Regular => &self.regular,
            PdfFace::Bold => &self.bold,
            PdfFace::Mono => self.mono.as_deref().unwrap_or(&self.regular[..]),
        }
    }

    /// Vertical metrics of the face, normalized to px at `font_size` — for
    /// the paint batch (baseline placement, 3b). Layout line height does NOT
    /// hard-pin CSS `normal` to `font_size * 1.2` anymore: it derives from
    /// these metrics (see [`FontBook::normal_line_height`], #16/blitz#878).
    ///
    /// `descent` is the positive distance BELOW the baseline (swash reports
    /// the descender magnitude; we normalize with `abs` so the sign
    /// convention can't leak).
    pub fn metrics(&self, font_size: f32, bold: bool) -> Option<ScaledMetrics> {
        if let Some((ascent, total)) = crate::web_fonts::try_metrics(font_size) {
            return Some(ScaledMetrics {
                ascent,
                descent: (total - ascent).max(0.0),
                line_gap: 0.0,
            });
        }
        self.primary_metrics(font_size, bold)
    }

    fn primary_metrics(&self, font_size: f32, bold: bool) -> Option<ScaledMetrics> {
        let table = self.primary_metrics_norm.get_or_init(|| {
            let compute = |is_bold: bool| -> Option<(f32, f32, f32)> {
                let bytes = self.face(is_bold);
                let font = self.font_ref(bytes)?;
                let m = MetricsProxy::from_font(&font).materialize_metrics(&font, &[]);
                if m.units_per_em == 0 {
                    return None;
                }
                let inv = 1.0 / m.units_per_em as f32;
                Some((m.ascent * inv, m.descent.abs() * inv, m.leading.abs() * inv))
            };
            [compute(false), compute(true)]
        });
        let (a, d, l) = table[usize::from(bold)]?;
        Some(ScaledMetrics {
            ascent: a * font_size,
            descent: d * font_size,
            line_gap: l * font_size,
        })
    }

    fn primary_normal_lh_ratio(&self, bold: bool) -> Option<f64> {
        let bytes = self.face(bold);
        let font = self.font_ref(bytes)?;
        let m = MetricsProxy::from_font(&font).materialize_metrics(&font, &[]);
        if m.units_per_em == 0 {
            return None;
        }
        Some(
            (f64::from(m.ascent) + f64::from(m.descent.abs()) + f64::from(m.leading.abs()))
                / f64::from(m.units_per_em),
        )
    }

    /// Used line height for `line-height: normal`: the face's own vertical
    /// extent (ascent + descent + line gap) like a real browser, not a flat
    /// 1.2× (#16, blitz#878). Layout asks once per text leaf, so the ratio
    /// is memoized per book fingerprint — the same book-identity contract
    /// as the raster cache. Falls back to the legacy 1.2 when the face
    /// won't parse.
    #[inline]
    pub fn normal_line_height(&self, font_size: f32, bold: bool) -> f32 {
        let ratios = self.normal_lh_ratios.get_or_init(|| {
            [
                self.primary_normal_lh_ratio(false).unwrap_or(1.2),
                self.primary_normal_lh_ratio(true).unwrap_or(1.2),
            ]
        });
        (f64::from(font_size) * ratios[usize::from(bold)]) as f32
    }
}

mod raster;
#[cfg(test)]
use raster::{RASTER_CACHE_MAX, RasterCache, SWASH_PANIC_FALLBACKS, colorize};
pub use raster::{TextRaster, clear_raster_cache};

// The token/wrap family lives in `text/wrap.rs` — batch 202 split this
// pure-function block out so the file rides back under the layering
// audit's god-file ratchet cap. Re-exports keep every existing
// `text::Token` / `super::text::greedy_wrap` path working unchanged.
mod tokenize;
pub(crate) use tokenize::{tokenize_into, tokenize_preserved_ws};
mod wrap;

#[cfg(test)]
pub(crate) use wrap::greedy_wrap_metrics;
pub(crate) use wrap::{
    SMALL_CAPS_RATIO, ShapedRun, cached_shaped_run, caps_case_runs, line_clamp_bake,
    measure_text_leaf_shaped, truncate_tokens,
};
pub use wrap::{Token, WrapLine, greedy_wrap, greedy_wrap_by, last_line_offset, tokens_of};

/// 批240 / blitz#924: `text-transform` case mapping, Chrome-grounded via a
/// headless probe table (2026-09-28). Uppercase/lowercase use the full
/// Unicode `str` mappings — context rules ride along (final sigma; dotted
/// capital İ lowers to `i` + combining dot). Capitalize is UAX#29 word
/// starts: only the FIRST character of each word is uppercased, so `2abc`
/// never capitalizes (the digit owns the word start); hyphens and Han
/// ideographs/kana break words (`Abc-Def`, `中文Abc`), while apostrophes,
/// underscores, digits and Hangul join (`Don't Stop`, `_world`, `2abc`).
/// Per text node — Chrome carries word state across element boundaries
/// (`he<span>llo</span>` → `Hello`); that cross-node case is a documented
/// v1 divergence.
pub(crate) fn apply_text_transform(text: &str, tt: diting_css::TextTransform) -> String {
    use diting_css::TextTransform;
    match tt {
        TextTransform::None => text.to_string(),
        TextTransform::Uppercase => text.to_uppercase(),
        TextTransform::Lowercase => text.to_lowercase(),
        TextTransform::Capitalize => {
            let mut out = String::with_capacity(text.len());
            let mut prev_joins = false; // previous char continues the word
            for c in text.chars() {
                if !prev_joins && c.is_lowercase() {
                    // Word start: uppercase it (multi-char expansions like
                    // ß→SS are legal; already-cased and uncased starts —
                    // `2abc`, `中文` — pass through untouched).
                    out.extend(c.to_uppercase());
                } else {
                    out.push(c);
                }
                prev_joins = text_transform_word_joiner(c);
            }
            out
        }
    }
}

/// UAX#29-lite: does this char CONTINUE the current word (blocking
/// capitalization of the next letter)? Letters — minus ideographs/kana,
/// which UAX#29 word-break rules split into their own words — plus digits
/// and the mid-word joiners (`_`, `'`, `’`, `:`, `·`) all join; whitespace,
/// hyphens and CJK break.
fn text_transform_word_joiner(c: char) -> bool {
    if c.is_ascii_digit() || matches!(c, '_' | '\'' | '\u{2019}' | ':' | '\u{00B7}') {
        return true;
    }
    if c.is_alphabetic() && !text_transform_ideographic_ish(c) {
        return true; // Hangul, Latin, Greek, … are ALetter
    }
    c.is_numeric() // non-ASCII Nd digits (２, ٣, …)
}

fn text_transform_ideographic_ish(c: char) -> bool {
    matches!(c as u32,
        0x3040..=0x30FF      // hiragana + katakana
        | 0x31F0..=0x31FF    // katakana phonetic extensions
        | 0x3400..=0x4DBF    // CJK extension A
        | 0x4E00..=0x9FFF    // CJK unified ideographs
        | 0xF900..=0xFAFF    // CJK compatibility ideographs
        | 0x20000..=0x2A6DF  // CJK extension B
    )
}

// The Han-unification slot model (#139): lang → slot, slot → face routing.
mod han;

pub use han::{HanSlot, face_han_slot, han_slot_for_lang, is_han_ideograph};

// The colocated contract suite (batch 219: moved out with the file riding
// the god-file ratchet cap — the layering audit exempts tests.rs).
#[cfg(test)]
mod tests;

/// Font vertical metrics scaled to a given size, all in px. `ascent` is the
/// distance above the baseline; `descent` the POSITIVE distance below it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScaledMetrics {
    pub ascent: f32,
    pub descent: f32,
    pub line_gap: f32,
}

/// Baseline offset below a line box's top edge, reproducing parley 0.10's
/// Chrome-style quantized metrics — the exact path blitz exercises
/// (parley src/layout/line_break.rs:1103-1129 with `quantize = true`):
///
/// - ascent and descent are rounded separately, THEN leading is derived:
///   `leading = line_height - (round(ascent) + round(descent))`;
/// - the leading is split with `above = floor(leading / 2)`, below gets the
///   rest (Chrome gives 'below' the larger half);
/// - `baseline = round(line_y) + round(ascent) + above`.
///
/// For the Noto Sans SC fixture (ascender 1.16em, descender 0.288em) the
/// natural extent (1.448em) EXCEEDS blitz's pinned `normal` line box
/// (1.2em): leading is negative, and the baseline lands at ~1.0em below the
/// line top (exactly fs at 12/16/20/24px) with glyph ink overflowing the
/// box top — the familiar cramped-CJK look, reproduced bit-for-bit.
pub fn baseline_offset(ascent: f32, descent: f32, line_height: f32) -> f32 {
    let a = ascent.round();
    let d = descent.round();
    let leading = line_height - (a + d);
    let above = (leading * 0.5).floor();
    a + above
}

#[cfg(test)]
mod thread_cache_tests {
    use super::*;

    #[test]
    fn clear_thread_text_caches_empties_lh_ratios_and_keeps_shaping_functional() {
        let _held = super::tests::isolated();
        let book = crate::diting_fonts::font_book();
        let lh_before = book.normal_line_height(16.0, false);
        let w_before = book.advance_width("café world", 16.0, false, false, None);
        let _ = book.rasterize("hello", 16.0, false, [0, 0, 0, 255], lh_before, false, None);
        assert!(ADVANCE_CACHE.with(|m| !m.borrow().is_empty()));

        clear_thread_text_caches();
        assert!(ADVANCE_CACHE.with(|m| m.borrow().is_empty()));

        // Re-populating after clear yields identical metrics and advances.
        assert_eq!(book.normal_line_height(16.0, false), lh_before);
        assert_eq!(
            book.advance_width("café world", 16.0, false, false, None),
            w_before
        );
    }

    #[test]
    fn trim_thread_text_caches_keeps_small_sets_and_evicts_oversized_sets() {
        let _held = super::tests::isolated();
        clear_thread_text_caches();
        let book = crate::diting_fonts::font_book();
        // Use non-ASCII tokens so ADVANCE_CACHE is exercised (pure printable
        // ASCII is served directly from `AsciiFastTable`).
        let _ = book.advance_width("café", 14.0, false, false, None);
        trim_thread_text_caches();
        assert!(
            ADVANCE_CACHE.with(|c| !c.borrow().is_empty()),
            "small single-suite working set must remain warm"
        );
        // Exceed bucket threshold (>32 buckets) and verify trim reclaims.
        for i in 0..40 {
            let _ = book.advance_width("日本語", 10.0 + i as f32, false, false, None);
        }
        trim_thread_text_caches();
        assert!(
            ADVANCE_CACHE.with(|c| c.borrow().is_empty()),
            "oversized cross-suite advance cache must be trimmed"
        );
    }

    #[test]
    fn ascii_fast_table_matches_swash_bit_for_bit() {
        let _held = super::tests::isolated();
        let book = crate::diting_fonts::font_book();
        let swash_direct = |text: &str, size: f32, bold: bool, mono: bool| -> f32 {
            let bytes = book.ascii_single_face(text, bold, mono).unwrap();
            let font = book.font_ref(bytes).unwrap();
            let mut total = 0.0f32;
            SHAPE_CTX.with_borrow_mut(|ctx| {
                let mut shaper = ctx.builder(font).size(size).build();
                shaper.add_str(text);
                shaper.shape_with(|cluster| total += cluster.advance());
            });
            total
        };
        let samples = [
            " ",
            "Hello, world!",
            "AVATAR WAITING To Yo Va We Te Tr Ta LT LY",
            "0123456789 $-+*/=()[]{}<>:;,.'\"?!@#%^&_|~`\\",
            "of for from after left before first final offline waffle",
            "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz",
        ];
        for (bold, mono) in [(false, false), (true, false), (false, true)] {
            for &size in &[12.0f32, 16.0, 21.5] {
                for s in samples {
                    let got = book.advance_width(s, size, bold, mono, None);
                    let expected = swash_direct(s, size, bold, mono);
                    assert_eq!(
                        got.to_bits(),
                        expected.to_bits(),
                        "mismatch for {s:?} (size={size}, bold={bold}, mono={mono}): got={got} expected={expected}"
                    );
                }
            }
        }
    }
}
