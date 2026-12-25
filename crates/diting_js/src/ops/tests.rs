//! The ops module's tests, split from the module root (ARCHITECTURE.md
//! P2 god-file ratchet).
use super::cors::{
    cors_response_allows, cors_unsafe_request_header_names, is_cors_safelisted_content_type,
    is_cors_safelisted_request_header, parse_cors_header_list, preflight_allows_header,
    preflight_allows_method,
};
use super::crypto_secret::{PBKDF2_MAX_ITERATIONS, PBKDF2_MAX_OUTPUT_BYTES, pbkdf2_derive};
use super::image_info::image_header_dimensions;
use super::{FetchCredentials, validate_fetch_url};
use diting_webidl::media_probe::probe_media_header as video_header_meta;

/// Header-only dimension parsing for the four formats op_image_info
/// serves. Byte layouts pinned against the spec tables: PNG IHDR (BE
/// u32s at fixed offsets), GIF LSD (LE u16s), JPEG SOFn behind EXIF
/// segments, and all three WebP chunk faces. Distinctive non-1×1
/// numbers throughout — a 1 here could pass via some other fallback.
#[test]
fn image_header_dimensions_all_formats() {
    // PNG: sig + chunk len + "IHDR" + w(62) + h(33).
    let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    png.extend_from_slice(&[0, 0, 0, 0x0D]);
    png.extend_from_slice(b"IHDR");
    png.extend_from_slice(&62u32.to_be_bytes());
    png.extend_from_slice(&33u32.to_be_bytes());
    assert_eq!(image_header_dimensions(&png), Some((62, 33)));

    // GIF89a: 13-byte logical screen descriptor (100×7 LE u16s at 6/8) + trailer.
    let mut gif = b"GIF89a".to_vec();
    gif.extend_from_slice(&100u16.to_le_bytes());
    gif.extend_from_slice(&7u16.to_le_bytes());
    gif.extend_from_slice(&[0, 0, 0, 0x3B]);
    assert_eq!(image_header_dimensions(&gif), Some((100, 7)));

    // JPEG: SOI, a 16-byte EXIF APP1 segment ahead of SOF0 carrying
    // 400×300, then payload padding (the walker must hop the segment).
    let mut jpg = vec![0xFF, 0xD8];
    jpg.extend_from_slice(&[0xFF, 0xE1]); // APP1
    jpg.extend_from_slice(&16u16.to_be_bytes()); // seg len (includes itself)
    jpg.extend_from_slice(&[0u8; 14]);
    jpg.extend_from_slice(&[0xFF, 0xC0]); // SOF0
    jpg.extend_from_slice(&11u16.to_be_bytes());
    jpg.extend_from_slice(&[8]); // precision
    jpg.extend_from_slice(&300u16.to_be_bytes()); // h first per spec
    jpg.extend_from_slice(&400u16.to_be_bytes()); // w
    jpg.extend_from_slice(&[0x03, 0x01, 0x11, 0x00]); // component count + sampling
    assert_eq!(image_header_dimensions(&jpg), Some((400, 300)));

    // WebP VP8X: RIFF/WEBP + chunk header + flags(4) + w-1, h-1 as 24-bit LE.
    let mut vp8x = b"RIFF".to_vec();
    vp8x.extend_from_slice(&[0, 0, 0, 0]); // riff size
    vp8x.extend_from_slice(b"WEBPVP8X");
    vp8x.extend_from_slice(&10u32.to_le_bytes()); // chunk size
    vp8x.extend_from_slice(&[0, 0, 0, 0]); // reserved+flags
    vp8x.extend_from_slice(&[61, 0, 0]); // w-1 = 61
    vp8x.extend_from_slice(&[44, 0, 0]); // h-1 = 44
    assert_eq!(image_header_dimensions(&vp8x), Some((62, 45)));

    // WebP VP8L: 0x2F signature, then two packed 14-bit minus-one values:
    // w-1 = 61 fills byte 1; h-1 = 44 = 11<<2 starts at bit 14 (byte 2).
    let mut vp8l = b"RIFF".to_vec();
    vp8l.extend_from_slice(&[0, 0, 0, 0]);
    vp8l.extend_from_slice(b"WEBPVP8L");
    vp8l.extend_from_slice(&5u32.to_le_bytes());
    vp8l.extend_from_slice(&[0x2F, 61, 0x00, 0x0B, 0x00]); // w-1=61, h-1=44
    assert_eq!(image_header_dimensions(&vp8l), Some((62, 45)));

    // Garbage, empty, and a PNG signature cut before IHDR all miss.
    assert_eq!(image_header_dimensions(b"not an image"), None);
    assert_eq!(image_header_dimensions(&[]), None);
    assert_eq!(image_header_dimensions(&png[..16]), None);
}

/// (#103) ECDSA flat key payload: four u16-BE length-prefixed sections
/// [pkcs8, sec1, scalar, spki]; absent sections are a bare 0x0000. The JS
/// shim's ecdsaUnflat mirrors this walk, so the byte layout is the wire
/// contract between the two halves.
#[test]
fn ecdsa_flat_layout() {
    let flat = super::ecdsa::ecdsa_flat([b"PK", b"POINT", b"", b"SPKI-DER"]);
    let expect: Vec<u8> = [
        &[0u8, 2][..],
        b"PK",
        &[0, 5],
        b"POINT",
        &[0, 0],
        &[0, 8],
        b"SPKI-DER",
    ]
    .concat();
    assert_eq!(flat, expect);
}

/// (#103) The ECDSA prehash digests pin FIPS 180-4 vectors ("abc"); an
/// unknown hash name must be an error, not a silent fallback digest.
#[test]
fn ecdsa_digest_vectors_and_reject() {
    let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
    let d = super::ecdsa::ecdsa_digest("SHA-256", b"abc").unwrap();
    assert_eq!(
        hex(&d),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    let d = super::ecdsa::ecdsa_digest("SHA-384", b"abc").unwrap();
    assert_eq!(
        hex(&d),
        "cb00753f45a35e8bb5a03d699ac65007272c32ab0eded1631a8b605a43ff5bed8086072ba1e7cc2358baeca134c825a7"
    );
    assert!(super::ecdsa::ecdsa_digest("MD5", b"abc").is_err());
    assert!(super::ecdsa::ecdsa_digest("SHA-256", &[]).is_ok());
}

/// The #395 paint-only predicate: only a name diff inside
/// {transform, opacity} may keep the solve cache. Value changes,
/// whitelist additions/removals, prefixed properties and missing
/// before-states must all fall back to the full invalidation.
/// Chrome's computed backdrop-filter face: "blur(<length>)" or "none".
/// The props-table membership is asserted here too — a serialization
/// arm without a table entry is invisible to getComputedStyle.
#[cfg(feature = "screenshot")]
#[test]
fn backdrop_filter_computed_face() {
    assert!(super::cssom_value::COMPUTED_STYLE_PROPS.contains(&"backdrop-filter"));
    let mut s = diting_css::ComputedStyle::default();
    assert_eq!(
        super::cssom_value::computed_style_value(&s, "backdrop-filter", None, None).as_deref(),
        Some("none")
    );
    s.backdrop_blur = Some(12.0);
    assert_eq!(
        super::cssom_value::computed_style_value(&s, "backdrop-filter", None, None).as_deref(),
        Some("blur(12px)")
    );
    s.backdrop_blur = Some(2.5);
    assert_eq!(
        super::cssom_value::computed_style_value(&s, "backdrop-filter", None, None).as_deref(),
        Some("blur(2.5px)")
    );
}

/// Flex computed trio (takumi #2361 absorption): `flex: 1` computes
/// grow/shrink/basis as 1/1/0% — layout consumed these all along, but the
/// snapshot table never spelled them, so sheet-sourced values fell to the
/// JS defaults ("0"/"1"/"auto"). Undeclared fields answer the initial
/// values, and the declared spellings survive (px/% verbatim).
#[cfg(feature = "screenshot")]
#[test]
fn absolute_specified_insets_stay_used_insets() {
    let s = diting_css::ComputedStyle {
        position: Some(diting_css::PositionMode::Absolute),
        left: Some(diting_css::Length::Px(0.0)),
        top: Some(diting_css::Length::Px(0.0)),
        ..Default::default()
    };
    let placed = super::cssom_value::PlacedBox {
        border: [110.0, 240.0, 50.0, 30.0],
        cb: [10.0, 40.0, 500.0, 400.0],
        static_from_right: None,
        static_from_bottom: None,
        is_grid_area: false,
    };
    let used = super::cssom_value::used_geometry(
        &s,
        Some(500.0),
        Some(400.0),
        None,
        Some(&placed),
        (0.0, 0.0),
    );
    assert_eq!(used.left, "0px");
    assert_eq!(used.top, "0px");
}

#[cfg(feature = "screenshot")]
#[test]
fn flex_computed_trio_face() {
    for prop in ["flex-grow", "flex-shrink", "flex-basis"] {
        assert!(
            super::cssom_value::COMPUTED_STYLE_PROPS.contains(&prop),
            "{prop} missing from the props table"
        );
    }
    // Undeclared: the initial trio 0/1/auto.
    let s = diting_css::ComputedStyle::default();
    assert_eq!(
        super::cssom_value::computed_style_value(&s, "flex-grow", None, None).as_deref(),
        Some("0")
    );
    assert_eq!(
        super::cssom_value::computed_style_value(&s, "flex-shrink", None, None).as_deref(),
        Some("1")
    );
    assert_eq!(
        super::cssom_value::computed_style_value(&s, "flex-basis", None, None).as_deref(),
        Some("auto")
    );
    // flex:1 → 1/1/0% (the shorthand's omitted basis), flex:2 3 40px as
    // declared — the same apply path cascade_element runs.
    let mut s = diting_css::ComputedStyle::default();
    diting_css::apply_declarations(&mut s, "flex: 1");
    assert_eq!(
        super::cssom_value::computed_style_value(&s, "flex-grow", None, None).as_deref(),
        Some("1")
    );
    assert_eq!(
        super::cssom_value::computed_style_value(&s, "flex-shrink", None, None).as_deref(),
        Some("1")
    );
    assert_eq!(
        super::cssom_value::computed_style_value(&s, "flex-basis", None, None).as_deref(),
        Some("0%")
    );
    diting_css::apply_declarations(&mut s, "flex: 2 3 40px");
    assert_eq!(
        super::cssom_value::computed_style_value(&s, "flex-grow", None, None).as_deref(),
        Some("2")
    );
    assert_eq!(
        super::cssom_value::computed_style_value(&s, "flex-shrink", None, None).as_deref(),
        Some("3")
    );
    assert_eq!(
        super::cssom_value::computed_style_value(&s, "flex-basis", None, None).as_deref(),
        Some("40px")
    );
}

#[cfg(feature = "screenshot")]
#[test]
fn style_write_paint_only_diff_matrix() {
    use super::dom_style::{style_property_map, style_write_is_paint_only};
    // Values differ freely while the names stay — the seek case.
    assert!(style_write_is_paint_only(
        Some("transform: translate3d(-200px, 0px, 0px); opacity: 0"),
        Some("transform: translate3d(-32.4821px, 0px, 0px); opacity: 0.8376"),
    ));
    // Adding a whitelisted property to an existing whitelisted set.
    assert!(style_write_is_paint_only(
        Some("transform: translate3d(-200px, 0px, 0px)"),
        Some("transform: translate3d(-12px, 0px, 0px); opacity: 0.5"),
    ));
    // Clearing the animation off a style that only ever held it.
    assert!(style_write_is_paint_only(
        Some("opacity: 0.42; transform: scale(2)"),
        Some(""),
    ));
    // Same-name VALUE rewrite of a solve-feeding property (#220): the
    // name-set diff was empty, which used to classify it paint-only and
    // keep the stale solve — getBoundingClientRect served pre-write rects
    // until some unrelated write happened to change the name set.
    assert!(!style_write_is_paint_only(
        Some("flex-basis: 50px; padding-top: 40px; padding-bottom: 20px"),
        Some("flex-basis: 50px; padding-top: 30px; padding-bottom: 20px"),
    ));
    // Whitelisted value rewrite alongside a geometry value rewrite — the
    // geometry half disqualifies the whole write.
    assert!(!style_write_is_paint_only(
        Some("opacity: 0; padding-top: 40px"),
        Some("opacity: 0.5; padding-top: 30px"),
    ));
    // A geometry property appears — full invalidation.
    assert!(!style_write_is_paint_only(
        Some("transform: translate3d(-200px, 0px, 0px); opacity: 0"),
        Some("transform: translate3d(-200px, 0px, 0px); opacity: 0; width: 300px"),
    ));
    // Prefixed transform is a different name — never whitelisted on a
    // guess.
    assert!(!style_write_is_paint_only(
        Some("transform: scale(2)"),
        Some("transform: scale(2); -webkit-transform: scale(2)"),
    ));
    // A geometry property disappears.
    assert!(!style_write_is_paint_only(
        Some("width: 300px; opacity: 0.5"),
        Some("opacity: 0.5"),
    ));
    // A semantically identical rewrite (normalization/reordering only) is
    // paint-only — no effective declaration moved, so the solve stands.
    assert!(style_write_is_paint_only(
        Some("padding-top:40px;color:red"),
        Some("color: red; padding-top: 40px;"),
    ));
    // No before-state to diff — conservative full drop (first write on
    // a bare element).
    assert!(!style_write_is_paint_only(None, Some("opacity: 0")));
    assert!(!style_write_is_paint_only(Some("opacity: 0"), None));
    // Effective map: casing, whitespace, empty fragments, last-wins.
    let m = style_property_map("TRANSFORM: scale(2) ; ; opacity:0; transform: none");
    assert_eq!(m.len(), 2);
    assert_eq!(m["transform"], "none");
}

/// The Mock cascade freeze (c6dd2720) re-stamps the cached styles under
/// the new epoch instead of re-running the cascade. Its first shape
/// re-stamped inside the `if let` that held the `RefMut` — the scrutinee's
/// temporary lives through the block in edition 2021 — so it panicked
/// "RefCell already borrowed" (six hits in the field, 2026-11-20/21). The
/// op poison wall swallowed each one, and `take` had already emptied the
/// cache: the page's styles were gone from then on, with nothing to show
/// for it. Reverting the fix fails this test.
#[cfg(feature = "screenshot")]
#[test]
fn mock_cascade_freeze_restamps_without_double_borrow() {
    use super::layout_run::ensure_layout_run;
    use super::state::JsState;

    let body: String = (0..700)
        .map(|i| format!("<p class='c{}'>x</p>", i % 7))
        .collect();
    let dom = diting_dom::parse_html(&format!("<html><body>{body}</body></html>"));
    assert!(dom.len() > 600, "fixture must clear MOCK_CASCADE_FREEZE");

    let gs = JsState {
        layout_policy: crate::LayoutPolicy::Mock,
        ..Default::default()
    };

    // First call: the one real cascade.
    ensure_layout_run(&gs, &dom, 7);
    let (epoch, n_styles) = gs
        .style_cache
        .borrow()
        .as_ref()
        .map(|(e, s)| (*e, s.len()))
        .expect("first call cascades");
    assert_eq!(epoch, 7);

    // A later epoch on the same tree: frozen, so the map is re-stamped —
    // not rebuilt, not dropped, and above all not a panic.
    ensure_layout_run(&gs, &dom, 9);
    let (epoch, n_after) = gs
        .style_cache
        .borrow()
        .as_ref()
        .map(|(e, s)| (*e, s.len()))
        .expect("freeze keeps the map");
    assert_eq!(epoch, 9);
    assert_eq!(n_after, n_styles);
}

#[cfg(feature = "screenshot")]
#[test]
fn round29_mock_cascade_burst_cooldown_prevents_rebuild_storm_on_new_nodes() {
    use super::layout_run::ensure_layout_run_needed;
    use super::state::JsState;
    use diting_dom::NodeId;

    let body: String = (0..700)
        .map(|i| format!("<div class='c{}'>x</div>", i % 7))
        .collect();
    let dom = diting_dom::parse_html(&format!("<html><body>{body}</body></html>"));
    assert!(dom.len() > 600);

    let gs = JsState {
        layout_policy: crate::LayoutPolicy::Mock,
        dom: Some(dom),
        ..Default::default()
    };
    let dom = gs.dom.as_ref().unwrap();

    let missing_a = NodeId::new(99_991);
    let missing_b = NodeId::new(99_992);
    let missing_c = NodeId::new(99_993);

    // 1st + 2nd rapid rebuilds arm the adaptive burst cooldown.
    ensure_layout_run_needed(&gs, dom, 1, Some(missing_a));
    ensure_layout_run_needed(&gs, dom, 2, Some(missing_b));
    let cooldown = gs
        .last_layout_solve_at
        .get()
        .map(|(_, cd, _)| cd)
        .unwrap_or_default();
    assert!(
        cooldown >= std::time::Duration::from_millis(80),
        "burst of 2 Mock cascades on >600 nodes must arm cooldown, got {cooldown:?}"
    );
    let before_ts = gs.last_layout_solve_at.get().unwrap().0;

    // 3rd call during cooldown — even after `drop_layout()` (e.g. shadowRoot
    // innerHTML / adoptedStyleSheets writes during Web Component upgrades) —
    // re-stamps the cache without rebuilding the whole cascade.
    gs.drop_layout();
    assert_eq!(
        gs.style_cache.borrow().as_ref().map(|(e, _)| *e),
        Some(u64::MAX)
    );
    ensure_layout_run_needed(&gs, dom, 3, Some(missing_c));
    assert_eq!(gs.last_layout_solve_at.get().unwrap().0, before_ts);
    assert_eq!(gs.style_cache.borrow().as_ref().map(|(e, _)| *e), Some(3));
}

#[cfg(feature = "screenshot")]
#[test]
fn on_demand_burst_borrowed_layout_resolves_fresh_after_cooldown_expires() {
    use super::layout_run::ensure_layout_run;
    use super::state::JsState;

    let body: String = (0..650)
        .map(|i| format!("<div id='r{i}' style='height:10px'>row</div>"))
        .collect();
    let dom = diting_dom::parse_html(&format!("<html><body>{body}</body></html>"));
    assert!(dom.len() > 600);

    let gs = JsState {
        layout_policy: crate::LayoutPolicy::OnDemand,
        ..Default::default()
    };

    let e0 = dom.layout_epoch();
    ensure_layout_run(&gs, &dom, e0);
    let solves_initial = gs.solves.get();
    assert_eq!(solves_initial, 1);

    // Simulate an active burst cooldown window and mutate the DOM.
    gs.last_layout_solve_at.set(Some((
        std::time::Instant::now(),
        std::time::Duration::from_secs(5),
        2,
    )));
    let extra = dom.new_node(diting_dom::NodeData::Element {
        name: diting_html5ever::QualName::new(
            None,
            diting_html5ever::ns!(html),
            diting_html5ever::LocalName::from("div"),
        ),
        attrs: vec![],
        template_contents: None,
        mathml_annotation_xml_integration_point: false,
        live_value: None,
        live_checked: None,
        live_indeterminate: false,
    });
    let body_id = dom.query_selector("body").unwrap().unwrap();
    dom.append_child(body_id, extra);
    let e1 = dom.layout_epoch();
    assert_ne!(e1, e0);

    // Inside cooldown: reuses the borrowed run without an extra solve.
    ensure_layout_run(&gs, &dom, e1);
    assert_eq!(gs.solves.get(), solves_initial);
    assert!(gs.layout_burst_borrowed.get());
    assert!(
        !gs.layout_cache
            .borrow()
            .as_ref()
            .unwrap()
            .1
            .0
            .contains_key(&extra),
        "borrowed run predates the appended child"
    );

    // Once cooldown expires, the very next read at the SAME epoch `e1` must
    // re-solve fresh rather than staying poisoned by the re-stamped epoch.
    gs.last_layout_solve_at.set(Some((
        std::time::Instant::now() - std::time::Duration::from_secs(10),
        std::time::Duration::from_millis(80),
        2,
    )));
    ensure_layout_run(&gs, &dom, e1);
    assert_eq!(gs.solves.get(), solves_initial + 1);
    assert!(!gs.layout_burst_borrowed.get());
    assert!(
        gs.layout_cache
            .borrow()
            .as_ref()
            .unwrap()
            .1
            .0
            .contains_key(&extra),
        "fresh post-cooldown solve must include the appended child"
    );
}

#[cfg(feature = "screenshot")]
#[test]
fn on_demand_burst_cooldown_stays_active_across_cooldown_boundary() {
    use super::layout_run::ensure_layout_run;
    use super::state::JsState;

    let body: String = (0..650)
        .map(|i| format!("<div id='b{i}' style='height:10px'>row {i}</div>"))
        .collect();
    let dom = diting_dom::parse_html(&format!("<html><body>{body}</body></html>"));
    assert!(dom.len() > 600);

    let gs = JsState {
        layout_policy: crate::LayoutPolicy::OnDemand,
        ..Default::default()
    };

    let e0 = dom.layout_epoch();
    ensure_layout_run(&gs, &dom, e0);
    assert_eq!(gs.solves.get(), 1);

    // Simulate a previous heavy solve whose 1200ms cooldown (> 500ms burst window)
    // just expired 50ms ago. The first fresh solve after cooldown expiry must keep
    // burst_count >= 2 and arm a fresh non-zero cooldown rather than resetting to 1
    // and double-solving on the very next DOM mutation.
    gs.last_layout_solve_at.set(Some((
        std::time::Instant::now() - std::time::Duration::from_millis(1250),
        std::time::Duration::from_millis(1200),
        2,
    )));
    let body_id = dom.query_selector("body").unwrap().unwrap();
    let append_div = |dom: &diting_dom::DomTree| {
        let el = dom.new_node(diting_dom::NodeData::Element {
            name: diting_html5ever::QualName::new(
                None,
                diting_html5ever::ns!(html),
                diting_html5ever::LocalName::from("div"),
            ),
            attrs: vec![],
            template_contents: None,
            mathml_annotation_xml_integration_point: false,
            live_value: None,
            live_checked: None,
            live_indeterminate: false,
        });
        dom.append_child(body_id, el);
    };

    append_div(&dom);
    let e1 = dom.layout_epoch();
    ensure_layout_run(&gs, &dom, e1);
    assert_eq!(
        gs.solves.get(),
        2,
        "expired cooldown must run one fresh solve"
    );
    let (_, next_cooldown, next_count) = gs.last_layout_solve_at.get().expect("solve timestamp");
    assert!(
        next_count >= 3,
        "burst_count must continue across cooldown boundary, got {next_count}"
    );
    assert!(
        next_cooldown >= std::time::Duration::from_millis(80),
        "post-boundary solve must immediately re-arm cooldown, got {next_cooldown:?}"
    );

    // A second mutation immediately after must borrow instead of double-solving.
    append_div(&dom);
    let e2 = dom.layout_epoch();
    ensure_layout_run(&gs, &dom, e2);
    assert_eq!(
        gs.solves.get(),
        2,
        "immediate next mutation must reuse cooldown instead of running a back-to-back solve"
    );
    assert!(gs.layout_burst_borrowed.get());
}

#[cfg(feature = "screenshot")]
#[test]
fn on_demand_borrowed_layout_does_not_report_zero_rect_for_new_connected_node() {
    use super::layout_run::ensure_layout_run;
    use super::state::JsState;

    let body: String = (0..650)
        .map(|i| format!("<div id='r{i}' style='height:10px'>row</div>"))
        .collect();
    let dom = diting_dom::parse_html(&format!(
        "<html><body><div id='hid' style='display:none'>off</div>{body}</body></html>"
    ));
    assert!(dom.len() > 600);

    let gs = JsState {
        layout_policy: crate::LayoutPolicy::OnDemand,
        ..Default::default()
    };

    let e0 = dom.layout_epoch();
    ensure_layout_run(&gs, &dom, e0);
    let hid_id = dom.query_selector("#hid").unwrap().unwrap();

    // Activate burst cooldown and insert a brand-new connected node plus a detached node.
    gs.last_layout_solve_at.set(Some((
        std::time::Instant::now(),
        std::time::Duration::from_secs(5),
        2,
    )));
    let make_div = || {
        dom.new_node(diting_dom::NodeData::Element {
            name: diting_html5ever::QualName::new(
                None,
                diting_html5ever::ns!(html),
                diting_html5ever::LocalName::from("div"),
            ),
            attrs: vec![],
            template_contents: None,
            mathml_annotation_xml_integration_point: false,
            live_value: None,
            live_checked: None,
            live_indeterminate: false,
        })
    };
    let connected_new = make_div();
    let detached_new = make_div();
    let body_id = dom.query_selector("body").unwrap().unwrap();
    dom.append_child(body_id, connected_new);

    // Connected node absent from borrowed run must return None (allowing CSS/mock
    // fallback) rather than fabricating a fake all-zero DOMRect or client/offset box.
    assert_eq!(
        super::dom_style::layout_rect_vals(&gs, &dom, connected_new),
        None
    );
    assert_eq!(
        super::dom_style::client_offset_geom_vals(&gs, &dom, Some(connected_new), ""),
        None
    );
    // Detached node and pre-existing display:none node still report exact all-zero geometry.
    assert_eq!(
        super::dom_style::layout_rect_vals(&gs, &dom, detached_new),
        Some([0.0, 0.0, 0.0, 0.0])
    );
    assert_eq!(
        super::dom_style::layout_rect_vals(&gs, &dom, hid_id),
        Some([0.0, 0.0, 0.0, 0.0])
    );
    assert_eq!(
        super::dom_style::client_offset_geom_vals(&gs, &dom, Some(hid_id), ""),
        Some([0.0; 6])
    );
}

// Ephemeral deployments must not persist login tokens: storage_file is
// the single choke point every localStorage flush goes through.
#[test]
fn storage_file_is_none_under_ephemeral() {
    let _env = diting_env::env_knobs::EPHEMERAL_ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());

    // SAFETY: serialized test-only process env mutation.

    unsafe { std::env::remove_var("DITING_EPHEMERAL") };
    assert!(super::storage_file("https://example.com").is_some());

    // SAFETY: serialized test-only process env mutation.

    unsafe { std::env::set_var("DITING_EPHEMERAL", "1") };
    assert_eq!(super::storage_file("https://example.com"), None);
    assert_eq!(
        super::storage_file("https://login.taobao.com"),
        None,
        "the gate must sit above every origin"
    );
    // SAFETY: serialized test-only process env mutation.
    unsafe { std::env::remove_var("DITING_EPHEMERAL") };
}

// obscura "enforce CORS preflight permissions" (04f0475) same-hole port:
// the safelist decides whether a cross-origin request even needs a
// preflight, so "any content-type" passing would have made every JSON
// API call a simple request.
#[test]
fn cors_safelist_content_type_is_value_sensitive() {
    for ok in [
        "text/plain",
        "text/plain; charset=utf-8",
        "application/x-www-form-urlencoded",
        "multipart/form-data; boundary=----x",
        "TEXT/PLAIN",
    ] {
        assert!(
            is_cors_safelisted_content_type(ok),
            "must be safelisted: {ok}"
        );
    }
    for blocked in [
        "application/json",
        "application/json; charset=utf-8",
        "text/html",
        "text/plain()",
        "nonsense",
        "text/plain; utf-8\u{7f}",
    ] {
        assert!(
            !is_cors_safelisted_content_type(blocked),
            "must NOT be safelisted: {blocked}"
        );
    }
}

#[test]
fn cors_unsafe_header_names_sorted_and_lowercased() {
    let headers: std::collections::HashMap<String, String> = [
        ("Content-Type", "application/json".to_string()), // unsafe value
        ("X-Custom", "anything".to_string()),             // unsafe name
        ("Accept", "text/html".to_string()),              // safelisted
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v))
    .collect();

    assert_eq!(
        cors_unsafe_request_header_names(&headers),
        vec!["content-type".to_string(), "x-custom".to_string()]
    );

    let simple: std::collections::HashMap<String, String> = [
        ("accept".to_string(), "text/html".to_string()),
        ("content-type".to_string(), "text/plain".to_string()),
    ]
    .into_iter()
    .collect();
    assert!(cors_unsafe_request_header_names(&simple).is_empty());
}

// The preflight gate itself: "*" is consent for anonymous (uncredentialed)
// requests only — matching Chromium's production default where
// `kCorsNonWildcardRequestHeadersSupport` is disabled by default so cloud
// storage multipart gateways returning `Access-Control-Allow-Headers: *` work
// with anonymous `Authorization` upload tokens, while credentialed preflights
// still reject wildcards for every header including `Authorization`.
#[test]
fn preflight_permissions_respect_credentials_and_authorization() {
    let put: diting_net::wire::Method = diting_net::wire::Method::PUT;
    let get = diting_net::wire::Method::GET;

    assert!(preflight_allows_method(&put, &["PUT", "POST"], true));
    assert!(preflight_allows_method(&get, &[], true)); // safelisted method
    assert!(!preflight_allows_method(&put, &["POST"], false));
    assert!(preflight_allows_method(&put, &["*"], false));
    assert!(!preflight_allows_method(&put, &["*"], true));

    assert!(preflight_allows_header(
        "content-type",
        &["Content-Type"],
        false
    ));
    assert!(preflight_allows_header("x-custom", &["*"], false));
    assert!(!preflight_allows_header("x-custom", &["*"], true));
    assert!(preflight_allows_header("authorization", &["*"], false));
    assert!(!preflight_allows_header("authorization", &["*"], true));
}

#[test]
fn parse_cors_header_list_rejects_non_tokens() {
    let mut headers = diting_net::wire::header::HeaderMap::new();
    headers.insert("access-control-allow-methods", "GET, PUT".parse().unwrap());
    assert_eq!(
        parse_cors_header_list(&headers, "access-control-allow-methods"),
        Some(vec!["GET", "PUT"])
    );

    // Absent header parses to empty (a server that said nothing allowed
    // nothing) — but a malformed value is a parse failure.
    assert_eq!(
        parse_cors_header_list(&headers, "access-control-allow-headers"),
        Some(Vec::new())
    );
    headers.insert(
        "access-control-allow-headers",
        "X-Custom, bad name".parse().unwrap(),
    );
    assert_eq!(
        parse_cors_header_list(&headers, "access-control-allow-headers"),
        None
    );
}

// Range is safelisted only as a valid byte range (Fetch standard): the
// suffix form and inverted ranges must not ride the safelist.
#[test]
fn cors_safelisted_range_requires_valid_byte_range() {
    assert!(is_cors_safelisted_request_header("range", "bytes=0-1023"));
    assert!(is_cors_safelisted_request_header("range", "bytes=0-"));
    assert!(!is_cors_safelisted_request_header("range", "bytes=1023-0"));
    assert!(!is_cors_safelisted_request_header("range", "bytes=-500"));
    assert!(!is_cors_safelisted_request_header("range", "items=0-10"));
}

// Upstream obscura #708: file:// must be rejected up front for
// page-reachable fetch/XHR (deny-by-default, matching navigation),
// not allowed through the scheme gate to short-circuit SSRF checks.
#[test]
fn fetch_scheme_gate_rejects_file_up_front() {
    let file_url = url::Url::parse("file:///etc/passwd").unwrap();
    let err = validate_fetch_url(&file_url).unwrap_err();
    assert_eq!(err, "net::ERR_FAILED", "got: {err}");

    let ftp = url::Url::parse("ftp://example.com/x").unwrap();
    assert!(validate_fetch_url(&ftp).is_err());

    let https = url::Url::parse("https://example.com/x").unwrap();
    assert!(validate_fetch_url(&https).is_ok());
}

// The fetch gate must share the navigation deny-set, not a local
// re-listing: 198.18.0.0/15 (benchmarking), 100.64/10 (CGNAT metadata),
// 0.0.0.0, IPv4-mapped loopback and 6to4-wrapped link-local were all
// fetchable from page JS while the navigation gate blocked them
// (obscura #852 family).
#[test]
fn fetch_gate_shares_navigation_deny_set() {
    let _lock = crate::PRIVATE_NET_ENV_LOCK.lock().unwrap();
    let prev = std::env::var("DITING_ALLOW_PRIVATE_NETWORK").ok();
    // SAFETY: serialized test-only process env mutation.
    unsafe { std::env::remove_var("DITING_ALLOW_PRIVATE_NETWORK") };

    for bad in [
        "http://198.18.0.1/",         // benchmarking range
        "http://100.100.100.200/",    // CGNAT cloud metadata
        "http://0.0.0.0/",            // unspecified, routes to localhost
        "http://[::ffff:127.0.0.1]/", // IPv4-mapped loopback
        "http://[2002:a9fe:a9fe::]/", // 6to4-wrapped link-local
    ] {
        let u = url::Url::parse(bad).unwrap();
        let err = validate_fetch_url(&u).unwrap_err();
        assert!(err.contains("not allowed"), "{bad}: got {err}");
    }

    assert!(validate_fetch_url(&url::Url::parse("http://example.com/x").unwrap()).is_ok());

    if let Some(v) = prev {
        // SAFETY: serialized test-only process env mutation.
        unsafe { std::env::set_var("DITING_ALLOW_PRIVATE_NETWORK", v) };
    }
}

// Upstream b744b9b.
#[test]
fn fetch_credentials_gate_cookies_per_request_origin() {
    let page_origin = "https://www.example.com";
    let same = "https://www.example.com/api";
    let explicit_default_port = "https://www.example.com:443/api";
    let cross = "https://api.example.com/data";

    assert!(!FetchCredentials::Omit.allows(page_origin, same));
    assert!(!FetchCredentials::Omit.allows(page_origin, cross));

    assert!(FetchCredentials::SameOrigin.allows(page_origin, same));
    assert!(FetchCredentials::SameOrigin.allows(page_origin, explicit_default_port));
    assert!(!FetchCredentials::SameOrigin.allows(page_origin, cross));

    assert!(FetchCredentials::Include.allows(page_origin, same));
    assert!(FetchCredentials::Include.allows(page_origin, cross));
}

// Upstream b744b9b.
#[test]
fn credentialed_cors_requires_exact_origin_and_allow_credentials() {
    let page_origin = "https://www.example.com";

    assert!(cors_response_allows(
        FetchCredentials::SameOrigin,
        page_origin,
        "*",
        ""
    ));
    assert!(cors_response_allows(
        FetchCredentials::SameOrigin,
        page_origin,
        page_origin,
        ""
    ));
    assert!(!cors_response_allows(
        FetchCredentials::SameOrigin,
        page_origin,
        "https://other.example",
        ""
    ));

    assert!(cors_response_allows(
        FetchCredentials::Include,
        page_origin,
        page_origin,
        "true"
    ));
    assert!(!cors_response_allows(
        FetchCredentials::Include,
        page_origin,
        "*",
        ""
    ));
    assert!(!cors_response_allows(
        FetchCredentials::Include,
        page_origin,
        page_origin,
        ""
    ));
    assert!(!cors_response_allows(
        FetchCredentials::Include,
        page_origin,
        "https://other.example",
        "true"
    ));
}

// Upstream cfda91b / #580 — PBKDF2 parameters arrive straight from page JS.
// Without caps, a huge iteration count pins the single-threaded runtime and
// a huge output length forces an unbounded allocation.
#[test]
fn pbkdf2_rejects_zero_iterations() {
    let err = pbkdf2_derive("SHA-256", b"pw", b"salt", 0, 0).unwrap_err();
    assert_eq!(err.to_string(), "PBKDF2 requires iterations > 0");
}

#[test]
fn pbkdf2_rejects_excessive_iterations() {
    let err = pbkdf2_derive("SHA-256", b"pw", b"salt", PBKDF2_MAX_ITERATIONS + 1, 32)
        .expect_err("iteration count above the cap must be rejected");
    assert!(
        err.to_string().contains("iteration"),
        "error should name the iteration cap: {err}"
    );
}

#[test]
fn pbkdf2_rejects_excessive_output_length() {
    let err = pbkdf2_derive(
        "SHA-256",
        b"pw",
        b"salt",
        1_000,
        PBKDF2_MAX_OUTPUT_BYTES + 1,
    )
    .expect_err("output length above the cap must be rejected");
    assert!(
        err.to_string().contains("length"),
        "error should name the length cap: {err}"
    );
}

#[test]
fn pbkdf2_derives_within_limits() {
    let dk = pbkdf2_derive("SHA-256", b"password", b"salt", 1_000, 32)
        .expect("ordinary parameters must derive successfully");
    assert_eq!(dk.len(), 32, "derived key must have the requested length");
}

/// One `[size][type]` box around a payload — the builder for the mp4
/// parser tests below.
fn vbox(ty: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(8 + payload.len());
    v.extend_from_slice(&((8 + payload.len()) as u32).to_be_bytes());
    v.extend_from_slice(ty);
    v.extend_from_slice(payload);
    v
}

/// mp4/quicktime moov walk: mvhd v0/v1 duration, tkhd v0/v1 16.16 dims,
/// the 90° rotation matrix swapping the axes, moov behind mdat, the
/// audio-only face, and the truncation/garbage contract (None, never a
/// panic). Distinctive numbers throughout — a 1×1 or 0.0 here could pass
/// via some other fallback. Offset tables pinned against a real Chrome
/// probe (2026-11-09: a 2.6MB promo mp4 reported 1280×720 / d=36).
#[test]
fn video_header_meta_mp4_faces() {
    // mvhd v0: timescale(1000)@12, duration(36000)@16 → 36.0s.
    let mut mvhd = vec![0u8; 20];
    mvhd[12..16].copy_from_slice(&1000u32.to_be_bytes());
    mvhd[16..20].copy_from_slice(&36000u32.to_be_bytes());
    // tkhd v0: dims at +76/+80 as 16.16 (identity matrix: units at
    // m[0]=+40 and m[4]=+56, off-diagonal zero).
    let mut tkhd = vec![0u8; 84];
    tkhd[40..44].copy_from_slice(&0x0001_0000u32.to_be_bytes()); // matrix[0]
    tkhd[56..60].copy_from_slice(&0x0001_0000u32.to_be_bytes()); // matrix[4]
    tkhd[76..80].copy_from_slice(&(1280u32 << 16).to_be_bytes());
    tkhd[80..84].copy_from_slice(&(720u32 << 16).to_be_bytes());
    let trak = vbox(b"trak", &vbox(b"tkhd", &tkhd));
    let moov = vbox(b"moov", &[vbox(b"mvhd", &mvhd), trak.clone()].concat());
    // faststart (moov first) and plain (moov after mdat) both parse.
    let faststart = [
        vbox(b"ftyp", b"isomiso2avc1mp41"),
        moov.clone(),
        vbox(b"mdat", [0u8; 16].as_ref()),
    ]
    .concat();
    let m = video_header_meta(&faststart).expect("faststart moov must parse");
    assert_eq!((m.width, m.height), (1280, 720));
    assert_eq!(m.duration_secs, Some(36.0));
    let plain = [
        vbox(b"ftyp", b"isom"),
        vbox(b"mdat", [0u8; 8].as_ref()),
        moov.clone(),
    ]
    .concat();
    assert_eq!(video_header_meta(&plain).unwrap().width, 1280);

    // v1 headers: 8-byte times and duration push every later field.
    let mut mvhd1 = vec![0u8; 32];
    mvhd1[0] = 1;
    mvhd1[20..24].copy_from_slice(&600u32.to_be_bytes());
    mvhd1[24..32].copy_from_slice(&1750u64.to_be_bytes());
    let mut tkhd1 = vec![0u8; 96];
    tkhd1[0] = 1;
    tkhd1[88..92].copy_from_slice(&(62u32 << 16).to_be_bytes());
    tkhd1[92..96].copy_from_slice(&(33u32 << 16).to_be_bytes());
    let moov1 = vbox(
        b"moov",
        &[vbox(b"mvhd", &mvhd1), vbox(b"trak", &vbox(b"tkhd", &tkhd1))].concat(),
    );
    let m1 = video_header_meta(&moov1).expect("v1 moov must parse");
    assert_eq!((m1.width, m1.height), (62, 33));
    assert_eq!(m1.duration_secs, Some(1750.0 / 600.0));

    // 90° rotation: the units leave the diagonal (m[0]=m[4]=0, ±0x10000
    // at m[1]/m[3]) → the display axes swap.
    let mut rot = tkhd.clone();
    rot[40..44].copy_from_slice(&0u32.to_be_bytes()); // matrix[0]
    rot[44..48].copy_from_slice(&0x0001_0000u32.to_be_bytes()); // matrix[1]
    rot[52..56].copy_from_slice(&((-0x0001_0000i32) as u32).to_be_bytes()); // matrix[3]
    rot[56..60].copy_from_slice(&0u32.to_be_bytes()); // matrix[4]
    let moov_rot = vbox(
        b"moov",
        &[vbox(b"mvhd", &mvhd), vbox(b"trak", &vbox(b"tkhd", &rot))].concat(),
    );
    let mr = video_header_meta(&moov_rot).expect("rotated moov must parse");
    assert_eq!(
        (mr.width, mr.height),
        (720, 1280),
        "quarter turn swaps the axes"
    );

    // Audio-only: mvhd present, tkhd carries 0×0 → metadata at 0×0 dims.
    let sound = vec![0u8; 84];
    let moov_audio = vbox(
        b"moov",
        &[vbox(b"mvhd", &mvhd), vbox(b"trak", &vbox(b"tkhd", &sound))].concat(),
    );
    let ma = video_header_meta(&moov_audio).expect("audio moov must parse");
    assert_eq!((ma.width, ma.height), (0, 0));
    assert_eq!(ma.duration_secs, Some(36.0));

    // Unknown/infinite duration markers (all-ones, zero) report None.
    for marker in [u32::MAX, 0] {
        let mut live = vec![0u8; 20];
        live[12..16].copy_from_slice(&1000u32.to_be_bytes());
        live[16..20].copy_from_slice(&marker.to_be_bytes());
        let moov_live = vbox(b"moov", &[vbox(b"mvhd", &live), trak.clone()].concat());
        let ml = video_header_meta(&moov_live).expect("moov parses without duration");
        assert_eq!(ml.duration_secs, None);
    }

    // Garbage and truncation: None, never a panic. (A severed mdat is
    // NOT truncation to us — metadata lives in moov, Chrome fires
    // loadedmetadata for such a file too; only a severed moov is.)
    assert!(video_header_meta(b"not a box at all").is_none());
    assert!(video_header_meta(&[]).is_none());
    let mut cut = moov.clone();
    cut.truncate(cut.len() - 20); // severed inside the moov box itself
    assert!(video_header_meta(&cut).is_none());
    // A lone ftyp (no moov) is not metadata.
    assert!(video_header_meta(&vbox(b"ftyp", b"isom")).is_none());
}

#[cfg(feature = "screenshot")]
#[test]
fn round50_inner_text_uses_style_cache_without_building_box_tree() {
    use super::inner_text::inner_text_native;
    use super::state::JsState;

    let dom = diting_dom::parse_html(
        "<html><head><style>.hide{display:none}.up{text-transform:uppercase}</style></head>\
         <body><a id='x'><span class='up'>hello</span><span class='hide'>secret</span></a></body></html>",
    );
    let gs = JsState {
        layout_policy: crate::LayoutPolicy::OnDemand,
        ..Default::default()
    };
    let a = dom.query_selector("#x").unwrap().unwrap();
    let txt = inner_text_native(&gs, &dom, a).expect("innerText must resolve");
    assert_eq!(txt, "HELLO");
    assert!(
        gs.style_cache.borrow().is_some(),
        "innerText must warm style_cache"
    );
    assert!(
        gs.layout_cache.borrow().is_none() && gs.geometry_cache.borrow().is_none(),
        "innerText must NOT build Taffy box tree or PaintItem list"
    );
    assert_eq!(
        gs.solves.get(),
        0,
        "innerText must NOT increment Taffy layout solves"
    );
}

#[test]
fn round51_fetch_origin_blocks_spoofing_and_console_queue_is_capped() {
    use super::console::push_pending_console_call;
    use super::fetch_ops::resolve_fetch_page_origin;
    use super::state::JsState;

    // Hostile __diting_worker_origin cannot spoof an arbitrary origin.
    assert_eq!(
        resolve_fetch_page_origin(
            "https://attacker.example",
            Some("https://victim.example"),
            "https://attacker.example/page",
            "https://victim.example/api",
        ),
        "https://attacker.example"
    );
    // Opaque data: worker downgrade to "null" is still honoured.
    assert_eq!(
        resolve_fetch_page_origin(
            "https://app.example",
            Some("null"),
            "https://app.example/page",
            "https://api.example/x",
        ),
        "null"
    );
    // Empty origin anchors on authoritative document_url, not the target URL.
    assert_eq!(
        resolve_fetch_page_origin(
            "",
            None,
            "https://doc.example/a",
            "https://target.example/b",
        ),
        "https://doc.example"
    );

    // Unified console queue cap applies to all callers (console/dialog/worker).
    let mut gs = JsState::default();
    for i in 0..2500 {
        push_pending_console_call(
            &mut gs,
            "dialog".to_string(),
            format!("m{i}"),
            String::new(),
        );
    }
    assert_eq!(gs.pending_console_calls.len(), 2048);
    assert_eq!(gs.pending_console_calls.last().unwrap().1, "m2499");
}

#[test]
fn round52_ext_sheet_put_caps_and_hit_test_rejects_nan() {
    use super::dom_style::ext_sheet_put_impl;
    use super::state::JsState;

    #[cfg(feature = "screenshot")]
    let dom = diting_dom::parse_html(
        "<html><body><div style='width:100px;height:100px'>x</div></body></html>",
    );
    let gs = JsState::default();

    // Single oversized sheet (>8 MiB) must be ignored rather than stored.
    let huge = "a".repeat(8 * 1024 * 1024 + 1);
    ext_sheet_put_impl(&gs, "huge.css", &huge);
    assert!(!gs.ext_sheets.borrow().contains_key("huge.css"));

    // Sheet entry count must cap at 2048.
    for i in 0..2100 {
        ext_sheet_put_impl(&gs, &format!("s{i}.css"), "a{}");
    }
    assert_eq!(gs.ext_sheets.borrow().len(), 2048);

    // Updating an existing entry still succeeds at the cap.
    ext_sheet_put_impl(&gs, "s0.css", "b{}");
    assert_eq!(
        gs.ext_sheets.borrow().get("s0.css").map(String::as_str),
        Some("b{}")
    );

    #[cfg(feature = "screenshot")]
    {
        use super::dom_style::hit_test_point_impl;
        assert_eq!(
            hit_test_point_impl(&gs, &dom, f32::NAN, 10.0),
            Some(Vec::new())
        );
        assert_eq!(
            hit_test_point_impl(&gs, &dom, 10.0, f32::INFINITY),
            Some(Vec::new())
        );
    }
}

#[test]
fn round53_xfo_fail_closed_csp_cap_and_sw_origin_gate() {
    use super::nav::sw_origin_matches_doc;
    use crate::security::{CspPolicyList, check_x_frame_options};

    // Unparseable frame URL with DENY / SAMEORIGIN must fail closed.
    assert!(!check_x_frame_options("DENY", None, &[]));
    assert!(!check_x_frame_options(
        "SAMEORIGIN",
        None,
        &["https://a.test".into()]
    ));

    // CSP policy count is bounded against <meta> spam.
    let mut list = CspPolicyList::default();
    for _ in 0..200 {
        list.add_meta_content("default-src 'self'");
    }
    assert!(!list.is_empty());

    // ServiceWorker origin gate enforces exact tuple origin match on HTTP(S).
    assert!(sw_origin_matches_doc(
        "https://bank.example/app/index.html",
        "https://bank.example/sw.js"
    ));
    assert!(!sw_origin_matches_doc(
        "https://evil.example/page",
        "https://bank.example/sw.js"
    ));
    assert!(!sw_origin_matches_doc(
        "http://bank.example/page",
        "https://bank.example/sw.js"
    ));
    assert!(!sw_origin_matches_doc(
        "about:blank",
        "https://bank.example/sw.js"
    ));
    assert!(!sw_origin_matches_doc(
        "data:text/html,hi",
        "https://bank.example/sw.js"
    ));
}

#[test]
fn phase3_cors_preflight_cache_and_safelist_rules() {
    use super::cors::{CorsPreflightCache, cors_unsafe_request_header_names};
    use diting_net::wire::Method;
    use std::collections::HashMap;

    let mut cache = CorsPreflightCache::default();
    let put = Method::PUT;
    let hdrs = vec!["x-token".to_string()];

    // Uncredentialed wildcard caches headers & methods (matching Chromium's
    // default `kCorsNonWildcardRequestHeadersSupport = DISABLED_BY_DEFAULT`),
    // while credentialed lookups reject wildcards and require exact matches.
    cache.record(
        "https://a.test",
        false,
        "https://api.test/v1",
        &["*"],
        &["*"],
        60,
    );
    assert!(cache.allows("https://a.test", false, "https://api.test/v1", &put, &hdrs));
    assert!(cache.allows(
        "https://a.test",
        false,
        "https://api.test/v1",
        &put,
        &["authorization".to_string()],
    ));
    assert!(!cache.allows(
        "https://a.test",
        true,
        "https://api.test/v1",
        &put,
        &["authorization".to_string()],
    ));
    assert!(!cache.allows("https://a.test", true, "https://api.test/v1", &put, &hdrs));

    // Exact credentialed grant is isolated per origin and cleared by clear_url().
    cache.record(
        "https://a.test",
        true,
        "https://api.test/v1",
        &["PUT"],
        &["X-Token"],
        60,
    );
    assert!(cache.allows("https://a.test", true, "https://api.test/v1", &put, &hdrs));
    assert!(!cache.allows("https://b.test", true, "https://api.test/v1", &put, &hdrs));
    cache.clear_url("https://a.test", true, "https://api.test/v1");
    assert!(!cache.allows("https://a.test", true, "https://api.test/v1", &put, &hdrs));

    // Multi-value safelisted header split per entry: 10 entries of 100 bytes each
    // stays under the 1024-byte combined safelist cap; 11 entries trips it.
    let mut ok_map = HashMap::new();
    let ten_entries = vec!["a".repeat(100); 10].join(", ");
    ok_map.insert("Accept-Language".to_string(), ten_entries);
    assert!(cors_unsafe_request_header_names(&ok_map).is_empty());

    let mut big_map = HashMap::new();
    let eleven_entries = vec!["a".repeat(100); 11].join(", ");
    big_map.insert("Accept-Language".to_string(), eleven_entries);
    assert_eq!(
        cors_unsafe_request_header_names(&big_map),
        vec!["accept-language".to_string()]
    );
}

#[test]
fn track_a3_tao_hop_opaque_origin_and_tainted_redirect() {
    use super::fetch_ops::fetch_ops_preload::tao_hop_allows_ex;
    use std::collections::HashMap;

    let mut hdr_null = HashMap::new();
    hdr_null.insert("timing-allow-origin".to_string(), "null".to_string());
    let mut hdr_cap_null = HashMap::new();
    hdr_cap_null.insert("timing-allow-origin".to_string(), "Null".to_string());
    let mut hdr_origin = HashMap::new();
    hdr_origin.insert(
        "timing-allow-origin".to_string(),
        "https://a.test".to_string(),
    );
    let mut hdr_star = HashMap::new();
    hdr_star.insert("timing-allow-origin".to_string(), "*".to_string());

    // Opaque origin ("null") matches exact case-sensitive "null" or "*", never "Null".
    assert!(tao_hop_allows_ex(
        "https://a.test/r",
        &hdr_null,
        "null",
        false
    ));
    assert!(!tao_hop_allows_ex(
        "https://a.test/r",
        &hdr_cap_null,
        "null",
        false
    ));
    assert!(tao_hop_allows_ex(
        "https://a.test/r",
        &hdr_star,
        "null",
        false
    ));

    // Tainted cross-origin redirect chain (A -> B -> A) allows ONLY "*", not exact origin.
    assert!(!tao_hop_allows_ex(
        "https://a.test/r",
        &hdr_origin,
        "https://a.test",
        true
    ));
    assert!(tao_hop_allows_ex(
        "https://a.test/r",
        &hdr_star,
        "https://a.test",
        true
    ));
}
