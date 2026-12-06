//! Per-host route memory (aginxos REQ #414, lifted out of search/dual_path.rs
//! 2026-11-22): which hosts' direct leg keeps dying, and which the proxy leg
//! carried after direct failed. One table for every transport — fetch,
//! download, render, robots, search all consult it through
//! `env_knobs::should_auto_proxy`, and it survives a process restart:
//! persisted to `app_data_dir/route-table.json` (0600, atomic tmp+rename, the
//! cookie store's discipline). Ephemeral instances keep it in memory only —
//! the benchmark fleet's learning is real within a run but writes nothing.
//!
//! Semantics (unchanged from dual_path): a direct success clears the host; a
//! direct failure bumps the streak and sentences the host at
//! [`DIRECT_FAIL_THRESHOLD`] for [`DIRECT_SKIP_SECS`]. A proxy leg that
//! carries the page after direct failed ([`note_proxy_win`]) is stronger
//! evidence than a bare probe failure, so it sentences longer
//! ([`PROXY_WIN_SKIP_SECS`]). Sentences expire and the next direct probe is
//! allowed through — networks change.
//!
//! Between the two sits [`note_proxy_pending`]: the moment a fetch starts
//! its proxy fallback after direct died at transport, the host is pinned to
//! the proxy for a short window ([`PROXY_PENDING_SECS`]). Without it the
//! streak is still below the threshold, so a caller's immediate retry (the
//! benchmark harness retries once, right away) walks the same dead direct
//! route again and burns its whole budget there — the proxy fallback only
//! ever gets the leftovers, and both attempts die. The pin is suspicion, not
//! proof: a proxy win supersedes it with the six-hour sentence, a later
//! direct success clears it, and if the proxy leg dies too the pin simply
//! expires and direct is probed again.

use std::collections::HashMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Consecutive direct failures before a host is sentenced to proxy-only.
pub const DIRECT_FAIL_THRESHOLD: u8 = 2;
/// How long a probe-failure sentence lasts; any direct success lifts it.
pub const DIRECT_SKIP_SECS: u64 = 600;
/// Proxy-confirmed sentence: the proxy leg carrying the page after direct
/// died is proof, not suspicion — the sentence runs six hours, not minutes.
pub const PROXY_WIN_SKIP_SECS: u64 = 6 * 3600;
/// How long a *started* proxy fallback pins the host to the proxy: long
/// enough that the caller's immediate retry goes straight through the tunnel
/// instead of re-burning its budget on the route that just died, short
/// enough that a fluke direct failure self-heals if the proxy leg dies too.
pub const PROXY_PENDING_SECS: u64 = 120;
/// How long a learned direct-win stays cached before re-probing.
pub const DIRECT_WIN_TTL_SECS: u64 = 2 * 3600;
/// Hosts tracked before eviction (expired first, then soonest-to-expire).
/// Sized so large crawls + all their CDN/subresource hosts never evict live
/// learned routes mid-run.
pub const DIRECT_FAILS_CAP: usize = 2048;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LearnedRoute {
    Direct,
    Proxy,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DirectFailState {
    pub fails: u8,
    pub skip_until: u64,
    #[serde(default)]
    pub preferred: Option<LearnedRoute>,
    #[serde(default)]
    pub preferred_until: u64,
    #[serde(default)]
    pub direct_ttfb_ms: u32,
    #[serde(default)]
    pub proxy_ttfb_ms: u32,
}

impl DirectFailState {
    fn empty() -> Self {
        Self {
            fails: 0,
            skip_until: 0,
            preferred: None,
            preferred_until: 0,
            direct_ttfb_ms: 0,
            proxy_ttfb_ms: 0,
        }
    }

    fn effective_expiry(&self) -> u64 {
        self.skip_until.max(self.preferred_until)
    }

    fn is_live(&self, now: u64) -> bool {
        self.skip_until > now
            || (self.preferred.is_some() && self.preferred_until > now)
            || (self.fails > 0 && self.skip_until == 0)
    }
}

fn ewma_ms(prev: u32, sample: u32) -> u32 {
    if sample == 0 {
        return prev;
    }
    if prev == 0 {
        return sample;
    }
    ((u64::from(prev) * 3 + u64::from(sample)) / 4) as u32
}

fn evict_if_over_cap(map: &mut HashMap<String, DirectFailState>, keep_host: &str, now: u64) {
    if map.len() <= DIRECT_FAILS_CAP {
        return;
    }
    map.retain(|k, s| k.as_str() == keep_host || s.is_live(now));
    while map.len() > DIRECT_FAILS_CAP {
        let Some(k) = map
            .iter()
            .filter(|(k, _)| k.as_str() != keep_host)
            .min_by_key(|(_, s)| (s.effective_expiry(), s.fails))
            .map(|(k, _)| k.clone())
        else {
            break;
        };
        map.remove(&k);
    }
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Host part of a URL — the table's key shape. None on unparseable input.
pub fn host_of(url: &str) -> Option<String> {
    url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_string()))
}

/// Seconds left on a host's proxy-only sentence (0 = probe allowed). Pure
/// half — the global path feeds it the shared map, tests feed their own.
pub fn direct_skip_remaining(map: &HashMap<String, DirectFailState>, host: &str, now: u64) -> u64 {
    match map.get(host) {
        Some(s) if s.skip_until > now => s.skip_until - now,
        _ => 0,
    }
}

/// Record a direct-probe outcome over any map. Ok clears the host; a fail
/// bumps the streak, sentencing it once the threshold is reached, and the
/// map is capped (expired entries first, then the soonest-to-expire).
pub fn note_direct_outcome(
    map: &mut HashMap<String, DirectFailState>,
    host: &str,
    ok: bool,
    now: u64,
) {
    if ok {
        map.remove(host);
        return;
    }
    let st = map
        .entry(host.to_string())
        .or_insert_with(DirectFailState::empty);
    if st.preferred == Some(LearnedRoute::Direct) {
        st.preferred = None;
        st.preferred_until = 0;
    }
    st.fails = st.fails.saturating_add(1);
    if st.fails >= DIRECT_FAIL_THRESHOLD {
        st.skip_until = now.saturating_add(DIRECT_SKIP_SECS);
    }
    evict_if_over_cap(map, host, now);
}

/// Pure lookup for a host's currently valid learned route (direct or proxy).
pub fn learned_route_in(
    map: &HashMap<String, DirectFailState>,
    host: &str,
    now: u64,
) -> Option<LearnedRoute> {
    let st = map.get(host)?;
    if st.skip_until > now {
        return Some(LearnedRoute::Proxy);
    }
    if let Some(pref) = st.preferred {
        if st.preferred_until > now {
            return Some(pref);
        }
    }
    None
}

/// Record a verified route win (e.g. from hedged racing or per-request
/// failover) along with observed TTFB in milliseconds.
pub fn note_route_win_in(
    map: &mut HashMap<String, DirectFailState>,
    host: &str,
    via_proxy: bool,
    ttfb_ms: u32,
    now: u64,
) {
    let st = map
        .entry(host.to_string())
        .or_insert_with(DirectFailState::empty);
    if via_proxy {
        st.proxy_ttfb_ms = ewma_ms(st.proxy_ttfb_ms, ttfb_ms);
        st.preferred = Some(LearnedRoute::Proxy);
        let until = now.saturating_add(PROXY_WIN_SKIP_SECS);
        if st.preferred_until < until {
            st.preferred_until = until;
        }
        if st.skip_until < until {
            st.skip_until = until;
        }
    } else {
        st.direct_ttfb_ms = ewma_ms(st.direct_ttfb_ms, ttfb_ms);
        st.fails = 0;
        st.skip_until = 0;
        st.preferred = Some(LearnedRoute::Direct);
        let until = now.saturating_add(DIRECT_WIN_TTL_SECS);
        if st.preferred_until < until {
            st.preferred_until = until;
        }
    }
    evict_if_over_cap(map, host, now);
}

/// Clear a cached `LearnedRoute::Direct` preference for `host` (e.g. when a
/// direct response won TTFB headers fast on a nearby CDN edge and then
/// throttled its body stream), allowing subsequent requests to hedge again.
pub fn clear_direct_win_in(map: &mut HashMap<String, DirectFailState>, host: &str) -> bool {
    let Some(st) = map.get_mut(host) else {
        return false;
    };
    if st.preferred != Some(LearnedRoute::Direct) {
        return false;
    }
    st.preferred = None;
    st.preferred_until = 0;
    true
}

/// Revoke a cached `LearnedRoute::Direct` entry in the shared route table.
pub fn clear_direct_win(host: &str) {
    let body = with_table(|m| {
        if clear_direct_win_in(m, host) {
            snapshot_for_persist(m)
        } else {
            None
        }
    });
    if let Some(body) = body {
        write_persisted_body(body);
    }
}

/// Clear any active proxy pin for `host` after a proxy transport failure so
/// subsequent requests can immediately try direct / race.
pub fn note_proxy_fail_in(map: &mut HashMap<String, DirectFailState>, host: &str) -> bool {
    let Some(st) = map.get_mut(host) else {
        return false;
    };
    let had_proxy = st.skip_until > 0 || st.preferred == Some(LearnedRoute::Proxy);
    if !had_proxy {
        return false;
    }
    st.skip_until = 0;
    if st.preferred == Some(LearnedRoute::Proxy) {
        st.preferred = None;
        st.preferred_until = 0;
    }
    true
}

/// The proxy fallback is starting after direct died (transport death or a
/// geo-stub body). Pin the host to the proxy for [`PROXY_PENDING_SECS`] —
/// never shortening a longer sentence already on the books, and never
/// touching the failure streak: the pin is about route timing, the streak
/// about direct-route health, and the direct failure itself was already
/// noted (or, on the geo path, wasn't one to note).
pub fn note_proxy_pending_outcome(
    map: &mut HashMap<String, DirectFailState>,
    host: &str,
    now: u64,
) {
    let st = map
        .entry(host.to_string())
        .or_insert_with(DirectFailState::empty);
    let until = now.saturating_add(PROXY_PENDING_SECS);
    if st.skip_until < until {
        st.skip_until = until;
    }
    evict_if_over_cap(map, host, now);
}

/// The table file: `DITING_STORAGE_DIR` / `DITING_COOKIE_STORE_DIR` pin an
/// isolated instance's table (same isolation contract as cache.db and the
/// cookie jar); everyone else shares `app_data_dir/route-table.json`.
/// Ephemeral instances get `None` — memory only, zero disk touch.
fn table_path() -> Option<PathBuf> {
    if crate::env_knobs::ephemeral() {
        return None;
    }
    if let Ok(dir) =
        std::env::var("DITING_STORAGE_DIR").or_else(|_| std::env::var("DITING_COOKIE_STORE_DIR"))
    {
        if !dir.is_empty() {
            return Some(PathBuf::from(dir).join("route-table.json"));
        }
    }
    #[cfg(test)]
    {
        None
    }
    #[cfg(not(test))]
    {
        crate::env_knobs::app_data_dir().map(|d| d.join("route-table.json"))
    }
}

fn load_table() -> HashMap<String, DirectFailState> {
    let Some(path) = table_path() else {
        return HashMap::new();
    };
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return HashMap::new();
    };
    let mut map: HashMap<String, DirectFailState> = serde_json::from_str(&raw).unwrap_or_default();
    // Expired sentences are dead weight on both memory and disk.
    let now = now_secs();
    map.retain(|_, s| s.is_live(now));
    map
}

/// Atomic, owner-only write (unique tmp + rename) — called *outside* the
/// `TABLE` mutex so disk I/O never blocks concurrent routing lookups, and
/// using a PID+sequence temp filename so multiple processes sharing
/// `app_data_dir` never race on the same `.tmp` path.
fn write_persisted_body(body: String) {
    static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let Some(path) = table_path() else {
        return;
    };
    let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_extension(format!("json.{}.{}.tmp", std::process::id(), seq));
    if std::fs::write(&tmp, body.as_bytes()).is_err() {
        return;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    if std::fs::rename(&tmp, &path).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

fn snapshot_for_persist(map: &HashMap<String, DirectFailState>) -> Option<String> {
    table_path()?;
    serde_json::to_string(map).ok()
}

static TABLE: std::sync::OnceLock<std::sync::Mutex<HashMap<String, DirectFailState>>> =
    std::sync::OnceLock::new();

fn with_table<R>(f: impl FnOnce(&mut HashMap<String, DirectFailState>) -> R) -> R {
    let m = TABLE.get_or_init(|| std::sync::Mutex::new(load_table()));
    let mut map = m.lock().unwrap_or_else(|e| e.into_inner());
    f(&mut map)
}

/// Seconds left on a host's proxy-only sentence (0 = direct allowed).
/// Read path — consults the shared table.
pub fn skip_direct_remaining(host: &str) -> u64 {
    with_table(|m| direct_skip_remaining(m, host, now_secs()))
}

/// A direct leg's outcome. Success lifts any sentence (and only persists
/// when an entry actually existed); failure bumps the streak, sentencing at
/// the threshold.
pub fn note_direct(host: &str, ok: bool) {
    let body = with_table(|m| {
        let changed = if ok {
            match m.get_mut(host) {
                // A per-hop hedge/failover already measured this host and
                // recorded the winning leg. The caller's "direct leg ok" is a
                // page-level classification that cannot see which leg the
                // document hop actually rode, so it must not erase that
                // evidence — only the failure streak resets.
                Some(st) if st.preferred.is_some() => {
                    let had = st.fails != 0;
                    st.fails = 0;
                    had
                }
                Some(_) => m.remove(host).is_some(),
                None => false,
            }
        } else {
            note_direct_outcome(m, host, false, now_secs());
            true
        };
        if changed {
            snapshot_for_persist(m)
        } else {
            None
        }
    });
    if let Some(body) = body {
        write_persisted_body(body);
    }
}

/// The proxy leg carried the page after direct failed (transport death or a
/// geo-stub body) — proof, not suspicion. Sentence the host to proxy for
/// [`PROXY_WIN_SKIP_SECS`].
pub fn note_proxy_win(host: &str) {
    let body = with_table(|m| {
        let now = now_secs();
        let until = now.saturating_add(PROXY_WIN_SKIP_SECS);
        let st = m
            .entry(host.to_string())
            .or_insert_with(DirectFailState::empty);
        st.fails = DIRECT_FAIL_THRESHOLD;
        st.skip_until = until;
        st.preferred = Some(LearnedRoute::Proxy);
        st.preferred_until = until;
        evict_if_over_cap(m, host, now);
        snapshot_for_persist(m)
    });
    if let Some(body) = body {
        write_persisted_body(body);
    }
}

/// Current learned route for `host` (if any unexpired entry exists).
pub fn learned_route(host: &str) -> Option<LearnedRoute> {
    with_table(|m| learned_route_in(m, host, now_secs()))
}

/// Record a verified route win (direct or proxy) with observed TTFB (ms).
/// Avoids rewriting disk when the host already holds the same unexpired
/// preferred route and has been updated recently.
pub fn note_route_win(host: &str, via_proxy: bool, ttfb_ms: u32) {
    let body = with_table(|m| {
        let now = now_secs();
        let target = if via_proxy {
            LearnedRoute::Proxy
        } else {
            LearnedRoute::Direct
        };
        let already_fresh = m.get(host).is_some_and(|s| {
            s.preferred == Some(target) && s.preferred_until > now.saturating_add(1800)
        });
        note_route_win_in(m, host, via_proxy, ttfb_ms, now);
        if !already_fresh {
            snapshot_for_persist(m)
        } else {
            None
        }
    });
    if let Some(body) = body {
        write_persisted_body(body);
    }
}

/// Clear any active proxy pin for `host` after a proxy transport failure.
pub fn note_proxy_fail(host: &str) {
    let body = with_table(|m| {
        if note_proxy_fail_in(m, host) {
            snapshot_for_persist(m)
        } else {
            None
        }
    });
    if let Some(body) = body {
        write_persisted_body(body);
    }
}

/// The proxy fallback for this host just started. Pin it to the proxy for
/// [`PROXY_PENDING_SECS`] so an immediate retry rides the tunnel with a full
/// budget instead of dying on direct twice. Superseded by
/// [`note_proxy_win`], cleared by a direct success.
pub fn note_proxy_pending(host: &str) {
    let body = with_table(|m| {
        note_proxy_pending_outcome(m, host, now_secs());
        snapshot_for_persist(m)
    });
    if let Some(body) = body {
        write_persisted_body(body);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fail_streak_sentences_at_threshold_and_success_lifts() {
        let mut m = HashMap::new();
        note_direct_outcome(&mut m, "x.com", false, 1000);
        assert_eq!(direct_skip_remaining(&m, "x.com", 1000), 0);
        note_direct_outcome(&mut m, "x.com", false, 1001);
        assert_eq!(direct_skip_remaining(&m, "x.com", 1001), DIRECT_SKIP_SECS);
        note_direct_outcome(&mut m, "x.com", true, 1002);
        assert_eq!(direct_skip_remaining(&m, "x.com", 1002), 0);
        assert!(!m.contains_key("x.com"));
    }

    #[test]
    fn sentence_expires_and_cap_evicts_soonest() {
        let mut m = HashMap::new();
        for i in 0..DIRECT_FAILS_CAP {
            let h = format!("h{i}.example");
            note_direct_outcome(&mut m, &h, false, 1000 + i as u64);
            note_direct_outcome(&mut m, &h, false, 1000 + i as u64);
        }
        assert_eq!(m.len(), DIRECT_FAILS_CAP);
        // One more host over the cap, noted while every sentence is still
        // inside its window (they run 1600..1663): the soonest-to-expire
        // (h0) is evicted, the fresh evidence lands.
        note_direct_outcome(&mut m, "overflow.example", false, 1100);
        note_direct_outcome(&mut m, "overflow.example", false, 1100);
        assert_eq!(m.len(), DIRECT_FAILS_CAP);
        assert!(!m.contains_key("h0.example"));
        assert!(m.contains_key("overflow.example"));
        // Expired entries stop sentencing.
        let past = 1000 + DIRECT_SKIP_SECS + 1;
        assert_eq!(direct_skip_remaining(&m, "h1.example", past + 1), 0);
    }

    #[test]
    fn proxy_pending_pins_briefly_then_lifts_or_hardens() {
        let mut m = HashMap::new();
        // The transport path: direct failed once (below threshold, no
        // sentence), then the fallback starts — the pin is the only sentence.
        note_direct_outcome(&mut m, "x.com", false, 1000);
        assert_eq!(direct_skip_remaining(&m, "x.com", 1000), 0);
        note_proxy_pending_outcome(&mut m, "x.com", 1000);
        assert_eq!(direct_skip_remaining(&m, "x.com", 1000), PROXY_PENDING_SECS);
        assert_eq!(m["x.com"].fails, 1, "pending must not touch the streak");
        // The pin expires on its own — a fluke direct failure self-heals.
        assert_eq!(
            direct_skip_remaining(&m, "x.com", 1000 + PROXY_PENDING_SECS),
            0
        );
        // A later direct success clears the pin like any other sentence.
        note_proxy_pending_outcome(&mut m, "x.com", 1100);
        note_direct_outcome(&mut m, "x.com", true, 1100);
        assert!(!m.contains_key("x.com"));
        // The geo path: direct transport was fine, so the pin lands on a
        // fresh entry — and never shortens a longer sentence already there.
        note_direct_outcome(&mut m, "geo.example", false, 2000);
        note_direct_outcome(&mut m, "geo.example", false, 2000);
        let sentenced_until = m["geo.example"].skip_until;
        note_proxy_pending_outcome(&mut m, "geo.example", 2010);
        assert_eq!(
            m["geo.example"].skip_until, sentenced_until,
            "pending must not move an existing longer sentence"
        );
    }

    #[test]
    fn file_roundtrip_and_corrupt_tolerance() {
        let dir =
            std::env::temp_dir().join(format!("diting-route-table-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("route-table.json");
        let mut m = HashMap::new();
        note_direct_outcome(&mut m, "a.example", false, 1000);
        note_direct_outcome(&mut m, "a.example", false, 1001);
        std::fs::write(&path, serde_json::to_string(&m).unwrap()).unwrap();
        let back: HashMap<String, DirectFailState> =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(back, m);
        std::fs::write(&path, b"not json").unwrap();
        let corrupt: HashMap<String, DirectFailState> =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap_or_default();
        assert!(corrupt.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn route_win_learns_ttfb_and_proxy_fail_clears() {
        let mut m = HashMap::new();
        assert_eq!(learned_route_in(&m, "cdn.example", 1000), None);

        // Legacy JSON without new fields deserializes cleanly.
        let legacy: HashMap<String, DirectFailState> =
            serde_json::from_str(r#"{"old.example":{"fails":2,"skip_until":5000}}"#).unwrap();
        assert_eq!(
            learned_route_in(&legacy, "old.example", 1000),
            Some(LearnedRoute::Proxy)
        );

        // Direct win caches direct route + EWMA TTFB.
        note_route_win_in(&mut m, "cdn.example", false, 200, 1000);
        assert_eq!(
            learned_route_in(&m, "cdn.example", 1000),
            Some(LearnedRoute::Direct)
        );
        assert_eq!(m["cdn.example"].direct_ttfb_ms, 200);
        note_route_win_in(&mut m, "cdn.example", false, 400, 1005);
        assert_eq!(m["cdn.example"].direct_ttfb_ms, 250);

        // Proxy win flips route to proxy; proxy failure clears it immediately.
        note_route_win_in(&mut m, "cdn.example", true, 350, 1010);
        assert_eq!(
            learned_route_in(&m, "cdn.example", 1010),
            Some(LearnedRoute::Proxy)
        );
        assert_eq!(m["cdn.example"].proxy_ttfb_ms, 350);
        assert!(note_proxy_fail_in(&mut m, "cdn.example"));
        assert_eq!(learned_route_in(&m, "cdn.example", 1010), None);
    }
}
