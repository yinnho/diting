//! Pure-Rust Chrome 145/157 Canvas 2D font metrics engine (`font_metrics.js`).
//!
//! Serves per-glyph advances, optical/band kerning, ligature/triple/Cf-kill
//! shaping deltas, and vertical ascent/descent directly from the zstd-compressed
//! process-wide `font_tables` cache (`js/font_metrics_data.zst`), eliminating the
//! 118 KB `font_metrics.js` script, per-realm `Map`/`Proxy` allocations, and
//! `_domRaw("font_table", ...)` JSON serialization round-trips.

use std::collections::HashMap;
use std::sync::Arc;

use super::font_metrics_cache::{
    def_tbl, get_adv, get_ak_map, get_cfkt, get_kern, get_tri, ligap_get, ligap_slice,
    lookup_family, lookup_generic, lookup_genq, midf_get, resolve_face, xp_index, FontTbl, Krb,
};
use super::font_metrics_consts::{
    AKC, AKCE, AKS_DG, AKS_DL, AKS_P, AKS_TA, AKS_TB, CF_ZW, SB_ARCH_A, SB_ARCH_F, SB_ARCH_HI,
    SB_ARCH_LO, SB_BUMP_A, SB_BUMP_F, SB_BUMP_HI, SB_BUMP_LO, XP,
};

const FALLBACK: usize = 79;

#[inline]
pub(super) fn px_bits(px: f64) -> u64 {
    (px + 0.0).to_bits()
}

/// Exact ECMAScript `Math.round(n)` (halfway cases round toward `+Infinity`).
#[inline]
pub(crate) fn js_round(n: f64) -> f64 {
    if !n.is_finite() || n == 0.0 {
        return 0.0;
    }
    let f = n.floor();
    if n - f >= 0.5 {
        f + 1.0
    } else {
        f
    }
}

pub(super) fn num_key(s: &str) -> Option<u32> {
    let mut it = s.encode_utf16();
    let a = u32::from(it.next()?);
    let b = u32::from(it.next()?);
    Some((a << 16) | b)
}

pub(super) fn t3_key(s: &str) -> Option<u64> {
    let mut it = s.encode_utf16();
    let a = u64::from(it.next()?);
    let b = u64::from(it.next()?);
    let c = u64::from(it.next()?);
    Some((a << 32) | (b << 16) | c)
}

#[inline]
fn is_cjk(c: u32) -> bool {
    (0x2E80..=0x9FFF).contains(&c)
        || (0xF900..=0xFAFF).contains(&c)
        || (0x20000..=0x2FA1F).contains(&c)
}

#[inline]
fn is_hangul(c: u32) -> bool {
    (0xAC00..=0xD7A3).contains(&c)
}

#[inline]
fn scq_l(c: i32) -> bool {
    (97..=122).contains(&c)
        || matches!(c, 0xB5 | 0xDF | 0x131 | 0x153)
        || ((0xE0..=0xFF).contains(&c) && c != 0xF7)
}

#[inline]
fn scq_lv(p: f64) -> f64 {
    ((p * 7.0 + 5.0) / 10.0).floor()
}

#[inline]
fn scq_h1(p: f64) -> f64 {
    ((((10.0 * scq_lv(p) - 5.0) / 7.0) * 2.0).ceil()) / 2.0
}

type SbBand = (f64, f64, &'static [f64], &'static [f64], usize);

fn sb_add(i: usize, px: f64, tbl: &FontTbl) -> f64 {
    let mut d = 0.0;
    let bands: [SbBand; 2] = [
        (SB_BUMP_LO, SB_BUMP_HI, SB_BUMP_A, SB_BUMP_F, 0),
        (SB_ARCH_LO, SB_ARCH_HI, SB_ARCH_A, SB_ARCH_F, 1),
    ];
    for (lo, hi, a_arr, f_arr, r) in bands {
        if px < lo || px > hi {
            continue;
        }
        let t = (px - lo) * 2.0;
        let j_f = t.floor();
        let j = j_f as usize;
        let fi = if j >= f_arr.len() - 1 {
            f_arr[f_arr.len() - 1]
        } else {
            f_arr[j] + (f_arr[j + 1] - f_arr[j]) * (t - j_f)
        };
        let mut a = a_arr.get(i).copied().unwrap_or(0.0);
        if let Some(sba) = &tbl.sba {
            if let Some(&ov) = sba[r].get(&i) {
                a = ov;
            }
        }
        d += a * fi;
    }
    d
}

fn interp_as(
    as_map: &HashMap<u64, HashMap<usize, f64>>,
    col: usize,
    px: f64,
    is_scq_glyph: bool,
) -> Option<f64> {
    if let Some(&v) = as_map.get(&px_bits(px)).and_then(|r| r.get(&col)) {
        return Some(v * px);
    }
    let g2 = px * 2.0;
    let lo2 = g2.floor();
    if g2 <= lo2 {
        return None;
    }
    let mut lo_v = as_map
        .get(&px_bits(lo2 / 2.0))
        .and_then(|r| r.get(&col))
        .copied();
    let mut hi_v = as_map
        .get(&px_bits((lo2 + 1.0) / 2.0))
        .and_then(|r| r.get(&col))
        .copied();
    if is_scq_glyph {
        let l = scq_lv(px);
        if lo_v.is_some() && scq_lv(lo2 / 2.0) != l {
            lo_v = None;
        }
        if hi_v.is_some() && scq_lv((lo2 + 1.0) / 2.0) != l {
            hi_v = None;
        }
        match (lo_v, hi_v) {
            (None, None) => {
                let h = scq_h1(px);
                let p0 = as_map.get(&px_bits(h)).and_then(|r| r.get(&col)).copied();
                let p1 = as_map
                    .get(&px_bits(h + 0.5))
                    .and_then(|r| r.get(&col))
                    .copied();
                if let (Some(v0), Some(v1)) = (p0, p1) {
                    return Some((v0 + (v1 - v0) * ((px - h) / 0.5)) * px);
                }
                if let Some(v0) = p0 {
                    return Some(v0 * px);
                }
            }
            (None, Some(hv)) => {
                if scq_lv((lo2 + 2.0) / 2.0) == l {
                    if let Some(&p2) = as_map
                        .get(&px_bits((lo2 + 2.0) / 2.0))
                        .and_then(|r| r.get(&col))
                    {
                        return Some((hv + (p2 - hv) * ((px - (lo2 + 1.0) / 2.0) / 0.5)) * px);
                    }
                }
                return Some(hv * px);
            }
            (Some(lv), None) => {
                if scq_lv((lo2 - 1.0) / 2.0) == l {
                    if let Some(&pm) = as_map
                        .get(&px_bits((lo2 - 1.0) / 2.0))
                        .and_then(|r| r.get(&col))
                    {
                        return Some((lv + (lv - pm) * ((px - lo2 / 2.0) / 0.5)) * px);
                    }
                }
                return Some(lv * px);
            }
            (Some(lv), Some(hv)) => {
                return Some((lv + (hv - lv) * (g2 - lo2)) * px);
            }
        }
    }
    if let (Some(lv), Some(hv)) = (lo_v, hi_v) {
        if hv * ((lo2 + 1.0) / 2.0) - lv * (lo2 / 2.0) - lv * 0.5 > 0.07 {
            return Some(lv * (lo2 / 2.0));
        }
        return Some((lv + (hv - lv) * (g2 - lo2)) * px);
    }
    None
}

fn x_adv(tbl: &FontTbl, i: usize, px: f64) -> f64 {
    if let Some(&v) = tbl.xp.as_ref().and_then(|m| m.get(&i)) {
        return v * px;
    }
    if let Some(as_map) = &tbl.as_map {
        if let Some(v) = interp_as(as_map, 95 + i, px, tbl.scq && scq_l(XP[i] as i32)) {
            return v;
        }
    }
    if let Some(xk) = &tbl.xk {
        let s = &xk.s;
        let t = &xk.t;
        if px <= s[0] {
            return get_adv(t[0])[i] * px;
        }
        let last = s.len() - 1;
        if px >= s[last] {
            return get_adv(t[last])[i] * px;
        }
        let mut j = 1;
        while s[j] < px {
            j += 1;
        }
        let a = get_adv(t[j - 1])[i];
        let b = get_adv(t[j])[i];
        let mut v = (a + (b - a) * (px - s[j - 1]) / (s[j] - s[j - 1])) * px;
        if tbl.sb {
            v += sb_add(95 + i, px, tbl);
        }
        return v;
    }
    let idx = tbl.x.unwrap_or_else(|| def_tbl().x.unwrap_or(0));
    get_adv(idx)[i] * px
}

fn adv(tbl: &FontTbl, c: u32, px: f64) -> f64 {
    if c > 126 {
        if let Some(xi) = xp_index(c) {
            return x_adv(tbl, xi, px);
        }
    }
    if is_cjk(c) {
        return px;
    }
    if is_hangul(c) {
        return 0.865 * px;
    }
    if !(32..127).contains(&c) {
        if CF_ZW.binary_search(&c).is_ok() {
            return 0.0;
        }
        return get_adv(def_tbl().t)[FALLBACK] * px;
    }
    let i = (c - 32) as usize;
    if let Some(as_map) = &tbl.as_map {
        if let Some(v) = interp_as(as_map, i, px, tbl.scq && scq_l(c as i32)) {
            return v;
        }
    }
    if let Some(kl) = &tbl.k {
        let s = &kl.s;
        let t = &kl.t;
        if px <= s[0] {
            return get_adv(t[0])[i] * px;
        }
        let last = s.len() - 1;
        if px >= s[last] {
            return get_adv(t[last])[i] * px;
        }
        let mut j = 1;
        while s[j] < px {
            j += 1;
        }
        let a = get_adv(t[j - 1])[i];
        let b = get_adv(t[j])[i];
        let mut v = (a + (b - a) * (px - s[j - 1]) / (s[j] - s[j - 1])) * px;
        if tbl.sb {
            v += sb_add(i, px, tbl);
        }
        return v;
    }
    if let Some(es) = &tbl.es {
        if es.x.get(i).copied().unwrap_or(false) && px < es.f + es.l.len() as f64 {
            let t = px - es.f;
            if t <= 0.0 {
                return es.l[0];
            }
            let lo_f = t.floor();
            let lo = lo_f as usize;
            return if lo >= es.l.len() - 1 {
                es.l[es.l.len() - 1]
            } else {
                es.l[lo] + (es.l[lo + 1] - es.l[lo]) * (t - lo_f)
            };
        }
    }
    get_adv(tbl.t)[i] * px
}

fn akv(mp: Option<&super::font_metrics_cache::AkCurveMap>, pk: u64, px: f64) -> f64 {
    let Some((s, v)) = mp.and_then(|m| m.get(&pk)) else {
        return 0.0;
    };
    let n = s.len();
    if px <= s[0] {
        return v[0] / 100.0;
    }
    if px >= s[n - 1] {
        return v[n - 1] / 100.0;
    }
    let mut lo = 0;
    while s[lo + 1] < px {
        lo += 1;
    }
    (v[lo] + (v[lo + 1] - v[lo]) * (px - s[lo]) / (s[lo + 1] - s[lo])) / 100.0
}

fn sparse_half_grid(
    b_map: &HashMap<u64, f64>,
    px: f64,
    sc: bool,
    lad: impl Fn(f64) -> f64,
) -> Option<f64> {
    if let Some(&d) = b_map.get(&px_bits(px)) {
        return Some(d / 100.0);
    }
    let g = px * 2.0;
    let lo = g.floor();
    let a = b_map.get(&px_bits(lo / 2.0)).copied();
    let b2 = b_map.get(&px_bits((lo + 1.0) / 2.0)).copied();
    let t = g - lo;
    if sc {
        let l = scq_lv(px);
        let mut ia: Option<f64> = None;
        let mut ib: Option<f64> = None;
        for s in 0..5 {
            let k = (lo - s as f64) / 2.0;
            if scq_lv(k) != l {
                break;
            }
            if b_map.contains_key(&px_bits(k)) {
                ia = Some(k);
                break;
            }
        }
        for s in 1..6 {
            let k = (lo + s as f64) / 2.0;
            if scq_lv(k) != l {
                break;
            }
            if b_map.contains_key(&px_bits(k)) {
                ib = Some(k);
                break;
            }
        }
        if let (Some(ka), Some(kb)) = (ia, ib) {
            let va = b_map[&px_bits(ka)];
            let vb = b_map[&px_bits(kb)];
            return Some((va + (vb - va) * (px - ka) / (kb - ka)) / 100.0);
        }
        if let Some(ka) = ia {
            let va = b_map[&px_bits(ka)];
            let mut ja: Option<f64> = None;
            for s in 1..5 {
                let k = ka - s as f64 * 0.5;
                if scq_lv(k) != l {
                    break;
                }
                if b_map.contains_key(&px_bits(k)) {
                    ja = Some(k);
                    break;
                }
            }
            if let Some(kja) = ja {
                let vja = b_map[&px_bits(kja)];
                return Some((va + (va - vja) * (px - ka) / (ka - kja)) / 100.0);
            }
            return Some(va / 100.0);
        }
        if let Some(kb) = ib {
            let vb = b_map[&px_bits(kb)];
            let mut jb: Option<f64> = None;
            for s in 1..5 {
                let k = kb + s as f64 * 0.5;
                if scq_lv(k) != l {
                    break;
                }
                if b_map.contains_key(&px_bits(k)) {
                    jb = Some(k);
                    break;
                }
            }
            if let Some(kjb) = jb {
                let vjb = b_map[&px_bits(kjb)];
                return Some((vb + (vjb - vb) * (px - kb) / (kjb - kb)) / 100.0);
            }
            return Some(vb / 100.0);
        }
    } else if let Some(va) = a {
        if let Some(vb2) = b2 {
            if t > 0.0 {
                return Some((va + (vb2 - va) * t) / 100.0);
            }
        }
        if t > 0.0 {
            return Some(lad(px) + (va / 100.0 - lad(lo / 2.0)) * (1.0 - t));
        }
        return Some(va / 100.0);
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn kern_of(
    m: &HashMap<u32, f64>,
    kk_m: Option<&HashMap<u32, [f64; 3]>>,
    kb_m: Option<&Krb>,
    a: u32,
    b: u32,
    px: f64,
    fm: Option<&HashMap<u32, f64>>,
    fr: Option<&HashMap<u32, f64>>,
    sc: bool,
) -> f64 {
    if a >= 0x10000 || b >= 0x10000 {
        return 0.0;
    }
    let key = (a << 16) | b;
    let mut v_opt = m
        .get(&key)
        .copied()
        .or_else(|| fm.and_then(|x| x.get(&key).copied()))
        .or_else(|| fr.and_then(|x| x.get(&key).copied()));
    if v_opt.is_none() {
        if kk_m.and_then(|x| x.get(&key)).is_none() {
            return 0.0;
        }
        v_opt = Some(0.0);
    }
    let v = v_opt.unwrap();
    let k_opt = kk_m.and_then(|x| x.get(&key)).copied();
    let lad = |p: f64| -> f64 {
        let Some(k) = k_opt else {
            return v * p / 10000.0;
        };
        if p >= 28.0 {
            v * p / 10000.0
        } else if p >= 24.0 {
            (k[2] + (v - k[2]) * (p - 24.0) / 4.0) * p / 10000.0
        } else if p >= 20.0 {
            (k[1] + (k[2] - k[1]) * (p - 20.0) / 4.0) * p / 10000.0
        } else if p >= 16.0 {
            (k[0] + (k[1] - k[0]) * (p - 16.0) / 4.0) * p / 10000.0
        } else {
            k[0] * p / 10000.0
        }
    };
    match kb_m {
        Some(Krb::Sparse(sm)) => {
            if px < 81.0 {
                if let Some(b_map) = sm.get(&key) {
                    if let Some(res) = sparse_half_grid(b_map, px, sc, lad) {
                        return res;
                    }
                }
            }
        }
        Some(Krb::Band(bm)) => {
            if let Some(band) = bm.get(&key) {
                if px < 6.0 + band.len() as f64 / 2.0 {
                    if px <= 6.0 {
                        return band[0] * px / 600.0;
                    }
                    let t = (px - 6.0) * 2.0;
                    let lo_f = t.floor();
                    let lo = lo_f as usize;
                    if lo >= band.len() - 1 {
                        let last_px = 6.0 + (band.len() - 1) as f64 / 2.0;
                        let kb_v = band[band.len() - 1] / 100.0;
                        let pn = 6.0 + band.len() as f64 / 2.0;
                        let kn = match k_opt {
                            Some(k) if pn < 28.0 => {
                                (k[2] + (v - k[2]) * (pn - 24.0) / 4.0) * pn / 10000.0
                            }
                            _ => v * pn / 10000.0,
                        };
                        return kb_v + (kn - kb_v) * (px - last_px);
                    }
                    return (band[lo] + (band[lo + 1] - band[lo]) * (t - lo_f)) / 100.0;
                }
            }
        }
        None => {}
    }
    lad(px)
}

fn kern_face(
    kk_m: &HashMap<u32, [f64; 3]>,
    v_m: &HashMap<u32, f64>,
    kb_m: Option<&Krb>,
    a: u32,
    b: u32,
    px: f64,
    sc: bool,
) -> f64 {
    if a >= 0x10000 || b >= 0x10000 {
        return 0.0;
    }
    let key = (a << 16) | b;
    let Some(&k) = kk_m.get(&key) else {
        return 0.0;
    };
    let v = v_m.get(&key).copied().unwrap_or(0.0);
    let lad = |p: f64| -> f64 {
        if p >= 28.0 {
            v * p / 10000.0
        } else if p >= 24.0 {
            (k[2] + (v - k[2]) * (p - 24.0) / 4.0) * p / 10000.0
        } else if p >= 20.0 {
            (k[1] + (k[2] - k[1]) * (p - 20.0) / 4.0) * p / 10000.0
        } else if p >= 16.0 {
            (k[0] + (k[1] - k[0]) * (p - 16.0) / 4.0) * p / 10000.0
        } else {
            k[0] * p / 10000.0
        }
    };
    if px < 100.0 {
        if let Some(Krb::Sparse(sm)) = kb_m {
            if let Some(o_map) = sm.get(&key) {
                if let Some(res) = sparse_half_grid(o_map, px, sc, lad) {
                    return res;
                }
            }
        }
    }
    lad(px)
}

fn sum_width(tbl: &FontTbl, raw_text: &[u16], px: f64) -> f64 {
    let has_cf = raw_text.iter().any(|&ch| {
        matches!(ch, 0x200C | 0x200D | 0x2066 | 0x2068 | 0x2069) || (0x2060..=0x2064).contains(&ch)
    });
    let stripped_buf: Vec<u16>;
    let gaps: Option<Vec<u8>>;
    let text: &[u16] = if has_cf {
        let mut t2 = Vec::with_capacity(raw_text.len());
        let mut gi = vec![0u8];
        let mut i = 0;
        while i < raw_text.len() {
            let ch = raw_text[i];
            if (0xD800..=0xDBFF).contains(&ch) && i + 1 < raw_text.len() {
                let lo = raw_text[i + 1];
                if (0xDC00..=0xDFFF).contains(&lo) {
                    t2.push(ch);
                    t2.push(lo);
                    gi.push(0);
                    i += 2;
                    continue;
                }
            }
            if ch == 0x200C {
                *gi.last_mut().unwrap() |= 1;
                i += 1;
                continue;
            }
            if ch == 0x200D {
                *gi.last_mut().unwrap() |= 4;
                i += 1;
                continue;
            }
            if (0x2060..=0x2064).contains(&ch) || matches!(ch, 0x2066 | 0x2068 | 0x2069) {
                *gi.last_mut().unwrap() |= 2;
                i += 1;
                continue;
            }
            t2.push(ch);
            gi.push(0);
            i += 1;
        }
        stripped_buf = t2;
        gaps = Some(gi);
        &stripped_buf
    } else {
        gaps = None;
        raw_text
    };

    let mut w = 0.0;
    let m = match tbl.kr {
        Some(kr) => get_kern(kr),
        None => match tbl.kr_r {
            Some(kr_r) if !tbl.kr0 => get_kern(kr_r),
            _ => None,
        },
    };
    let kk_m = tbl.kk_m.as_deref();
    let kb_m = tbl.krb_m.as_ref();
    let tm = tbl.k3.and_then(get_tri);
    let k3m = tbl.k3m.as_deref();
    let k3k = tbl.k3k.as_deref();
    let k3g = tbl.k3g.as_deref();
    let k3s = tbl.k3s.as_deref();
    let mid3_m = tbl.mid_m;
    let fm_m = tbl.kfm_m.as_deref();
    let fr_m = tbl.kr_r.and_then(get_kern);
    let face_su = m.is_none() && kk_m.is_some() && tbl.v_m.is_some();
    let ak_t = tbl.ak.as_deref();
    let akj_m = ak_t.and_then(|t| get_ak_map("AKJ", t));
    let ake_m = ak_t.and_then(|t| get_ak_map("AKE", t));

    let li_m = match tbl.kr {
        Some(kr) => ligap_slice(kr),
        None => match tbl.kr_r {
            Some(kr_r) if !tbl.kr0 => ligap_slice(kr_r),
            _ => None,
        },
    };
    let li_r = tbl.kr_r.and_then(ligap_slice);
    let ctm = tbl.k3.and_then(get_cfkt);

    let mut a_a1 = false;
    let mut a_a2 = false;
    let mut a_b1 = false;
    let mut a_b2 = false;
    let mut p1: i32 = -1;
    let mut p2: i32 = -1;
    let mut vp: usize = 0;

    let mut i = 0;
    while i < text.len() {
        let mut c = u32::from(text[i]);
        if (0xD800..=0xDBFF).contains(&c) && i + 1 < text.len() {
            let lo = u32::from(text[i + 1]);
            if (0xDC00..=0xDFFF).contains(&lo) {
                c = 0x10000 + ((c - 0xD800) << 10) + (lo - 0xDC00);
                i += 1;
            }
        }
        w += adv(tbl, c, px);

        let c_bmp = c < 0x10000;
        let mut ak_skip = false;
        let mut ak_add = 0.0;
        let mut ak_sup = false;
        if ak_t.is_some() && p1 >= 0 && c_bmp {
            let wk3: u64 = if p2 >= 0 {
                ((p2 as u64) << 32) | ((p1 as u64) << 16) | u64::from(c)
            } else {
                0
            };
            let p1_u = p1 as u32;
            let p2_u = p2.max(0) as u32;
            if AKS_DL.binary_search(&c).is_ok()
                && a_a2
                && AKS_P.binary_search(&p1_u).is_ok()
                && !(p2 >= 0
                    && AKS_TA.binary_search(&p2_u).is_ok()
                    && AKC.binary_search(&wk3).is_ok())
            {
                ak_skip = true;
                ak_sup = true;
            } else if a_b2
                && ((AKS_P.binary_search(&c).is_ok()
                    && AKS_DG.binary_search(&c).is_err()
                    && !(p2 >= 0
                        && AKS_TB.binary_search(&p2_u).is_ok()
                        && AKC.binary_search(&wk3).is_ok()))
                    || (AKS_DG.binary_search(&c).is_ok()
                        && p2 >= 0
                        && AKS_P.binary_search(&p2_u).is_ok()
                        && AKC.binary_search(&wk3).is_err()))
            {
                ak_add = akv(akj_m.as_deref(), ((p1 as u64) << 16) | u64::from(c), px);
                ak_sup = !(p2 >= 0 && AKS_TB.binary_search(&p2_u).is_ok());
            }
            if c == 0x204F && i >= 3 && p2 >= 0 && AKCE.binary_search(&wk3).is_err() {
                ak_add += akv(ake_m.as_deref(), ((p2 as u64) << 16) | (p1 as u64), px);
            }
        }

        let scq = tbl.scq && scq_l(p1) && scq_l(c as i32);
        let g1 = gaps
            .as_ref()
            .map(|g| if vp > 0 { g[vp - 1] } else { 0 })
            .unwrap_or(0);
        let g2 = gaps.as_ref().map(|g| g[vp]).unwrap_or(0);

        let mut ct_hit = false;
        if gaps.is_some() && p1 >= 0 && c_bmp {
            if let Some(tm_map) = tm.as_deref() {
                if p2 >= 0
                    && tm_map
                        .contains_key(&(((p2 as u64) << 32) | ((p1 as u64) << 16) | u64::from(c)))
                {
                    ct_hit = true;
                } else if g2 != 0 && i + 1 < text.len() {
                    let mut nk = u32::from(text[i + 1]);
                    if (0xD800..=0xDBFF).contains(&nk) && i + 2 < text.len() {
                        let lo2 = u32::from(text[i + 2]);
                        if (0xDC00..=0xDFFF).contains(&lo2) {
                            nk = 0x10000 + ((nk - 0xD800) << 10) + (lo2 - 0xDC00);
                        }
                    }
                    if nk < 0x10000
                        && tm_map.contains_key(
                            &(((p1 as u64) << 32) | (u64::from(c) << 16) | u64::from(nk)),
                        )
                    {
                        ct_hit = true;
                    }
                }
            }
        }

        if p1 >= 0 && !ak_skip && c_bmp {
            if let Some(m_map) = m.as_deref() {
                let le = if gaps.is_some() && !ct_hit {
                    let qk = ((p1 as u32) << 16) | c;
                    li_m.and_then(|s| ligap_get(s, qk))
                        .or_else(|| li_r.and_then(|s| ligap_get(s, qk)))
                } else {
                    None
                };
                if let Some((r_val, _)) = le.filter(|&(_, mask)| (g2 & mask) != 0) {
                    w += r_val as f64 * px / 10000.0;
                } else {
                    w += kern_of(
                        m_map,
                        kk_m,
                        kb_m,
                        p1 as u32,
                        c,
                        px,
                        fm_m,
                        if tbl.kr_s { None } else { fr_m.as_deref() },
                        scq,
                    );
                }
            } else if face_su {
                w += kern_face(
                    kk_m.unwrap(),
                    tbl.v_m.as_deref().unwrap(),
                    kb_m,
                    p1 as u32,
                    c,
                    px,
                    scq,
                );
            }
        }
        if ak_add != 0.0 {
            w += ak_add;
        }

        if c_bmp && p2 >= 0 && (tm.is_some() || k3m.is_some() || k3k.is_some() || k3s.is_some()) {
            let q = ((p2 as u64) << 32) | ((p1 as u64) << 16) | u64::from(c);
            let mut tv = if let Some(&ov) = k3m.and_then(|x| x.get(&q)) {
                Some(ov)
            } else if k3k.is_some_and(|x| x.contains(&q)) {
                None
            } else {
                tm.as_deref().and_then(|x| x.get(&q).copied())
            };
            if let Some(sp) = k3s.and_then(|x| x.get(&q)) {
                if px <= 28.0 {
                    let fi = px - 5.0;
                    let ii = fi as i32;
                    tv = Some(if fi <= 0.0 {
                        sp[0]
                    } else if ii >= 23 {
                        sp[23]
                    } else {
                        let u = ii as usize;
                        sp[u] + (sp[u + 1] - sp[u]) * (fi - ii as f64)
                    });
                }
            }
            if tv.is_some() && text.len() != 3 {
                let fv = k3g
                    .and_then(|x| x.get(&q).copied())
                    .or_else(|| mid3_m.and_then(|s| midf_get(s, q)));
                if fv.is_some() {
                    tv = fv;
                }
            }
            if ak_sup {
                tv = None;
            }
            let mut cd = 0.0;
            if gaps.is_some() && (g1 != 0 || g2 != 0) {
                if let Some(ct) = ctm.as_deref().and_then(|x| x.get(&q)) {
                    let leg = |g: u8| -> Option<usize> {
                        if (g & 1) != 0 {
                            Some(0)
                        } else if (g & 4) != 0 {
                            Some(2)
                        } else if (g & 2) != 0 {
                            Some(1)
                        } else {
                            None
                        }
                    };
                    if let Some(l1) = leg(g1) {
                        cd += ct[l1];
                    }
                    if let Some(l2) = leg(g2) {
                        cd += ct[3 + l2];
                    }
                }
            }
            if let Some(tv_v) = tv {
                w += tv_v * px / 10000.0;
            }
            if cd != 0.0 {
                w += cd * px / 10000.0;
            }
        }

        if ak_t.is_some() {
            let n_a = AKS_TA.binary_search(&c).is_ok() || (AKS_P.binary_search(&c).is_ok() && a_a1);
            let n_b = AKS_TB.binary_search(&c).is_ok() || (AKS_P.binary_search(&c).is_ok() && a_b1);
            a_a2 = a_a1;
            a_a1 = n_a;
            a_b2 = a_b1;
            a_b1 = n_b;
        }
        p2 = p1;
        p1 = if c_bmp { c as i32 } else { -1 };
        vp += 1;
        i += 1;
    }
    w
}

fn vertical(tbl: &FontTbl, px: f64) -> [i32; 2] {
    if let Some(&pair) = tbl.s.as_ref().and_then(|s| s.get(&px_bits(px))) {
        return pair;
    }
    [
        js_round(px * tbl.asc) as i32,
        js_round(px * tbl.desc) as i32,
    ]
}

/// Host entry registered into `diting_runtime::webidl::register_font_metrics_host`.
pub(crate) fn measure_text_host(
    req: &mut diting_runtime::webidl::FontMeasureReq<'_>,
) -> diting_runtime::webidl::FontMeasureOut {
    if !req.px.is_finite() || req.px <= 0.0 {
        return diting_runtime::webidl::FontMeasureOut {
            width: 0.0,
            vmet: None,
        };
    }

    let mut tbl: Option<Arc<FontTbl>> = None;
    let mut factor = 1.0;
    for &(name, quoted) in req.fams {
        if name.is_empty() {
            continue;
        }
        let lc = name.to_lowercase();
        if !quoted {
            if let Some(g) = lookup_generic(&lc) {
                tbl = Some(g);
                break;
            }
        } else if let Some(q) = lookup_genq(&lc) {
            tbl = Some(q);
            break;
        }
        if let Some(t2) = lookup_family(&lc) {
            tbl = Some(t2);
            break;
        }
        if let Some(f) = (req.installed_factor)(name) {
            factor = f;
            break;
        }
    }
    let base_tbl = tbl
        .or_else(|| lookup_generic("sans-serif"))
        .unwrap_or_else(def_tbl);

    let face: Option<String> = if req.small_caps {
        let vkey: Option<String> =
            if req.weight_num && (100..=900).contains(&req.weight) && req.weight != 400 {
                Some(req.weight.to_string())
            } else if req.bold_tok {
                Some(if req.italic_tok { "z" } else { "b" }.to_string())
            } else if req.italic_tok {
                Some("i".to_string())
            } else {
                None
            };
        Some(
            vkey.as_deref()
                .and_then(|vk| base_tbl.sc_l.as_ref()?.get(vk).cloned())
                .unwrap_or_else(|| "S".to_string()),
        )
    } else if req.weight_num && req.weight == 500 {
        Some("M".to_string())
    } else if req.weight_num && (100..=300).contains(&req.weight) {
        Some(req.weight.to_string())
    } else if req.weight_num && req.weight >= 600 {
        let nk = req.weight.to_string();
        if resolve_face(&base_tbl, &nk).is_some() {
            Some(nk)
        } else {
            Some(if req.italic_tok { "Z" } else { "B" }.to_string())
        }
    } else if req.bold_tok && req.italic_tok {
        Some("Z".to_string())
    } else if req.bold_tok {
        Some("B".to_string())
    } else if req.italic_tok {
        Some("I".to_string())
    } else {
        None
    };

    let ftbl = if let Some(f) = face.as_deref() {
        resolve_face(&base_tbl, f).unwrap_or_else(|| {
            if f.starts_with('S') {
                resolve_face(&base_tbl, "S").unwrap_or_else(|| Arc::clone(&base_tbl))
            } else if f.parse::<i32>().is_ok_and(|n| n >= 600) {
                resolve_face(&base_tbl, "B").unwrap_or_else(|| Arc::clone(&base_tbl))
            } else {
                Arc::clone(&base_tbl)
            }
        })
    } else {
        Arc::clone(&base_tbl)
    };

    let raw_w = sum_width(&ftbl, req.text_utf16, req.px) * factor;
    let scaled = raw_w * 1e6;
    let width = if scaled.is_finite() {
        js_round(scaled) / 1e6
    } else {
        raw_w
    };
    let vmet = Some(vertical(&ftbl, req.px));
    diting_runtime::webidl::FontMeasureOut { width, vmet }
}
