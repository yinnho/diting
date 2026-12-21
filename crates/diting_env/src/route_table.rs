//! Per-host dynamic route memory (`app_data_dir/route-table.json`), shared by
//! every transport (`/fetch`, CDP, `/search`, `/download`, `robots`, `ws`).
//!
//! Zero hardcoded domains: each machine learns its own direct vs proxy routes
//! from real traffic and persists them with TTLs so network changes self-heal.
//! Hosts are normalized like ProxyMaster (`www.` stripped, lowercase) and
//! lookups fall back one level to the parent domain so learning `wikipedia.org`
//! also covers `en.wikipedia.org`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};

pub const DIRECT_FAIL_THRESHOLD: u8 = 2;
pub const DIRECT_SKIP_SECS: u64 = 600;
pub const PROXY_WIN_SKIP_SECS: u64 = 6 * 3600;
pub const PROXY_PENDING_SECS: u64 = 120;
pub const DIRECT_WIN_TTL_SECS: u64 = 2 * 3600;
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

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Normalize a host key (`www.` stripped, lowercased) so `www.example.com` and
/// `example.com` share one learned entry.
pub fn normalize_host(host: &str) -> String {
    let lower = host.trim().to_ascii_lowercase();
    match lower.strip_prefix("www.") {
        Some(rest) if rest.contains('.') => rest.to_string(),
        _ => lower,
    }
}

/// Extract normalized host key from a URL string.
pub fn host_of(url: &str) -> Option<String> {
    url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(normalize_host))
}

/// Parent domain if `host` is a subdomain (`a.b.com` -> `Some("b.com")`,
/// `b.com` -> `None`, IP literals -> `None`).
fn parent_domain(host: &str) -> Option<&str> {
    if host.starts_with('[') || host.parse::<std::net::IpAddr>().is_ok() {
        return None;
    }
    let (_, rest) = host.split_once('.')?;
    rest.contains('.').then_some(rest)
}

fn ewma_ms(prev: u32, sample: u32) -> u32 {
    match (prev, sample) {
        (_, 0) => prev,
        (0, s) => s,
        (p, s) => ((u64::from(p) * 3 + u64::from(s)) / 4) as u32,
    }
}

fn evict_if_over_cap(map: &mut HashMap<String, DirectFailState>, keep_host: &str, now: u64) {
    if map.len() <= DIRECT_FAILS_CAP {
        return;
    }
    map.retain(|k, s| k == keep_host || s.is_live(now));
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

pub fn direct_skip_remaining(map: &HashMap<String, DirectFailState>, host: &str, now: u64) -> u64 {
    let key = normalize_host(host);
    match map.get(&key) {
        Some(s) if s.skip_until > now => s.skip_until - now,
        _ => 0,
    }
}

fn state_route(st: &DirectFailState, now: u64) -> Option<LearnedRoute> {
    if st.skip_until > now {
        return Some(LearnedRoute::Proxy);
    }
    st.preferred.filter(|_| st.preferred_until > now)
}

/// Pure lookup for a host's currently valid learned route (exact normalized
/// host first, then parent domain fallback).
pub fn learned_route_in(
    map: &HashMap<String, DirectFailState>,
    host: &str,
    now: u64,
) -> Option<LearnedRoute> {
    let key = normalize_host(host);
    if let Some(route) = map.get(&key).and_then(|s| state_route(s, now)) {
        return Some(route);
    }
    let parent = parent_domain(&key)?;
    map.get(parent).and_then(|s| state_route(s, now))
}

pub fn note_direct_outcome(
    map: &mut HashMap<String, DirectFailState>,
    host: &str,
    ok: bool,
    now: u64,
) {
    let key = normalize_host(host);
    if ok {
        map.remove(&key);
        return;
    }
    let st = map
        .entry(key.clone())
        .or_insert_with(DirectFailState::empty);
    if st.preferred == Some(LearnedRoute::Direct) {
        st.preferred = None;
        st.preferred_until = 0;
    }
    st.fails = st.fails.saturating_add(1);
    if st.fails >= DIRECT_FAIL_THRESHOLD {
        st.skip_until = now.saturating_add(DIRECT_SKIP_SECS);
    }
    evict_if_over_cap(map, &key, now);
}

pub fn note_route_win_in(
    map: &mut HashMap<String, DirectFailState>,
    host: &str,
    via_proxy: bool,
    ttfb_ms: u32,
    now: u64,
) {
    let key = normalize_host(host);
    let st = map
        .entry(key.clone())
        .or_insert_with(DirectFailState::empty);
    if via_proxy {
        st.proxy_ttfb_ms = ewma_ms(st.proxy_ttfb_ms, ttfb_ms);
        st.preferred = Some(LearnedRoute::Proxy);
        let until = now.saturating_add(PROXY_WIN_SKIP_SECS);
        st.preferred_until = st.preferred_until.max(until);
        st.skip_until = st.skip_until.max(until);
    } else {
        st.direct_ttfb_ms = ewma_ms(st.direct_ttfb_ms, ttfb_ms);
        st.fails = 0;
        st.skip_until = 0;
        st.preferred = Some(LearnedRoute::Direct);
        st.preferred_until = st
            .preferred_until
            .max(now.saturating_add(DIRECT_WIN_TTL_SECS));
    }
    evict_if_over_cap(map, &key, now);
}

pub fn note_proxy_fail_in(map: &mut HashMap<String, DirectFailState>, host: &str) -> bool {
    let key = normalize_host(host);
    let Some(st) = map.get_mut(&key) else {
        return false;
    };
    if st.skip_until == 0 && st.preferred != Some(LearnedRoute::Proxy) {
        return false;
    }
    st.skip_until = 0;
    if st.preferred == Some(LearnedRoute::Proxy) {
        st.preferred = None;
        st.preferred_until = 0;
    }
    true
}

pub fn clear_direct_win_in(map: &mut HashMap<String, DirectFailState>, host: &str) -> bool {
    let key = normalize_host(host);
    let Some(st) = map.get_mut(&key) else {
        return false;
    };
    if st.preferred != Some(LearnedRoute::Direct) {
        return false;
    }
    st.preferred = None;
    st.preferred_until = 0;
    true
}

pub fn note_proxy_pending_outcome(
    map: &mut HashMap<String, DirectFailState>,
    host: &str,
    now: u64,
) {
    let key = normalize_host(host);
    let st = map
        .entry(key.clone())
        .or_insert_with(DirectFailState::empty);
    st.skip_until = st.skip_until.max(now.saturating_add(PROXY_PENDING_SECS));
    evict_if_over_cap(map, &key, now);
}

// ---------------------------------------------------------------------------
// Process-wide shared table + atomic disk persistence
// ---------------------------------------------------------------------------

fn table_path() -> Option<PathBuf> {
    if crate::env_knobs::ephemeral() {
        return None;
    }
    if let Some(dir) = crate::env_knobs::data_dir_override() {
        return Some(dir.join("route-table.json"));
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
    let Some(raw) = table_path().and_then(|p| std::fs::read_to_string(p).ok()) else {
        return HashMap::new();
    };
    let mut map: HashMap<String, DirectFailState> = serde_json::from_str(&raw).unwrap_or_default();
    let now = now_secs();
    map.retain(|_, s| s.is_live(now));
    map
}

fn write_persisted_to_path(path: &PathBuf, body: &str) {
    static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_extension(format!("json.{}.{}.tmp", std::process::id(), seq));
    if std::fs::write(&tmp, body.as_bytes()).is_err() {
        return;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600)).is_err() {
            let _ = std::fs::remove_file(&tmp);
            return;
        }
    }
    if std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// Pending debounced `route-table.json` payload drained by a dedicated
/// background thread so direct/proxy flips never perform synchronous disk I/O
/// on V8 or network worker threads.
type RouteFlushSlot = (Mutex<Option<(PathBuf, String)>>, std::sync::Condvar);

static ROUTE_FLUSH_PENDING: OnceLock<RouteFlushSlot> = OnceLock::new();
static ROUTE_FLUSH_IO: Mutex<()> = Mutex::new(());
const ROUTE_FLUSH_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(250);

fn route_flush_slot() -> &'static RouteFlushSlot {
    ROUTE_FLUSH_PENDING.get_or_init(|| (Mutex::new(None), std::sync::Condvar::new()))
}

fn ensure_route_flusher() {
    static FLUSHER: std::sync::Once = std::sync::Once::new();
    FLUSHER.call_once(|| {
        let _ = std::thread::Builder::new()
            .name("route-table-flush".to_string())
            .spawn(|| loop {
                let (lock, cv) = route_flush_slot();
                let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                let guard = cv
                    .wait_while(guard, |slot| slot.is_none())
                    .unwrap_or_else(|e| e.into_inner());
                drop(guard);
                std::thread::sleep(ROUTE_FLUSH_DEBOUNCE);
                flush_persisted_now();
            });
    });
}

fn schedule_persist(path: PathBuf, body: String) {
    ensure_route_flusher();
    let (lock, cv) = route_flush_slot();
    *lock.lock().unwrap_or_else(|e| e.into_inner()) = Some((path, body));
    cv.notify_one();
}

/// Synchronously flush any pending debounced `route-table.json` update to disk
/// (called by the background flusher, shutdown hooks, and tests).
pub fn flush_persisted_now() {
    let _io = ROUTE_FLUSH_IO.lock().unwrap_or_else(|e| e.into_inner());
    let pending = {
        let (lock, _) = route_flush_slot();
        lock.lock().unwrap_or_else(|e| e.into_inner()).take()
    };
    if let Some((path, body)) = pending {
        write_persisted_to_path(&path, &body);
    }
}

static TABLE: OnceLock<Mutex<HashMap<String, DirectFailState>>> = OnceLock::new();

fn with_table<R>(f: impl FnOnce(&mut HashMap<String, DirectFailState>) -> R) -> R {
    let m = TABLE.get_or_init(|| Mutex::new(load_table()));
    let mut map = m.lock().unwrap_or_else(|e| e.into_inner());
    f(&mut map)
}

fn mutate_table(f: impl FnOnce(&mut HashMap<String, DirectFailState>, u64) -> bool) {
    let pending = with_table(|m| {
        if f(m, now_secs()) {
            table_path().and_then(|p| serde_json::to_string(m).ok().map(|b| (p, b)))
        } else {
            None
        }
    });
    if let Some((path, body)) = pending {
        schedule_persist(path, body);
    }
}

pub fn skip_direct_remaining(host: &str) -> u64 {
    with_table(|m| direct_skip_remaining(m, host, now_secs()))
}

pub fn learned_route(host: &str) -> Option<LearnedRoute> {
    with_table(|m| learned_route_in(m, host, now_secs()))
}

pub fn note_direct(host: &str, ok: bool) {
    let key = normalize_host(host);
    mutate_table(|m, now| {
        if ok {
            match m.get_mut(&key) {
                Some(st) if st.preferred.is_some() => {
                    let had = st.fails != 0;
                    st.fails = 0;
                    had
                }
                Some(_) => m.remove(&key).is_some(),
                None => false,
            }
        } else {
            note_direct_outcome(m, &key, false, now);
            true
        }
    });
}

pub fn note_proxy_win(host: &str) {
    mutate_table(|m, now| {
        let key = normalize_host(host);
        let until = now.saturating_add(PROXY_WIN_SKIP_SECS);
        let st = m.entry(key.clone()).or_insert_with(DirectFailState::empty);
        st.fails = DIRECT_FAIL_THRESHOLD;
        st.skip_until = until;
        st.preferred = Some(LearnedRoute::Proxy);
        st.preferred_until = until;
        evict_if_over_cap(m, &key, now);
        true
    });
}

pub fn note_route_win(host: &str, via_proxy: bool, ttfb_ms: u32) {
    mutate_table(|m, now| {
        let key = normalize_host(host);
        let target = if via_proxy {
            LearnedRoute::Proxy
        } else {
            LearnedRoute::Direct
        };
        let already_fresh = m.get(&key).is_some_and(|s| {
            s.preferred == Some(target) && s.preferred_until > now.saturating_add(1800)
        });
        note_route_win_in(m, &key, via_proxy, ttfb_ms, now);
        !already_fresh
    });
}

pub fn note_proxy_fail(host: &str) {
    mutate_table(|m, _| note_proxy_fail_in(m, host));
}

pub fn clear_direct_win(host: &str) {
    mutate_table(|m, _| clear_direct_win_in(m, host));
}

pub fn note_proxy_pending(host: &str) {
    mutate_table(|m, now| {
        note_proxy_pending_outcome(m, host, now);
        true
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_host_strips_www_and_matches_parent_domain() {
        let mut m = HashMap::new();
        note_route_win_in(&mut m, "www.example.org", true, 120, 1000);
        assert_eq!(
            learned_route_in(&m, "example.org", 1000),
            Some(LearnedRoute::Proxy)
        );
        assert_eq!(
            learned_route_in(&m, "docs.example.org", 1000),
            Some(LearnedRoute::Proxy)
        );
        // Exact subdomain override wins over parent domain.
        note_route_win_in(&mut m, "cn.example.org", false, 30, 1000);
        assert_eq!(
            learned_route_in(&m, "cn.example.org", 1000),
            Some(LearnedRoute::Direct)
        );
    }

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
        note_direct_outcome(&mut m, "overflow.example", false, 1100);
        note_direct_outcome(&mut m, "overflow.example", false, 1100);
        assert_eq!(m.len(), DIRECT_FAILS_CAP);
        assert!(!m.contains_key("h0.example"));
        assert!(m.contains_key("overflow.example"));
        assert_eq!(
            direct_skip_remaining(&m, "h1.example", 1000 + DIRECT_SKIP_SECS + 2),
            0
        );
    }

    #[test]
    fn proxy_pending_pins_briefly_then_lifts_or_hardens() {
        let mut m = HashMap::new();
        note_direct_outcome(&mut m, "x.com", false, 1000);
        note_proxy_pending_outcome(&mut m, "x.com", 1000);
        assert_eq!(direct_skip_remaining(&m, "x.com", 1000), PROXY_PENDING_SECS);
        assert_eq!(m["x.com"].fails, 1);
        assert_eq!(
            direct_skip_remaining(&m, "x.com", 1000 + PROXY_PENDING_SECS),
            0
        );
        note_proxy_pending_outcome(&mut m, "x.com", 1100);
        note_direct_outcome(&mut m, "x.com", true, 1100);
        assert!(!m.contains_key("x.com"));
    }

    #[test]
    fn route_win_learns_ttfb_and_proxy_fail_clears() {
        let mut m = HashMap::new();
        note_route_win_in(&mut m, "fast.example", false, 120, 1000);
        assert_eq!(
            learned_route_in(&m, "fast.example", 1001),
            Some(LearnedRoute::Direct)
        );
        assert_eq!(m["fast.example"].direct_ttfb_ms, 120);
        note_route_win_in(&mut m, "fast.example", false, 200, 1002);
        assert_eq!(m["fast.example"].direct_ttfb_ms, 140);

        note_route_win_in(&mut m, "blocked.example", true, 350, 1000);
        assert_eq!(
            learned_route_in(&m, "blocked.example", 1001),
            Some(LearnedRoute::Proxy)
        );
        assert!(note_proxy_fail_in(&mut m, "blocked.example"));
        assert_eq!(learned_route_in(&m, "blocked.example", 1002), None);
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
    fn debounced_schedule_persist_and_flush_now_writes_atomically() {
        let dir = std::env::temp_dir().join(format!(
            "diting-route-table-debounce-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let path = dir.join("route-table.json");
        let mut m = HashMap::new();
        note_direct_outcome(&mut m, "shop.example", false, 2000);
        note_direct_outcome(&mut m, "shop.example", false, 2001);
        let body = serde_json::to_string(&m).unwrap();

        schedule_persist(path.clone(), body);
        flush_persisted_now();

        let raw = std::fs::read_to_string(&path).expect("flushed route-table.json must exist");
        let back: HashMap<String, DirectFailState> =
            serde_json::from_str(&raw).expect("flushed route-table.json must be valid JSON");
        assert_eq!(back, m);
        assert!(
            !path.with_extension("json.tmp").exists(),
            "atomic rename must not leave tmp file behind"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
