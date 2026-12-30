//! Pure-Rust TrueType subsetter for PDF `FontFile2` embedding.
//!
//! Keeps `.notdef` (GID 0), every GID in `used_gids`, and composite glyph
//! components recursively. When `remap_dense` is true, kept GIDs are packed
//! densely into `0..keep.len()` (updating composite component references) so
//! sparse high GIDs do not inflate `loca`/`hmtx`. Whenever glyph count changes
//! (`new_ng != orig_ng` or `remap_dense`), emits a compact 32-byte `post` v3.0
//! table so `post` never contradicts `maxp.numGlyphs`.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

pub(crate) fn subset_ttf_inner<'a>(
    bytes: &'a [u8],
    used_gids: &BTreeSet<u16>,
    remap_dense: bool,
) -> (Cow<'a, [u8]>, Option<BTreeMap<u16, u16>>) {
    let rb_u16 = |buf: &[u8], off: usize| -> Option<u16> {
        let s = buf.get(off..off + 2)?;
        Some(u16::from_be_bytes([s[0], s[1]]))
    };
    let rb_u32 = |buf: &[u8], off: usize| -> Option<u32> {
        let s = buf.get(off..off + 4)?;
        Some(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
    };
    if bytes.len() < 12 || rb_u32(bytes, 0) != Some(0x0001_0000) {
        return (Cow::Borrowed(bytes), None);
    }
    let Some(num_tables) = rb_u16(bytes, 4).map(usize::from) else {
        return (Cow::Borrowed(bytes), None);
    };
    if bytes.len() < 12 + num_tables * 16 {
        return (Cow::Borrowed(bytes), None);
    }
    let mut tables: BTreeMap<[u8; 4], &[u8]> = BTreeMap::new();
    for i in 0..num_tables {
        let rec = 12 + i * 16;
        let tag: [u8; 4] = bytes[rec..rec + 4].try_into().unwrap_or([0; 4]);
        let (Some(off), Some(len)) = (rb_u32(bytes, rec + 8), rb_u32(bytes, rec + 12)) else {
            return (Cow::Borrowed(bytes), None);
        };
        let (off, len) = (off as usize, len as usize);
        let Some(slice) = bytes.get(off..off.saturating_add(len)) else {
            return (Cow::Borrowed(bytes), None);
        };
        tables.insert(tag, slice);
    }
    let (
        Some(&orig_head),
        Some(&orig_maxp),
        Some(&orig_hhea),
        Some(&orig_hmtx),
        Some(&orig_loca),
        Some(&orig_glyf),
    ) = (
        tables.get(b"head"),
        tables.get(b"maxp"),
        tables.get(b"hhea"),
        tables.get(b"hmtx"),
        tables.get(b"loca"),
        tables.get(b"glyf"),
    )
    else {
        return (Cow::Borrowed(bytes), None);
    };
    if orig_head.len() < 54 || orig_maxp.len() < 6 || orig_hhea.len() < 36 {
        return (Cow::Borrowed(bytes), None);
    }
    let Some(loc_fmt) = rb_u16(orig_head, 50) else {
        return (Cow::Borrowed(bytes), None);
    };
    let Some(orig_ng) = rb_u16(orig_maxp, 4).map(usize::from) else {
        return (Cow::Borrowed(bytes), None);
    };
    let Some(orig_nhm) = rb_u16(orig_hhea, 34).map(usize::from) else {
        return (Cow::Borrowed(bytes), None);
    };
    if orig_ng == 0 || orig_nhm == 0 || orig_nhm > orig_ng {
        return (Cow::Borrowed(bytes), None);
    }
    let mut offsets: Vec<usize> = Vec::with_capacity(orig_ng + 1);
    match loc_fmt {
        0 => {
            if orig_loca.len() < (orig_ng + 1) * 2 {
                return (Cow::Borrowed(bytes), None);
            }
            for i in 0..=orig_ng {
                offsets.push(usize::from(rb_u16(orig_loca, i * 2).unwrap_or(0)) * 2);
            }
        }
        1 => {
            if orig_loca.len() < (orig_ng + 1) * 4 {
                return (Cow::Borrowed(bytes), None);
            }
            for i in 0..=orig_ng {
                offsets.push(rb_u32(orig_loca, i * 4).unwrap_or(0) as usize);
            }
        }
        _ => return (Cow::Borrowed(bytes), None),
    }

    // Expand composite glyph components transitively starting from {0} U used_gids.
    let mut keep: BTreeSet<u16> = BTreeSet::new();
    let mut stack: Vec<u16> = Vec::with_capacity(used_gids.len() + 1);
    keep.insert(0);
    stack.push(0);
    for &g in used_gids {
        if (g as usize) < orig_ng && keep.insert(g) {
            stack.push(g);
        }
    }
    while let Some(gid) = stack.pop() {
        let g = gid as usize;
        let (start, end) = (offsets[g], offsets[g + 1]);
        if end <= start || end > orig_glyf.len() || end - start < 10 {
            continue;
        }
        let n_contours = i16::from_be_bytes([orig_glyf[start], orig_glyf[start + 1]]);
        if n_contours >= 0 {
            continue;
        }
        let mut pos = start + 10;
        while pos + 4 <= end {
            let flags = u16::from_be_bytes([orig_glyf[pos], orig_glyf[pos + 1]]);
            let comp = u16::from_be_bytes([orig_glyf[pos + 2], orig_glyf[pos + 3]]);
            if (comp as usize) < orig_ng && keep.insert(comp) {
                stack.push(comp);
            }
            pos += 4;
            pos += if flags & 0x0001 != 0 { 4 } else { 2 };
            pos += if flags & 0x0008 != 0 {
                2
            } else if flags & 0x0040 != 0 {
                4
            } else if flags & 0x0080 != 0 {
                8
            } else {
                0
            };
            if flags & 0x0020 == 0 {
                break;
            }
        }
    }

    let dense_map: Option<BTreeMap<u16, u16>> = if remap_dense {
        Some(
            keep.iter()
                .enumerate()
                .map(|(idx, &old)| (old, idx as u16))
                .collect(),
        )
    } else {
        None
    };
    let kept_list: Vec<u16> = keep.iter().copied().collect();
    let new_ng = if dense_map.is_some() {
        kept_list.len().max(1)
    } else {
        (keep.iter().next_back().copied().unwrap_or(0) as usize + 1)
            .min(orig_ng)
            .max(1)
    };
    let mut new_glyf: Vec<u8> = Vec::new();
    let mut new_loca: Vec<u8> = Vec::with_capacity((new_ng + 1) * 4);
    let append_glyph = |old_gid: usize, dst: &mut Vec<u8>, map: Option<&BTreeMap<u16, u16>>| {
        let (start, end) = (offsets[old_gid], offsets[old_gid + 1]);
        if start < end && end <= orig_glyf.len() {
            let base = dst.len();
            dst.extend_from_slice(&orig_glyf[start..end]);
            if let Some(m) = map
                && end - start >= 10
                && i16::from_be_bytes([dst[base], dst[base + 1]]) < 0
            {
                let mut pos = base + 10;
                let end_dst = base + (end - start);
                while pos + 4 <= end_dst {
                    let flags = u16::from_be_bytes([dst[pos], dst[pos + 1]]);
                    let comp = u16::from_be_bytes([dst[pos + 2], dst[pos + 3]]);
                    let mapped = m.get(&comp).copied().unwrap_or(0);
                    dst[pos + 2..pos + 4].copy_from_slice(&mapped.to_be_bytes());
                    pos += 4;
                    pos += if flags & 0x0001 != 0 { 4 } else { 2 };
                    pos += if flags & 0x0008 != 0 {
                        2
                    } else if flags & 0x0040 != 0 {
                        4
                    } else if flags & 0x0080 != 0 {
                        8
                    } else {
                        0
                    };
                    if flags & 0x0020 == 0 {
                        break;
                    }
                }
            }
            while !dst.len().is_multiple_of(4) {
                dst.push(0);
            }
        }
    };
    if dense_map.is_some() {
        for &old_gid in &kept_list {
            new_loca.extend_from_slice(&(new_glyf.len() as u32).to_be_bytes());
            append_glyph(old_gid as usize, &mut new_glyf, dense_map.as_ref());
        }
    } else {
        for g in 0..new_ng {
            new_loca.extend_from_slice(&(new_glyf.len() as u32).to_be_bytes());
            if keep.contains(&(g as u16)) {
                append_glyph(g, &mut new_glyf, None);
            }
        }
    }
    new_loca.extend_from_slice(&(new_glyf.len() as u32).to_be_bytes());
    if new_glyf.is_empty() {
        new_glyf.extend_from_slice(&[0u8; 4]);
    }

    let mut new_head = orig_head.to_vec();
    new_head[8..12].copy_from_slice(&[0, 0, 0, 0]);
    new_head[50..52].copy_from_slice(&1u16.to_be_bytes());

    let mut new_maxp = orig_maxp.to_vec();
    new_maxp[4..6].copy_from_slice(&(new_ng as u16).to_be_bytes());

    let mut new_hhea = orig_hhea.to_vec();
    new_hhea[34..36].copy_from_slice(&(new_ng as u16).to_be_bytes());

    let mut new_hmtx: Vec<u8> = Vec::with_capacity(new_ng * 4);
    let last_adv = orig_hmtx
        .get((orig_nhm - 1) * 4..(orig_nhm - 1) * 4 + 2)
        .unwrap_or(&[0, 0]);
    let push_hmtx = |old_g: usize, dst: &mut Vec<u8>| {
        if old_g < orig_nhm {
            if let Some(ent) = orig_hmtx.get(old_g * 4..old_g * 4 + 4) {
                dst.extend_from_slice(ent);
            } else {
                dst.extend_from_slice(&[0, 0, 0, 0]);
            }
        } else {
            let lsb_off = orig_nhm * 4 + (old_g - orig_nhm) * 2;
            let lsb = orig_hmtx.get(lsb_off..lsb_off + 2).unwrap_or(&[0, 0]);
            dst.extend_from_slice(last_adv);
            dst.extend_from_slice(lsb);
        }
    };
    if dense_map.is_some() {
        for &old_gid in &kept_list {
            push_hmtx(old_gid as usize, &mut new_hmtx);
        }
    } else {
        for g in 0..new_ng {
            push_hmtx(g, &mut new_hmtx);
        }
    }

    // Minimal valid format-4 cmap (single sentinel segment 0xFFFF).
    let minimal_cmap: Vec<u8> = vec![
        0, 0, 0, 1, 0, 3, 0, 1, 0, 0, 0, 12, // header + record (3,1 -> 12)
        0, 4, 0, 24, 0, 0, 0, 2, 0, 2, 0, 0, 0, 0, // format 4, len 24, segCountX2=2
        0xFF, 0xFF, 0, 0, 0xFF, 0xFF, 0, 1, 0, 0, // end, pad, start, delta, rangeOff
    ];

    let mut out_tables: BTreeMap<[u8; 4], Vec<u8>> = BTreeMap::new();
    out_tables.insert(*b"cmap", minimal_cmap);
    out_tables.insert(*b"glyf", new_glyf);
    out_tables.insert(*b"head", new_head);
    out_tables.insert(*b"hhea", new_hhea);
    out_tables.insert(*b"hmtx", new_hmtx);
    out_tables.insert(*b"loca", new_loca);
    out_tables.insert(*b"maxp", new_maxp);
    for tag in [b"OS/2", b"cvt ", b"fpgm", b"name", b"post", b"prep"] {
        if tag == b"post" && (dense_map.is_some() || new_ng != orig_ng) {
            // Emit compact 32-byte post format 3.0 whenever GIDs are remapped
            // or `maxp.numGlyphs` changes, so a retained `post` v2.0 table's
            // `numberOfGlyphs` never contradicts `maxp.numGlyphs`.
            let mut post3 = vec![0u8; 32];
            post3[0..4].copy_from_slice(&0x0003_0000u32.to_be_bytes());
            if let Some(&orig_post) = tables.get(b"post")
                && orig_post.len() >= 32
            {
                post3[4..32].copy_from_slice(&orig_post[4..32]);
            }
            out_tables.insert(*tag, post3);
        } else if let Some(&data) = tables.get(tag) {
            out_tables.insert(*tag, data.to_vec());
        }
    }

    let nt = out_tables.len() as u16;
    let mut entry_sel = 0u16;
    let mut max_pow2 = 1u16;
    while max_pow2.saturating_mul(2) <= nt {
        max_pow2 *= 2;
        entry_sel += 1;
    }
    let search_range = max_pow2 * 16;
    let range_shift = nt * 16 - search_range;

    let checksum = |buf: &[u8]| -> u32 {
        let mut sum = 0u32;
        let mut idx = 0usize;
        while idx < buf.len() {
            let b0 = *buf.get(idx).unwrap_or(&0);
            let b1 = *buf.get(idx + 1).unwrap_or(&0);
            let b2 = *buf.get(idx + 2).unwrap_or(&0);
            let b3 = *buf.get(idx + 3).unwrap_or(&0);
            sum = sum.wrapping_add(u32::from_be_bytes([b0, b1, b2, b3]));
            idx += 4;
        }
        sum
    };

    let mut out = Vec::new();
    out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    out.extend_from_slice(&nt.to_be_bytes());
    out.extend_from_slice(&search_range.to_be_bytes());
    out.extend_from_slice(&entry_sel.to_be_bytes());
    out.extend_from_slice(&range_shift.to_be_bytes());

    let mut cur_off = 12 + (nt as usize) * 16;
    let mut head_off = None;
    for (tag, data) in &out_tables {
        if tag == b"head" {
            head_off = Some(cur_off);
        }
        out.extend_from_slice(tag);
        out.extend_from_slice(&checksum(data).to_be_bytes());
        out.extend_from_slice(&(cur_off as u32).to_be_bytes());
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        cur_off += (data.len() + 3) & !3;
    }
    for data in out_tables.values() {
        out.extend_from_slice(data);
        while !out.len().is_multiple_of(4) {
            out.push(0);
        }
    }
    if let Some(ho) = head_off
        && ho + 12 <= out.len()
    {
        let adj = 0xB1B0_AFBAu32.wrapping_sub(checksum(&out));
        out[ho + 8..ho + 12].copy_from_slice(&adj.to_be_bytes());
    }
    (Cow::Owned(out), dense_map)
}

#[cfg(test)]
pub(crate) fn subset_ttf_preserve_gids<'a>(
    bytes: &'a [u8],
    used_gids: &BTreeSet<u16>,
) -> Cow<'a, [u8]> {
    subset_ttf_inner(bytes, used_gids, false).0
}
