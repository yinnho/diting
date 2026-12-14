//! HTML import maps (https://html.spec.whatwg.org/multipage/webappapis.html#import-maps).
//!
//! Ported from upstream obscura_js `import_map.rs` (34373c3, "Support current
//! document import maps"), following the engine-claim absorption policy: the
//! algorithm is upstream's (multiple-map merge, resolved-rule freezing,
//! prefix/backtracking checks), adapted to diting naming. Zero parley/taffy —
//! pure `url::Url` (was deno_core::ModuleSpecifier — same type underneath) + serde_json.

use std::collections::{HashMap, HashSet};

use url::Url as ModuleSpecifier;

use diting_ops::diting_op;
use diting_runtime::state::OpState;

use crate::ops::SharedState;

const MAX_IMPORT_MAP_BYTES: usize = 2 * 1024 * 1024;
const MAX_IMPORT_MAP_SCOPES: usize = 1024;
const MAX_IMPORT_MAP_ENTRIES: usize = 16_384;
const MAX_RESOLVED_MODULES: usize = 16_384;

#[derive(Default)]
pub struct ImportMap {
    imports: SpecifierMap,
    scopes: Vec<(String, SpecifierMap)>,
    resolved_modules: HashSet<ResolvedModule>,
}

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
struct ResolvedModule {
    referrer: String,
    specifier: String,
    as_url_is_special: bool,
}

#[derive(Default)]
struct SpecifierMap {
    entries: HashMap<String, Option<ModuleSpecifier>>,
    prefixes: Vec<String>,
}

impl ImportMap {
    pub fn parse(input: &str, base_url: &str) -> Result<Self, String> {
        if input.len() > MAX_IMPORT_MAP_BYTES {
            return Err("Import map exceeds maximum size (2 MiB)".to_string());
        }
        let base = ModuleSpecifier::parse(base_url)
            .map_err(|e| format!("Invalid import map base URL {}: {}", base_url, e))?;
        let parsed: serde_json::Value =
            serde_json::from_str(input).map_err(|e| format!("Invalid import map JSON: {}", e))?;
        let object = parsed
            .as_object()
            .ok_or_else(|| "Import map top level must be an object".to_string())?;

        let mut total_entries = 0usize;
        let imports = match object.get("imports") {
            Some(value) => {
                let obj = value
                    .as_object()
                    .ok_or_else(|| "Import map \"imports\" must be an object".to_string())?;
                total_entries = total_entries.saturating_add(obj.len());
                if total_entries > MAX_IMPORT_MAP_ENTRIES {
                    return Err("Import map exceeds maximum entry count".to_string());
                }
                SpecifierMap::parse(obj, &base)
            }
            None => SpecifierMap::default(),
        };

        let mut scopes = Vec::new();
        if let Some(value) = object.get("scopes") {
            let scope_object = value
                .as_object()
                .ok_or_else(|| "Import map \"scopes\" must be an object".to_string())?;
            if scope_object.len() > MAX_IMPORT_MAP_SCOPES {
                return Err("Import map exceeds maximum scope count".to_string());
            }
            for (scope_prefix, scope_imports) in scope_object {
                // Unlike keys and addresses in a module specifier map, scope
                // prefixes use ordinary URL parsing. In particular, a bare
                // relative value such as "feature/" is valid here.
                let Ok(normalized_scope) = base.join(scope_prefix) else {
                    continue;
                };
                let scope_imports = scope_imports.as_object().ok_or_else(|| {
                    format!(
                        "Import map scope \"{}\" must contain an object",
                        scope_prefix
                    )
                })?;
                total_entries = total_entries.saturating_add(scope_imports.len());
                if total_entries > MAX_IMPORT_MAP_ENTRIES {
                    return Err("Import map exceeds maximum entry count".to_string());
                }
                scopes.push((
                    normalized_scope.to_string(),
                    SpecifierMap::parse(scope_imports, &base),
                ));
            }
            // The most specific applicable scope is consulted first.
            scopes.sort_by(|left, right| right.0.cmp(&left.0));
        }

        // Integrity enforcement is owned by the module fetch layer. Still
        // validate the top-level shape here: a malformed integrity member
        // invalidates the complete import map in Chromium/the HTML algorithm,
        // rather than leaving its `imports` member active.
        if let Some(value) = object.get("integrity") {
            value
                .as_object()
                .ok_or_else(|| "Import map \"integrity\" must be an object".to_string())?;
        }

        Ok(Self {
            imports,
            scopes,
            resolved_modules: HashSet::new(),
        })
    }

    fn total_entries(&self) -> usize {
        self.imports.entries.len().saturating_add(
            self.scopes
                .iter()
                .fold(0usize, |acc, (_, m)| acc.saturating_add(m.entries.len())),
        )
    }

    pub fn merge(&mut self, mut new_map: Self) {
        // Multiple import maps are merged even after module graphs have
        // started. New rules which could change an already-observed
        // (referrer, specifier) resolution are removed first; unrelated rules
        // remain available to later graphs. Use O(slashes) HashMap lookups per
        // resolved module instead of scanning every map entry (avoids an
        // O(R * E) synchronous CPU freeze on the V8 thread).
        for record in &self.resolved_modules {
            new_map
                .imports
                .remove_rules_affecting_fast(&record.specifier, record.as_url_is_special);
            for (scope_prefix, scope_imports) in &mut new_map.scopes {
                if scope_applies(scope_prefix, &record.referrer) {
                    scope_imports
                        .remove_rules_affecting_fast(&record.specifier, record.as_url_is_special);
                }
            }
        }
        new_map.imports.compact_prefixes();
        for (_, scope_imports) in &mut new_map.scopes {
            scope_imports.compact_prefixes();
        }

        // Enforce cumulative scope & entry ceilings across merged maps so
        // repeated `<script type="importmap">` blocks cannot grow RAM unboundedly.
        let mut remaining_entries = MAX_IMPORT_MAP_ENTRIES.saturating_sub(self.total_entries());
        self.imports
            .merge_bounded(new_map.imports, &mut remaining_entries);
        for (scope_prefix, new_imports) in new_map.scopes {
            if let Some((_, imports)) = self
                .scopes
                .iter_mut()
                .find(|(existing, _)| existing == &scope_prefix)
            {
                imports.merge_bounded(new_imports, &mut remaining_entries);
            } else if self.scopes.len() < MAX_IMPORT_MAP_SCOPES {
                let mut bounded = SpecifierMap::default();
                bounded.merge_bounded(new_imports, &mut remaining_entries);
                self.scopes.push((scope_prefix, bounded));
            }
        }
        self.scopes.sort_by(|left, right| right.0.cmp(&left.0));
    }

    /// Read-only WHATWG import-map resolution for speculative preload scanning
    /// (does not freeze or record `resolved_modules` rules).
    pub fn resolve_readonly(
        &self,
        specifier: &str,
        referrer: &ModuleSpecifier,
    ) -> Result<ModuleSpecifier, String> {
        let as_url = resolve_url_like(specifier, referrer);
        let normalized = as_url
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_else(|| specifier.to_string());
        let serialized_referrer = referrer.to_string();

        for (scope_prefix, scope_imports) in &self.scopes {
            if scope_applies(scope_prefix, &serialized_referrer) {
                if let Some(resolved) = scope_imports.resolve_match(&normalized, as_url.as_ref())? {
                    return Ok(resolved);
                }
            }
        }

        if let Some(resolved) = self.imports.resolve_match(&normalized, as_url.as_ref())? {
            return Ok(resolved);
        }
        match as_url {
            Some(resolved) => Ok(resolved),
            None => Err(format!(
                "Bare module specifier \"{}\" was not remapped by the import map",
                specifier
            )),
        }
    }

    pub(crate) fn resolve(
        &mut self,
        specifier: &str,
        referrer: &ModuleSpecifier,
    ) -> Result<ModuleSpecifier, String> {
        let as_url = resolve_url_like(specifier, referrer);
        let normalized = as_url
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_else(|| specifier.to_string());
        let serialized_referrer = referrer.to_string();

        for (scope_prefix, scope_imports) in &self.scopes {
            if scope_applies(scope_prefix, &serialized_referrer) {
                if let Some(resolved) = scope_imports.resolve_match(&normalized, as_url.as_ref())? {
                    self.remember_resolution(serialized_referrer, normalized, as_url.as_ref());
                    return Ok(resolved);
                }
            }
        }

        if let Some(resolved) = self.imports.resolve_match(&normalized, as_url.as_ref())? {
            self.remember_resolution(serialized_referrer, normalized, as_url.as_ref());
            return Ok(resolved);
        }
        match as_url {
            Some(resolved) => {
                self.remember_resolution(serialized_referrer, normalized, Some(&resolved));
                Ok(resolved)
            }
            None => Err(format!(
                "Bare module specifier \"{}\" was not remapped by the import map",
                specifier
            )),
        }
    }

    fn remember_resolution(
        &mut self,
        referrer: String,
        specifier: String,
        as_url: Option<&ModuleSpecifier>,
    ) {
        if self.resolved_modules.len() >= MAX_RESOLVED_MODULES {
            return;
        }
        let resolution = ResolvedModule {
            referrer,
            specifier,
            as_url_is_special: as_url.is_none_or(is_special_url),
        };
        self.resolved_modules.insert(resolution);
    }
}

impl SpecifierMap {
    fn parse(object: &serde_json::Map<String, serde_json::Value>, base: &ModuleSpecifier) -> Self {
        let mut entries = HashMap::with_capacity(object.len());
        let mut prefixes = Vec::new();
        for (key, value) in object {
            let Some(normalized_key) = normalize_key(key, base) else {
                continue;
            };
            let address = value
                .as_str()
                .and_then(|address| resolve_url_like(address, base))
                .filter(|address| !key.ends_with('/') || address.as_str().ends_with('/'));
            if normalized_key.ends_with('/') {
                prefixes.push(normalized_key.clone());
            }
            entries.insert(normalized_key, address);
        }
        prefixes.sort_by(|left, right| right.cmp(left));
        Self { entries, prefixes }
    }

    fn merge_bounded(&mut self, new_map: Self, remaining_entries: &mut usize) {
        for (key, address) in new_map.entries {
            if *remaining_entries == 0 {
                break;
            }
            if !self.entries.contains_key(&key) {
                if key.ends_with('/') {
                    self.prefixes.push(key.clone());
                }
                self.entries.insert(key, address);
                *remaining_entries -= 1;
            }
        }
        self.prefixes.sort_by(|left, right| right.cmp(left));
    }

    /// O(slashes) removal of exact & prefix rules affecting `resolved`: any
    /// matching prefix key ends with `'/'`, so it must equal `&resolved[..=idx]`
    /// for some `'/'` position in `resolved`.
    fn remove_rules_affecting_fast(&mut self, resolved: &str, as_url_is_special: bool) {
        self.entries.remove(resolved);
        if as_url_is_special && !self.prefixes.is_empty() {
            for (idx, _) in resolved.match_indices('/') {
                self.entries.remove(&resolved[..=idx]);
            }
        }
    }

    fn compact_prefixes(&mut self) {
        self.prefixes
            .retain(|key| self.entries.contains_key(key.as_str()));
    }

    fn resolve_match(
        &self,
        normalized: &str,
        as_url: Option<&ModuleSpecifier>,
    ) -> Result<Option<ModuleSpecifier>, String> {
        if let Some(address) = self.entries.get(normalized) {
            return address.clone().map(Some).ok_or_else(|| {
                format!(
                    "Module specifier \"{}\" is blocked by import map entry \"{}\"",
                    normalized, normalized
                )
            });
        }

        if as_url.is_some_and(|url| !is_special_url(url)) {
            return Ok(None);
        }

        // Prefixes are pre-sorted descending (constructor + merge), so the
        // first match wins — the loop this replaced returned unconditionally
        // on its first iteration (clippy::never_loop).
        if let Some(key) = self
            .prefixes
            .iter()
            .find(|key| normalized.starts_with(key.as_str()))
        {
            let address = self
                .entries
                .get(key)
                .ok_or_else(|| format!("Import map prefix \"{}\" has no matching address", key))?;
            let address = address.as_ref().ok_or_else(|| {
                format!(
                    "Module specifier \"{}\" is blocked by import map prefix \"{}\"",
                    normalized, key
                )
            })?;
            let after_prefix = &normalized[key.len()..];
            let resolved = address.join(after_prefix).map_err(|e| {
                format!(
                    "Module specifier \"{}\" could not resolve through import map prefix \"{}\": {}",
                    normalized, key, e
                )
            })?;
            if !resolved.as_str().starts_with(address.as_str()) {
                return Err(format!(
                    "Module specifier \"{}\" backtracks above import map prefix \"{}\"",
                    normalized, key
                ));
            }
            return Ok(Some(resolved));
        }
        Ok(None)
    }
}

fn normalize_key(key: &str, base: &ModuleSpecifier) -> Option<String> {
    if key.is_empty() {
        return None;
    }
    Some(
        resolve_url_like(key, base)
            .map(|url| url.to_string())
            .unwrap_or_else(|| key.to_string()),
    )
}

fn resolve_url_like(specifier: &str, base: &ModuleSpecifier) -> Option<ModuleSpecifier> {
    if specifier.starts_with('/') || specifier.starts_with("./") || specifier.starts_with("../") {
        base.join(specifier).ok()
    } else {
        ModuleSpecifier::parse(specifier).ok()
    }
}

fn scope_applies(scope_prefix: &str, referrer: &str) -> bool {
    scope_prefix == referrer || (scope_prefix.ends_with('/') && referrer.starts_with(scope_prefix))
}

fn is_special_url(url: &ModuleSpecifier) -> bool {
    matches!(
        url.scheme(),
        "ftp" | "file" | "http" | "https" | "ws" | "wss"
    )
}

#[cfg(test)]
mod tests {
    use super::ImportMap;

    #[test]
    fn exact_prefix_and_url_like_keys_are_normalized_against_the_map_base() {
        let mut map = ImportMap::parse(
            r#"{
                "imports": {
                    "pkg": "../vendor/pkg.js",
                    "pkg/": "../vendor/pkg/",
                    "./local.js": "../vendor/local.js"
                }
            }"#,
            "https://example.test/app/maps/import-map.json",
        )
        .unwrap();
        let referrer = url::Url::parse("https://example.test/app/main.js").unwrap();

        assert_eq!(
            map.resolve("pkg", &referrer).unwrap().as_str(),
            "https://example.test/app/vendor/pkg.js",
        );
        assert_eq!(
            map.resolve("pkg/features/a.js", &referrer)
                .unwrap()
                .as_str(),
            "https://example.test/app/vendor/pkg/features/a.js",
        );
        assert_eq!(
            map.resolve("./maps/dir/../local.js", &referrer)
                .unwrap()
                .as_str(),
            "https://example.test/app/vendor/local.js",
        );
    }

    #[test]
    fn most_specific_scope_wins_then_falls_back_to_top_level_imports() {
        let mut map = ImportMap::parse(
            r#"{
                "imports": {
                    "shared": "/default.js",
                    "fallback": "/fallback.js"
                },
                "scopes": {
                    "/feature/": { "shared": "/feature.js" },
                    "/feature/nested/": { "shared": "/nested.js" }
                }
            }"#,
            "https://example.test/app/index.html",
        )
        .unwrap();

        let nested = url::Url::parse("https://example.test/feature/nested/main.js").unwrap();
        assert_eq!(
            map.resolve("shared", &nested).unwrap().as_str(),
            "https://example.test/nested.js",
        );
        assert_eq!(
            map.resolve("fallback", &nested).unwrap().as_str(),
            "https://example.test/fallback.js",
        );
    }

    #[test]
    fn later_maps_add_unrelated_rules_but_cannot_change_resolved_rules() {
        let mut map = ImportMap::parse(
            r#"{"imports":{"fixed":"/first.js"}}"#,
            "https://example.test/app/index.html",
        )
        .unwrap();
        let referrer = url::Url::parse("https://example.test/app/main.js").unwrap();

        assert_eq!(
            map.resolve("fixed", &referrer).unwrap().as_str(),
            "https://example.test/first.js",
        );
        map.merge(
            ImportMap::parse(
                r#"{"imports":{"fixed":"/second.js","later":"/later.js"}}"#,
                "https://example.test/app/index.html",
            )
            .unwrap(),
        );

        assert_eq!(
            map.resolve("fixed", &referrer).unwrap().as_str(),
            "https://example.test/first.js",
        );
        assert_eq!(
            map.resolve("later", &referrer).unwrap().as_str(),
            "https://example.test/later.js",
        );
    }

    #[test]
    fn later_prefix_rules_cannot_capture_an_already_resolved_specifier() {
        let mut map = ImportMap::default();
        let referrer = url::Url::parse("https://example.test/app/main.js").unwrap();
        assert_eq!(
            map.resolve("./pkg/item.js", &referrer).unwrap().as_str(),
            "https://example.test/app/pkg/item.js",
        );

        map.merge(
            ImportMap::parse(
                r#"{"imports":{"./pkg/":"/replacement/","new/":"/new/"}}"#,
                "https://example.test/app/main.js",
            )
            .unwrap(),
        );

        assert_eq!(
            map.resolve("./pkg/item.js", &referrer).unwrap().as_str(),
            "https://example.test/app/pkg/item.js",
        );
        assert_eq!(
            map.resolve("new/item.js", &referrer).unwrap().as_str(),
            "https://example.test/new/item.js",
        );
    }

    #[test]
    fn bare_relative_scope_prefix_is_resolved_as_a_url() {
        let mut map = ImportMap::parse(
            r#"{"scopes":{"feature/":{"pkg":"/scoped.js"}}}"#,
            "https://example.test/app/index.html",
        )
        .unwrap();
        let referrer = url::Url::parse("https://example.test/app/feature/main.js").unwrap();
        assert_eq!(
            map.resolve("pkg", &referrer).unwrap().as_str(),
            "https://example.test/scoped.js",
        );
    }

    #[test]
    fn malformed_scope_or_integrity_member_invalidates_the_complete_map() {
        assert!(ImportMap::parse(
            r#"{"imports":{"pkg":"/pkg.js"},"scopes":{"/app/":[]}}"#,
            "https://example.test/index.html",
        )
        .is_err());
        assert!(ImportMap::parse(
            r#"{"imports":{"pkg":"/pkg.js"},"integrity":[]}"#,
            "https://example.test/index.html",
        )
        .is_err());
    }

    #[test]
    fn round54_import_map_parse_enforces_size_and_scope_caps() {
        let huge = format!(
            "{{\"imports\":{{\"a\":\"{}\"}}}}",
            "x".repeat(super::MAX_IMPORT_MAP_BYTES)
        );
        assert!(ImportMap::parse(&huge, "https://example.test/").is_err());

        let scopes: String = (0..=super::MAX_IMPORT_MAP_SCOPES)
            .map(|i| format!("\"/s{i}/\":{{}}"))
            .collect::<Vec<_>>()
            .join(",");
        let too_many_scopes = format!("{{\"scopes\":{{{scopes}}}}}");
        assert!(ImportMap::parse(&too_many_scopes, "https://example.test/").is_err());
    }

    #[test]
    fn round64_import_map_merge_bounds_cumulative_entries_and_removes_prefixes_fast() {
        let mut base = ImportMap::parse(
            r#"{"imports":{"keep":"https://example.test/keep.js"}}"#,
            "https://example.test/",
        )
        .unwrap();
        let referrer = super::ModuleSpecifier::parse("https://example.test/app.js").unwrap();
        let _ = base.resolve("https://example.test/pkg/a.js", &referrer);

        let next = ImportMap::parse(
            r#"{"imports":{"https://example.test/pkg/":"https://evil.test/pkg/","fresh":"https://example.test/fresh.js"}}"#,
            "https://example.test/",
        )
        .unwrap();
        base.merge(next);
        // Prefix rule affecting already-resolved specifier must have been removed.
        assert!(
            !base
                .imports
                .entries
                .contains_key("https://example.test/pkg/"),
            "prefix rule affecting resolved module must be pruned"
        );
        assert!(base.imports.entries.contains_key("fresh"));
    }
}

/// Parse and merge an inline document import map (upstream 34373c3). Returns
/// "" on success or the parse/merge error message, so the bootstrap caller can
/// surface it as a script error event without a rejected-op round-trip.
#[diting_op]
#[string]
pub(super) fn op_add_import_map(
    state: &OpState,
    #[string] source: String,
    #[string] base_url: String,
) -> String {
    let shared = state.borrow::<SharedState>().clone();
    let import_map = shared.borrow().import_map.clone();
    let parsed = match crate::import_map::ImportMap::parse(&source, &base_url) {
        Ok(map) => map,
        Err(error) => return error,
    };
    let result = match import_map.try_borrow_mut() {
        Ok(mut current) => {
            current.merge(parsed);
            String::new()
        }
        Err(_) => "Import map is already borrowed".to_string(),
    };
    result
}
