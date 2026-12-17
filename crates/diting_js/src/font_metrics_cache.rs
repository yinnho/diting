//! Lazy zstd-table decoder and process-wide struct cache for `super::font_metrics`.

use serde_json::Value;
use std::borrow::Borrow;
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::Hash;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use super::font_metrics::{num_key, px_bits, t3_key};
use super::font_metrics_consts::{GENERIC, LIGAP, MIDF, XP};

const SU_FACES: &[&str] = &[
    "B", "I", "Z", "M", "S", "100", "200", "300", "600", "800", "900", "SB", "SI", "SZ", "S100",
    "S200", "S300", "S500", "S600", "S800", "S900",
];
const SU_AK: &[&str] = &["B", "I", "M", "S", "100", "300", "900"];

#[derive(Clone)]
pub(super) struct KnotLadder {
    pub s: Vec<f64>,
    pub t: Vec<usize>,
}

#[derive(Clone)]
pub(super) struct EmojiLadder {
    pub f: f64,
    pub l: Vec<f64>,
    pub x: Vec<bool>,
}

#[derive(Clone)]
pub(super) enum Krb {
    Sparse(Arc<HashMap<u32, HashMap<u64, f64>>>),
    Band(Arc<HashMap<u32, Vec<f64>>>),
}

#[derive(Clone)]
struct SufEntry {
    kk_m: Arc<HashMap<u32, [f64; 3]>>,
    v_m: Arc<HashMap<u32, f64>>,
    krb_m: Arc<HashMap<u32, HashMap<u64, f64>>>,
}

#[derive(Clone)]
struct TrifEntry {
    m: Option<Arc<HashMap<u64, f64>>>,
    k: Option<Arc<HashSet<u64>>>,
    g: Option<Arc<HashMap<u64, f64>>>,
}

#[derive(Clone)]
pub(super) struct FontTbl {
    pub fam_key: String,
    pub t: usize,
    pub x: Option<usize>,
    pub asc: f64,
    pub desc: f64,
    pub s: Option<HashMap<u64, [i32; 2]>>,
    pub as_map: Option<HashMap<u64, HashMap<usize, f64>>>,
    pub xp: Option<HashMap<usize, f64>>,
    pub k: Option<KnotLadder>,
    pub xk: Option<KnotLadder>,
    pub es: Option<EmojiLadder>,
    pub sb: bool,
    pub scq: bool,
    pub sba: Option<[HashMap<usize, f64>; 2]>,
    pub sc_l: Option<HashMap<String, String>>,
    pub kr: Option<usize>,
    pub kr_r: Option<usize>,
    pub kr0: bool,
    pub kr_s: bool,
    pub k3: Option<usize>,
    pub k3f: Option<String>,
    pub kfm_m: Option<Arc<HashMap<u32, f64>>>,
    pub kk_m: Option<Arc<HashMap<u32, [f64; 3]>>>,
    pub v_m: Option<Arc<HashMap<u32, f64>>>,
    pub krb_m: Option<Krb>,
    pub k3m: Option<Arc<HashMap<u64, f64>>>,
    pub k3k: Option<Arc<HashSet<u64>>>,
    pub k3g: Option<Arc<HashMap<u64, f64>>>,
    pub k3s: Option<Arc<HashMap<u64, [f64; 24]>>>,
    pub mid_m: Option<&'static [(u64, f64)]>,
    pub ak: Option<String>,
    pub faces_list: Option<HashSet<String>>,
    pub inline_faces: Option<HashMap<String, Arc<FontTbl>>>,
}

pub(super) type CfktMap = HashMap<u64, [f64; 6]>;
pub(super) type TspMap = HashMap<u64, [f64; 24]>;
pub(super) type AkCurveMap = HashMap<u64, (Vec<f64>, Vec<f64>)>;
pub(super) type SuKkMap = HashMap<u32, [f64; 3]>;
pub(super) type SuKbMap = HashMap<u32, HashMap<u64, f64>>;

/// Maximum cached entries per metadata map (`adv`, `names`, `faces`, `genq`).
const MAX_METRICS_CACHE_ENTRIES: usize = 32;
/// Tighter cap for the heaviest decoded kerning/triple/spline maps.
const MAX_HEAVY_TABLE_ENTRIES: usize = 16;

/// Bounded LRU map for decoded font-metrics tables.
///
/// Caps process-global `MetricsCache` memory across long-lived sessions that
/// visit many sites or probe arbitrary unknown font families.
struct BoundedMap<K, V> {
    cap: usize,
    map: HashMap<K, V>,
    order: VecDeque<K>,
}

impl<K: Eq + Hash + Clone, V: Clone> BoundedMap<K, V> {
    fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            map: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    fn get<Q>(&mut self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let val = self.map.get(key)?.clone();
        // Promote on hit unless already MRU (fast O(1) path for same-font runs).
        let is_back = self.order.back().is_some_and(|back| {
            let b: &Q = back.borrow();
            b == key
        });
        if !is_back {
            if let Some(pos) = self.order.iter().position(|k| {
                let b: &Q = k.borrow();
                b == key
            }) {
                if let Some(k) = self.order.remove(pos) {
                    self.order.push_back(k);
                }
            }
        }
        Some(val)
    }

    fn insert(&mut self, key: K, val: V) {
        if self.map.contains_key(&key) {
            self.map.insert(key.clone(), val);
            if self.order.back() != Some(&key) {
                if let Some(pos) = self.order.iter().position(|k| k == &key) {
                    self.order.remove(pos);
                }
                self.order.push_back(key);
            }
            return;
        }
        while self.map.len() >= self.cap {
            let Some(old) = self.order.pop_front() else {
                break;
            };
            self.map.remove(&old);
        }
        self.order.push_back(key.clone());
        self.map.insert(key, val);
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.map.len()
    }
}

struct MetricsCache {
    adv: BoundedMap<usize, Arc<Vec<f64>>>,
    names: BoundedMap<String, Option<Arc<FontTbl>>>,
    faces: BoundedMap<String, Option<Arc<FontTbl>>>,
    genq: BoundedMap<String, Option<Arc<FontTbl>>>,
    kern: BoundedMap<usize, Option<Arc<HashMap<u32, f64>>>>,
    tri: BoundedMap<usize, Option<Arc<HashMap<u64, f64>>>>,
    cfkt: BoundedMap<usize, Option<Arc<CfktMap>>>,
    trif: BoundedMap<String, Option<TrifEntry>>,
    tsp: BoundedMap<String, Option<Arc<TspMap>>>,
    suf: BoundedMap<String, Option<SufEntry>>,
    su_kk: Option<Arc<SuKkMap>>,
    su_kb: Option<Arc<SuKbMap>>,
    akj: BoundedMap<String, Option<Arc<AkCurveMap>>>,
    ake: BoundedMap<String, Option<Arc<AkCurveMap>>>,
}

impl Default for MetricsCache {
    fn default() -> Self {
        Self {
            adv: BoundedMap::new(MAX_METRICS_CACHE_ENTRIES),
            names: BoundedMap::new(MAX_METRICS_CACHE_ENTRIES),
            faces: BoundedMap::new(MAX_METRICS_CACHE_ENTRIES),
            genq: BoundedMap::new(MAX_METRICS_CACHE_ENTRIES),
            kern: BoundedMap::new(MAX_HEAVY_TABLE_ENTRIES),
            tri: BoundedMap::new(MAX_HEAVY_TABLE_ENTRIES),
            cfkt: BoundedMap::new(MAX_HEAVY_TABLE_ENTRIES),
            trif: BoundedMap::new(MAX_HEAVY_TABLE_ENTRIES),
            tsp: BoundedMap::new(MAX_HEAVY_TABLE_ENTRIES),
            suf: BoundedMap::new(MAX_HEAVY_TABLE_ENTRIES),
            su_kk: None,
            su_kb: None,
            akj: BoundedMap::new(MAX_HEAVY_TABLE_ENTRIES),
            ake: BoundedMap::new(MAX_HEAVY_TABLE_ENTRIES),
        }
    }
}

static METRICS_CACHE: OnceLock<Mutex<MetricsCache>> = OnceLock::new();

fn cache() -> &'static Mutex<MetricsCache> {
    METRICS_CACHE.get_or_init(|| Mutex::new(MetricsCache::default()))
}

fn lock_cache() -> MutexGuard<'static, MetricsCache> {
    cache().lock().unwrap_or_else(PoisonError::into_inner)
}

/// Drop all parsed font-metrics structs from the process-wide `METRICS_CACHE`.
/// Subsequent font measurements re-decode lazily from `font_tables`.
pub(crate) fn clear_metrics_cache() {
    if let Some(lock) = METRICS_CACHE.get() {
        let mut guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
        *guard = MetricsCache::default();
    }
}

pub(super) fn xp_index(cp: u32) -> Option<usize> {
    static MAP: OnceLock<HashMap<u32, usize>> = OnceLock::new();
    MAP.get_or_init(|| {
        XP.iter()
            .copied()
            .enumerate()
            .map(|(i, c)| (c, i))
            .collect()
    })
    .get(&cp)
    .copied()
}

pub(super) fn midf_slice(fam: &str) -> Option<&'static [(u64, f64)]> {
    MIDF.binary_search_by_key(&fam, |&(k, _)| k)
        .ok()
        .map(|i| MIDF[i].1)
}

pub(super) fn midf_get(slice: &'static [(u64, f64)], key: u64) -> Option<f64> {
    slice
        .binary_search_by_key(&key, |&(k, _)| k)
        .ok()
        .map(|i| slice[i].1)
}

pub(super) fn ligap_slice(idx: usize) -> Option<&'static [(u32, i32, u8)]> {
    LIGAP
        .binary_search_by_key(&idx, |&(i, _)| i)
        .ok()
        .map(|i| LIGAP[i].1)
}

pub(super) fn ligap_get(slice: &'static [(u32, i32, u8)], pk: u32) -> Option<(i32, u8)> {
    slice
        .binary_search_by_key(&pk, |&(k, _, _)| k)
        .ok()
        .map(|i| (slice[i].1, slice[i].2))
}

fn ft_json(tbl: &str, key: &str) -> Option<Value> {
    let raw = crate::font_tables::lookup(tbl, key);
    if raw.is_empty() {
        return None;
    }
    serde_json::from_str(&raw).ok()
}

pub(super) fn get_adv(idx: usize) -> Arc<Vec<f64>> {
    if let Some(v) = lock_cache().adv.get(&idx) {
        return v;
    }
    let parsed = ft_json("ADV", &idx.to_string())
        .and_then(|v| v.as_array().cloned())
        .map(|arr| arr.into_iter().map(|x| x.as_f64().unwrap_or(0.0)).collect())
        .unwrap_or_else(|| vec![0.0; 95]);
    let arc = Arc::new(parsed);
    lock_cache().adv.insert(idx, Arc::clone(&arc));
    arc
}

pub(super) fn get_kern(idx: usize) -> Option<Arc<HashMap<u32, f64>>> {
    if let Some(v) = lock_cache().kern.get(&idx) {
        return v;
    }
    let parsed = ft_json("KERN", &idx.to_string()).and_then(|v| {
        let obj = v.as_object()?;
        let mut m = HashMap::with_capacity(obj.len());
        for (k, val) in obj {
            if let (Some(nk), Some(fv)) = (num_key(k), val.as_f64()) {
                m.insert(nk, fv);
            }
        }
        Some(Arc::new(m))
    });
    lock_cache().kern.insert(idx, parsed.clone());
    parsed
}

pub(super) fn get_tri(idx: usize) -> Option<Arc<HashMap<u64, f64>>> {
    if let Some(v) = lock_cache().tri.get(&idx) {
        return v;
    }
    let parsed = ft_json("TRI", &idx.to_string()).and_then(|v| {
        let obj = v.as_object()?;
        let mut m = HashMap::with_capacity(obj.len());
        for (k, val) in obj {
            if let (Some(tk), Some(fv)) = (t3_key(k), val.as_f64()) {
                m.insert(tk, fv);
            }
        }
        Some(Arc::new(m))
    });
    lock_cache().tri.insert(idx, parsed.clone());
    parsed
}

pub(super) fn get_cfkt(idx: usize) -> Option<Arc<HashMap<u64, [f64; 6]>>> {
    if let Some(v) = lock_cache().cfkt.get(&idx) {
        return v;
    }
    let parsed = ft_json("CFKT", &idx.to_string()).and_then(|v| {
        let obj = v.as_object()?;
        let mut m = HashMap::with_capacity(obj.len());
        for (k, val) in obj {
            let arr = val.as_array()?;
            if arr.len() >= 6 {
                if let Some(tk) = t3_key(k) {
                    let mut row = [0.0; 6];
                    for (i, slot) in row.iter_mut().enumerate() {
                        *slot = arr[i].as_f64().unwrap_or(0.0);
                    }
                    m.insert(tk, row);
                }
            }
        }
        Some(Arc::new(m))
    });
    lock_cache().cfkt.insert(idx, parsed.clone());
    parsed
}

fn get_trif(tag: &str) -> Option<TrifEntry> {
    if let Some(v) = lock_cache().trif.get(tag) {
        return v;
    }
    let parsed = ft_json("TRIF", tag).and_then(|v| {
        let obj = v.as_object()?;
        let m = obj.get("m").and_then(|x| x.as_object()).map(|mo| {
            Arc::new(
                mo.iter()
                    .filter_map(|(k, v)| Some((t3_key(k)?, v.as_f64()?)))
                    .collect(),
            )
        });
        let k = obj
            .get("k")
            .and_then(|x| x.as_array())
            .map(|ka| Arc::new(ka.iter().filter_map(|v| t3_key(v.as_str()?)).collect()));
        let g = obj.get("g").and_then(|x| x.as_object()).map(|go| {
            Arc::new(
                go.iter()
                    .filter_map(|(k, v)| Some((t3_key(k)?, v.as_f64()?)))
                    .collect(),
            )
        });
        Some(TrifEntry { m, k, g })
    });
    lock_cache().trif.insert(tag.to_string(), parsed.clone());
    parsed
}

fn get_tsp(tag: &str) -> Option<Arc<HashMap<u64, [f64; 24]>>> {
    if let Some(v) = lock_cache().tsp.get(tag) {
        return v;
    }
    let parsed = ft_json("TSP", tag).and_then(|v| {
        let obj = v.as_object()?;
        let mut m = HashMap::with_capacity(obj.len());
        for (k, val) in obj {
            let arr = val.as_array()?;
            if arr.len() >= 24 {
                if let Some(tk) = t3_key(k) {
                    let mut row = [0.0; 24];
                    for (i, slot) in row.iter_mut().enumerate() {
                        *slot = arr[i].as_f64().unwrap_or(0.0);
                    }
                    m.insert(tk, row);
                }
            }
        }
        Some(Arc::new(m))
    });
    lock_cache().tsp.insert(tag.to_string(), parsed.clone());
    parsed
}

fn parse_kk_map(v: &Value) -> Arc<HashMap<u32, [f64; 3]>> {
    let mut m = HashMap::new();
    if let Some(obj) = v.as_object() {
        for (k, val) in obj {
            if let (Some(nk), Some(arr)) = (num_key(k), val.as_array()) {
                if arr.len() >= 3 {
                    m.insert(
                        nk,
                        [
                            arr[0].as_f64().unwrap_or(0.0),
                            arr[1].as_f64().unwrap_or(0.0),
                            arr[2].as_f64().unwrap_or(0.0),
                        ],
                    );
                }
            }
        }
    }
    Arc::new(m)
}

fn parse_sparse_kb(v: &Value) -> Arc<HashMap<u32, HashMap<u64, f64>>> {
    let mut m = HashMap::new();
    if let Some(obj) = v.as_object() {
        for (k, inner) in obj {
            if let (Some(nk), Some(io)) = (num_key(k), inner.as_object()) {
                let mut sub = HashMap::with_capacity(io.len());
                for (px_s, pv) in io {
                    if let (Ok(px), Some(f)) = (px_s.parse::<f64>(), pv.as_f64()) {
                        sub.insert(px_bits(px), f);
                    }
                }
                m.insert(nk, sub);
            }
        }
    }
    Arc::new(m)
}

fn get_su_base() -> (Arc<SuKkMap>, Arc<SuKbMap>) {
    {
        let g = lock_cache();
        if let (Some(kk), Some(kb)) = (g.su_kk.clone(), g.su_kb.clone()) {
            return (kk, kb);
        }
    }
    let kk = ft_json("SU", "kk")
        .map(|v| parse_kk_map(&v))
        .unwrap_or_default();
    let kb = ft_json("SU", "kb")
        .map(|v| parse_sparse_kb(&v))
        .unwrap_or_default();
    let mut g = lock_cache();
    g.su_kk = Some(Arc::clone(&kk));
    g.su_kb = Some(Arc::clone(&kb));
    (kk, kb)
}

fn get_suf(tag: &str) -> Option<SufEntry> {
    if !SU_FACES.contains(&tag) {
        return None;
    }
    if let Some(v) = lock_cache().suf.get(tag) {
        return v;
    }
    let parsed = ft_json("SUF", tag).and_then(|v| {
        let obj = v.as_object()?;
        let kk_m = obj.get("kk").map(parse_kk_map)?;
        let v_m = Arc::new(
            obj.get("v100")?
                .as_object()?
                .iter()
                .filter_map(|(k, x)| Some((num_key(k)?, x.as_f64()?)))
                .collect(),
        );
        let krb_m = obj.get("kb").map(parse_sparse_kb)?;
        Some(SufEntry { kk_m, v_m, krb_m })
    });
    lock_cache().suf.insert(tag.to_string(), parsed.clone());
    parsed
}

pub(super) fn get_ak_map(tbl_name: &str, tag: &str) -> Option<Arc<AkCurveMap>> {
    {
        let mut g = lock_cache();
        let map = if tbl_name == "AKJ" {
            &mut g.akj
        } else {
            &mut g.ake
        };
        if let Some(v) = map.get(tag) {
            return v;
        }
    }
    let parsed = ft_json(tbl_name, tag).and_then(|v| {
        let obj = v.as_object()?;
        let mut m = HashMap::with_capacity(obj.len());
        for (k, val) in obj {
            let pk = k.parse::<u64>().ok()?;
            let pair = val.as_array()?;
            if pair.len() >= 2 {
                let s: Vec<f64> = pair[0]
                    .as_array()?
                    .iter()
                    .map(|x| x.as_f64().unwrap_or(0.0))
                    .collect();
                let vvec: Vec<f64> = pair[1]
                    .as_array()?
                    .iter()
                    .map(|x| x.as_f64().unwrap_or(0.0))
                    .collect();
                m.insert(pk, (s, vvec));
            }
        }
        Some(Arc::new(m))
    });
    let mut g = lock_cache();
    let map = if tbl_name == "AKJ" {
        &mut g.akj
    } else {
        &mut g.ake
    };
    map.insert(tag.to_string(), parsed.clone());
    parsed
}

fn parse_knot_ladder(v: &Value) -> Option<KnotLadder> {
    let o = v.as_object()?;
    let s = o
        .get("s")?
        .as_array()?
        .iter()
        .map(|x| x.as_f64().unwrap_or(0.0))
        .collect();
    let t = o
        .get("t")?
        .as_array()?
        .iter()
        .map(|x| x.as_u64().unwrap_or(0) as usize)
        .collect();
    Some(KnotLadder { s, t })
}

fn parse_raw_tbl(fam_key: &str, v: &Value) -> Option<FontTbl> {
    let o = v.as_object()?;
    let s = o.get("s").and_then(|x| x.as_object()).map(|so| {
        so.iter()
            .filter_map(|(k, arr)| {
                let px = k.parse::<f64>().ok()?;
                let a = arr.as_array()?;
                Some((
                    px_bits(px),
                    [a.first()?.as_i64()? as i32, a.get(1)?.as_i64()? as i32],
                ))
            })
            .collect()
    });
    let as_map = o.get("as").and_then(|x| x.as_object()).map(|ao| {
        ao.iter()
            .filter_map(|(k, row)| {
                let px = k.parse::<f64>().ok()?;
                let ro = row.as_object()?;
                let rm = ro
                    .iter()
                    .filter_map(|(idx_s, fv)| Some((idx_s.parse::<usize>().ok()?, fv.as_f64()?)))
                    .collect();
                Some((px_bits(px), rm))
            })
            .collect()
    });
    let xp = o.get("xp").and_then(|x| x.as_object()).map(|xo| {
        xo.iter()
            .filter_map(|(idx_s, fv)| Some((idx_s.parse::<usize>().ok()?, fv.as_f64()?)))
            .collect()
    });
    let es = o.get("es").and_then(|x| x.as_object()).and_then(|eo| {
        let f = eo.get("f")?.as_f64()?;
        let l = eo
            .get("l")?
            .as_array()?
            .iter()
            .map(|n| n.as_f64().unwrap_or(0.0))
            .collect();
        let xvec = eo
            .get("x")?
            .as_array()?
            .iter()
            .map(|n| n.as_i64().unwrap_or(0) != 0)
            .collect();
        Some(EmojiLadder { f, l, x: xvec })
    });
    let sba = o.get("sba").and_then(|x| x.as_object()).map(|so| {
        let parse_side = |key: &str| -> HashMap<usize, f64> {
            so.get(key)
                .and_then(|v| v.as_object())
                .map(|m| {
                    m.iter()
                        .filter_map(|(k, v)| Some((k.parse::<usize>().ok()?, v.as_f64()?)))
                        .collect()
                })
                .unwrap_or_default()
        };
        [parse_side("bump"), parse_side("arch")]
    });
    let sc_l = o.get("scL").and_then(|x| x.as_object()).map(|lo| {
        lo.iter()
            .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
            .collect()
    });
    let kfm_m = o.get("kfm").and_then(|x| x.as_object()).map(|ko| {
        Arc::new(
            ko.iter()
                .filter_map(|(k, v)| Some((num_key(k)?, v.as_f64()?)))
                .collect(),
        )
    });
    let krb_m = o.get("krb").and_then(|x| x.as_object()).map(|ko| {
        Krb::Band(Arc::new(
            ko.iter()
                .filter_map(|(k, arr)| {
                    let nk = num_key(k)?;
                    let vec = arr
                        .as_array()?
                        .iter()
                        .map(|n| n.as_f64().unwrap_or(0.0))
                        .collect();
                    Some((nk, vec))
                })
                .collect(),
        ))
    });
    let faces_list = o.get("__faces").and_then(|x| x.as_array()).map(|fa| {
        fa.iter()
            .filter_map(|s| Some(s.as_str()?.to_string()))
            .collect()
    });
    let inline_faces = o.get("f").and_then(|x| x.as_object()).map(|fo| {
        fo.iter()
            .filter_map(|(fk, fv)| Some((fk.clone(), Arc::new(parse_raw_tbl(fam_key, fv)?))))
            .collect()
    });

    Some(FontTbl {
        fam_key: fam_key.to_string(),
        t: o.get("t").and_then(|x| x.as_u64()).unwrap_or(0) as usize,
        x: o.get("x").and_then(|x| x.as_u64()).map(|n| n as usize),
        asc: o.get("asc").and_then(|x| x.as_f64()).unwrap_or(0.905),
        desc: o.get("desc").and_then(|x| x.as_f64()).unwrap_or(0.212),
        s,
        as_map,
        xp,
        k: o.get("k").and_then(parse_knot_ladder),
        xk: o.get("xk").and_then(parse_knot_ladder),
        es,
        sb: o.get("sb").and_then(|x| x.as_i64()).unwrap_or(0) != 0,
        scq: o.get("scq").and_then(|x| x.as_i64()).unwrap_or(0) != 0,
        sba,
        sc_l,
        kr: o.get("kr").and_then(|x| x.as_u64()).map(|n| n as usize),
        kr_r: o.get("krR").and_then(|x| x.as_u64()).map(|n| n as usize),
        kr0: o.get("kr0").and_then(|x| x.as_i64()).unwrap_or(0) != 0,
        kr_s: o.get("krS").and_then(|x| x.as_i64()).unwrap_or(0) != 0,
        k3: o.get("k3").and_then(|x| x.as_u64()).map(|n| n as usize),
        k3f: o
            .get("k3f")
            .and_then(|x| x.as_str())
            .map(ToString::to_string),
        kfm_m,
        kk_m: None,
        v_m: None,
        krb_m,
        k3m: None,
        k3k: None,
        k3g: None,
        k3s: None,
        mid_m: None,
        ak: None,
        faces_list,
        inline_faces,
    })
}

fn fix_k3f(e: &mut FontTbl) {
    if let Some(tag) = e.k3f.clone() {
        if let Some(trif) = get_trif(&tag) {
            if trif.m.is_some() {
                e.k3m = trif.m;
            }
            if trif.k.is_some() {
                e.k3k = trif.k;
            }
            if trif.g.is_some() {
                e.k3g = trif.g;
            }
        }
    }
}

pub(super) fn lookup_family(nk: &str) -> Option<Arc<FontTbl>> {
    if let Some(cached) = lock_cache().names.get(nk) {
        return cached;
    }
    let raw = ft_json("NAMES", nk);
    let built = raw
        .as_ref()
        .and_then(|v| parse_raw_tbl(nk, v))
        .map(|mut fam| {
            let mm = midf_slice(nk);
            if nk == "system-ui" {
                fam.k3s = get_tsp("R");
                if mm.is_some() {
                    fam.mid_m = mm;
                }
                let (kk, kb) = get_su_base();
                fam.kk_m = Some(kk);
                fam.krb_m = Some(Krb::Sparse(kb));
                fam.ak = Some("R".to_string());
            } else if mm.is_some() {
                fam.mid_m = mm;
            }
            Arc::new(fam)
        });
    lock_cache().names.insert(nk.to_string(), built.clone());
    built
}

pub(super) fn lookup_generic(name_lc: &str) -> Option<Arc<FontTbl>> {
    let target = GENERIC
        .binary_search_by_key(&name_lc, |&(k, _)| k)
        .ok()
        .map(|i| GENERIC[i].1)?;
    lookup_family(target)
}

pub(super) fn lookup_genq(name_lc: &str) -> Option<Arc<FontTbl>> {
    if let Some(cached) = lock_cache().genq.get(name_lc) {
        return cached;
    }
    let built = ft_json("GENQ", name_lc)
        .and_then(|v| parse_raw_tbl(name_lc, &v))
        .map(Arc::new);
    lock_cache().genq.insert(name_lc.to_string(), built.clone());
    built
}

pub(super) fn def_tbl() -> Arc<FontTbl> {
    lookup_family("__absent__").expect("__absent__ font table exists")
}

pub(super) fn resolve_face(fam: &Arc<FontTbl>, face: &str) -> Option<Arc<FontTbl>> {
    if let Some(inline) = &fam.inline_faces {
        return inline.get(face).cloned();
    }
    let faces = fam.faces_list.as_ref()?;
    if !faces.contains(face) {
        return None;
    }
    let full_key = format!("{}#{face}", fam.fam_key);
    if let Some(cached) = lock_cache().faces.get(full_key.as_str()) {
        return cached;
    }
    let raw_krb = ft_json("NAMES_F", &full_key);
    let built = raw_krb
        .as_ref()
        .and_then(|v| parse_raw_tbl(&fam.fam_key, v))
        .map(|mut e| {
            let has_band_krb = e.krb_m.clone();
            if fam.fam_key == "system-ui" {
                fix_k3f(&mut e);
                if face != "R" {
                    if let Some(tsp) = get_tsp(face) {
                        e.k3s = Some(tsp);
                    }
                }
                if fam.mid_m.is_some() && e.mid_m.is_none() {
                    e.mid_m = fam.mid_m;
                }
                if let Some(m) = get_suf(face) {
                    e.kk_m = Some(m.kk_m);
                    e.v_m = Some(m.v_m);
                    e.krb_m = Some(Krb::Sparse(m.krb_m));
                }
                if matches!(face, "100" | "200" | "300") && e.kk_m.is_none() {
                    e.kr = fam.kr;
                    e.kk_m = fam.kk_m.clone();
                    e.krb_m = fam.krb_m.clone();
                }
                if matches!(face, "600" | "800" | "900") && e.kk_m.is_none() && faces.contains("B")
                {
                    if let Some(b) = get_suf("B") {
                        e.kk_m = Some(b.kk_m);
                        e.v_m = Some(b.v_m);
                        e.krb_m = Some(Krb::Sparse(b.krb_m));
                    }
                }
                if SU_AK.contains(&face) {
                    e.ak = Some(face.to_string());
                }
                if has_band_krb.is_some() {
                    e.krb_m = has_band_krb;
                }
            } else {
                fix_k3f(&mut e);
                if fam.mid_m.is_some() && e.mid_m.is_none() {
                    e.mid_m = fam.mid_m;
                }
            }
            Arc::new(e)
        });
    lock_cache().faces.insert(full_key, built.clone());
    built
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_map_enforces_cap_and_promotes_lru_hits() {
        let mut m: BoundedMap<String, usize> = BoundedMap::new(3);
        m.insert("a".to_string(), 1);
        m.insert("b".to_string(), 2);
        m.insert("c".to_string(), 3);
        assert_eq!(m.len(), 3);

        // Touch "a" so "b" becomes the least-recently-used key.
        assert_eq!(m.get("a"), Some(1));
        m.insert("d".to_string(), 4);
        assert_eq!(m.len(), 3);
        assert_eq!(m.get("b"), None, "LRU entry must be evicted");
        assert_eq!(m.get("a"), Some(1), "recently accessed entry survives");
        assert_eq!(m.get("c"), Some(3));
        assert_eq!(m.get("d"), Some(4));

        // Re-inserting an existing key updates in place without growing len/order.
        m.insert("c".to_string(), 30);
        assert_eq!(m.len(), 3);
        assert_eq!(m.order.len(), 3);
        assert_eq!(m.get("c"), Some(30));
    }

    #[test]
    fn metrics_cache_names_map_stays_bounded_under_unknown_font_storm() {
        for i in 0..(MAX_METRICS_CACHE_ENTRIES + 24) {
            let fam = format!("__synthetic_unknown_font_{i}__");
            assert!(lookup_family(&fam).is_none());
        }
        let len = lock_cache().names.len();
        assert!(
            len <= MAX_METRICS_CACHE_ENTRIES,
            "names cache must not exceed {MAX_METRICS_CACHE_ENTRIES}, got {len}"
        );
    }

    #[test]
    fn clear_metrics_cache_resets_tables_and_repopulates() {
        let mut local = MetricsCache::default();
        local.adv.insert(0, Arc::new(vec![1.0, 2.0]));
        local.names.insert("test".to_string(), None);
        assert_eq!(local.adv.len(), 1);
        assert_eq!(local.names.len(), 1);
        local = MetricsCache::default();
        assert_eq!(local.adv.len(), 0);
        assert_eq!(local.names.len(), 0);

        let _ = lookup_family("__absent__");
        clear_metrics_cache();
        assert!(lookup_family("__absent__").is_some());
    }
}
