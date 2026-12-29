//! Process-wide bounded LRU V8 script compilation code cache
//! (`v8::script_compiler::CachedData`).
//!
//! Caches V8 serialized bytecode for classic scripts and ES modules whose UTF-8
//! source is at least [`MIN_SCRIPT_BYTES`] (2 KiB), keyed by a 128-bit
//! MurmurHash3-x64 digest + exact byte length + module flag + V8 version tag.
//! Bounded by both [`MAX_ENTRIES`] and [`MAX_TOTAL_BYTES`] with strict LRU
//! eviction, and safe against stale/corrupted cached bytes (V8 marks
//! `CachedData::rejected()` and transparently recompiles from source, after
//! which the stale entry is evicted and replaced).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

/// Minimum UTF-8 source length (in bytes) eligible for code caching.
/// Tiny inline expressions and probes bypass the cache completely.
pub(crate) const MIN_SCRIPT_BYTES: usize = 2048;

/// Maximum size of a single cached bytecode blob (4 MiB).
const MAX_ENTRY_BYTES: usize = 4 * 1024 * 1024;

/// Maximum total cached bytecode across all entries (64 MiB).
const MAX_TOTAL_BYTES: usize = 64 * 1024 * 1024;

/// Maximum number of distinct scripts/modules retained in the cache.
const MAX_ENTRIES: usize = 384;

/// Lightweight snapshot of process-wide code cache telemetry.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CodeCacheStats {
    pub hits: u64,
    pub misses: u64,
    pub rejections: u64,
    pub evictions: u64,
    pub entries: usize,
    pub bytes: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct CacheKey {
    source_len: usize,
    hash_a: u64,
    hash_b: u64,
    is_module: bool,
    version_tag: u32,
}

impl CacheKey {
    fn new(source: &str, is_module: bool) -> Self {
        let (hash_a, hash_b) = murmur3_x64_128(source.as_bytes(), 0x517c_c1b7_2722_0a95);
        Self {
            source_len: source.len(),
            hash_a,
            hash_b,
            is_module,
            version_tag: v8::script_compiler::cached_data_version_tag(),
        }
    }
}

struct CacheEntry {
    data: Arc<[u8]>,
    last_used: u64,
}

struct CodeCache {
    entries: HashMap<CacheKey, CacheEntry>,
    total_bytes: usize,
    max_total_bytes: usize,
    max_entries: usize,
    clock: u64,
    hits: u64,
    misses: u64,
    rejections: u64,
    evictions: u64,
}

impl CodeCache {
    fn new() -> Self {
        Self::with_limits(MAX_ENTRIES, MAX_TOTAL_BYTES)
    }

    fn with_limits(max_entries: usize, max_total_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            total_bytes: 0,
            max_total_bytes,
            max_entries,
            clock: 0,
            hits: 0,
            misses: 0,
            rejections: 0,
            evictions: 0,
        }
    }

    fn stats(&self) -> CodeCacheStats {
        CodeCacheStats {
            hits: self.hits,
            misses: self.misses,
            rejections: self.rejections,
            evictions: self.evictions,
            entries: self.entries.len(),
            bytes: self.total_bytes,
        }
    }

    fn get(&mut self, key: &CacheKey) -> Option<Arc<[u8]>> {
        if let Some(entry) = self.entries.get_mut(key) {
            self.clock = self.clock.wrapping_add(1);
            entry.last_used = self.clock;
            self.hits += 1;
            Some(Arc::clone(&entry.data))
        } else {
            self.misses += 1;
            None
        }
    }

    fn evict(&mut self, key: &CacheKey) {
        if let Some(old) = self.entries.remove(key) {
            self.total_bytes = self.total_bytes.saturating_sub(old.data.len());
        }
    }

    fn insert(&mut self, key: CacheKey, bytes: Vec<u8>) {
        let len = bytes.len();
        if len == 0 || len > MAX_ENTRY_BYTES || len > self.max_total_bytes || self.max_entries == 0
        {
            return;
        }
        self.evict(&key);
        while self.entries.len() >= self.max_entries
            || self.total_bytes.saturating_add(len) > self.max_total_bytes
        {
            let Some(lru_key) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(k, _)| *k)
            else {
                break;
            };
            if let Some(removed) = self.entries.remove(&lru_key) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.data.len());
                self.evictions += 1;
            }
        }
        self.clock = self.clock.wrapping_add(1);
        self.total_bytes += len;
        self.entries.insert(
            key,
            CacheEntry {
                data: Arc::from(bytes),
                last_used: self.clock,
            },
        );
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.entries.shrink_to_fit();
        self.total_bytes = 0;
    }

    fn record_rejection(&mut self, key: &CacheKey, fresh: Option<Vec<u8>>) {
        self.rejections += 1;
        self.evict(key);
        if let Some(bytes) = fresh {
            self.insert(*key, bytes);
        }
    }
}

fn global_cache() -> &'static Mutex<CodeCache> {
    static CACHE: OnceLock<Mutex<CodeCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(CodeCache::new()))
}

/// Return a snapshot of the process-wide V8 script code cache statistics.
pub fn stats() -> CodeCacheStats {
    let guard = global_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.stats()
}

/// Drop all cached V8 script/module bytecode blobs from the process-wide code
/// cache (called when active sessions reach zero so idle daemons release RAM).
pub fn clear() {
    let mut guard = global_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.clear();
}

/// Standard 128-bit MurmurHash3 (x64_128) in pure safe Rust.
/// Single pass over 16-byte blocks (~8 GiB/s) with full 128-bit avalanche.
fn murmur3_x64_128(data: &[u8], seed: u64) -> (u64, u64) {
    const C1: u64 = 0x87c3_7b91_1142_53d5;
    const C2: u64 = 0x4cf5_ad43_2745_937f;

    #[inline]
    fn fmix64(mut k: u64) -> u64 {
        k ^= k >> 33;
        k = k.wrapping_mul(0xff51_afd7_ed55_8ccd);
        k ^= k >> 33;
        k = k.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
        k ^ (k >> 33)
    }

    let mut h1 = seed;
    let mut h2 = seed;

    let (chunks, tail) = data.as_chunks::<16>();
    for chunk in chunks {
        let mut k1 = u64::from_le_bytes(chunk[0..8].try_into().unwrap());
        let mut k2 = u64::from_le_bytes(chunk[8..16].try_into().unwrap());

        k1 = k1.wrapping_mul(C1).rotate_left(31).wrapping_mul(C2);
        h1 ^= k1;
        h1 = h1
            .rotate_left(27)
            .wrapping_add(h2)
            .wrapping_mul(5)
            .wrapping_add(0x52dc_e729);

        k2 = k2.wrapping_mul(C2).rotate_left(33).wrapping_mul(C1);
        h2 ^= k2;
        h2 = h2
            .rotate_left(31)
            .wrapping_add(h1)
            .wrapping_mul(5)
            .wrapping_add(0x3849_5ab5);
    }

    let mut k1 = 0u64;
    let mut k2 = 0u64;
    for (i, &b) in tail.iter().enumerate() {
        if i < 8 {
            k1 |= u64::from(b) << (i * 8);
        } else {
            k2 |= u64::from(b) << ((i - 8) * 8);
        }
    }
    if tail.len() > 8 {
        k2 = k2.wrapping_mul(C2).rotate_left(33).wrapping_mul(C1);
        h2 ^= k2;
    }
    if !tail.is_empty() {
        k1 = k1.wrapping_mul(C1).rotate_left(31).wrapping_mul(C2);
        h1 ^= k1;
    }

    let len = data.len() as u64;
    h1 ^= len;
    h2 ^= len;
    h1 = h1.wrapping_add(h2);
    h2 = h2.wrapping_add(h1);
    h1 = fmix64(h1);
    h2 = fmix64(h2);
    h1 = h1.wrapping_add(h2);
    h2 = h2.wrapping_add(h1);
    (h1, h2)
}

fn compile_classic_with_cache<'s>(
    cache: &Mutex<CodeCache>,
    scope: &mut v8::PinScope<'s, '_>,
    source_str: &str,
    code_v8: v8::Local<'s, v8::String>,
    origin: Option<&v8::ScriptOrigin>,
) -> Option<v8::Local<'s, v8::Script>> {
    if source_str.len() < MIN_SCRIPT_BYTES {
        return v8::Script::compile(scope, code_v8, origin);
    }

    let key = CacheKey::new(source_str, false);
    let cached_bytes = {
        let mut guard = cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.get(&key)
    };

    if let Some(bytes) = cached_bytes
        && bytes.len() <= i32::MAX as usize
    {
        // SAFETY INVARIANT: `CachedData::new(&bytes)` holds a non-owning raw
        // pointer into `bytes` (`BufferNotOwned`), and `Source` erases `'a`
        // in rusty_v8. Keeping `source` strictly inside this inner block
        // guarantees `source` (and its `CachedData`) drops before `bytes`.
        let (compiled, rejected) = {
            let cd = v8::script_compiler::CachedData::new(&bytes);
            let mut source = v8::script_compiler::Source::new_with_cached_data(code_v8, origin, cd);
            let compiled = v8::script_compiler::compile(
                scope,
                &mut source,
                v8::script_compiler::CompileOptions::ConsumeCodeCache,
                v8::script_compiler::NoCacheReason::NoReason,
            );
            let rejected = source.get_cached_data().is_some_and(|d| d.rejected());
            (compiled, rejected)
        };
        drop(bytes);

        if rejected {
            let fresh = compiled
                .as_ref()
                .and_then(|s| s.get_unbound_script(scope).create_code_cache())
                .map(|cd| cd.to_vec());
            let mut guard = cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.record_rejection(&key, fresh);
        }
        return compiled;
    }

    let mut source = v8::script_compiler::Source::new(code_v8, origin);
    let compiled = v8::script_compiler::compile(
        scope,
        &mut source,
        v8::script_compiler::CompileOptions::NoCompileOptions,
        v8::script_compiler::NoCacheReason::NoReason,
    )?;
    if let Some(cd) = compiled.get_unbound_script(scope).create_code_cache() {
        let vec = cd.to_vec();
        let mut guard = cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(key, vec);
    }
    Some(compiled)
}

fn compile_module_with_cache<'s>(
    cache: &Mutex<CodeCache>,
    scope: &mut v8::PinScope<'s, '_>,
    source_str: &str,
    code_v8: v8::Local<'s, v8::String>,
    origin: &v8::ScriptOrigin,
) -> Option<v8::Local<'s, v8::Module>> {
    if source_str.len() < MIN_SCRIPT_BYTES {
        let mut source = v8::script_compiler::Source::new(code_v8, Some(origin));
        return v8::script_compiler::compile_module(scope, &mut source);
    }

    let key = CacheKey::new(source_str, true);
    let cached_bytes = {
        let mut guard = cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.get(&key)
    };

    if let Some(bytes) = cached_bytes
        && bytes.len() <= i32::MAX as usize
    {
        // SAFETY INVARIANT: `source` (owning the non-owning `CachedData`)
        // drops at the end of this block strictly before `bytes` drops.
        let (compiled, rejected) = {
            let cd = v8::script_compiler::CachedData::new(&bytes);
            let mut source =
                v8::script_compiler::Source::new_with_cached_data(code_v8, Some(origin), cd);
            let compiled = v8::script_compiler::compile_module2(
                scope,
                &mut source,
                v8::script_compiler::CompileOptions::ConsumeCodeCache,
                v8::script_compiler::NoCacheReason::NoReason,
            );
            let rejected = source.get_cached_data().is_some_and(|d| d.rejected());
            (compiled, rejected)
        };
        drop(bytes);

        if rejected {
            let fresh = compiled
                .as_ref()
                .filter(|m| m.is_source_text_module())
                .and_then(|m| m.get_unbound_module_script(scope).create_code_cache())
                .map(|cd| cd.to_vec());
            let mut guard = cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.record_rejection(&key, fresh);
        }
        return compiled;
    }

    let mut source = v8::script_compiler::Source::new(code_v8, Some(origin));
    let compiled = v8::script_compiler::compile_module2(
        scope,
        &mut source,
        v8::script_compiler::CompileOptions::NoCompileOptions,
        v8::script_compiler::NoCacheReason::NoReason,
    )?;
    if compiled.is_source_text_module()
        && let Some(cd) = compiled
            .get_unbound_module_script(scope)
            .create_code_cache()
    {
        let vec = cd.to_vec();
        let mut guard = cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(key, vec);
    }
    Some(compiled)
}

/// Opaque cache key token returned by [`compile_classic_cached_deferred_store`]
/// on a cache miss (or rejected cache entry) so the caller can serialize and
/// store bytecode via [`store_classic_code_cache_after_run`] AFTER executing
/// `script.run(scope)`. Serializing post-run captures inner functions that were
/// lazily compiled during script initialization, cutting `Runtime_CompileLazy`
/// on subsequent loads while serializing only once per unique script.
#[derive(Clone, Copy, Debug)]
pub struct PendingClassicCacheStore {
    key: CacheKey,
}

fn compile_classic_deferred_with_cache<'s>(
    cache: &Mutex<CodeCache>,
    scope: &mut v8::PinScope<'s, '_>,
    source_str: &str,
    code_v8: v8::Local<'s, v8::String>,
    origin: Option<&v8::ScriptOrigin>,
) -> Option<(v8::Local<'s, v8::Script>, Option<PendingClassicCacheStore>)> {
    if source_str.len() < MIN_SCRIPT_BYTES {
        return v8::Script::compile(scope, code_v8, origin).map(|s| (s, None));
    }

    let key = CacheKey::new(source_str, false);
    let cached_bytes = {
        let mut guard = cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.get(&key)
    };

    if let Some(bytes) = cached_bytes
        && bytes.len() <= i32::MAX as usize
    {
        // SAFETY INVARIANT: `source` (owning the non-owning `CachedData`)
        // drops at the end of this block strictly before `bytes` drops.
        let (compiled, rejected) = {
            let cd = v8::script_compiler::CachedData::new(&bytes);
            let mut source = v8::script_compiler::Source::new_with_cached_data(code_v8, origin, cd);
            let compiled = v8::script_compiler::compile(
                scope,
                &mut source,
                v8::script_compiler::CompileOptions::ConsumeCodeCache,
                v8::script_compiler::NoCacheReason::NoReason,
            );
            let rejected = source.get_cached_data().is_some_and(|d| d.rejected());
            (compiled, rejected)
        };
        drop(bytes);

        if rejected {
            let mut guard = cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.record_rejection(&key, None);
            return compiled.map(|s| (s, Some(PendingClassicCacheStore { key })));
        }
        return compiled.map(|s| (s, None));
    }

    let mut source = v8::script_compiler::Source::new(code_v8, origin);
    let compiled = v8::script_compiler::compile(
        scope,
        &mut source,
        v8::script_compiler::CompileOptions::NoCompileOptions,
        v8::script_compiler::NoCacheReason::NoReason,
    )?;
    Some((compiled, Some(PendingClassicCacheStore { key })))
}

fn store_classic_after_run_with_cache(
    cache: &Mutex<CodeCache>,
    scope: &mut v8::PinScope<'_, '_>,
    script: v8::Local<'_, v8::Script>,
    pending: PendingClassicCacheStore,
) {
    if let Some(cd) = script.get_unbound_script(scope).create_code_cache() {
        let vec = cd.to_vec();
        let mut guard = cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(pending.key, vec);
    }
}

/// Compile a classic script using the process-wide V8 bytecode cache.
///
/// Scripts shorter than [`MIN_SCRIPT_BYTES`] bypass the cache with zero
/// overhead. Syntax errors or termination leave the caller's `tc_scope`
/// untouched and return `None` without polluting the cache.
pub fn compile_classic_cached<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    source_str: &str,
    code_v8: v8::Local<'s, v8::String>,
    origin: Option<&v8::ScriptOrigin>,
) -> Option<v8::Local<'s, v8::Script>> {
    compile_classic_with_cache(global_cache(), scope, source_str, code_v8, origin)
}

/// Compile a classic script consuming cached bytecode on hit, or deferring
/// bytecode serialization until after `script.run(scope)` on miss/rejection.
/// Call [`store_classic_code_cache_after_run`] if `script.run` completes
/// without throwing or terminating.
pub fn compile_classic_cached_deferred_store<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    source_str: &str,
    code_v8: v8::Local<'s, v8::String>,
    origin: Option<&v8::ScriptOrigin>,
) -> Option<(v8::Local<'s, v8::Script>, Option<PendingClassicCacheStore>)> {
    compile_classic_deferred_with_cache(global_cache(), scope, source_str, code_v8, origin)
}

/// Serialize and store post-execution V8 bytecode for a script previously
/// compiled via [`compile_classic_cached_deferred_store`].
pub fn store_classic_code_cache_after_run(
    scope: &mut v8::PinScope<'_, '_>,
    script: v8::Local<'_, v8::Script>,
    pending: PendingClassicCacheStore,
) {
    store_classic_after_run_with_cache(global_cache(), scope, script, pending);
}

/// Convenience wrapper for callers that only hold a `v8::Local<v8::String>`:
/// avoids allocating a Rust `String` completely when `utf8_length < MIN_SCRIPT_BYTES`.
pub fn compile_classic_v8_str_cached<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    code_v8: v8::Local<'s, v8::String>,
    origin: Option<&v8::ScriptOrigin>,
) -> Option<v8::Local<'s, v8::Script>> {
    if code_v8.utf8_length(scope) < MIN_SCRIPT_BYTES {
        return v8::Script::compile(scope, code_v8, origin);
    }
    let source_str = code_v8.to_rust_string_lossy(scope);
    compile_classic_cached(scope, &source_str, code_v8, origin)
}

/// Compile an ES module using the process-wide V8 bytecode cache.
pub fn compile_module_cached<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    source_str: &str,
    code_v8: v8::Local<'s, v8::String>,
    origin: &v8::ScriptOrigin,
) -> Option<v8::Local<'s, v8::Module>> {
    compile_module_with_cache(global_cache(), scope, source_str, code_v8, origin)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vm::Vm;

    fn make_large_classic_script(tag: &str, expected: i32) -> String {
        let mut s = format!("(function() {{ const tag = {tag:?}; let acc = 0;\n");
        let mut i = 0;
        while s.len() < MIN_SCRIPT_BYTES + 1024 {
            s.push_str(&format!(
                "function helper_{i}(x) {{ return (x ^ {i}) + ({i} % 7); }}\n"
            ));
            i += 1;
        }
        s.push_str(&format!(
            "acc = helper_0(10) + helper_1(20) - helper_0(10) - helper_1(20) + {expected};\n\
             return tag + ':' + acc; }})()"
        ));
        assert!(s.len() >= MIN_SCRIPT_BYTES);
        s
    }

    fn make_large_module_script(tag: &str, expected: i32) -> String {
        let mut s = format!("const tag = {tag:?};\n");
        let mut i = 0;
        while s.len() < MIN_SCRIPT_BYTES + 1024 {
            s.push_str(&format!(
                "function mod_helper_{i}(x) {{ return (x + {i}) * 3; }}\n"
            ));
            i += 1;
        }
        s.push_str(&format!(
            "export const value = tag + ':' + (mod_helper_0(1) - mod_helper_0(1) + {expected});\n"
        ));
        assert!(s.len() >= MIN_SCRIPT_BYTES);
        s
    }

    fn mk_origin<'s>(
        scope: &mut v8::PinScope<'s, '_>,
        name: &str,
        is_module: bool,
    ) -> v8::ScriptOrigin<'s> {
        let ns = v8::String::new(scope, name).unwrap();
        v8::ScriptOrigin::new(
            scope,
            ns.into(),
            0,
            0,
            false,
            -1,
            None,
            false,
            false,
            is_module,
            None,
        )
    }

    #[test]
    fn classic_first_compile_misses_and_second_compile_hits_in_new_vm() {
        let cache = Mutex::new(CodeCache::new());
        let src = make_large_classic_script("classic-cross-vm", 42);

        // 1st compile in VM #1 -> cache miss & populate.
        let mut vm1 = Vm::new();
        let res1 = vm1.with_scope(|scope| {
            let code = v8::String::new(scope, &src).unwrap();
            let origin = mk_origin(scope, "https://a.example/bundle.js", false);
            let script =
                compile_classic_with_cache(&cache, scope, &src, code, Some(&origin)).unwrap();
            script.run(scope).unwrap().to_rust_string_lossy(scope)
        });
        assert_eq!(res1, "classic-cross-vm:42");
        let st1 = cache.lock().unwrap().stats();
        assert_eq!(st1.misses, 1);
        assert_eq!(st1.hits, 0);
        assert_eq!(st1.rejections, 0);
        assert_eq!(st1.entries, 1);
        assert!(st1.bytes > 0);

        // 2nd compile in brand-new VM #2 with a different URL origin -> cache hit, zero rejection!
        let mut vm2 = Vm::new();
        let res2 = vm2.with_scope(|scope| {
            let code = v8::String::new(scope, &src).unwrap();
            let origin = mk_origin(scope, "https://b.example/bundle.js", false);
            let script =
                compile_classic_with_cache(&cache, scope, &src, code, Some(&origin)).unwrap();
            script.run(scope).unwrap().to_rust_string_lossy(scope)
        });
        assert_eq!(res2, "classic-cross-vm:42");
        let st2 = cache.lock().unwrap().stats();
        assert_eq!(st2.misses, 1);
        assert_eq!(st2.hits, 1);
        assert_eq!(st2.rejections, 0);
        assert_eq!(st2.entries, 1);
    }

    #[test]
    fn module_compile_populates_and_hits_in_new_vm() {
        let cache = Mutex::new(CodeCache::new());
        let src = make_large_module_script("esm-cross-vm", 99);

        fn noop_resolve<'s>(
            _context: v8::Local<'s, v8::Context>,
            _specifier: v8::Local<'s, v8::String>,
            _import_attributes: v8::Local<'s, v8::FixedArray>,
            _referrer: v8::Local<'s, v8::Module>,
        ) -> Option<v8::Local<'s, v8::Module>> {
            None
        }

        // 1st compile in VM #1 -> miss & populate.
        let mut vm1 = Vm::new();
        let out1 = vm1.with_scope(|scope| {
            let code = v8::String::new(scope, &src).unwrap();
            let origin = mk_origin(scope, "https://a.example/mod.mjs", true);
            let m = compile_module_with_cache(&cache, scope, &src, code, &origin).unwrap();
            assert_eq!(m.instantiate_module(scope, noop_resolve), Some(true));
            let _ = m.evaluate(scope).unwrap();
            let ns = v8::Local::<v8::Object>::try_from(m.get_module_namespace()).unwrap();
            let k = v8::String::new(scope, "value").unwrap();
            ns.get(scope, k.into()).unwrap().to_rust_string_lossy(scope)
        });
        assert_eq!(out1, "esm-cross-vm:99");
        let st1 = cache.lock().unwrap().stats();
        assert_eq!(st1.misses, 1);
        assert_eq!(st1.hits, 0);
        assert_eq!(st1.rejections, 0);
        assert_eq!(st1.entries, 1);
        assert!(st1.bytes > 0);

        // 2nd compile in brand-new VM #2 -> hit without rejection!
        let mut vm2 = Vm::new();
        let out2 = vm2.with_scope(|scope| {
            let code = v8::String::new(scope, &src).unwrap();
            let origin = mk_origin(scope, "https://b.example/mod.mjs", true);
            let m = compile_module_with_cache(&cache, scope, &src, code, &origin).unwrap();
            assert_eq!(m.instantiate_module(scope, noop_resolve), Some(true));
            let _ = m.evaluate(scope).unwrap();
            let ns = v8::Local::<v8::Object>::try_from(m.get_module_namespace()).unwrap();
            let k = v8::String::new(scope, "value").unwrap();
            ns.get(scope, k.into()).unwrap().to_rust_string_lossy(scope)
        });
        assert_eq!(out2, "esm-cross-vm:99");
        let st2 = cache.lock().unwrap().stats();
        assert_eq!(st2.misses, 1);
        assert_eq!(st2.hits, 1);
        assert_eq!(st2.rejections, 0);
        assert_eq!(st2.entries, 1);
    }

    #[test]
    fn corrupted_cached_bytes_are_rejected_evicted_and_recompiled_cleanly() {
        let cache = Mutex::new(CodeCache::new());
        let src = make_large_classic_script("corrupt-recovery", 777);
        let mut vm = Vm::new();

        // Ensure V8 is initialized before calling `cached_data_version_tag()`.
        let key = CacheKey::new(&src, false);
        cache
            .lock()
            .unwrap()
            .insert(key, vec![0xDE, 0xAD, 0xBE, 0xEF, 0x11, 0x22, 0x33, 0x44]);

        // 1st run hits corrupted entry -> V8 rejects, compiles from source, replaces entry.
        let out1 = vm.with_scope(|scope| {
            let code = v8::String::new(scope, &src).unwrap();
            let script = compile_classic_with_cache(&cache, scope, &src, code, None).unwrap();
            script.run(scope).unwrap().to_rust_string_lossy(scope)
        });
        assert_eq!(out1, "corrupt-recovery:777");
        let st1 = cache.lock().unwrap().stats();
        assert_eq!(st1.hits, 1);
        assert_eq!(st1.rejections, 1);
        assert_eq!(st1.entries, 1);
        assert!(
            st1.bytes > 8,
            "corrupted 8-byte stub replaced with valid V8 bytecode"
        );

        // 2nd run hits the newly healed entry with ZERO additional rejections.
        let out2 = vm.with_scope(|scope| {
            let code = v8::String::new(scope, &src).unwrap();
            let script = compile_classic_with_cache(&cache, scope, &src, code, None).unwrap();
            script.run(scope).unwrap().to_rust_string_lossy(scope)
        });
        assert_eq!(out2, "corrupt-recovery:777");
        let st2 = cache.lock().unwrap().stats();
        assert_eq!(st2.hits, 2);
        assert_eq!(st2.rejections, 1);
    }

    #[test]
    fn small_scripts_bypass_cache() {
        let cache = Mutex::new(CodeCache::new());
        let mut vm = Vm::new();

        let tiny = "21 + 21";
        let below_threshold = format!("{}; 123", " ".repeat(MIN_SCRIPT_BYTES - 10));
        assert!(below_threshold.len() < MIN_SCRIPT_BYTES);

        let (r1, r2) = vm.with_scope(|scope| {
            let c1 = v8::String::new(scope, tiny).unwrap();
            let s1 = compile_classic_with_cache(&cache, scope, tiny, c1, None).unwrap();
            let v1 = s1.run(scope).unwrap().int32_value(scope).unwrap();

            let c2 = v8::String::new(scope, &below_threshold).unwrap();
            let s2 = compile_classic_with_cache(&cache, scope, &below_threshold, c2, None).unwrap();
            let v2 = s2.run(scope).unwrap().int32_value(scope).unwrap();
            (v1, v2)
        });
        assert_eq!(r1, 42);
        assert_eq!(r2, 123);
        let st = cache.lock().unwrap().stats();
        assert_eq!(st.hits, 0);
        assert_eq!(st.misses, 0);
        assert_eq!(st.entries, 0);
        assert_eq!(st.bytes, 0);
    }

    #[test]
    fn syntax_error_returns_none_without_polluting_cache() {
        let cache = Mutex::new(CodeCache::new());
        let mut vm = Vm::new();
        let bad = format!("{} function broken( {{{{", " ".repeat(MIN_SCRIPT_BYTES));

        let caught = vm.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let code = v8::String::new(tc, &bad).unwrap();
            let res = compile_classic_with_cache(&cache, tc, &bad, code, None);
            assert!(res.is_none());
            tc.has_caught()
        });
        assert!(caught);
        let st = cache.lock().unwrap().stats();
        assert_eq!(st.misses, 1);
        assert_eq!(st.entries, 0);
        assert_eq!(st.bytes, 0);
    }

    #[test]
    fn lru_byte_cap_and_entry_cap_evict_oldest_entries() {
        let mut cache = CodeCache::with_limits(4, 100);
        let k = |id: u64| CacheKey {
            source_len: MIN_SCRIPT_BYTES + id as usize,
            hash_a: id,
            hash_b: id.wrapping_mul(31),
            is_module: false,
            version_tag: 1,
        };

        cache.insert(k(1), vec![1u8; 40]);
        cache.insert(k(2), vec![2u8; 40]);
        // Touch k(1) so k(2) becomes the least-recently-used entry.
        assert!(cache.get(&k(1)).is_some());
        // Inserting 40 bytes pushes total to 120 > 100 -> must evict k(2), keeping k(1) and k(3).
        cache.insert(k(3), vec![3u8; 40]);

        let st = cache.stats();
        assert_eq!(st.entries, 2);
        assert_eq!(st.bytes, 80);
        assert_eq!(st.evictions, 1);
        assert!(cache.get(&k(2)).is_none(), "LRU entry k(2) must be evicted");
        assert!(cache.get(&k(1)).is_some(), "recently used k(1) must remain");
        assert!(
            cache.get(&k(3)).is_some(),
            "newly inserted k(3) must remain"
        );

        // Now verify entry-count cap (max_entries = 4) with tiny entries.
        let mut small = CodeCache::with_limits(2, 1024);
        small.insert(k(10), vec![1; 10]);
        small.insert(k(11), vec![2; 10]);
        small.insert(k(12), vec![3; 10]);
        assert_eq!(small.stats().entries, 2);
        assert_eq!(small.stats().evictions, 1);
        assert!(small.get(&k(10)).is_none());
        assert!(small.get(&k(11)).is_some());
        assert!(small.get(&k(12)).is_some());

        small.clear();
        assert_eq!(small.stats().entries, 0);
        assert_eq!(small.stats().bytes, 0);
        assert!(small.get(&k(11)).is_none());
    }

    #[test]
    fn vm_execute_script_hits_process_global_code_cache() {
        let src = make_large_classic_script("global-vm-exec-unique-9381", 2026);
        let mut vm1 = Vm::new();
        let before = stats();
        let out1 = vm1.eval_string(&src).unwrap();
        assert_eq!(out1, "global-vm-exec-unique-9381:2026");

        let mut vm2 = Vm::new();
        let out2 = vm2.eval_string(&src).unwrap();
        assert_eq!(out2, "global-vm-exec-unique-9381:2026");
        let after = stats();
        assert!(
            after.hits > before.hits,
            "second eval_string in fresh Vm must hit global code cache (before={}, after={})",
            before.hits,
            after.hits
        );
    }

    #[test]
    fn deferred_store_captures_post_run_lazy_bytecode_and_hits_cleanly() {
        let cache = Mutex::new(CodeCache::new());
        let src = make_large_classic_script("deferred-post-run", 314);

        let mut vm1 = Vm::new();
        let out1 = vm1.with_scope(|scope| {
            let code = v8::String::new(scope, &src).unwrap();
            let origin = mk_origin(scope, "https://a.example/deferred.js", false);
            let (script, pending) =
                compile_classic_deferred_with_cache(&cache, scope, &src, code, Some(&origin))
                    .unwrap();
            let pending = pending.expect("cache miss must return deferred store token");
            assert_eq!(
                cache.lock().unwrap().stats().entries,
                0,
                "miss must not serialize before script.run()"
            );
            let res = script.run(scope).unwrap().to_rust_string_lossy(scope);
            store_classic_after_run_with_cache(&cache, scope, script, pending);
            res
        });
        assert_eq!(out1, "deferred-post-run:314");
        let st1 = cache.lock().unwrap().stats();
        assert_eq!(st1.misses, 1);
        assert_eq!(st1.hits, 0);
        assert_eq!(st1.rejections, 0);
        assert_eq!(st1.entries, 1);
        assert!(st1.bytes > 0);

        let mut vm2 = Vm::new();
        let out2 = vm2.with_scope(|scope| {
            let code = v8::String::new(scope, &src).unwrap();
            let origin = mk_origin(scope, "https://b.example/deferred.js", false);
            let (script, pending) =
                compile_classic_deferred_with_cache(&cache, scope, &src, code, Some(&origin))
                    .unwrap();
            assert!(pending.is_none(), "clean hit must not re-serialize");
            script.run(scope).unwrap().to_rust_string_lossy(scope)
        });
        assert_eq!(out2, "deferred-post-run:314");
        let st2 = cache.lock().unwrap().stats();
        assert_eq!(st2.misses, 1);
        assert_eq!(st2.hits, 1);
        assert_eq!(st2.rejections, 0);
        assert_eq!(st2.entries, 1);
    }

    #[test]
    fn deferred_store_recovers_from_corrupted_entry() {
        let cache = Mutex::new(CodeCache::new());
        let src = make_large_classic_script("deferred-corrupt", 888);
        let mut vm = Vm::new();

        let key = CacheKey::new(&src, false);
        cache
            .lock()
            .unwrap()
            .insert(key, vec![0xDE, 0xAD, 0xBE, 0xEF, 1, 2, 3, 4]);

        let out1 = vm.with_scope(|scope| {
            let code = v8::String::new(scope, &src).unwrap();
            let (script, pending) =
                compile_classic_deferred_with_cache(&cache, scope, &src, code, None).unwrap();
            let pending = pending.expect("rejected entry must schedule fresh post-run store");
            let res = script.run(scope).unwrap().to_rust_string_lossy(scope);
            store_classic_after_run_with_cache(&cache, scope, script, pending);
            res
        });
        assert_eq!(out1, "deferred-corrupt:888");
        let st1 = cache.lock().unwrap().stats();
        assert_eq!(st1.hits, 1);
        assert_eq!(st1.rejections, 1);
        assert_eq!(st1.entries, 1);
        assert!(st1.bytes > 8);

        let out2 = vm.with_scope(|scope| {
            let code = v8::String::new(scope, &src).unwrap();
            let (script, pending) =
                compile_classic_deferred_with_cache(&cache, scope, &src, code, None).unwrap();
            assert!(pending.is_none());
            script.run(scope).unwrap().to_rust_string_lossy(scope)
        });
        assert_eq!(out2, "deferred-corrupt:888");
        let st2 = cache.lock().unwrap().stats();
        assert_eq!(st2.hits, 2);
        assert_eq!(st2.rejections, 1);
    }
}
