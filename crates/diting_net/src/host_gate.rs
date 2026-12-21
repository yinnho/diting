//! Per-host connect-failure circuit breaker.
//!
//! Why this exists: a host whose edge refuses our connect (RST at the
//! handshake, broken pipe before a byte lands) is not merely slow — it is a
//! storm generator. The page's own SDKs retry failed beacons without
//! backoff (the 2026-11-28 buyertrade shape: one mmstat host produced 663
//! transport failures inside a few minutes of page life). Every one of
//! those failures is a connect attempt that parks an in-flight slot for
//! the whole TCP/TLS window and an op completion the event loop must
//! deliver — hundreds of dead deliveries starve the live requests
//! (mtop fetches landing 76-114s late on a network that answers curl in
//! 170ms). Real browsers face the same refusing edges whenever a user runs
//! a tracker blocker, so failing fast is not a behavioral tell: the page
//! already cannot reach the host either way. What the gate changes is that
//! the refusal stops costing the engine a connect attempt per retry.
//!
//! The rule: after FAILURE_THRESHOLD consecutive send-phase failures to
//! one host, requests fast-fail for BACKOFF without touching the network.
//! The first failure after the window is a real probe — success clears the
//! host outright, failure re-closes the gate. A response of any status
//! counts as success (the host spoke; whatever it said, the pipe works).
//! Body-phase failures don't count either way — the server answered, so
//! the connect path is healthy by definition.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::failure::NetFailure;

/// Consecutive send-phase failures that close the gate. Low enough that a
/// hard-refusing edge is priced in within seconds of a retry storm, high
/// enough that one flaky connection pair doesn't condemn a healthy host.
const FAILURE_THRESHOLD: u32 = 3;

/// The fast-fail window. Long enough to flatten a storm into one probe per
/// half minute, short enough that a genuinely recovering host (edge flap,
/// proxy tunnel re-dial) is re-tried almost as soon as it could matter.
const BACKOFF: Duration = Duration::from_secs(30);

struct HostState {
    consecutive: u32,
    open_until: Option<Instant>,
    last_kind: NetFailure,
}

/// The breaker table. Not `Default`-derived so the door on `open` reads
/// naturally; state is per-client (per page context) deliberately — one
/// context's poisoned edge must not close another context's door, and the
/// discovery cost of three failures is trivial per session.
#[derive(Default)]
pub struct HostGate {
    hosts: HashMap<String, HostState>,
}

impl HostGate {
    pub fn new() -> Self {
        HostGate::default()
    }

    /// `Some(kind)` when the host's gate is closed and the request must
    /// fast-fail with the shape of the failure that closed it. `None` lets
    /// the request through — either because the host is healthy or because
    /// the backoff expired and this request is the probe.
    pub fn check(&mut self, host: &str) -> Option<NetFailure> {
        let state = self.hosts.get_mut(host)?;
        let until = state.open_until?;
        if Instant::now() < until {
            Some(state.last_kind.clone())
        } else {
            // Window expired: this request probes. Clear the window but keep
            // the count, so a failing probe re-closes on the next record
            // without needing three fresh failures.
            state.open_until = None;
            None
        }
    }

    /// A send-phase failure: the connect never produced a response. The
    /// kind is remembered so the fast-fail replays the host's own refusal
    /// shape rather than inventing a new one. Returns true when this
    /// failure is the one that closed the gate — the caller logs once per
    /// window there instead of per fast-fail (the storm shape is hundreds
    /// of fast-fails a minute; one line per closure is the observable).
    pub fn record_failure(&mut self, host: &str, kind: NetFailure) -> bool {
        // Bound the table: hosts that failed once and were never contacted
        // again would otherwise live for the client's whole lifetime.
        if self.hosts.len() >= 1024 && !self.hosts.contains_key(host) {
            let now = Instant::now();
            self.hosts
                .retain(|_, s| s.open_until.is_some_and(|until| until > now));
            if self.hosts.len() >= 1024 {
                self.hosts.clear();
            }
        }
        let state = self
            .hosts
            .entry(host.to_string())
            .or_insert_with(|| HostState {
                consecutive: 0,
                open_until: None,
                last_kind: NetFailure::Other,
            });
        state.consecutive += 1;
        state.last_kind = kind;
        if state.consecutive >= FAILURE_THRESHOLD && state.open_until.is_none() {
            state.open_until = Some(Instant::now() + BACKOFF);
            return true;
        }
        false
    }

    /// The host produced an HTTP response of any status: the connect path
    /// is healthy, full stop.
    pub fn record_success(&mut self, host: &str) {
        self.hosts.remove(host);
    }

    /// Test/diagnostic door: is the host currently fast-failing?
    pub fn is_open(&self, host: &str) -> bool {
        self.hosts
            .get(host)
            .and_then(|s| s.open_until)
            .is_some_and(|until| Instant::now() < until)
    }
}

/// The gate key for a URL: host plus non-default port. Two services on one
/// hostname don't share a fate — a refused :8443 says nothing about :443.
pub fn gate_key(url: &url::Url) -> String {
    match url.port() {
        Some(port) => format!("{}:{port}", url.host_str().unwrap_or("")),
        None => url.host_str().unwrap_or("").to_string(),
    }
}

/// `DITING_HOST_BREAKER=0` disables the breaker (diagnostic backdoor, same
/// shape as DITING_STEALTH=0 — the 2026-11-28 investigation only converged
/// because such a door existed for the transport below it).
pub fn breaker_enabled() -> bool {
    diting_env::env_knobs::parse_env_bool(
        std::env::var("DITING_HOST_BREAKER").ok().as_deref(),
        true,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn three_failures_close_the_gate_and_fast_fail_replays_the_kind() {
        let mut gate = HostGate::new();
        for _ in 0..2 {
            gate.record_failure("dead.example", NetFailure::ConnectionReset);
            assert_eq!(gate.check("dead.example"), None);
        }
        gate.record_failure("dead.example", NetFailure::ConnectionReset);
        assert_eq!(
            gate.check("dead.example"),
            Some(NetFailure::ConnectionReset)
        );
        assert!(gate.is_open("dead.example"));
    }

    #[test]
    fn a_success_clears_the_count() {
        let mut gate = HostGate::new();
        for _ in 0..2 {
            gate.record_failure("flaky.example", NetFailure::TimedOut);
        }
        gate.record_success("flaky.example");
        gate.record_failure("flaky.example", NetFailure::TimedOut);
        // One failure after the reset: the gate stays open for traffic.
        assert_eq!(gate.check("flaky.example"), None);
    }

    #[test]
    fn the_backoff_expiry_lets_a_probe_through() {
        let mut gate = HostGate::new();
        for _ in 0..3 {
            gate.record_failure("dead.example", NetFailure::ConnectionRefused);
        }
        assert!(gate.is_open("dead.example"));
        // Force-expire the window by re-opening it in the past — the state
        // is crate-private, so reach through the public surface instead:
        // after BACKOFF the check must return None exactly once before the
        // probe's own outcome is recorded. Simulate by direct manipulation.
        let state = gate.hosts.get_mut("dead.example").unwrap();
        state.open_until = Some(Instant::now() - Duration::from_secs(1));
        assert_eq!(gate.check("dead.example"), None, "probe goes through");
        // The probe failed too: one record re-closes immediately.
        gate.record_failure("dead.example", NetFailure::ConnectionRefused);
        assert!(gate.is_open("dead.example"));
    }

    #[test]
    fn hosts_do_not_share_a_fate() {
        let mut gate = HostGate::new();
        for _ in 0..3 {
            gate.record_failure("dead.example", NetFailure::ConnectionReset);
        }
        assert_eq!(gate.check("alive.example"), None);
    }

    #[test]
    fn gate_key_distinguishes_non_default_ports() {
        let a = url::Url::parse("https://example.com:8443/x").unwrap();
        let b = url::Url::parse("https://example.com/x").unwrap();
        assert_eq!(gate_key(&a), "example.com:8443");
        assert_eq!(gate_key(&b), "example.com");
    }
}
