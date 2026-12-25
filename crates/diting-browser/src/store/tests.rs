use super::*;

fn test_store() -> Store {
    let path = std::env::temp_dir().join(format!("agx-store-test-{}.db", uuid::Uuid::new_v4()));
    Store::open(&path).expect("open test store")
}

fn page(store: &Store, owner: &str, url: &str, title: &str, content: &str) {
    store.record_fetch(owner, url, title, content, "http", false);
}

#[test]
fn reopen_migrates_pre_drift_schema() {
    let path = std::env::temp_dir().join(format!("agx-store-mig-{}.db", uuid::Uuid::new_v4()));
    {
        let s = Store::open(&path).unwrap();
        page(&s, "a", "https://example.cn/x", "t", "body");
        // Roll the schema back to the pre-drift shape so the reopen below
        // exercises the ALTER TABLE migration branch for real.
        s.conn
            .execute_batch(
                "ALTER TABLE pages DROP COLUMN prev_hash;
                            ALTER TABLE pages DROP COLUMN prev_fetched_at;",
            )
            .unwrap();
    }
    let s = Store::open(&path).unwrap();
    // Migration re-added the drift columns with their defaults.
    let (prev_hash, prev_fetched_at): (String, i64) = s
        .conn
        .query_row("SELECT prev_hash, prev_fetched_at FROM pages", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!(prev_hash, "");
    assert_eq!(prev_fetched_at, 0);
    // The drift upsert still works on the migrated row: the second sample
    // carries the first sample's content hash.
    page(&s, "a", "https://example.cn/x", "t", "body v2");
    let (prev_hash, content_hash): (String, String) = s
        .conn
        .query_row("SELECT prev_hash, content_hash FROM pages", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!(prev_hash, hex(&Sha256::digest(b"body")));
    assert_eq!(content_hash, hex(&Sha256::digest(b"body v2")));
}

#[test]
fn same_url_upserts_instead_of_duplicating() {
    let s = test_store();
    page(&s, "a", "https://x.test/p", "old title", "old content");
    page(&s, "a", "https://x.test/p#frag", "new title", "new content");
    let n: i64 = s
        .conn
        .query_row("SELECT COUNT(*) FROM pages", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 1);
    let title: String = s
        .conn
        .query_row("SELECT title FROM pages", [], |r| r.get(0))
        .unwrap();
    assert_eq!(title, "new title");
}

#[test]
fn purge_drops_expired_rows_and_fts() {
    let s = test_store();
    let ts = now();
    s.conn
        .execute(
            "INSERT INTO pages (owner,url,norm_url,title,content,tier,truncated,content_hash,fetched_at,expires_at)
             VALUES ('a','https://x.test/old','https://x.test/old','t','body','','0','',?1,?2)",
            params![ts - 100, ts - 50],
        )
        .unwrap();
    let id: i64 = s
        .conn
        .query_row("SELECT id FROM pages", [], |r| r.get(0))
        .unwrap();
    s.conn
        .execute(
            "INSERT INTO pages_fts (rowid, title, content, url) VALUES (?1,'t','body','u')",
            params![id],
        )
        .unwrap();
    LAST_PURGE.store(0, Ordering::Relaxed);
    s.purge_expired();
    let n: i64 = s
        .conn
        .query_row("SELECT COUNT(*) FROM pages", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 0);
    let f: i64 = s
        .conn
        .query_row(
            "SELECT COUNT(*) FROM pages_fts WHERE pages_fts MATCH 'body'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(f, 0);
}

#[test]
fn session_snapshots_roundtrip_and_purge() {
    let s = test_store();
    assert!(s.load_session_snapshot("s_1").unwrap().is_none());
    s.save_session_snapshot("s_1", "{\"url\":\"https://x.test\"}")
        .unwrap();
    let (snap, at) = s.load_session_snapshot("s_1").unwrap().unwrap();
    assert_eq!(snap, "{\"url\":\"https://x.test\"}");
    assert!(at > 0);
    // Upsert overwrites; ids are independent.
    s.save_session_snapshot("s_1", "{\"url\":\"https://y.test\"}")
        .unwrap();
    s.save_session_snapshot("s_2", "{\"url\":\"https://z.test\"}")
        .unwrap();
    assert_eq!(
        s.load_session_snapshot("s_1").unwrap().unwrap().0,
        "{\"url\":\"https://y.test\"}"
    );
    assert!(s.delete_session_snapshot("s_1").unwrap());
    assert!(!s.delete_session_snapshot("s_1").unwrap());
    assert!(s.load_session_snapshot("s_2").unwrap().is_some());
    // Age-based purge only touches rows past the cutoff.
    s.conn
        .execute(
            "UPDATE session_snapshots SET updated_at=?1 WHERE id='s_2'",
            params![now() - 100_000],
        )
        .unwrap();
    s.purge_session_snapshots(50_000).unwrap();
    assert!(s.load_session_snapshot("s_2").unwrap().is_none());
}

#[test]
fn normalize_url_strips_fragment_default_port_and_case() {
    assert_eq!(
        normalize_url("HTTPS://Example.COM:443/Path?q=1#frag"),
        "https://example.com/Path?q=1"
    );
    assert_eq!(
        normalize_url("http://example.com:8080/a"),
        "http://example.com:8080/a"
    );
}

#[test]
fn accounts_roundtrip_owner_isolation_and_listing() {
    let s = test_store();
    let record = r#"{"version":1,"cookies":["cookie2=t; Domain=.taobao.com; Path=/","sg=1; Domain=.taobao.com; Path=/"],"url":"https://www.taobao.com/"}"#;
    s.save_account("owner-a", "scraper", record).unwrap();
    // Upsert overwrites in place, keeping one row per (owner, name).
    let v2 = r#"{"version":1,"cookies":["cookie2=v2; Domain=.taobao.com; Path=/"],"url":"https://www.taobao.com/"}"#;
    s.save_account("owner-a", "scraper", v2).unwrap();
    let rows: i64 = s
        .conn
        .query_row("SELECT COUNT(*) FROM accounts", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 1);

    let (loaded, _) = s.load_account("owner-a", "scraper").unwrap().unwrap();
    assert!(loaded.contains("cookie2=v2"));

    // Same name under another owner is a different account.
    assert!(s.load_account("owner-b", "scraper").unwrap().is_none());
    s.save_account("owner-b", "scraper", record).unwrap();
    assert!(s.load_account("owner-b", "scraper").unwrap().is_some());

    // Listing: metadata only — names/domains/counts, never cookie values.
    let rows = s.list_accounts("owner-a").unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].name, "scraper");
    assert_eq!(rows[0].cookie_count, 1);
    assert_eq!(rows[0].domains, vec!["taobao.com".to_string()]);
    assert!(rows[0].verify_url.is_none());
    assert!(rows[0].persona_ua.is_none());

    // The persona rides the listing as its UA; the fp_seed stays
    // server-side (callers can't act on it, and the summary is
    // metadata-only by contract).
    let with_persona = r#"{"version":1,"persona":{"fp_seed":42,"user_agent":"UA-X"},"cookies":[]}"#;
    s.save_account("owner-a", "publisher", with_persona)
        .unwrap();
    let rows = s.list_accounts("owner-a").unwrap();
    let publisher = rows.iter().find(|r| r.name == "publisher").unwrap();
    assert_eq!(publisher.persona_ua.as_deref(), Some("UA-X"));

    assert!(s.delete_account("owner-a", "scraper").unwrap());
    assert!(!s.delete_account("owner-a", "scraper").unwrap()); // already gone
    assert!(s.load_account("owner-a", "scraper").unwrap().is_none());
    assert!(s.load_account("owner-b", "scraper").unwrap().is_some());
}

#[test]
fn account_mutate_is_field_scoped_and_creates_rows() {
    let s = test_store();
    // Absent record: the mutation creates the row and the closure sees the
    // version-1 skeleton (same tolerance persona_for had with absent rows).
    let seen_version = s
        .mutate_account("o", "acct", |rec| {
            rec["persona"] = serde_json::json!({"fp_seed": 7, "user_agent": "UA"});
            rec["version"].as_u64().unwrap_or(0)
        })
        .unwrap();
    assert_eq!(seen_version, 1);
    // A second mutation only touches its field — the persona survives it.
    s.mutate_account("o", "acct", |rec| {
        rec["verify"] = serde_json::json!({"url": "https://x/", "predicate": "p"});
    })
    .unwrap();
    let (text, _) = s.load_account("o", "acct").unwrap().unwrap();
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["persona"]["fp_seed"], 7);
    assert_eq!(v["verify"]["url"], "https://x/");
    // An unparsable stored record degrades to a fresh skeleton instead of
    // failing the whole mutation (a corrupt row must not wedge field writes).
    s.save_account("o", "broken", "not json").unwrap();
    assert!(
        s.mutate_account("o", "broken", |rec| rec["k"] = serde_json::json!(1))
            .is_ok()
    );
    let (text, _) = s.load_account("o", "broken").unwrap().unwrap();
    assert!(text.contains("\"k\":1"), "got {text}");
}

#[test]
fn split_cjk_produces_per_char_tokens() {
    assert_eq!(split_cjk("浏览器go"), "浏 览 器 go");
    assert_eq!(split_cjk("plain"), "plain");
}

struct SavedEnv(&'static str, Option<std::ffi::OsString>);
impl SavedEnv {
    fn pin(k: &'static str, v: &str) -> Self {
        let prev = std::env::var_os(k);
        crate::test_support::set_env(k, v);
        SavedEnv(k, prev)
    }
    fn unset(k: &'static str) -> Self {
        let prev = std::env::var_os(k);
        crate::test_support::remove_env(k);
        SavedEnv(k, prev)
    }
}
impl Drop for SavedEnv {
    fn drop(&mut self) {
        match self.1.take() {
            Some(v) => crate::test_support::set_env(self.0, v),
            None => crate::test_support::remove_env(self.0),
        }
    }
}

/// #203: the store db ignored every isolation knob — an instance with a
/// pinned private STORAGE_DIR/COOKIE_STORE_DIR still read the shared
/// ~/.diting/cache.db, so startup `restore_all()` revived foreign
/// sessions (stale localStorage IDB ghosts included) straight into the
/// "fresh" instance. Ephemeral is the no-disk-state contract and outranks
/// even an explicitly pinned store path.
#[test]
fn db_path_honors_ephemeral_and_isolation_dirs() {
    let _env = crate::config::EPHEMERAL_ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let base = std::env::temp_dir().join(format!("agx-dbpath-test-{}", uuid::Uuid::new_v4()));
    let _eph = SavedEnv::unset("DITING_EPHEMERAL");
    let _store = SavedEnv::unset("DITING_STORE_PATH");
    let _storage = SavedEnv::unset("DITING_STORAGE_DIR");
    let _cookie = SavedEnv::unset("DITING_COOKIE_STORE_DIR");

    let iso = base.join("iso");
    let _pin_storage = SavedEnv::pin("DITING_STORAGE_DIR", iso.to_str().unwrap());
    assert_eq!(db_path(), iso.join("cache.db"));

    crate::test_support::remove_env("DITING_STORAGE_DIR");
    let cookies = base.join("cookies");
    let _pin_cookie = SavedEnv::pin("DITING_COOKIE_STORE_DIR", cookies.to_str().unwrap());
    assert_eq!(db_path(), cookies.join("cache.db"));

    crate::test_support::set_env("DITING_STORE_PATH", "/definitely/pinned.db");
    crate::test_support::set_env("DITING_EPHEMERAL", "1");
    assert_eq!(
        db_path(),
        std::path::PathBuf::from(":memory:"),
        "ephemeral must outrank an explicit store path"
    );
}

#[test]
fn round49_section_for_hit_is_owner_scoped() {
    let st = test_store();
    st.record_fetch(
        "session-secret",
        "https://docs.example.test/page",
        "Private",
        "## Secret Heading\n\ncontains confidential_token here",
        "fast",
        false,
    );
    assert_eq!(
        st.section_for_hit(
            "session-secret",
            "https://docs.example.test/page",
            &["confidential_token"]
        )
        .as_deref(),
        Some("Secret Heading")
    );
    assert!(
        st.section_for_hit(
            REST_OWNER,
            "https://docs.example.test/page",
            &["confidential_token"]
        )
        .is_none()
    );
}

#[test]
fn round64_ephemeral_memory_store_creates_no_disk_file() {
    let mem_path = std::path::Path::new(":memory:");
    let existed_before = mem_path.exists();
    let st = Store::open(mem_path).expect("in-memory store must open");
    let (h, _) = st.record_fetch(
        "owner",
        "https://example.test/",
        "T",
        "hello",
        "fast",
        false,
    );
    assert!(!h.is_empty());
    if !existed_before {
        assert!(
            !mem_path.exists(),
            "Store::open(':memory:') must not create a literal ./:memory: file on disk"
        );
    }
}

#[test]
fn session_counter_watermark_is_monotonic_across_reopens() {
    let dir = std::env::temp_dir().join(format!("agx-wm-test-{}", uuid::Uuid::new_v4()));
    let path = dir.join("cache.db");
    {
        let st = Store::open(&path).expect("open store");
        assert_eq!(st.load_session_counter_watermark().unwrap(), 1);
        st.bump_session_counter_watermark(42).unwrap();
        assert_eq!(st.load_session_counter_watermark().unwrap(), 42);
        // A lower bump must never move the watermark backwards.
        st.bump_session_counter_watermark(7).unwrap();
        assert_eq!(st.load_session_counter_watermark().unwrap(), 42);
        st.bump_session_counter_watermark(99).unwrap();
    }
    // Reopening from disk preserves the high-water mark across restarts.
    {
        let st = Store::open(&path).expect("reopen store");
        assert_eq!(st.load_session_counter_watermark().unwrap(), 99);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn enforce_retention_bounds_caps_pages_bytes_and_searches_with_incremental_vacuum() {
    let dir = std::env::temp_dir().join(format!("agx-ret-test-{}", uuid::Uuid::new_v4()));
    let path = dir.join("cache.db");
    let st = Store::open(&path).expect("open store");

    let auto_vac: i64 = st
        .conn
        .query_row("PRAGMA auto_vacuum", [], |r| r.get(0))
        .expect("query auto_vacuum");
    assert_eq!(
        auto_vac, 2,
        "store must configure PRAGMA auto_vacuum=INCREMENTAL (2)"
    );

    // Insert 10 pages (~100 bytes each) with monotonically increasing fetched_at
    // and 8 cached searches.
    let base_ts = now();
    for i in 0..10i64 {
        let url = format!("https://ret.example.test/page-{i}");
        let body = format!("## Section {i}\n\ntoken_{i} {}", "x".repeat(75));
        st.record_fetch("owner", &url, &format!("Title {i}"), &body, "fast", false);
        st.conn
            .execute(
                "UPDATE pages SET fetched_at = ?1, expires_at = ?2 WHERE url = ?3",
                rusqlite::params![base_ts + i, base_ts + 86_400, url],
            )
            .unwrap();
    }
    for i in 0..8i64 {
        let q = format!("query-{i}");
        st.record_search("owner", &q, "general", "[]", 0);
        st.conn
            .execute(
                "UPDATE searches SET searched_at = ?1, expires_at = ?2 WHERE query = ?3",
                rusqlite::params![base_ts + i, base_ts + 86_400, q],
            )
            .unwrap();
    }

    // Cap at max_pages=5, max_page_bytes=320 (~3 pages), max_searches=3.
    let removed = st.enforce_retention_bounds(base_ts + 20, 5, 320, 3);
    assert!(
        removed >= 12,
        "expected oldest pages + searches evicted, got {removed}"
    );

    let page_count: i64 = st
        .conn
        .query_row("SELECT COUNT(*) FROM pages", [], |r| r.get(0))
        .unwrap();
    let fts_count: i64 = st
        .conn
        .query_row("SELECT COUNT(*) FROM pages_fts", [], |r| r.get(0))
        .unwrap();
    let total_bytes: i64 = st
        .conn
        .query_row(
            "SELECT COALESCE(SUM(LENGTH(CAST(content AS BLOB))), 0) FROM pages",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let search_count: i64 = st
        .conn
        .query_row("SELECT COUNT(*) FROM searches", [], |r| r.get(0))
        .unwrap();

    assert!(
        (1..=3).contains(&page_count),
        "unexpected page_count={page_count}"
    );
    assert_eq!(
        fts_count, page_count,
        "pages_fts must stay in lockstep with pages"
    );
    assert!(total_bytes <= 320, "page byte cap breached: {total_bytes}");
    assert_eq!(
        search_count, 3,
        "search row cap must retain exactly 3 newest rows"
    );

    // Newest page survives and stays searchable via FTS; oldest is gone.
    assert!(
        st.section_for_hit("owner", "https://ret.example.test/page-9", &["token_9"])
            .is_some()
    );
    assert!(
        st.section_for_hit("owner", "https://ret.example.test/page-0", &["token_0"])
            .is_none()
    );
    st.shrink_memory()
        .expect("shrink_memory with incremental_vacuum must succeed");

    let _ = std::fs::remove_dir_all(&dir);
}
