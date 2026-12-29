use super::*;
use crate::runtime::JsRuntime;

#[test]
fn computed_style_snapshot_omits_custom_props_and_lazy_ops_resolve_them() {
    let dom = diting_dom::parse_html(
        r#"<!doctype html><html><head><style>
            :root { --a: 10px; --b: rgb(1, 2, 3); --c: var(--a); }
            #x { color: var(--b); background-attachment: var(--att); --att: fixed; }
            #x::before { content: "hi"; --p: 42px; }
        </style></head><body><div id="x"></div></body></html>"#,
    );
    let nid = dom.query_selector("#x").unwrap().unwrap();
    let gs = JsState::new();

    let snap_raw = computed_style_snapshot_json(&gs, &dom, nid, "");
    let snap: serde_json::Value = serde_json::from_str(&snap_raw).unwrap();
    assert_eq!(snap["color"], "rgb(1, 2, 3)");
    assert_eq!(snap["background-attachment"], "fixed");
    assert!(snap.get("--a").is_none(), "base snapshot must omit --a");
    assert!(snap.get("--b").is_none(), "base snapshot must omit --b");
    assert!(snap.get("--att").is_none(), "base snapshot must omit --att");

    assert_eq!(custom_prop_lookup(&gs, &dom, nid, "", "--a"), "10px");
    assert_eq!(
        custom_prop_lookup(&gs, &dom, nid, "", "--b"),
        "rgb(1, 2, 3)"
    );
    assert_eq!(custom_prop_lookup(&gs, &dom, nid, "", "--c"), "10px");
    assert_eq!(custom_prop_lookup(&gs, &dom, nid, "", "--att"), "fixed");
    assert_eq!(custom_prop_lookup(&gs, &dom, nid, "", "--missing"), "");
    assert_eq!(
        custom_prop_lookup(&gs, &dom, nid, "::before", "--p"),
        "42px"
    );

    let all_raw = custom_props_all_json(&gs, &dom, nid, "");
    let all: serde_json::Value = serde_json::from_str(&all_raw).unwrap();
    assert_eq!(all["--a"], "10px");
    assert_eq!(all["--b"], "rgb(1, 2, 3)");
    assert_eq!(all["--c"], "10px");
    assert_eq!(all["--att"], "fixed");
}

#[test]
fn cached_var_rules_reuses_arc_and_skips_custom_only_rules() {
    let dom = diting_dom::parse_html(
        r#"<!doctype html><html><head><style>
            :root { --t1: 1px; --t2: var(--t1); --t3: var(--t2); }
            #x { color: red; background-attachment: var(--att); --att: local; }
        </style></head><body><div id="x"></div></body></html>"#,
    );
    let nid = dom.query_selector("#x").unwrap().unwrap();
    let gs = JsState::new();

    let _ = computed_style_snapshot_json(&gs, &dom, nid, "");
    let first = cached_unmodeled_var_rules(&gs).expect("cache populated");
    let second = cached_unmodeled_var_rules(&gs).expect("cache hit");
    assert!(Arc::ptr_eq(&first, &second), "must reuse cached Arc");
    assert!(
        !first.iter().any(|(sel, _)| sel == ":root"),
        "custom-only :root rule must be filtered out"
    );
    assert!(
        first.iter().any(|(sel, decls)| sel == "#x"
            && decls.iter().any(|(p, _, _)| p == "background-attachment")),
        "unmodeled var() rule must be retained"
    );

    gs.release_layout_quiet();
    assert!(gs.var_rules_cache.borrow().is_none());
}

#[test]
fn session_props_isolation_prevents_cross_session_tls_leak() {
    let dom_a =
        diting_dom::parse_html("<!doctype html><html><body><div id='a'></div></body></html>");
    let dom_b =
        diting_dom::parse_html("<!doctype html><html><body><div id='b'></div></body></html>");
    let nid_a = dom_a.query_selector("#a").unwrap().unwrap();
    let nid_b = dom_b.query_selector("#b").unwrap().unwrap();

    let gs_a = JsState::new();
    gs_a.registered_props.borrow_mut().push((
        "--only-a".to_string(),
        "<color>".to_string(),
        true,
        Some("rgb(10, 20, 30)".to_string()),
    ));
    let gs_b = JsState::new();
    gs_b.registered_props.borrow_mut().push((
        "--only-b".to_string(),
        "<length>".to_string(),
        false,
        Some("12px".to_string()),
    ));

    // Warm both sessions on the same thread, then query out of order.
    let _ = computed_style_snapshot_json(&gs_a, &dom_a, nid_a, "");
    let _ = computed_style_snapshot_json(&gs_b, &dom_b, nid_b, "");

    assert_eq!(
        custom_prop_lookup(&gs_a, &dom_a, nid_a, "", "--only-a"),
        "rgb(10, 20, 30)"
    );
    assert_eq!(custom_prop_lookup(&gs_a, &dom_a, nid_a, "", "--only-b"), "");
    assert_eq!(
        custom_prop_lookup(&gs_b, &dom_b, nid_b, "", "--only-b"),
        "12px"
    );
    assert_eq!(custom_prop_lookup(&gs_b, &dom_b, nid_b, "", "--only-a"), "");
}

#[test]
fn get_computed_style_lazy_custom_props_and_bounded_cache_in_js() {
    let mut divs = String::new();
    for i in 0..90 {
        divs.push_str(&format!("<div id='d{i}'></div>"));
    }
    let html = format!(
        "<!doctype html><html><head><style>:root {{ --brand: rgb(7, 8, 9); --sz: 24px; }}</style></head><body>{divs}</body></html>"
    );
    let dom = diting_dom::parse_html(&html);
    let mut rt = JsRuntime::new();
    rt.set_dom(dom);
    rt.set_url("http://example.com/test");

    let val = rt
        .evaluate(
            r#"(() => {
                const els = [];
                for (let i = 0; i < 90; i++) {
                    const el = document.getElementById('d' + i);
                    els.push(el);
                    getComputedStyle(el).color;
                }
                const csLast = getComputedStyle(els[89]);
                const brand = csLast.getPropertyValue('--brand');
                const szBracket = csLast['--sz'];
                const missing = csLast.getPropertyValue('--nope');
                const lenBefore = csLast.length;
                const names = Array.from(csLast);
                return {
                    brand,
                    szBracket,
                    missing,
                    hasBrandInList: names.includes('--brand'),
                    hasSzInList: names.includes('--sz'),
                    lenMatches: lenBefore === names.length,
                    noLegacyGlobal: globalThis.__diting_cs_st === undefined,
                    nids: els.map(el => globalThis._nodeId(el)),
                };
            })()"#,
        )
        .unwrap();
    assert_eq!(val["brand"], "rgb(7, 8, 9)");
    assert_eq!(val["szBracket"], "24px");
    assert_eq!(val["missing"], "");
    assert_eq!(val["hasBrandInList"], true);
    assert_eq!(val["hasSzInList"], true);
    assert_eq!(val["lenMatches"], true);
    assert_eq!(val["noLegacyGlobal"], true);
    let nids: Vec<u32> = val["nids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_u64().unwrap() as u32)
        .collect();
    let retained = nids
        .iter()
        .filter(|&&n| rt.cs_cache_has_elem_nid(n))
        .count();
    let oldest_evicted = !rt.cs_cache_has_elem_nid(nids[0]);
    let newest_kept = rt.cs_cache_has_elem_nid(nids[89]);
    assert_eq!(retained, 64);
    assert!(oldest_evicted);
    assert!(newest_kept);
}

#[test]
fn css_zoom_str_reads_zoom_accum_and_var_rules_skip_modeled_props() {
    let mut extra_rules = String::new();
    for i in 0..320 {
        extra_rules.push_str(&format!(".unused-{i} {{ color: var(--brand); }}\n"));
    }
    let html = format!(
        r#"<!doctype html><html><head><style>
            :root {{ --brand: rgb(11, 22, 33); --att: local; }}
            {extra_rules}
            #outer {{ zoom: 1.5; }}
            #inner {{ color: var(--brand); background-attachment: var(--att); }}
        </style></head><body>
            <div id="plain"></div>
            <div id="outer"><div id="inner"></div></div>
        </body></html>"#
    );
    let dom = diting_dom::parse_html(&html);
    let plain = dom.query_selector("#plain").unwrap().unwrap();
    let inner = dom.query_selector("#inner").unwrap().unwrap();
    let gs = JsState::new();

    assert_eq!(css_zoom_val(&gs, &dom, plain), 1.0);
    assert_eq!(css_zoom_val(&gs, &dom, inner), 1.5);

    let snap_raw = computed_style_snapshot_json(&gs, &dom, inner, "");
    let snap: serde_json::Value = serde_json::from_str(&snap_raw).unwrap();
    assert_eq!(snap["color"], "rgb(11, 22, 33)");
    assert_eq!(snap["background-attachment"], "local");
}

#[test]
fn style_only_get_computed_style_skips_layout_solve_and_upgrades_on_layout_prop() {
    let html = r#"<!doctype html><html><head><style>
        #wrap { width: 400px; }
        #box {
            display: block;
            color: rgb(1, 2, 3);
            padding-top: 10%;
            width: 200px;
            height: 100px;
        }
    </style></head><body style="margin:0"><div id="wrap"><div id="box">hi</div></div></body></html>"#;
    let dom = diting_dom::parse_html(html);
    let mut rt = JsRuntime::new();
    rt.set_dom(dom);
    rt.set_url("http://example.com/test");

    let non_layout = rt
        .evaluate(
            r#"(() => {
                const cs = getComputedStyle(document.getElementById('box'));
                return [cs.display, cs.color, cs.visibility, cs.position];
            })()"#,
        )
        .unwrap();
    assert_eq!(
        non_layout,
        serde_json::json!(["block", "rgb(1, 2, 3)", "visible", "static"])
    );
    rt.with_state(|st| {
        assert_eq!(
            st.solves.get(),
            0,
            "non-layout getComputedStyle properties must not trigger Taffy layout solve"
        );
        assert!(st.layout_cache.borrow().is_none());
        assert!(st.style_cache.borrow().is_some());
    });

    // Requesting layout-dependent properties in the same epoch upgrades cleanly.
    let layout_props = rt
        .evaluate(
            r#"(() => {
                const cs = getComputedStyle(document.getElementById('box'));
                return [cs.paddingTop, cs.transformOrigin, cs.width];
            })()"#,
        )
        .unwrap();
    // content-box: border-box height is 100px + 40px padding-top = 140px -> transform-origin y = 70px.
    assert_eq!(
        layout_props,
        serde_json::json!(["40px", "100px 70px", "200px"])
    );
    rt.with_state(|st| {
        assert_eq!(st.solves.get(), 1);
        assert!(
            !st.layout_paint_ready.get(),
            "layout upgrade from getComputedStyle stays geometry-only (no PaintItems)"
        );
    });
}

#[test]
fn style_only_get_computed_style_upgrades_for_container_query_descendant() {
    let html = r#"<!doctype html><html><head><style>
        #c { container-type: inline-size; width: 300px; }
        #plain { color: rgb(4, 5, 6); }
        @container (min-width: 200px) {
            #inside { color: rgb(9, 8, 7); }
        }
    </style></head><body><div id="plain"></div><div id="c"><div id="inside"></div></div></body></html>"#;
    let dom = diting_dom::parse_html(html);
    let mut rt = JsRuntime::new();
    rt.set_dom(dom);
    rt.set_url("http://example.com/test");

    let plain_color = rt
        .evaluate("getComputedStyle(document.getElementById('plain')).color")
        .unwrap();
    assert_eq!(plain_color, "rgb(4, 5, 6)");
    rt.with_state(|st| {
        assert_eq!(
            st.solves.get(),
            0,
            "element outside container-type ancestor stays style-only"
        );
    });

    let inside_color = rt
        .evaluate("getComputedStyle(document.getElementById('inside')).color")
        .unwrap();
    assert_eq!(inside_color, "rgb(9, 8, 7)");
}

#[test]
fn emitted_prop_partition_covers_all_computed_style_props() {
    let default_style = diting_css::ComputedStyle::default();
    let mut seen = HashSet::new();
    for &prop in cssom_value::COMPUTED_STYLE_PROPS {
        assert!(
            seen.insert(prop),
            "duplicate property in COMPUTED_STYLE_PROPS: {prop}"
        );
        let always = unmodeled_var::is_always_emitted_prop(prop);
        let cond = cond_prop_bit(prop).is_some();
        assert!(
            always ^ cond,
            "property {prop} must be classified as either always-emitted or conditional (always={always}, cond={cond})"
        );
        if always {
            assert!(
                computed_style_value(&default_style, prop, None, None).is_some(),
                "always-emitted property {prop} returned None for default ComputedStyle"
            );
        }
    }
}

#[test]
fn streaming_json_escapes_special_chars_and_resolves_indexed_unmodeled_vars() {
    let mut filler = String::new();
    for i in 0..1600 {
        filler.push_str(&format!(
            ".primer-{i} {{ padding-top: var(--sp); background-attachment: var(--att); }}\n"
        ));
    }
    let html = format!(
        r#"<!doctype html><html><head><style>
            :root {{ --sp: 8px; --att: fixed; --rep: no-repeat; --bg: rgb(12, 34, 56); }}
            {filler}
            #target::before {{ content: "a\"b\\c\nd"; }}
            :where(#target, .alias) {{ background-attachment: var(--att); background-repeat: var(--rep); }}
            #target {{ background-color: var(--bg); }}
        </style></head><body><div id="target" style="perspective-origin: 25% 75%"></div></body></html>"#
    );
    let dom = diting_dom::parse_html(&html);
    let nid = dom.query_selector("#target").unwrap().unwrap();
    let gs = JsState::new();

    let snap_raw = computed_style_snapshot_json(&gs, &dom, nid, "");
    let snap: serde_json::Value = serde_json::from_str(&snap_raw).expect("valid JSON snapshot");
    assert_eq!(snap["background-color"], "rgb(12, 34, 56)");
    assert_eq!(snap["background-attachment"], "fixed");
    assert_eq!(snap["background-repeat"], "no-repeat");
    // JsState::new() viewport is 1920x1000 (body width 1904 -> 25% = 476px);
    // `#target::before` contributes one 23.168px line box -> 75% = 17.376px.
    assert_eq!(snap["perspective-origin"], "476px 17.376px");

    // Verify always-emitted padding-top rules were stripped out of var_rules_cache.
    let rules = cached_unmodeled_var_rules(&gs).expect("var rules cached");
    assert!(
        rules
            .iter()
            .all(|(_, decls)| decls.iter().all(|(p, _, _)| p != "padding-top")),
        "always-emitted modeled properties must be filtered out of var_rules_cache"
    );

    // Verify pseudo content string with quotes, backslashes, and control chars parses as valid JSON.
    let before_raw = computed_style_snapshot_json(&gs, &dom, nid, "::before");
    let before: serde_json::Value =
        serde_json::from_str(&before_raw).expect("valid JSON pseudo snapshot");
    assert!(
        before["content"]
            .as_str()
            .is_some_and(|s| s.contains('a') && s.contains('d')),
        "pseudo content serialized cleanly: {:?}",
        before["content"]
    );
}

#[test]
fn computed_style_prop_fast_path_matches_snapshot_and_handles_modes() {
    let html = r#"<!doctype html><html><head><style>
        :root { --accent: rgb(10, 20, 30); }
        #wrap { width: 400px; }
        #z { zoom: 2; }
        #box {
            display: flex;
            position: relative;
            left: 12px;
            color: var(--accent);
            padding-top: 10%;
            width: 200px;
            height: 100px;
        }
        #box::before { content: "hi"; color: rgb(4, 5, 6); }
        #grid { display: grid; grid-template-columns: 100px 200px; width: 300px; }
    </style></head><body style="margin:0">
        <div id="wrap"><div id="box">hi</div></div>
        <div id="z"><div id="zchild" style="font-size: 20px">z</div></div>
        <div id="grid"><div>a</div><div>b</div></div>
        <ul><li id="li1">item</li></ul>
    </body></html>"#;
    let dom = diting_dom::parse_html(html);
    let box_id = dom.query_selector("#box").unwrap().unwrap();
    let zchild = dom.query_selector("#zchild").unwrap().unwrap();
    let grid_id = dom.query_selector("#grid").unwrap().unwrap();
    let li_id = dom.query_selector("#li1").unwrap().unwrap();
    let gs = JsState::new();

    // style_only must not trigger Taffy solve.
    assert_eq!(
        computed_style_prop_str(&gs, &dom, box_id, "display|style_only"),
        "flex"
    );
    assert_eq!(
        computed_style_prop_str(&gs, &dom, box_id, "color|style_only"),
        "rgb(10, 20, 30)"
    );
    assert_eq!(
        computed_style_prop_str(&gs, &dom, li_id, "display|style_only"),
        "list-item"
    );
    assert_eq!(
        computed_style_prop_str(&gs, &dom, box_id, "--accent|style_only"),
        "rgb(10, 20, 30)"
    );
    assert_eq!(
        computed_style_prop_str(&gs, &dom, box_id, "content|::before|style_only"),
        "\"hi\""
    );
    assert_eq!(
        computed_style_prop_str(&gs, &dom, box_id, "color|::before|style_only"),
        "rgb(4, 5, 6)"
    );
    // Unmodeled / unset property returns "".
    assert_eq!(
        computed_style_prop_str(&gs, &dom, box_id, "background-attachment|style_only"),
        ""
    );
    assert_eq!(
        computed_style_prop_str(&gs, &dom, box_id, "visibility|style_only"),
        ""
    );
    assert_eq!(
        gs.solves.get(),
        0,
        "style_only prop queries must skip layout solve"
    );

    // Zoomed element unzooms px values and exposes `_zoom_accum`.
    assert_eq!(
        computed_style_prop_str(&gs, &dom, zchild, "font-size|style_only"),
        "20px"
    );
    assert_eq!(
        computed_style_prop_str(&gs, &dom, zchild, "_zoom_accum|style_only"),
        "2"
    );
    assert_eq!(
        computed_style_prop_str(&gs, &dom, box_id, "_zoom_accum|style_only"),
        ""
    );

    // Full-layout prop queries resolve used percentage padding, insets, transform-origin, and grid tracks.
    assert_eq!(
        computed_style_prop_str(&gs, &dom, box_id, "padding-top"),
        "40px"
    );
    assert_eq!(computed_style_prop_str(&gs, &dom, box_id, "left"), "12px");
    assert_eq!(computed_style_prop_str(&gs, &dom, box_id, "right"), "-12px");
    assert_eq!(
        computed_style_prop_str(&gs, &dom, box_id, "transform-origin"),
        "100px 70px"
    );
    assert_eq!(
        computed_style_prop_str(&gs, &dom, grid_id, "grid-template-columns"),
        "100px 200px"
    );
    assert_eq!(gs.solves.get(), 1);
}

#[test]
fn iframe_no_scroll_cache_shared_across_geom_and_style_and_style_only_skips_layout() {
    let html = r#"<!doctype html><html><body style="margin:0">
        <iframe id="f" scrolling="no" style="width:400px;height:300px;border:0;display:block"></iframe>
    </body></html>"#;
    let dom = diting_dom::parse_html(html);
    let mut rt = JsRuntime::new();
    rt.set_dom(dom);
    rt.set_url("http://example.com/test");

    rt.evaluate(
        r#"(() => {
            const f = document.getElementById('f');
            const d = f.contentDocument;
            d.open();
            d.write('<!doctype html><html><head><style>:root{--c:rgb(12,34,56)} #box{width:180px;height:90px;color:var(--c);display:block}</style></head><body style="margin:0"><div id="box">hello</div></body></html>');
            d.close();
        })()"#,
    )
    .unwrap();

    // 1. Style-only property read inside iframe populates iframe_style_cache without solving Taffy.
    let color = rt
        .evaluate(
            r#"(() => {
                const f = document.getElementById('f');
                const box = f.contentDocument.getElementById('box');
                return f.contentWindow.getComputedStyle(box).color;
            })()"#,
        )
        .unwrap();
    assert_eq!(color, serde_json::json!("rgb(12, 34, 56)"));
    rt.with_state(|st| {
        assert!(
            st.iframe_style_cache.borrow().is_some(),
            "style-only iframe read must populate iframe_style_cache (layout={}, sheet={}, main_layout={}, main_style={})",
            st.iframe_layout_cache.borrow().is_some(),
            st.iframe_sheet_parse_cache.borrow().is_some(),
            st.layout_cache.borrow().is_some(),
            st.style_cache.borrow().is_some(),
        );
        assert!(
            st.iframe_layout_cache.borrow().is_none(),
            "style-only iframe read must not run Taffy layout"
        );
        assert!(
            st.iframe_sheet_parse_cache.borrow().is_some(),
            "iframe stylesheet parse cache must be populated"
        );
    });

    // 2. First layout read (`getBoundingClientRect`) builds one geometry-only `no_scroll=true` run.
    let rect = rt
        .evaluate(
            r#"(() => {
                const box = document.getElementById('f').contentDocument.getElementById('box');
                const r = box.getBoundingClientRect();
                return [r.width, r.height];
            })()"#,
        )
        .unwrap();
    assert_eq!(rect, serde_json::json!([180, 90]));
    let first_ptr = rt.with_state(|st| {
        let g = st.iframe_layout_cache.borrow();
        let entry = g.as_ref().expect("iframe_layout_cache populated");
        assert!(
            !entry.4,
            "DOM geometry read must stay geometry-only (no paint items)"
        );
        assert!(
            entry.6.3.is_empty(),
            "geometry-only run must have zero PaintItems"
        );
        std::rc::Rc::as_ptr(&entry.6) as usize
    });

    // 3. Subsequent offsetHeight / clientWidth / scrollHeight / getComputedStyle.width / gBCR
    // must ALL hit the exact same cached LayoutRun (zero no_scroll=true/false ping-pong).
    let mixed = rt
        .evaluate(
            r#"(() => {
                const f = document.getElementById('f');
                const box = f.contentDocument.getElementById('box');
                const gcs = f.contentWindow.getComputedStyle(box);
                return [
                    box.offsetHeight,
                    box.clientWidth,
                    box.scrollHeight,
                    gcs.width,
                    box.getBoundingClientRect().width,
                ];
            })()"#,
        )
        .unwrap();
    assert_eq!(mixed, serde_json::json!([90, 180, 90, "180px", 180]));
    let second_ptr = rt.with_state(|st| {
        let g = st.iframe_layout_cache.borrow();
        let entry = g.as_ref().expect("iframe_layout_cache still warm");
        std::rc::Rc::as_ptr(&entry.6) as usize
    });
    assert_eq!(
        first_ptr, second_ptr,
        "gBCR, offsetHeight, clientWidth, scrollHeight, and getComputedStyle must share one iframe_layout_cache entry without no_scroll ping-pong"
    );

    // 4. Canvas pixel commits inside an iframe must NOT invalidate main-document
    // `layout_cache` or geometry-only `iframe_layout_cache`.
    rt.with_state(|st| {
        assert!(st.layout_cache.borrow().is_some());
        let rev_before = st.layout_rev.get();
        st.drop_canvas_paint(false);
        assert_eq!(st.layout_rev.get(), rev_before.wrapping_add(1));
        assert!(
            st.layout_cache.borrow().is_some(),
            "iframe canvas draw must not drop main-document layout_cache"
        );
        assert!(
            st.iframe_layout_cache.borrow().is_some(),
            "iframe canvas draw must not drop geometry-only iframe_layout_cache"
        );
    });
}

#[test]
fn materialize_shared_styles_shares_arc_ptr_eq_with_style_tree() {
    use std::sync::Arc;

    let html = "<!doctype html><html><head><style>\
        html,body{margin:0}\
        #plain1{width:120px;height:30px;color:rgb(10,20,30)}\
        #plain2{width:90px;height:20px;color:rgb(40,50,60)}\
        #scroller{width:200px;height:100px;overflow:scroll}\
        #pseudo_host{width:80px;height:20px}\
        #pseudo_host::before{content:'x';display:block;width:140px;height:50px}\
    </style></head><body>\
        <div id='plain1'>a</div>\
        <div id='plain2'>b</div>\
        <div id='scroller'><div style='height:240px'></div></div>\
        <div id='pseudo_host'></div>\
    </body></html>";
    let dom = diting_dom::parse_html(html);
    let plain1 = dom.get_element_by_id("plain1").unwrap();
    let plain2 = dom.get_element_by_id("plain2").unwrap();
    let scroller = dom.get_element_by_id("scroller").unwrap();
    let pseudo_host = dom.get_element_by_id("pseudo_host").unwrap();
    let gs = JsState {
        layout_policy: crate::LayoutPolicy::OnDemand,
        viewport: (800.0, 600.0),
        ..Default::default()
    };

    // 1. StyleOnly path (`materialize_shared_styles(shared, None)`) must share
    // every single Arc with `StyleTree::styles()`.
    super::super::layout_run::ensure_styles_needed(&gs, &dom, dom.layout_epoch(), Some(plain1));
    {
        let sessions = gs.incremental_sessions.borrow();
        let tree_styles = sessions
            .main
            .as_ref()
            .expect("main incremental session populated")
            .session
            .styles();
        let sc = gs.style_cache.borrow();
        let (_, cached) = sc.as_ref().expect("style_cache populated");
        assert_eq!(cached.len(), tree_styles.len());
        for (&id, arc) in tree_styles {
            assert!(
                Arc::ptr_eq(arc, &cached[&id]),
                "StyleOnly style_cache must share Arc::ptr_eq with StyleTree::styles() for {id:?}"
            );
        }
    }

    // 2. GeometryOnly layout path (`materialize_shared_styles(shared, Some(solved))`)
    // must keep Arc::ptr_eq for all unannotated nodes and CoW only sparse
    // scrollbar/pseudo-overflow annotated nodes.
    super::super::layout_run::ensure_layout_run(&gs, &dom, dom.layout_epoch());
    {
        let sessions = gs.incremental_sessions.borrow();
        let tree_styles = sessions
            .main
            .as_ref()
            .expect("main incremental session alive")
            .session
            .styles();
        let lc = gs.layout_cache.borrow();
        let (_, run) = lc.as_ref().expect("layout_cache populated");
        let cached = &run.2;
        assert!(
            Arc::ptr_eq(&tree_styles[&plain1], &cached[&plain1]),
            "unannotated #plain1 must share Arc::ptr_eq with StyleTree::styles()"
        );
        assert!(
            Arc::ptr_eq(&tree_styles[&plain2], &cached[&plain2]),
            "unannotated #plain2 must share Arc::ptr_eq with StyleTree::styles()"
        );
        assert!(
            !Arc::ptr_eq(&tree_styles[&scroller], &cached[&scroller]),
            "annotated #scroller must copy-on-write without mutating StyleTree::styles()"
        );
        assert!(tree_styles[&scroller].used_scrollbar.is_none());
        assert!(cached[&scroller].used_scrollbar.is_some());
        assert!(
            !Arc::ptr_eq(&tree_styles[&pseudo_host], &cached[&pseudo_host]),
            "annotated #pseudo_host must copy-on-write without mutating StyleTree::styles()"
        );
        assert!(
            cached[&pseudo_host]
                .pseudos
                .as_ref()
                .and_then(|p| p.overflow_extent)
                .is_some()
        );
    }
}
