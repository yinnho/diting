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

use std::cell::RefCell;
use std::collections::HashMap;

use crate::CustomProps;

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Alt {
    Literal(String),
    Typed { ty: String, mult: char },
}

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

thread_local! {
    static ACTIVE: RefCell<Registry> = RefCell::new(Registry::default());
    static JS: RefCell<HashMap<String, RegProp>> = RefCell::new(HashMap::new());
}

fn rebuild(r: &mut Registry) {
    r.non_inherit = r
        .map
        .iter()
        .filter(|(_, p)| !p.inherits)
        .map(|(n, _)| n.clone())
        .collect();
}

pub(super) fn is_css_wide(v: &str) -> bool {
    matches!(
        v.trim().to_ascii_lowercase().as_str(),
        "initial" | "inherit" | "unset" | "revert" | "revert-layer"
    )
}

pub(super) fn is_ident(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    let first_ok = first.is_alphabetic() || first == '_' || first as u32 >= 0x80 || first == '-';
    if !first_ok {
        return false;
    }
    if first == '-'
        && !s.starts_with("--")
        && !s
            .chars()
            .nth(1)
            .is_some_and(|c| c.is_alphabetic() || c == '_' || c as u32 >= 0x80)
    {
        return false;
    }
    s.chars()
        .all(|c| c.is_alphanumeric() || c == '_' || c == '-' || c as u32 >= 0x80)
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

const ABS_LEN: &[&str] = &["px", "cm", "mm", "q", "in", "pt", "pc"];
const FONT_CONTAINER_LEN: &[&str] = &[
    "em", "rem", "ex", "rex", "cap", "rcap", "ch", "rch", "ic", "ric", "lh", "rlh", "cqw", "cqh",
    "cqi", "cqb", "cqmin", "cqmax",
];
const VIEWPORT_LEN: &[&str] = &[
    "vw", "vh", "vi", "vb", "vmin", "vmax", "svw", "svh", "svi", "svb", "svmin", "svmax", "lvw",
    "lvh", "lvi", "lvb", "lvmin", "lvmax", "dvw", "dvh", "dvi", "dvb", "dvmin", "dvmax",
];

fn is_math_fn(v: &str) -> bool {
    let l = v.to_ascii_lowercase();
    (l.starts_with("calc(")
        || l.starts_with("min(")
        || l.starts_with("max(")
        || l.starts_with("clamp("))
        && l.ends_with(')')
}

fn type_matches(ty: &str, v: &str) -> bool {
    let v = v.trim();
    if v.is_empty() {
        return false;
    }
    match ty {
        "number" => is_math_fn(v) || matches!(split_num(v), Some((_, u)) if u.is_empty()),
        "integer" => {
            is_math_fn(v)
                || matches!(split_num(v), Some((n, u)) if u.is_empty() && !n.contains(['.', 'e', 'E']))
        }
        "percentage" => is_math_fn(v) || matches!(split_num(v), Some((_, "%"))),
        "length" | "length-percentage" => {
            if is_math_fn(v) {
                return true;
            }
            match split_num(v) {
                Some((n, u)) => {
                    let ul = u.to_ascii_lowercase();
                    ABS_LEN.contains(&ul.as_str())
                        || FONT_CONTAINER_LEN.contains(&ul.as_str())
                        || VIEWPORT_LEN.contains(&ul.as_str())
                        || (u.is_empty()
                            && n.trim_start_matches(['+', '-'])
                                .chars()
                                .all(|c| c == '0' || c == '.'))
                        || (ty == "length-percentage" && u == "%")
                }
                None => false,
            }
        }
        "angle" => {
            is_math_fn(v)
                || matches!(split_num(v), Some((n, u)) if ["deg", "grad", "rad", "turn"].contains(&u.to_ascii_lowercase().as_str())
                    || (u.is_empty() && n.trim_start_matches(['+', '-']).chars().all(|c| c == '0' || c == '.')))
        }
        "time" => {
            is_math_fn(v)
                || matches!(split_num(v), Some((_, u)) if ["s", "ms"].contains(&u.to_ascii_lowercase().as_str()))
        }
        "resolution" => {
            is_math_fn(v)
                || matches!(split_num(v), Some((_, u)) if ["dpi", "dpcm", "dppx", "x"].contains(&u.to_ascii_lowercase().as_str()))
        }
        "color" => {
            super::parse_color(v).is_some()
                || v.eq_ignore_ascii_case("currentcolor")
                || v.eq_ignore_ascii_case("transparent")
                || (v.ends_with(')') && {
                    let l = v.to_ascii_lowercase();
                    l.starts_with("contrast-color(")
                        || l.starts_with("color-mix(")
                        || l.starts_with("light-dark(")
                })
        }
        "custom-ident" => is_ident(v) && !is_css_wide(v),
        "url" => v.to_ascii_lowercase().starts_with("url(") && v.ends_with(')'),
        "image" => {
            let l = v.to_ascii_lowercase();
            v.ends_with(')')
                && (l.starts_with("url(")
                    || l.starts_with("image-set(")
                    || l.contains("-gradient(")
                    || l.starts_with("cross-fade("))
        }
        "transform-function" => {
            v.ends_with(')') && v.find('(').is_some_and(|i| i > 0 && is_ident(&v[..i]))
        }
        "transform-list" => {
            // A run of transform functions: every top-level token is `name(...)`.
            let mut depth = 0i32;
            let mut ok = true;
            let mut last_close = true;
            for c in v.chars() {
                match c {
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth < 0 {
                            ok = false;
                        }
                        last_close = depth == 0;
                    }
                    c if depth == 0 && !c.is_whitespace() => last_close = false,
                    _ => {}
                }
            }
            ok && depth == 0 && last_close && v.contains('(')
        }
        _ => false,
    }
}

const TYPES: &[&str] = &[
    "length",
    "number",
    "percentage",
    "length-percentage",
    "color",
    "image",
    "url",
    "integer",
    "angle",
    "time",
    "resolution",
    "transform-function",
    "transform-list",
    "custom-ident",
];

/// `Some(None)` = universal `*`; `Some(Some(alts))` = a data-type grammar;
/// `None` = not a valid syntax string.
fn parse_syntax(s: &str) -> Option<Option<Vec<Alt>>> {
    let s = s.trim();
    if s == "*" {
        return Some(None);
    }
    if s.is_empty() {
        return None;
    }
    let mut alts = Vec::new();
    for part in s.split('|') {
        let p = part.trim();
        if let Some(body) = p.strip_prefix('<') {
            let (ty, mult) = match body.strip_suffix(">+") {
                Some(t) => (t, '+'),
                None => match body.strip_suffix(">#") {
                    Some(t) => (t, '#'),
                    None => (body.strip_suffix('>')?, ' '),
                },
            };
            if !TYPES.contains(&ty) || (mult != ' ' && ty == "transform-list") {
                return None;
            }
            alts.push(Alt::Typed {
                ty: ty.to_string(),
                mult,
            });
        } else if is_ident(p) && !is_css_wide(p) {
            alts.push(Alt::Literal(p.to_string()));
        } else {
            return None;
        }
    }
    Some(Some(alts))
}

fn alts_match(alts: &[Alt], value: &str) -> bool {
    alts.iter().any(|a| match a {
        Alt::Literal(l) => value == l,
        Alt::Typed { ty, mult: ' ' } => type_matches(ty, value),
        Alt::Typed { ty, mult: '+' } => {
            let items = super::props_compute::split_top_ws(value);
            !items.is_empty() && items.iter().all(|i| type_matches(ty, i))
        }
        Alt::Typed { ty, .. } => {
            let items = super::split_top_level_commas(value);
            !items.is_empty() && items.iter().all(|i| type_matches(ty, i.trim()))
        }
    })
}

fn contains_unit_in(v: &str, units: &[&str]) -> bool {
    v.split(|c: char| c.is_whitespace() || matches!(c, ',' | '(' | ')' | '+' | '*' | '/'))
        .any(|tok| {
            split_num(tok).is_some_and(|(_, u)| units.contains(&u.to_ascii_lowercase().as_str()))
        })
}

/// An initial value must parse for the syntax and be computationally
/// independent (no font-relative / container-relative lengths, no `var()`).
/// Viewport units (`vw`, `vh`, `vi`, `vb`, `sv*`, `lv*`, `dv*`) ARE
/// computationally independent per CSS Properties & Values 1.
fn initial_ok(alts: &[Alt], v: &str) -> bool {
    if is_css_wide(v) || v.to_ascii_lowercase().contains("var(") || !alts_match(alts, v) {
        return false;
    }
    !contains_unit_in(v, FONT_CONTAINER_LEN)
}

fn build(syntax: &str, inherits: bool, initial: Option<&str>) -> Option<RegProp> {
    let alts = parse_syntax(syntax)?;
    let raw_initial = initial.map(|s| s.trim().to_string());
    let mut computed_initial = raw_initial.clone();
    let mut has_vp_unit = false;
    if let Some(a) = &alts {
        if let Some(iv) = raw_initial.as_deref() {
            if !initial_ok(a, iv) {
                return None;
            }
            has_vp_unit = contains_unit_in(iv, VIEWPORT_LEN);
            if let Some(norm) =
                super::props_compute::compute_registered_value(a, iv, &super::FontCtx::default())
            {
                computed_initial = Some(norm);
            }
        }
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

fn insert(name: &str, p: RegProp) {
    ACTIVE.with(|r| {
        let mut r = r.borrow_mut();
        r.map.insert(name.to_string(), p);
        rebuild(&mut r);
    });
}

/// The active registry as a comparable value. The cascade reads it
/// (inheritance, initial values, syntax checks), so a style memo keys on
/// it: two equal snapshots cascade identically.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RegistrySnapshot(Vec<(String, RegProp)>);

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
        r.map = snap.0.iter().cloned().collect();
        rebuild(&mut r);
    });
}

/// Synchronize the per-document `CSS.registerProperty` table before parsing
/// stylesheets or restoring a cached `@property` snapshot, isolating runtimes
/// that share a thread.
pub fn sync_js_entries(entries: &[(String, String, bool, Option<String>)]) {
    let mut map = HashMap::with_capacity(entries.len());
    for (name, syntax, inherits, initial) in entries {
        if let Some(p) = build(syntax, *inherits, initial.as_deref()) {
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
    let name = prelude.trim();
    if !name.starts_with("--") || name.len() < 3 {
        return;
    }
    if JS.with(|j| j.borrow().contains_key(name)) {
        return;
    }
    let mut syntax = "*".to_string();
    let mut inherits = true;
    let mut initial = None;
    for (k, v) in super::split_declarations(inner) {
        let v = v.trim();
        match k.as_str() {
            "syntax" => {
                if let Some(unq) = v
                    .strip_prefix('"')
                    .and_then(|s| s.strip_suffix('"'))
                    .or_else(|| v.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
                {
                    if parse_syntax(unq).is_some() {
                        syntax = unq.to_string();
                    }
                }
            }
            "inherits" => match v.to_ascii_lowercase().as_str() {
                "true" => inherits = true,
                "false" => inherits = false,
                _ => {}
            },
            "initial-value" => initial = Some(v.to_string()),
            _ => {}
        }
    }
    if let Some(p) = build(&syntax, inherits, initial.as_deref()) {
        insert(name, p);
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
            || value.to_ascii_lowercase().contains("var(")
            || alts_match(alts, value.trim())
    })
}

/// True when `name` is registered with `inherits: false`.
pub(crate) fn is_non_inherited(name: &str) -> bool {
    ACTIVE.with(|r| r.borrow().map.get(name).is_some_and(|p| !p.inherits))
}

/// True when `name` is registered with the universal syntax (`*`).
pub(crate) fn is_universal_registered(name: &str) -> bool {
    ACTIVE.with(|r| r.borrow().map.get(name).is_some_and(|p| p.alts.is_none()))
}

/// Validate and normalize a substituted custom property value against a
/// registered non-`*` syntax.
/// - `None`: property is unregistered or universal `*` (keep raw value).
/// - `Some(Some(computed))`: matches registered syntax, normalized to computed form.
/// - `Some(None)`: fails registered syntax (IACVT → behaves as `unset`).
pub(crate) fn compute_registered(
    name: &str,
    value: &str,
    fonts: &super::FontCtx,
) -> Option<Option<String>> {
    ACTIVE.with(|r| {
        let r = r.borrow();
        let alts = r.map.get(name)?.alts.as_ref()?;
        Some(super::props_compute::compute_registered_value(
            alts, value, fonts,
        ))
    })
}

fn resolve_initial(p: &RegProp, fonts: &super::FontCtx) -> Option<String> {
    if p.has_vp_unit {
        if let (Some(alts), Some(raw)) = (&p.alts, &p.raw_initial) {
            if let Some(norm) = super::props_compute::compute_registered_value(alts, raw, fonts) {
                return Some(norm);
            }
        }
    }
    p.initial.clone()
}

/// The value `var(name)` sees: the element's own/inherited value, else the
/// registered initial value resolved against `fonts`.
pub(crate) fn lookup_with_fonts(
    custom: &CustomProps,
    name: &str,
    fonts: &super::FontCtx,
) -> Option<String> {
    if let Some(v) = custom.get(name) {
        return (!v.is_empty()).then(|| v.clone());
    }
    ACTIVE.with(|r| {
        r.borrow()
            .map
            .get(name)
            .and_then(|p| resolve_initial(p, fonts))
    })
}

/// The value `var(name)` sees: the element's own/inherited value, else the
/// registered initial value.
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
pub(crate) fn inherit_custom(parent: &CustomProps) -> CustomProps {
    if parent.is_empty() {
        return CustomProps::new();
    }
    ACTIVE.with(|r| {
        let r = r.borrow();
        if r.non_inherit.is_empty() {
            return parent.clone();
        }
        let mut tombstones: HashMap<String, Option<String>> = HashMap::new();
        for n in &r.non_inherit {
            if parent.contains_key(n) {
                tombstones.insert(n.clone(), None);
            }
        }
        if tombstones.is_empty() {
            parent.clone()
        } else {
            parent.with_overlay(tombstones)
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
            if let Some(p) = build(syntax, *inherits, initial.as_deref()) {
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
        r.borrow()
            .map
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
