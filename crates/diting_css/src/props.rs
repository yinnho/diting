//! `@property` / `CSS.registerProperty` registry (CSS Properties & Values).
//!
//! What it models: the registered initial value as the fallback for an unset
//! custom property (cascade `var()` and the computed-style snapshot),
//! `inherits: false` (a registered property is not copied down from its
//! parent), and syntax validation (a declaration whose value does not match a
//! non-`*` syntax is ignored, so the property falls back to its initial
//! value). Not modelled: typed animation, computed-value normalisation
//! (`1in` -> `96px`).
//!
//! The registry is thread-local: style resolution is single-threaded per
//! session. `reset_for_parse` is called when a document's stylesheets are
//! (re)parsed; the rules found there land via `define_from_rule`, and
//! `CSS.registerProperty` calls ride in through `register_js`, which survive
//! reparses until the runtime is rebuilt (`clear_js`).

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::CustomProps;
use crate::props_compute::PropComputeCtx;
#[cfg(test)]
use crate::props_syntax::is_css_wide;
use crate::props_syntax::{
    Alt, VIEWPORT_LEN, contains_unit_in, parse_at_property_rule, parse_syntax,
    validate_initial_value,
};

#[derive(Clone, Debug, PartialEq)]
struct RegProp {
    /// `None` = universal syntax (`*`).
    alts: Option<Vec<Alt>>,
    raw_syntax: String,
    inherits: bool,
    initial: Option<String>,
    raw_initial: Option<String>,
    has_vp_unit: bool,
}

#[derive(Default)]
struct Registry {
    map: HashMap<String, RegProp>,
    non_inherit: Vec<String>,
}

type BuildCacheMap = HashMap<(String, bool, Option<String>), Option<RegProp>>;

/// Count of threads whose `ACTIVE` `@property` registry is currently non-empty.
/// When `0` (99.9% of documents without `@property`), hot cascade lookups skip
/// TLS (`_tlv_get_addr`), `RefCell::borrow`, and SipHash `HashMap::get` completely.
static ACTIVE_REG_THREADS: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static ACTIVE: RefCell<Registry> = RefCell::new(Registry::default());
    static ACTIVE_HAS_ENTRIES: Cell<bool> = const { Cell::new(false) };
    static JS: RefCell<HashMap<String, RegProp>> = RefCell::new(HashMap::new());
    static BUILD_CACHE: RefCell<BuildCacheMap> = RefCell::new(HashMap::new());
}

#[inline(always)]
pub(crate) fn is_registry_empty_fast() -> bool {
    ACTIVE_REG_THREADS.load(Ordering::Relaxed) == 0
}

#[inline(always)]
fn active_registry_is_empty_fast() -> bool {
    is_registry_empty_fast()
}

#[inline]
fn sync_active_flag(now_non_empty: bool) {
    ACTIVE_HAS_ENTRIES.with(|flag| {
        let prev = flag.get();
        if prev != now_non_empty {
            flag.set(now_non_empty);
            if now_non_empty {
                ACTIVE_REG_THREADS.fetch_add(1, Ordering::Relaxed);
            } else {
                ACTIVE_REG_THREADS.fetch_sub(1, Ordering::Relaxed);
            }
        }
    });
}

fn rebuild(r: &mut Registry) {
    r.non_inherit = r
        .map
        .iter()
        .filter(|(_, p)| !p.inherits)
        .map(|(n, _)| n.clone())
        .collect();
    sync_active_flag(!r.map.is_empty());
}

/// Split `1.5e3px` into (number, unit). `None` when it does not start with
/// a CSS number.
pub(super) fn split_num(s: &str) -> Option<(&str, &str)> {
    let b = s.as_bytes();
    let mut i = 0;
    if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
        i += 1;
    }
    let digits_start = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    let mut seen = i > digits_start;
    if i < b.len() && b[i] == b'.' {
        let frac = i + 1;
        let mut j = frac;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
        if j > frac {
            seen = true;
            i = j;
        } else if seen {
            // "1." is not a CSS number; stop before the dot.
        }
    }
    if !seen {
        return None;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        let mut j = i + 1;
        if j < b.len() && (b[j] == b'+' || b[j] == b'-') {
            j += 1;
        }
        let exp = j;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
        if j > exp {
            i = j;
        }
    }
    Some((&s[..i], &s[i..]))
}

fn build(syntax: &str, inherits: bool, initial: Option<&str>) -> Option<RegProp> {
    let alts = parse_syntax(syntax)?;
    let raw_initial = initial.map(|s| s.trim().to_string());
    let mut computed_initial = None;
    let mut has_vp_unit = false;
    if let Some(iv) = raw_initial.as_deref() {
        let validated = validate_initial_value(syntax, iv).ok()?;
        if alts.is_some() {
            has_vp_unit = contains_unit_in(iv, VIEWPORT_LEN);
        }
        computed_initial = Some(validated);
    }
    Some(RegProp {
        alts,
        raw_syntax: syntax.trim().to_string(),
        inherits,
        initial: computed_initial,
        raw_initial,
        has_vp_unit,
    })
}

fn build_cached(syntax: &str, inherits: bool, initial: Option<&str>) -> Option<RegProp> {
    let key = (syntax.to_string(), inherits, initial.map(str::to_string));
    if let Some(hit) = BUILD_CACHE.with(|c| c.borrow().get(&key).cloned()) {
        return hit;
    }
    let val = build(syntax, inherits, initial);
    BUILD_CACHE.with(|c| {
        let mut cache = c.borrow_mut();
        if cache.len() >= 512 {
            cache.clear();
        }
        cache.insert(key, val.clone());
    });
    val
}

fn insert(name: &str, p: RegProp) {
    ACTIVE.with(|r| {
        let mut r = r.borrow_mut();
        let inherits = p.inherits;
        r.map.insert(name.to_string(), p);
        if inherits {
            r.non_inherit.retain(|n| n != name);
        } else if !r.non_inherit.iter().any(|n| n == name) {
            r.non_inherit.push(name.to_string());
        }
        sync_active_flag(!r.map.is_empty());
    });
}

/// The active registry as a comparable value. The cascade reads it
/// (inheritance, initial values, syntax checks), so a style memo keys on
/// it: two equal snapshots cascade identically.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RegistrySnapshot(Vec<(String, RegProp)>);

impl RegistrySnapshot {
    /// O(log N) lookup of `(raw_syntax, inherits, initial)` for a single
    /// `@property`-registered name without modifying thread-local state.
    pub fn registered_info(&self, name: &str) -> Option<(String, bool, Option<String>)> {
        let idx = self
            .0
            .binary_search_by(|(k, _)| k.as_str().cmp(name))
            .ok()?;
        let p = &self.0[idx].1;
        Some((p.raw_syntax.clone(), p.inherits, p.initial.clone()))
    }

    /// Iterate registered `@property` names in sorted order without touching
    /// thread-local state.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(|(k, _)| k.as_str())
    }

    /// O(log N) lookup of a single `@property` initial value resolved against
    /// `fonts`, without modifying thread-local state.
    pub fn initial_with_fonts(&self, name: &str, fonts: &super::FontCtx) -> Option<String> {
        let idx = self
            .0
            .binary_search_by(|(k, _)| k.as_str().cmp(name))
            .ok()?;
        resolve_initial(&self.0[idx].1, fonts)
    }

    /// Return all registered `@property` entries as `(name, raw_syntax, inherits, resolved_initial)`
    /// without touching thread-local state.
    pub fn resolved_entries(&self, fonts: &super::FontCtx) -> Vec<(String, String, bool, String)> {
        self.0
            .iter()
            .map(|(k, p)| {
                let init = resolve_initial(p, fonts).unwrap_or_default();
                (k.clone(), p.raw_syntax.clone(), p.inherits, init)
            })
            .collect()
    }
}

/// Fast single-entry `(raw_syntax, inherits, initial)` lookup for a
/// `CSS.registerProperty` entry without installing the full registry.
pub fn registered_info_for_js_entry(
    syntax: &str,
    inherits: bool,
    initial: Option<&str>,
) -> Option<(String, bool, Option<String>)> {
    let p = build_cached(syntax, inherits, initial)?;
    Some((p.raw_syntax, p.inherits, p.initial))
}

/// Fast single-entry initial-value lookup for a `CSS.registerProperty` entry
/// resolved against `fonts`, without installing the full registry.
pub fn initial_for_js_entry(
    syntax: &str,
    inherits: bool,
    initial: Option<&str>,
    fonts: &super::FontCtx,
) -> Option<String> {
    let p = build_cached(syntax, inherits, initial)?;
    resolve_initial(&p, fonts)
}

impl RegistrySnapshot {
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

pub fn registry_snapshot() -> RegistrySnapshot {
    ACTIVE.with(|r| {
        let mut v: Vec<(String, RegProp)> = r
            .borrow()
            .map
            .iter()
            .map(|(k, p)| (k.clone(), p.clone()))
            .collect();
        v.sort_by(|a, b| a.0.cmp(&b.0));
        RegistrySnapshot(v)
    })
}

pub fn restore_snapshot(snap: &RegistrySnapshot) {
    ACTIVE.with(|r| {
        let mut r = r.borrow_mut();
        if snap.0.is_empty() && r.map.is_empty() {
            return;
        }
        r.map = snap.0.iter().cloned().collect();
        rebuild(&mut r);
    });
}

/// Merge `extras` (e.g. shadow-tree `@property` snapshots) on top of `base`
/// (light-document `@property` snapshot) in tree order.
pub fn merge_snapshots(base: &RegistrySnapshot, extras: &[&RegistrySnapshot]) -> RegistrySnapshot {
    let mut map: HashMap<String, RegProp> = base.0.iter().cloned().collect();
    for extra in extras {
        for (k, p) in &extra.0 {
            map.insert(k.clone(), p.clone());
        }
    }
    let mut v: Vec<(String, RegProp)> = map.into_iter().collect();
    v.sort_by(|a, b| a.0.cmp(&b.0));
    RegistrySnapshot(v)
}

/// Synchronize the per-document `CSS.registerProperty` table before parsing
/// stylesheets or restoring a cached `@property` snapshot, isolating runtimes
/// that share a thread.
pub fn sync_js_entries(entries: &[(String, String, bool, Option<String>)]) {
    if entries.is_empty() && JS.with(|j| j.borrow().is_empty()) {
        return;
    }
    let mut map = HashMap::with_capacity(entries.len());
    for (name, syntax, inherits, initial) in entries {
        if let Some(p) = build_cached(syntax, *inherits, initial.as_deref()) {
            map.insert(name.clone(), p);
        }
    }
    JS.with(|j| *j.borrow_mut() = map.clone());
    ACTIVE.with(|r| {
        let mut r = r.borrow_mut();
        for (k, p) in map {
            r.map.insert(k, p);
        }
        rebuild(&mut r);
    });
}

/// A new stylesheet parse starts: drop the previous document's `@property`
/// rules, keep the `CSS.registerProperty` entries.
pub(crate) fn reset_for_parse() {
    let js = JS.with(|j| j.borrow().clone());
    ACTIVE.with(|r| {
        let mut r = r.borrow_mut();
        r.map = js;
        rebuild(&mut r);
    });
}

/// `@property --name { syntax; inherits; initial-value }`.
/// Per CSS Properties & Values 1 (2025): `syntax` defaults to `"*"`,
/// `inherits` defaults to `true`, and `initial-value` is optional for any
/// syntax (defaulting to guaranteed-invalid). `CSS.registerProperty` always
/// takes precedence over `@property`.
pub(crate) fn define_from_rule(prelude: &str, inner: &str) {
    let Some(parsed) = parse_at_property_rule(prelude, inner) else {
        return;
    };
    if JS.with(|j| j.borrow().contains_key(&parsed.name)) {
        return;
    }
    if let Some(p) = build(
        &parsed.syntax,
        parsed.inherits,
        parsed.initial_value.as_deref(),
    ) {
        insert(&parsed.name, p);
    }
}

/// `CSS.registerProperty` (already validated on the JS side).
pub fn register_js(name: &str, syntax: &str, inherits: bool, initial: Option<&str>) {
    if let Some(p) = build(syntax, inherits, initial) {
        JS.with(|j| j.borrow_mut().insert(name.to_string(), p.clone()));
        insert(name, p);
    }
}

/// The runtime was rebuilt: forget script registrations.
pub fn clear_js() {
    JS.with(|j| j.borrow_mut().clear());
    ACTIVE.with(|r| {
        let mut r = r.borrow_mut();
        r.map.clear();
        rebuild(&mut r);
    });
}

/// Declaring `name: value`: false when `name` is registered with a data-type
/// syntax and the value does not match (the declaration is then ignored).
#[cfg(test)]
pub(crate) fn value_acceptable(name: &str, value: &str) -> bool {
    ACTIVE.with(|r| {
        let r = r.borrow();
        let Some(Some(alts)) = r.map.get(name).map(|p| p.alts.as_ref()) else {
            return true;
        };
        is_css_wide(value)
            || crate::props_syntax::contains_var_fn(value)
            || super::props_compute::compute_registered_value(
                alts,
                value,
                &PropComputeCtx::default(),
            )
            .is_some()
    })
}

/// True when `name` is registered with a non-universal (`!= "*"`) syntax.
#[inline]
pub(crate) fn is_registered_typed(name: &str) -> bool {
    if active_registry_is_empty_fast() {
        return false;
    }
    ACTIVE.with(|r| r.borrow().map.get(name).is_some_and(|p| p.alts.is_some()))
}

/// True when `name` is registered with `inherits: false`.
#[inline]
pub(crate) fn is_non_inherited(name: &str) -> bool {
    if active_registry_is_empty_fast() {
        return false;
    }
    ACTIVE.with(|r| r.borrow().map.get(name).is_some_and(|p| !p.inherits))
}

/// True when at least one registered `@property` has `inherits: false`.
#[inline]
pub fn has_non_inherited_registered() -> bool {
    if active_registry_is_empty_fast() {
        return false;
    }
    ACTIVE.with(|r| !r.borrow().non_inherit.is_empty())
}

/// True when `name` is registered with the universal syntax (`*`).
#[inline]
pub(crate) fn is_universal_registered(name: &str) -> bool {
    if active_registry_is_empty_fast() {
        return false;
    }
    ACTIVE.with(|r| r.borrow().map.get(name).is_some_and(|p| p.alts.is_none()))
}

/// Validate and normalize a substituted custom property value against a
/// registered non-`*` syntax using full `PropComputeCtx` (line height, color,
/// color-scheme, and declaring-sheet base URL).
#[inline]
pub fn compute_registered_with_ctx(
    name: &str,
    value: &str,
    ctx: &PropComputeCtx<'_>,
) -> Option<Option<String>> {
    if active_registry_is_empty_fast() {
        return None;
    }
    ACTIVE.with(|r| {
        let r = r.borrow();
        let alts = r.map.get(name)?.alts.as_ref()?;
        Some(super::props_compute::compute_registered_value(
            alts, value, ctx,
        ))
    })
}

/// Validate and normalize a substituted custom property value against a
/// registered non-`*` syntax.
/// - `None`: property is unregistered or universal `*` (keep raw value).
/// - `Some(Some(computed))`: matches registered syntax, normalized to computed form.
/// - `Some(None)`: fails registered syntax (IACVT → behaves as `unset`).
pub fn compute_registered(
    name: &str,
    value: &str,
    fonts: &super::FontCtx,
) -> Option<Option<String>> {
    let ctx = PropComputeCtx::from_fonts(fonts);
    compute_registered_with_ctx(name, value, &ctx)
}

fn resolve_initial(p: &RegProp, fonts: &super::FontCtx) -> Option<String> {
    if p.has_vp_unit
        && let (Some(alts), Some(raw)) = (&p.alts, &p.raw_initial)
    {
        let ctx = PropComputeCtx::from_fonts(fonts);
        if let Some(norm) = super::props_compute::compute_registered_value(alts, raw, &ctx) {
            return Some(norm);
        }
    }
    p.initial.clone()
}

/// The value `var(name)` sees: the element's own/inherited value, else the
/// registered initial value resolved against `fonts`.
#[inline]
pub(crate) fn lookup_with_fonts(
    custom: &CustomProps,
    name: &str,
    fonts: &super::FontCtx,
) -> Option<String> {
    if let Some(v) = custom.get(name) {
        return (!v.is_empty()).then(|| v.clone());
    }
    if active_registry_is_empty_fast() {
        return None;
    }
    ACTIVE.with(|r| {
        r.borrow()
            .map
            .get(name)
            .and_then(|p| resolve_initial(p, fonts))
    })
}

/// Zero-copy borrowed lookup for `var(name)` resolved against `fonts`,
/// avoiding intermediate `String` allocations on defined custom properties.
#[inline]
pub(crate) fn lookup_cow_with_fonts<'a>(
    custom: &'a CustomProps,
    name: &str,
    fonts: &super::FontCtx,
) -> Option<Cow<'a, str>> {
    if let Some(v) = custom.get(name) {
        return (!v.is_empty()).then_some(Cow::Borrowed(v.as_str()));
    }
    if active_registry_is_empty_fast() {
        return None;
    }
    ACTIVE.with(|r| {
        r.borrow()
            .map
            .get(name)
            .and_then(|p| resolve_initial(p, fonts))
            .map(Cow::Owned)
    })
}

/// Zero-copy borrowed lookup for `var(name)` avoiding intermediate `String`
/// allocations on every defined custom-property substitution.
#[inline]
pub(crate) fn lookup_cow<'a>(custom: &'a CustomProps, name: &str) -> Option<Cow<'a, str>> {
    if let Some(v) = custom.get(name) {
        return (!v.is_empty()).then_some(Cow::Borrowed(v.as_str()));
    }
    if active_registry_is_empty_fast() {
        return None;
    }
    let fonts = super::FontCtx::default();
    ACTIVE.with(|r| {
        r.borrow()
            .map
            .get(name)
            .and_then(|p| resolve_initial(p, &fonts))
            .map(Cow::Owned)
    })
}

/// The value `var(name)` sees: the element's own/inherited value, else the
/// registered initial value.
#[allow(dead_code)]
#[inline]
pub(crate) fn lookup(custom: &CustomProps, name: &str) -> Option<String> {
    lookup_with_fonts(custom, name, &super::FontCtx::default())
}

/// Look up registered metadata `(raw_syntax, inherits, initial)` for `name`.
pub fn registered_info(name: &str) -> Option<(String, bool, Option<String>)> {
    ACTIVE.with(|r| {
        r.borrow()
            .map
            .get(name)
            .map(|p| (p.raw_syntax.clone(), p.inherits, p.initial.clone()))
    })
}

/// All currently registered custom property names (both `@property` and
/// `CSS.registerProperty`).
pub fn registered_prop_names() -> Vec<String> {
    ACTIVE.with(|r| r.borrow().map.keys().cloned().collect())
}

/// The custom-property map a child starts from: the parent's, minus the
/// registered `inherits: false` names. Pushes a tiny tombstone overlay only
/// when non-inherited keys are actually present in `parent`, avoiding full
/// map clones.
#[inline]
pub(crate) fn inherit_custom(parent: &CustomProps) -> CustomProps {
    if parent.is_empty() || active_registry_is_empty_fast() {
        return parent.clone();
    }
    ACTIVE.with(|r| {
        let r = r.borrow();
        if r.non_inherit.is_empty() {
            return parent.clone();
        }
        let mut tombstones: rustc_hash::FxHashMap<String, Option<String>> =
            rustc_hash::FxHashMap::default();
        for n in &r.non_inherit {
            if parent.contains_key(n) {
                tombstones.insert(n.clone(), None);
            }
        }
        if tombstones.is_empty() {
            parent.clone()
        } else {
            parent.with_overlay_fx(tombstones)
        }
    })
}

/// Panic-safe RAII guard that installs one session's `@property` snapshot
/// overlaid with its `CSS.registerProperty` entries into the thread-local
/// cascade registry, then restores the previous thread-local `ACTIVE` and `JS`
/// tables on drop (even during an unwind).
pub struct PropsScopeGuard {
    prev_active: HashMap<String, RegProp>,
    prev_js: HashMap<String, RegProp>,
}

impl PropsScopeGuard {
    /// Save the current thread-local `ACTIVE` and `JS` registries, then install
    /// `snapshot` (parsed `@property` rules, if any) overlaid with `js_entries`
    /// (`CSS.registerProperty` entries for this session).
    pub fn enter(
        snapshot: Option<&RegistrySnapshot>,
        js_entries: &[(String, String, bool, Option<String>)],
    ) -> Self {
        let mut js_map = HashMap::with_capacity(js_entries.len());
        for (name, syntax, inherits, initial) in js_entries {
            if let Some(p) = build_cached(syntax, *inherits, initial.as_deref()) {
                js_map.insert(name.clone(), p);
            }
        }
        let mut active_map: HashMap<String, RegProp> = match snapshot {
            Some(snap) => snap.0.iter().cloned().collect(),
            None => HashMap::with_capacity(js_map.len()),
        };
        for (k, p) in &js_map {
            active_map.insert(k.clone(), p.clone());
        }
        let prev_js = JS.with(|j| std::mem::replace(&mut *j.borrow_mut(), js_map));
        let prev_active = ACTIVE.with(|r| {
            let mut r = r.borrow_mut();
            let prev = std::mem::replace(&mut r.map, active_map);
            rebuild(&mut r);
            prev
        });
        Self {
            prev_active,
            prev_js,
        }
    }
}

impl Drop for PropsScopeGuard {
    fn drop(&mut self) {
        let prev_js = std::mem::take(&mut self.prev_js);
        let prev_active = std::mem::take(&mut self.prev_active);
        JS.with(|j| *j.borrow_mut() = prev_js);
        ACTIVE.with(|r| {
            let mut r = r.borrow_mut();
            r.map = prev_active;
            rebuild(&mut r);
        });
    }
}

/// Run `f` with the thread-local property registry scoped to one session's
/// `@property` snapshot and `CSS.registerProperty` entries, restoring the
/// previous thread-local state on exit or unwind.
pub fn with_session_props<R>(
    snapshot: Option<&RegistrySnapshot>,
    js_entries: &[(String, String, bool, Option<String>)],
    f: impl FnOnce() -> R,
) -> R {
    let _guard = PropsScopeGuard::enter(snapshot, js_entries);
    f()
}

/// Registered initial value for a single custom property `name` resolved
/// against `fonts` (O(1) lookup, avoiding allocating the full missing-initials
/// table when querying one `--*` property).
pub fn initial_with_fonts(name: &str, fonts: &super::FontCtx) -> Option<String> {
    ACTIVE.with(|r| {
        r.borrow()
            .map
            .get(name)
            .and_then(|p| resolve_initial(p, fonts))
    })
}

/// Registered initial values for names the element's map does not carry —
/// resolving viewport-unit initials against `fonts`.
pub fn missing_initials_with_fonts(
    custom: &CustomProps,
    fonts: &super::FontCtx,
) -> Vec<(String, String)> {
    ACTIVE.with(|r| {
        let r = r.borrow();
        if r.map.is_empty() {
            return Vec::new();
        }
        r.map
            .iter()
            .filter(|(n, _)| !custom.contains_key(n))
            .filter_map(|(n, p)| resolve_initial(p, fonts).map(|i| (n.clone(), i)))
            .collect()
    })
}

/// Registered initial values for names the element's map does not carry —
/// the computed-style snapshot adds them so `getComputedStyle(el)
/// .getPropertyValue('--x')` sees what `var(--x)` sees.
pub fn missing_initials(custom: &CustomProps) -> Vec<(String, String)> {
    missing_initials_with_fonts(custom, &super::FontCtx::default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn props_scope_guard_isolates_sessions_and_restores_on_panic() {
        let _outer = PropsScopeGuard::enter(None, &[]);
        register_js("--outer", "<color>", true, Some("rgb(1, 2, 3)"));
        assert!(registered_info("--outer").is_some());

        let sess_a = vec![(
            "--sess-a".to_string(),
            "<length>".to_string(),
            false,
            Some("10vw".to_string()),
        )];
        let sess_b = vec![(
            "--sess-b".to_string(),
            "<color>".to_string(),
            true,
            Some("rgb(9, 8, 7)".to_string()),
        )];

        with_session_props(None, &sess_a, || {
            assert!(registered_info("--outer").is_none());
            assert!(registered_info("--sess-a").is_some());
            assert!(registered_info("--sess-b").is_none());
            let fctx = crate::FontCtx {
                own: 16.0,
                root: 16.0,
                viewport_w: 800.0,
                viewport_h: 600.0,
            };
            assert_eq!(
                initial_with_fonts("--sess-a", &fctx).as_deref(),
                Some("80px")
            );
            assert_eq!(initial_with_fonts("--sess-b", &fctx), None);

            // Nested sibling session on the same thread must not leak into sess_a.
            let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _g = PropsScopeGuard::enter(None, &sess_b);
                assert!(registered_info("--sess-b").is_some());
                assert!(registered_info("--sess-a").is_none());
                panic!("simulated unwind inside sibling session");
            }));
            assert!(panicked.is_err());

            // After panic unwind, sess_a is restored cleanly.
            assert!(registered_info("--sess-a").is_some());
            assert!(registered_info("--sess-b").is_none());
        });

        // Outer TLS state is restored cleanly.
        assert!(registered_info("--outer").is_some());
        assert!(registered_info("--sess-a").is_none());
        assert!(registered_info("--sess-b").is_none());
    }
}
