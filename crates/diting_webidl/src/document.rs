//! Non-layout per-realm Document, ResourceTiming, Stylesheet, and ScriptCtx
//! state shared directly between `diting_page` / `diting_js` and
//! `WebidlRealmState` via `Rc` — zero `LayoutStyleHost` vtable hops.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;

use diting_dom::NodeId;

pub use crate::layout_host::DomNavActivation as NavActivation;

struct Facts {
    url: String,
    title: String,
    referrer: String,
    referrer_policy_header: String,
    encoding: String,
    content_type: String,
    history_pos: i32,
    history_total: i32,
    nav_activation: Option<NavActivation>,
    history_urls: Vec<String>,
}

/// Document identity shared by the page and the committed realm.
pub struct Document {
    facts: RefCell<Facts>,
}

impl Document {
    /// A blank document: `about:blank`, UTF-8, empty strings, history 0/1.
    #[allow(clippy::new_ret_no_self)]
    pub fn new() -> Rc<Self> {
        Rc::new(Self {
            facts: RefCell::new(Facts {
                url: "about:blank".to_string(),
                title: String::new(),
                referrer: String::new(),
                referrer_policy_header: String::new(),
                encoding: "UTF-8".to_string(),
                content_type: String::new(),
                history_pos: 0,
                history_total: 1,
                nav_activation: None,
                history_urls: Vec::new(),
            }),
        })
    }

    pub fn url(&self) -> String {
        self.facts.borrow().url.clone()
    }

    pub fn set_url(&self, url: &str) {
        self.facts.borrow_mut().url = url.to_string();
    }

    pub fn title(&self) -> String {
        self.facts.borrow().title.clone()
    }

    pub fn set_title(&self, title: &str) {
        self.facts.borrow_mut().title = title.to_string();
    }

    pub fn referrer(&self) -> String {
        self.facts.borrow().referrer.clone()
    }

    pub fn set_referrer(&self, referrer: &str) {
        self.facts.borrow_mut().referrer = referrer.to_string();
    }

    pub fn referrer_policy(&self) -> String {
        self.facts.borrow().referrer_policy_header.clone()
    }

    pub fn set_referrer_policy(&self, policy: &str) {
        self.facts.borrow_mut().referrer_policy_header = policy.to_string();
    }

    pub fn encoding(&self) -> String {
        self.facts.borrow().encoding.clone()
    }

    pub fn set_encoding(&self, encoding: &str) {
        self.facts.borrow_mut().encoding = encoding.to_string();
    }

    pub fn content_type(&self) -> String {
        self.facts.borrow().content_type.clone()
    }

    pub fn set_content_type(&self, content_type: &str) {
        self.facts.borrow_mut().content_type = content_type.to_string();
    }

    pub fn history_pos(&self) -> i32 {
        self.facts.borrow().history_pos
    }

    pub fn history_total(&self) -> i32 {
        self.facts.borrow().history_total
    }

    pub fn set_history(&self, pos: i32, total: i32) {
        let mut facts = self.facts.borrow_mut();
        facts.history_pos = pos;
        facts.history_total = total;
    }

    pub fn nav_activation(&self) -> Option<NavActivation> {
        self.facts.borrow().nav_activation.clone()
    }

    pub fn set_nav_activation(&self, act: Option<NavActivation>) {
        self.facts.borrow_mut().nav_activation = act;
    }

    pub fn history_urls(&self) -> Vec<String> {
        self.facts.borrow().history_urls.clone()
    }

    pub fn set_history_urls(&self, urls: Vec<String>) {
        self.facts.borrow_mut().history_urls = urls;
    }
}

/// Real per-request timing entry backing `performance.getEntriesByType('resource')`.
#[derive(Debug, Clone)]
pub struct ResourceTimingRecord {
    pub name: String,
    pub initiator: &'static str,
    pub start_epoch_ms: f64,
    pub duration_ms: f64,
    pub status: u16,
    pub body_size: usize,
    pub render_blocking: bool,
    pub content_type: String,
    pub content_encoding: String,
    pub next_hop_protocol: String,
    pub from_cache: bool,
    pub tao_passed: bool,
    pub encoded_body_size: Option<usize>,
    pub redirect_start_ms: f64,
    pub redirect_end_ms: f64,
    pub server_timing: String,
    pub is_opaque_no_cors: bool,
}

impl Default for ResourceTimingRecord {
    fn default() -> Self {
        Self {
            name: String::new(),
            initiator: "other",
            start_epoch_ms: 0.0,
            duration_ms: 0.0,
            status: 0,
            body_size: 0,
            render_blocking: false,
            content_type: String::new(),
            content_encoding: String::new(),
            next_hop_protocol: "http/1.1".to_string(),
            from_cache: false,
            tao_passed: true,
            encoded_body_size: None,
            redirect_start_ms: 0.0,
            redirect_end_ms: 0.0,
            server_timing: String::new(),
            is_opaque_no_cors: false,
        }
    }
}

/// Active script execution metadata (base URL + CSP nonce) for `import()`.
#[derive(Clone, Debug)]
pub struct ActiveScriptMeta {
    pub base_url: String,
    pub nonce: Option<String>,
}

/// Per-realm script execution context stack & referrer table, shared directly
/// between `WebidlRealmState`, `JsState`, and `DitingModuleLoader`.
#[derive(Default)]
pub struct ScriptCtxRegistry {
    stack: Vec<ActiveScriptMeta>,
    by_referrer: HashMap<String, ActiveScriptMeta>,
    by_referrer_opts: HashMap<String, diting_runtime::modules::ScriptHostOptions>,
    by_script_id: HashMap<i32, diting_runtime::modules::ScriptHostOptions>,
    script_sources: HashMap<i32, String>,
    script_source_order: VecDeque<i32>,
    script_source_bytes: usize,
    doc_base_override: Option<String>,
    render_blocking_urls: std::collections::HashSet<String>,
}

const MAX_SCRIPT_SOURCES_COUNT: usize = 256;
const MAX_SCRIPT_SOURCES_TOTAL_BYTES: usize = 2 * 1024 * 1024;
const IFRAME_TEARDOWN_SCRIPT_SOURCES_BYTES: usize = 512 * 1024;

/// Return `old_url`'s directory prefix when `old_url` is a real document URL
/// distinct from `main_url` and strictly narrower than `main_url`'s directory.
pub(crate) fn iframe_sub_dir_prefix<'a>(
    old_url: &'a str,
    main_url: Option<&str>,
) -> Option<&'a str> {
    if old_url.is_empty()
        || old_url == "about:blank"
        || old_url == "about:srcdoc"
        || main_url.is_some_and(|m| m == old_url)
    {
        return None;
    }
    let idir = url_dir_prefix(old_url)?;
    let main_dir = main_url.and_then(url_dir_prefix);
    main_dir
        .is_none_or(|mdir| idir != mdir && (idir.len() > mdir.len() || !mdir.starts_with(idir)))
        .then_some(idir)
}

pub(crate) fn url_dir_prefix(url: &str) -> Option<&str> {
    let clean = url.split(['?', '#']).next()?;
    let scheme_end = clean.find("://")?;
    let after_scheme = scheme_end + 3;
    let path_start = clean[after_scheme..].find('/')? + after_scheme;
    let last_slash = clean.rfind('/')?;
    (last_slash >= path_start).then_some(&clean[..=last_slash])
}

/// Extract `@import` target URLs from CSS text (`@import "..."` or `@import url(...)`).
pub(crate) fn extract_css_import_urls(css: &str, out: &mut Vec<String>) {
    if css.len() < 8
        || !css
            .as_bytes()
            .windows(7)
            .any(|w| w.eq_ignore_ascii_case(b"@import"))
    {
        return;
    }
    let lower = css.to_ascii_lowercase();
    let mut pos = 0usize;
    while let Some(rel) = lower[pos..].find("@import") {
        let idx = pos + rel + 7;
        let rest = css[idx..].trim_start();
        let target = rest
            .strip_prefix("url(")
            .or_else(|| rest.strip_prefix("URL("))
            .map(str::trim_start)
            .unwrap_or(rest);
        if let Some(&first) = target.as_bytes().first() {
            let raw = if first == b'"' || first == b'\'' {
                target[1..]
                    .find(first as char)
                    .map_or("", |e| &target[1..1 + e])
            } else {
                let end = target
                    .find(|c: char| c == ')' || c == ';' || c.is_ascii_whitespace())
                    .unwrap_or(target.len());
                &target[..end]
            };
            let trimmed = raw.trim();
            if !trimmed.is_empty() && out.len() < 32 {
                out.push(trimmed.to_string());
            }
        }
        pos = idx;
    }
}

/// Transitively expand a set of stylesheet URLs through `@import` rules
/// stored in `sheets` (bounded at 128 total URLs).
pub(crate) fn expand_css_imports_in_sheets(
    urls: &mut std::collections::HashSet<String>,
    sheets: &crate::dom_core::VersionedExtSheets,
) {
    let mut queue: Vec<String> = urls.iter().cloned().collect();
    let mut raw_imports = Vec::new();
    while let Some(cur) = queue.pop() {
        if urls.len() >= 128 {
            break;
        }
        let Some(css) = sheets.get(&cur) else {
            continue;
        };
        raw_imports.clear();
        extract_css_import_urls(css, &mut raw_imports);
        if raw_imports.is_empty() {
            continue;
        }
        let base = url::Url::parse(&cur).ok();
        for raw in &raw_imports {
            let resolved = base
                .as_ref()
                .and_then(|b| b.join(raw).ok())
                .map(|u| u.to_string())
                .or_else(|| url::Url::parse(raw).ok().map(|u| u.to_string()));
            if let Some(abs) = resolved
                && urls.insert(abs.clone())
            {
                queue.push(abs);
            }
        }
    }
}

impl ScriptCtxRegistry {
    pub fn push(&mut self, base_url: &str, nonce: &str) {
        if self.stack.len() < 256 {
            self.stack.push(ActiveScriptMeta {
                base_url: base_url.to_string(),
                nonce: (!nonce.is_empty()).then(|| nonce.to_string()),
            });
        }
    }

    pub fn pop(&mut self) {
        self.stack.pop();
    }

    pub fn register(&mut self, referrer: &str, base_url: &str, nonce: &str) {
        if referrer.is_empty() {
            return;
        }
        if self.by_referrer.len() < 4096 {
            self.by_referrer.insert(
                referrer.to_string(),
                ActiveScriptMeta {
                    base_url: base_url.to_string(),
                    nonce: (!nonce.is_empty()).then(|| nonce.to_string()),
                },
            );
        }
    }

    pub fn set_doc_base(&mut self, doc_base: &str) {
        self.doc_base_override = (!doc_base.is_empty()).then(|| doc_base.to_string());
    }

    pub fn active_base_url(&self) -> Option<&str> {
        self.stack.last().map(|meta| meta.base_url.as_str())
    }

    pub fn nonce_for_resolved(&self, resolved: &str) -> Option<String> {
        self.by_referrer
            .get(resolved)
            .and_then(|meta| meta.nonce.clone())
            .or_else(|| self.stack.last().and_then(|meta| meta.nonce.clone()))
    }

    pub fn resolve_referrer(&self, referrer: &str, eff_base: &str) -> (String, Option<String>) {
        if referrer == "<inline-handler>" {
            let doc_b = self
                .doc_base_override
                .clone()
                .unwrap_or_else(|| eff_base.to_string());
            return (doc_b, None);
        }
        if referrer.is_empty()
            || referrer.starts_with('<')
            || referrer == "about:blank"
            || referrer == "undefined"
        {
            if let Some(top) = self.stack.last() {
                return (top.base_url.clone(), top.nonce.clone());
            }
            let doc_b = self
                .doc_base_override
                .clone()
                .unwrap_or_else(|| eff_base.to_string());
            return (doc_b, None);
        }
        if let Some(meta) = self.by_referrer.get(referrer) {
            return (meta.base_url.clone(), meta.nonce.clone());
        }
        let stack_nonce = self.stack.last().and_then(|m| m.nonce.clone());
        (referrer.to_string(), stack_nonce)
    }

    pub fn record_nonce_if_absent(&mut self, resolved: &str, nonce: String) {
        if self.by_referrer.len() < 4096 {
            self.by_referrer
                .entry(resolved.to_string())
                .or_insert_with(|| ActiveScriptMeta {
                    base_url: resolved.to_string(),
                    nonce: Some(nonce),
                });
        }
    }

    pub fn mark_render_blocking_url(&mut self, url: &str) {
        if !url.is_empty() && self.render_blocking_urls.len() < 4096 {
            self.render_blocking_urls.insert(url.to_string());
        }
    }

    pub fn take_render_blocking_url(&mut self, url: &str) -> bool {
        self.render_blocking_urls.remove(url)
    }

    pub fn register_script_source(&mut self, script_id: i32, source: &str) {
        if script_id <= 0 || source.len() > 65_536 {
            return;
        }
        if let Some(prev) = self.script_sources.remove(&script_id) {
            self.script_source_bytes = self.script_source_bytes.saturating_sub(prev.len());
            if let Some(pos) = self
                .script_source_order
                .iter()
                .position(|&id| id == script_id)
            {
                self.script_source_order.remove(pos);
            }
        }
        while self.script_sources.len() >= MAX_SCRIPT_SOURCES_COUNT
            || self.script_source_bytes.saturating_add(source.len())
                > MAX_SCRIPT_SOURCES_TOTAL_BYTES
        {
            let Some(oldest) = self.script_source_order.pop_front() else {
                self.script_sources.clear();
                self.script_source_bytes = 0;
                break;
            };
            if let Some(removed) = self.script_sources.remove(&oldest) {
                self.script_source_bytes = self.script_source_bytes.saturating_sub(removed.len());
            }
        }
        self.script_source_bytes = self.script_source_bytes.saturating_add(source.len());
        self.script_source_order.push_back(script_id);
        self.script_sources.insert(script_id, source.to_string());
    }

    fn remove_script_source(&mut self, script_id: i32) {
        if let Some(removed) = self.script_sources.remove(&script_id) {
            self.script_source_bytes = self.script_source_bytes.saturating_sub(removed.len());
        }
    }

    /// Prune disposed iframe script IDs and iframe-scoped URLs so old suites'
    /// raw JS sources and script-host option maps do not accumulate across runs.
    pub fn prune_iframe_scripts(
        &mut self,
        script_ids: &[i32],
        old_url: Option<&str>,
        main_url: Option<&str>,
    ) {
        for &sid in script_ids {
            self.by_script_id.remove(&sid);
            self.remove_script_source(sid);
        }
        if let Some(url) = old_url.filter(|u| {
            !u.is_empty()
                && *u != "about:blank"
                && *u != "about:srcdoc"
                && main_url.is_none_or(|m| m != *u)
        }) {
            let sub_dir = iframe_sub_dir_prefix(url, main_url);
            let matches_iframe =
                |cand: &str| cand == url || sub_dir.is_some_and(|dir| cand.starts_with(dir));
            self.by_referrer
                .retain(|k, m| !matches_iframe(k) && !matches_iframe(&m.base_url));
            self.by_referrer_opts
                .retain(|k, o| !matches_iframe(k) && !matches_iframe(&o.base_url));
            let mut dead_sids = Vec::new();
            self.by_script_id.retain(|&sid, o| {
                if matches_iframe(&o.base_url) {
                    dead_sids.push(sid);
                    false
                } else {
                    true
                }
            });
            for sid in dead_sids {
                self.remove_script_source(sid);
            }
        }
        while self.script_source_bytes > IFRAME_TEARDOWN_SCRIPT_SOURCES_BYTES {
            let Some(oldest) = self.script_source_order.pop_front() else {
                self.script_sources.clear();
                self.script_source_bytes = 0;
                break;
            };
            self.remove_script_source(oldest);
        }
        if self.script_source_order.len() > self.script_sources.len().saturating_mul(2).max(64) {
            self.script_source_order
                .retain(|id| self.script_sources.contains_key(id));
        }
    }

    pub fn lookup_script_source_line(&self, script_id: i32, line_1based: u32) -> Option<String> {
        if line_1based == 0 {
            return None;
        }
        let src = self.script_sources.get(&script_id)?;
        src.split('\n')
            .nth((line_1based - 1) as usize)
            .map(|l| l.strip_suffix('\r').unwrap_or(l).to_string())
    }

    pub fn register_script_id_opts(
        &mut self,
        script_id: i32,
        opts: diting_runtime::modules::ScriptHostOptions,
    ) {
        if script_id > 0 && self.by_script_id.len() < 4096 {
            self.by_script_id.insert(script_id, opts);
        }
    }

    pub fn register_referrer_opts(
        &mut self,
        referrer: &str,
        opts: diting_runtime::modules::ScriptHostOptions,
    ) {
        if !referrer.is_empty() && self.by_referrer_opts.len() < 4096 {
            self.by_referrer_opts.insert(referrer.to_string(), opts);
        }
    }

    pub fn options_for_script_ids(
        &self,
        ids: &[i32],
    ) -> Option<diting_runtime::modules::ScriptHostOptions> {
        for &id in ids {
            if let Some(opts) = self.by_script_id.get(&id) {
                return Some(opts.clone());
            }
        }
        None
    }

    pub fn options_for_referrer(
        &self,
        referrer: &str,
    ) -> Option<diting_runtime::modules::ScriptHostOptions> {
        if let Some(opts) = self.by_referrer_opts.get(referrer) {
            return Some(opts.clone());
        }
        self.by_referrer
            .get(referrer)
            .map(|m| diting_runtime::modules::ScriptHostOptions {
                base_url: m.base_url.clone(),
                nonce: m.nonce.clone().unwrap_or_default(),
                credentials: "same-origin".to_string(),
                referrer_policy: String::new(),
                opaque_base: false,
            })
    }
}

/// Shared non-layout realm handles attached once per browsing-context `Vm`.
#[derive(Clone)]
pub struct RealmSharedHandles {
    pub document: Rc<Document>,
    pub current_script: Rc<RefCell<u32>>,
    pub resource_timings: Rc<RefCell<Vec<ResourceTimingRecord>>>,
    pub pending_async_rt: std::sync::Arc<std::sync::Mutex<Vec<ResourceTimingRecord>>>,
    pub script_ctx: Rc<RefCell<ScriptCtxRegistry>>,
    pub has_css_transitions: Rc<Cell<bool>>,
}

impl Default for RealmSharedHandles {
    fn default() -> Self {
        Self {
            document: Document::new(),
            current_script: Rc::new(RefCell::new(0)),
            resource_timings: Rc::new(RefCell::new(Vec::new())),
            pending_async_rt: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            script_ctx: Rc::new(RefCell::new(ScriptCtxRegistry::default())),
            has_css_transitions: Rc::new(Cell::new(false)),
        }
    }
}

/// Canonical external-stylesheet / link-claim mutator with DoS size/count caps.
/// Returns `true` when layout caches should be invalidated.
pub fn ext_sheet_put_raw(
    ext_sheets: &RefCell<crate::dom_core::VersionedExtSheets>,
    sheet_link_claims: &RefCell<HashMap<NodeId, String>>,
    key: &str,
    value: &str,
) -> bool {
    const MAX_EXT_SHEETS: usize = 2048;
    const MAX_EXT_SHEET_BYTES: usize = 8 * 1024 * 1024;
    const MAX_EXT_SHEETS_TOTAL_BYTES: usize = 64 * 1024 * 1024;
    if let Some(rest) = key.strip_prefix("\u{0}link_unclaim:") {
        if let Ok(raw) = rest.parse::<u32>() {
            sheet_link_claims.borrow_mut().remove(&NodeId::new(raw));
        }
        return false;
    }
    if value.is_empty()
        && (key == "\u{0}adopted"
            || key.starts_with("\u{0}adopted_shadow:")
            || key.starts_with("\u{0}adopted_iframe:")
            || key.starts_with("\u{0}iframe_base:")
            || key.starts_with("\u{0}style:")
            || key.starts_with("\u{0}style_imp:")
            || key.starts_with("\u{0}link:")
            || key.starts_with("\u{0}link_en:"))
    {
        return ext_sheets.borrow_mut().remove(key).is_some();
    } else if value.len() <= MAX_EXT_SHEET_BYTES {
        let mut map = ext_sheets.borrow_mut();
        let existing_len = map.get(key).map_or(0, String::len);
        let total_bytes = map.total_bytes();
        let new_total = total_bytes.saturating_sub(existing_len) + value.len();
        let within_count = existing_len > 0 || map.contains_key(key) || map.len() < MAX_EXT_SHEETS;
        if within_count && new_total <= MAX_EXT_SHEETS_TOTAL_BYTES {
            map.insert(key.to_string(), value.to_string());
        }
    }
    true
}

// ---------------------------------------------------------------------------
// Direct realm-state accessors (zero LayoutStyleHost vtable dispatch)
// ---------------------------------------------------------------------------

#[inline]
fn with_realm<R>(
    scope: &v8::PinScope<'_, '_>,
    f: impl FnOnce(&crate::realm_state::WebidlRealmState) -> R,
) -> Option<R> {
    let mut f_opt = Some(f);
    if let Some(res) =
        crate::realm_state::with_active_realm_ref(scope, |st| (f_opt.take().unwrap())(st))
    {
        return Some(res);
    }
    let st = crate::realm_state::realm_from_scope(scope)?;
    Some((f_opt.take().unwrap())(&st))
}

pub(crate) fn document_url(scope: &v8::PinScope<'_, '_>) -> Option<String> {
    with_realm(scope, |st| st.document.borrow().url())
}

pub(crate) fn document_referrer(scope: &v8::PinScope<'_, '_>) -> String {
    with_realm(scope, |st| st.document.borrow().referrer()).unwrap_or_default()
}

pub(crate) fn document_encoding(scope: &v8::PinScope<'_, '_>) -> Option<String> {
    with_realm(scope, |st| st.document.borrow().encoding())
}

pub(crate) fn document_content_type(scope: &v8::PinScope<'_, '_>) -> String {
    with_realm(scope, |st| st.document.borrow().content_type()).unwrap_or_default()
}

pub(crate) fn set_document_title(scope: &v8::PinScope<'_, '_>, title: &str) {
    let _ = with_realm(scope, |st| st.document.borrow().set_title(title));
}

pub(crate) fn history_pos_total(scope: &v8::PinScope<'_, '_>) -> (usize, usize) {
    with_realm(scope, |st| {
        let doc = st.document.borrow();
        (
            doc.history_pos().max(0) as usize,
            doc.history_total().max(0) as usize,
        )
    })
    .unwrap_or((0, 1))
}

pub(crate) fn history_urls(scope: &v8::PinScope<'_, '_>) -> Vec<String> {
    with_realm(scope, |st| st.document.borrow().history_urls()).unwrap_or_default()
}

pub(crate) fn nav_activation(scope: &v8::PinScope<'_, '_>) -> Option<NavActivation> {
    with_realm(scope, |st| st.document.borrow().nav_activation()).flatten()
}

pub(crate) fn current_script_nid(scope: &v8::PinScope<'_, '_>) -> i32 {
    with_realm(scope, |st| *st.current_script.borrow().borrow() as i32).unwrap_or(0)
}

pub(crate) fn ext_sheets(scope: &v8::PinScope<'_, '_>) -> Option<Vec<(String, String)>> {
    with_realm(scope, |st| {
        st.dom_core
            .borrow()
            .ext_sheets
            .borrow()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    })
}

pub(crate) fn has_ext_sheet(scope: &v8::PinScope<'_, '_>, key: &str) -> bool {
    with_realm(scope, |st| {
        st.dom_core.borrow().ext_sheets.borrow().contains_key(key)
    })
    .unwrap_or(false)
}

/// True when `key` in `ext_sheets` can only affect an orphan fabricated
/// `<iframe>` document (never the main document's cascade or layout).
pub fn is_iframe_only_ext_sheet_key(dom: Option<&diting_dom::DomTree>, key: &str) -> bool {
    if key.starts_with("\u{0}iframe_base:") || key.starts_with("\u{0}adopted_iframe:") {
        return true;
    }
    let rest = key
        .strip_prefix("\u{0}style:")
        .or_else(|| key.strip_prefix("\u{0}link:"))
        .or_else(|| key.strip_prefix("\u{0}link_en:"));
    if let Some(raw) = rest
        && let Ok(nid) = raw.parse::<u32>()
        && let Some(dom) = dom
    {
        return !dom.is_connected(NodeId::new(nid));
    }
    false
}

pub(crate) fn ext_sheet_put(scope: &v8::PinScope<'_, '_>, key: &str, value: &str) {
    let (should_invalidate, iframe_only) = with_realm(scope, |st| {
        let core = st.dom_core.borrow();
        core.bump_mutation_epoch();
        let changed = ext_sheet_put_raw(&core.ext_sheets, &core.sheet_link_claims, key, value);
        let dom_guard = st.dom_tree.borrow();
        let iframe_only = is_iframe_only_ext_sheet_key(dom_guard.as_ref(), key);
        (changed, iframe_only)
    })
    .unwrap_or((false, false));
    if should_invalidate {
        let _ = crate::layout_host::with_layout_host_ref(scope, |h| {
            h.invalidate_layout(!iframe_only);
        });
    }
}

pub fn stylesheet_epoch(scope: &v8::PinScope<'_, '_>) -> Option<u64> {
    with_realm(scope, |st| {
        let dom_guard = st.dom_tree.borrow();
        let Some(dom) = dom_guard.as_ref() else {
            return 0;
        };
        let tree_slot = (dom.tree_id().wrapping_sub(1) % 0x001f_ffff) + 1;
        let ext_len = (st.dom_core.borrow().ext_sheets.borrow().len() as u64) & 0x0fff;
        let dom_ep = dom.stylesheet_epoch() & 0x000f_ffff;
        (tree_slot << 32) | (ext_len << 20) | dom_ep
    })
}

pub(crate) fn has_css_anim_or_transition(scope: &v8::PinScope<'_, '_>) -> bool {
    with_realm(scope, |st| {
        let dom_guard = st.dom_tree.borrow();
        let Some(dom) = dom_guard.as_ref() else {
            return true;
        };
        dom.stylesheet_elem_count() > 0
            || dom.has_inline_style()
            || dom.has_shadow_roots()
            || !st.dom_core.borrow().ext_sheets.borrow().is_empty()
            || st.has_css_transitions.borrow().get()
            || st.active_css_anims.get() > 0
    })
    .unwrap_or(true)
}

pub(crate) fn set_active_css_anims(scope: &v8::PinScope<'_, '_>, count: u32) {
    let _ = with_realm(scope, |st| st.active_css_anims.set(count));
}

pub(crate) fn set_has_css_transitions(scope: &v8::PinScope<'_, '_>, active: bool) {
    let _ = with_realm(scope, |st| st.has_css_transitions.borrow().set(active));
}

pub fn active_css_anim_count(scope: &v8::PinScope<'_, '_>) -> u32 {
    with_realm(scope, |st| st.active_css_anim_count()).unwrap_or(0)
}

pub fn has_active_css_animations(scope: &v8::PinScope<'_, '_>) -> bool {
    with_realm(scope, |st| st.has_active_css_animations()).unwrap_or(false)
}

pub(crate) fn raf_frame_ms(scope: &v8::PinScope<'_, '_>) -> Option<i32> {
    with_realm(scope, |st| st.raf_frame_ms())
}

pub(crate) fn resource_timings(scope: &v8::PinScope<'_, '_>) -> Option<Vec<ResourceTimingRecord>> {
    with_realm(scope, |st| st.resource_timings.borrow().borrow().clone())
}

pub(crate) fn clear_resource_timings(scope: &v8::PinScope<'_, '_>) {
    let _ = with_realm(scope, |st| {
        st.resource_timings.borrow().borrow_mut().clear()
    });
}

pub(crate) fn take_pending_async_rt(scope: &v8::PinScope<'_, '_>) -> Vec<ResourceTimingRecord> {
    with_realm(scope, |st| {
        st.pending_async_rt
            .borrow()
            .lock()
            .map(|mut q| std::mem::take(&mut *q))
            .unwrap_or_default()
    })
    .unwrap_or_default()
}

pub(crate) fn push_script_ctx(scope: &v8::PinScope<'_, '_>, base_url: &str, nonce: &str) {
    let _ = with_realm(scope, |st| {
        st.script_ctx.borrow().borrow_mut().push(base_url, nonce)
    });
}

pub(crate) fn pop_script_ctx(scope: &v8::PinScope<'_, '_>) {
    let _ = with_realm(scope, |st| st.script_ctx.borrow().borrow_mut().pop());
}

pub(crate) fn register_script_ctx(
    scope: &v8::PinScope<'_, '_>,
    url: &str,
    base_url: &str,
    nonce: &str,
) {
    let _ = with_realm(scope, |st| {
        st.script_ctx
            .borrow()
            .borrow_mut()
            .register(url, base_url, nonce)
    });
}

pub(crate) fn sync_script_doc_base(scope: &v8::PinScope<'_, '_>, base_url: &str) {
    let _ = with_realm(scope, |st| {
        st.script_ctx.borrow().borrow_mut().set_doc_base(base_url)
    });
}

pub(crate) fn mark_script_render_blocking(scope: &v8::PinScope<'_, '_>, url: &str) {
    let _ = with_realm(scope, |st| {
        st.script_ctx
            .borrow()
            .borrow_mut()
            .mark_render_blocking_url(url)
    });
}

pub fn register_script_source(scope: &v8::PinScope<'_, '_>, script_id: i32, source: &str) {
    let _ = with_realm(scope, |st| {
        st.script_ctx
            .borrow()
            .borrow_mut()
            .register_script_source(script_id, source)
    });
}

pub(crate) fn prune_script_ctx_for_iframe(
    scope: &v8::PinScope<'_, '_>,
    script_ids: &[i32],
    old_url: Option<&str>,
) {
    let main_url = document_url(scope);
    let _ = with_realm(scope, |st| {
        st.script_ctx.borrow().borrow_mut().prune_iframe_scripts(
            script_ids,
            old_url,
            main_url.as_deref(),
        );
    });
}

pub(crate) fn lookup_script_source_line(
    scope: &v8::PinScope<'_, '_>,
    script_id: i32,
    line_1based: u32,
) -> Option<String> {
    with_realm(scope, |st| {
        st.script_ctx
            .borrow()
            .borrow()
            .lookup_script_source_line(script_id, line_1based)
    })
    .flatten()
}

pub fn register_script_id_options(
    scope: &v8::PinScope<'_, '_>,
    script_id: i32,
    opts: diting_runtime::modules::ScriptHostOptions,
) {
    let _ = with_realm(scope, |st| {
        st.script_ctx
            .borrow()
            .borrow_mut()
            .register_script_id_opts(script_id, opts)
    });
}

pub fn register_referrer_options(
    scope: &v8::PinScope<'_, '_>,
    referrer: &str,
    opts: diting_runtime::modules::ScriptHostOptions,
) {
    let _ = with_realm(scope, |st| {
        st.script_ctx
            .borrow()
            .borrow_mut()
            .register_referrer_opts(referrer, opts)
    });
}

/// Capture the active script's [`diting_runtime::modules::ScriptHostOptions`]
/// by inspecting the live V8 JS call stack (first matching `script_id` or
/// `script_name`), falling back to `ScriptCtxRegistry::stack`.
///
/// Returns `None` if the top-most script frame is `<inline-handler>` so inline
/// event handlers never inherit a triggering script's base URL or CSP nonce.
pub fn capture_active_script_options(
    scope: &mut v8::PinScope<'_, '_>,
) -> Option<diting_runtime::modules::ScriptHostOptions> {
    let mut ids = Vec::new();
    let mut names = Vec::new();
    if let Some(trace) = v8::StackTrace::current_stack_trace(scope, 16) {
        let count = trace.get_frame_count();
        for i in 0..count {
            if let Some(frame) = trace.get_frame(scope, i) {
                if let Some(name) = frame.get_script_name(scope) {
                    let ns = name.to_rust_string_lossy(scope);
                    if ns == "<inline-handler>" {
                        return None;
                    }
                    if !ns.is_empty() && !ns.starts_with('<') && ns != "undefined" {
                        names.push(ns);
                    }
                }
                let sid = frame.get_script_id() as i32;
                if sid > 0 {
                    ids.push(sid);
                }
            }
        }
    }
    with_realm(scope, |st| {
        let reg = st.script_ctx.borrow();
        let reg = reg.borrow();
        if let Some(opts) = reg.options_for_script_ids(&ids) {
            return Some(opts);
        }
        for name in &names {
            if let Some(opts) = reg.options_for_referrer(name) {
                return Some(opts);
            }
        }
        if let Some(top) = reg.stack.last() {
            return Some(diting_runtime::modules::ScriptHostOptions {
                base_url: top.base_url.clone(),
                nonce: top.nonce.clone().unwrap_or_default(),
                credentials: "same-origin".to_string(),
                referrer_policy: String::new(),
                opaque_base: false,
            });
        }
        if let Some(name) = names.first() {
            return Some(diting_runtime::modules::ScriptHostOptions {
                base_url: name.clone(),
                nonce: String::new(),
                credentials: "same-origin".to_string(),
                referrer_policy: String::new(),
                opaque_base: false,
            });
        }
        None
    })
    .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_ctx_caps_sources_and_prunes_disposed_iframe_scripts() {
        let mut reg = ScriptCtxRegistry::default();
        let main = "https://speedometer.test/index.html";
        let suite = "https://speedometer.test/resources/todomvc/react/index.html";
        let suite_js = "https://speedometer.test/resources/todomvc/react/app.js";
        let main_js = "https://speedometer.test/resources/main.mjs";

        reg.register(main_js, main, "n-main");
        reg.register(suite_js, suite, "n-suite");
        reg.register_script_id_opts(
            10,
            diting_runtime::modules::ScriptHostOptions {
                base_url: main.to_string(),
                ..Default::default()
            },
        );
        reg.register_script_id_opts(
            20,
            diting_runtime::modules::ScriptHostOptions {
                base_url: suite.to_string(),
                ..Default::default()
            },
        );
        reg.register_script_source(10, "const mainRunner = 1;");
        reg.register_script_source(20, "const suiteBundle = 2;");

        // Register > 2 MiB of sources to verify FIFO byte cap.
        let big = "x".repeat(40_000);
        for sid in 100..180 {
            reg.register_script_source(sid, &big);
        }
        assert!(
            reg.script_source_bytes <= MAX_SCRIPT_SOURCES_TOTAL_BYTES,
            "script_source_bytes={} exceeded cap",
            reg.script_source_bytes
        );

        reg.prune_iframe_scripts(&[20], Some(suite), Some(main));
        assert!(reg.options_for_script_ids(&[20]).is_none());
        assert!(reg.lookup_script_source_line(20, 1).is_none());
        assert!(reg.options_for_referrer(suite_js).is_none());
        assert!(reg.options_for_script_ids(&[10]).is_some());
        assert!(reg.options_for_referrer(main_js).is_some());
        assert!(
            reg.script_source_bytes <= IFRAME_TEARDOWN_SCRIPT_SOURCES_BYTES,
            "teardown trim left {} bytes",
            reg.script_source_bytes
        );
    }
}
