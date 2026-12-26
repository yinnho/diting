// Colocated contract suite — split out of the god file (ratchet).
use super::*;

// ---- @container parsing (moli#282) ----

#[test]
fn container_rules_parse_out_of_the_plain_pool() {
    let (plain, _kf, containers) = parse_stylesheet_full(
        ".a { color: red } \
         @container (min-width: 200px) { .b { color: blue } } \
         @container side (width >= 300px) { .c { color: green } } \
         @media (min-width: 1px) { @container (max-width: 50px) { .e { color: pink } } }",
        (1000.0, 800.0),
        CssMediaType::Screen,
        &MediaOverrides::default(),
    );
    assert_eq!(plain.len(), 1, "only the base rule stays in the plain pool");
    assert_eq!(plain[0].selector, ".a");
    assert_eq!(
        containers.len(),
        3,
        "@container nested in a PASSING @media still lands"
    );
    let [unnamed, named, in_media] = &containers[..] else {
        panic!()
    };

    assert_eq!(unnamed.name, None);
    let cond = unnamed.condition.as_ref().unwrap();
    assert_eq!(cond.0.len(), 1);
    assert_eq!(cond.0[0].cmp, ContainerCmp::Ge);
    assert_eq!(cond.0[0].axis, ContainerAxis::Width);
    assert_eq!(cond.0[0].px, 200.0);
    assert_eq!(unnamed.rules.len(), 1);
    assert_eq!(unnamed.rules[0].selector, ".b");

    assert_eq!(named.name.as_deref(), Some("side"));
    let cond = named.condition.as_ref().unwrap();
    assert_eq!(
        cond.0[0].cmp,
        ContainerCmp::Ge,
        "reversed operands flip the comparison"
    );
    assert_eq!(cond.0[0].px, 300.0);

    let cond = in_media.condition.as_ref().unwrap();
    assert_eq!(cond.0[0].cmp, ContainerCmp::Le);
    assert_eq!(cond.0[0].px, 50.0);
}

#[test]
fn container_unparseable_condition_drops_the_whole_rule() {
    // v1: size-range triples and style queries do not parse — the arm
    // must NEVER match, so the rule leaves no trace (an "always match"
    // fallback would style things the author never asked for).
    let (plain, _kf, containers) = parse_stylesheet_full(
        "@container (400px <= width <= 600px) { .d { color: black } } \
         @container style(--accent: yes) { .f { color: white } } \
         @container (width: 123px) { .g { color: gray } }",
        (1000.0, 800.0),
        CssMediaType::Screen,
        &MediaOverrides::default(),
    );
    assert!(plain.is_empty());
    assert_eq!(
        containers.len(),
        1,
        "triple and style query drop; the colon form survives"
    );
    let cond = containers[0].condition.as_ref().unwrap();
    assert_eq!(cond.0[0].cmp, ContainerCmp::Eq);
    assert_eq!(cond.0[0].px, 123.0);
}

#[test]
fn container_nested_and_composes_conditions() {
    let (_plain, _kf, containers) = parse_stylesheet_full(
        "@container (min-width: 100px) { \
           @container (max-width: 400px) { .h { color: red } } \
         }",
        (1000.0, 800.0),
        CssMediaType::Screen,
        &MediaOverrides::default(),
    );
    assert_eq!(
        containers.len(),
        1,
        "the nested spelling flattens to one rule"
    );
    let cond = containers[0].condition.as_ref().unwrap();
    assert_eq!(cond.0.len(), 2, "outer and inner conditions AND-compose");
    assert!(cond.matches(250.0, 600.0));
    assert!(!cond.matches(50.0, 600.0), "below the outer min");
    assert!(!cond.matches(500.0, 600.0), "above the inner max");
}

#[test]
fn container_condition_matches_and_semantics() {
    let cond = parse_container_condition("(min-width: 100px) and (max-height: 50px)").unwrap();
    assert_eq!(cond.0.len(), 2);
    assert!(cond.matches(100.0, 50.0), "boundaries are inclusive");
    assert!(!cond.matches(99.0, 50.0));
    assert!(!cond.matches(100.0, 51.0));
    let eq = parse_container_condition("(width: 200px)").unwrap();
    assert!(eq.matches(200.0, 999.0));
    assert!(!eq.matches(201.0, 999.0));
    // A bare `(width)` query or an empty condition is unparseable here.
    assert!(parse_container_condition("(width)").is_none());
    assert!(parse_container_condition("").is_none());
}

// ---- stylesheet parsing ----

#[test]
fn custom_property_braces_do_not_reflatten_forever() {
    // globo.com 2026-11-23 native stack overflow: a nested rule whose
    // prelude starts with `--` makes flatten re-emit the braces into a
    // declaration (`div { --a { color: red } }` → `div{--a{color: red};}`),
    // and the parser's flatten reparse saw `{` in decls again and called
    // flatten on its own output — a fixed point, ~700k native frames, the
    // v8-page thread's 32MB stack gone. The reparse now runs with flatten
    // disabled, so the braces land as literal declaration text.
    let rules = parse_stylesheet("div { --a { color: red } }");
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0].selector, "div");
    assert!(rules[0].declarations.contains("--a"));

    // Same poison inside a group rule: the @media body is fresh text, so
    // flatten may run there once — but its output must not loop.
    let rules = parse_stylesheet("@media screen { div { --a { c: red } span { c: blue } } }");
    assert!(rules.iter().any(|r| r.selector == "div"));
    assert!(rules.iter().any(|r| r.selector.contains("span")));

    // Ordinary nesting still desugars after the fix.
    let rules = parse_stylesheet("div { span { color: blue } color: red; }");
    assert!(rules.iter().any(|r| r.selector == "div"
        && r.declarations.contains("color")
        && r.declarations.contains("red")));
    assert!(
        rules
            .iter()
            .any(|r| r.selector.contains(":is(div)") && r.selector.contains("span"))
    );
}

#[test]
fn pathological_nesting_caps_instead_of_blowing_the_stack() {
    // Two adversarial shapes, both one native frame per level on the old
    // code: @media nested 5000 deep (parser recursion) and selector nesting
    // 5000 deep (flatten recursion). The caps turn them into drops; the
    // test process surviving at all is the assertion.
    let mut media = String::new();
    for _ in 0..5000 {
        media.push_str("@media screen{");
    }
    media.push_str("a{color:red}");
    for _ in 0..5000 {
        media.push('}');
    }
    assert!(parse_stylesheet(&media).is_empty());

    let mut nest = String::from("a{");
    for _ in 0..5000 {
        nest.push_str("a{");
    }
    nest.push_str("color:red");
    for _ in 0..5001 {
        nest.push('}');
    }
    let rules = parse_stylesheet(&nest);
    assert!(rules.is_empty() || rules.len() == 1);
}

#[test]
fn grid_areas_minmax_and_shorthand_parse() {
    // Vector 2022's scaffold: minmax + rem tracks, the rows/columns
    // shorthand, the areas matrix, and named-area item placement.
    let mut s = ComputedStyle::default();
    apply_declarations(
        &mut s,
        "grid-template-columns: 11.5rem minmax(0, 60rem) 16rem",
    );
    assert_eq!(
        s.grid_template_columns.as_deref(),
        Some(&vec![
            GridTrack::Px(184.0),
            GridTrack::MinMax {
                min: TrackSize::Px(0.0),
                max: TrackSize::Px(960.0)
            },
            GridTrack::Px(256.0),
        ]),
    );

    let mut s = ComputedStyle::default();
    apply_declarations(
        &mut s,
        "grid-template: min-content 1fr min-content / auto minmax(0, 1fr)",
    );
    assert_eq!(
        s.grid_template_rows.as_deref(),
        Some(&vec![GridTrack::Auto, GridTrack::Fr(1.0), GridTrack::Auto])
    );
    assert_eq!(
        s.grid_template_columns.as_deref(),
        Some(&vec![
            GridTrack::Auto,
            GridTrack::MinMax {
                min: TrackSize::Px(0.0),
                max: TrackSize::Fr(1.0)
            }
        ]),
    );

    let mut s = ComputedStyle::default();
    apply_declarations(
        &mut s,
        "grid-template-areas: 'siteNotice siteNotice' 'columnStart pageContent' 'footer footer'",
    );
    assert_eq!(
        s.grid_template_areas.as_deref(),
        Some(&vec![
            vec!["siteNotice".into(), "siteNotice".into()],
            vec!["columnStart".into(), "pageContent".into()],
            vec!["footer".into(), "footer".into()],
        ]),
    );
    // Non-rectangular matrices are invalid → the whole declaration drops.
    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "grid-template-areas: 'a b' 'a'");
    assert_eq!(s.grid_template_areas, None);

    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "grid-area: pageContent");
    assert_eq!(s.grid_area, Some("pageContent".into()));
    // The 4-value numeric form is not this batch; it must not half-parse.
    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "grid-area: 2 / 1 / 3 / 2");
    assert_eq!(s.grid_area, None);
}

#[test]
fn grid_areas_shorthand_sets_rows_and_quotes() {
    // Chrome spells the areas with double quotes. An omitted row size is
    // `auto`. The `grid` shorthand resets auto-flow; `grid-template` does not.
    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "grid: 'a a' / 1fr 1fr");
    assert_eq!(s.grid_areas_specified.as_deref(), Some("\"a a\""));
    assert_eq!(s.grid_rows_specified.as_deref(), Some("auto"));
    assert_eq!(s.grid_cols_specified.as_deref(), Some("1fr 1fr"));
    assert_eq!(
        s.grid_template_rows.as_deref(),
        Some(&vec![GridTrack::Auto])
    );
    assert_eq!(s.grid_auto_flow_specified, None);

    let mut s = ComputedStyle::default();
    apply_declarations(
        &mut s,
        "grid: auto-flow dense / 100px; grid-template: 'a a' 20px / 1fr 1fr",
    );
    assert_eq!(s.grid_areas_specified.as_deref(), Some("\"a a\""));
    assert_eq!(s.grid_rows_specified.as_deref(), Some("20px"));
    assert_eq!(s.grid_cols_specified.as_deref(), Some("1fr 1fr"));
    assert_eq!(s.grid_auto_flow_specified.as_deref(), Some("dense"));

    let mut s = ComputedStyle::default();
    apply_declarations(
        &mut s,
        "grid: auto-flow dense / 100px; grid: 'a a' / 1fr 1fr",
    );
    assert_eq!(s.grid_auto_flow_specified, None);

    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "grid-template-areas: 'a   a'");
    assert_eq!(s.grid_areas_specified.as_deref(), Some("\"a a\""));
    assert_eq!(s.grid_template_rows, None);
    apply_declarations(&mut s, "grid-template-areas: 'a ... b'");
    assert_eq!(s.grid_areas_specified.as_deref(), Some("\"a . b\""));

    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "grid: 'a a' 'b'");
    assert_eq!(s.grid_areas_specified, None);
    apply_declarations(&mut s, "grid: 'a a' / none");
    assert_eq!(s.grid_areas_specified, None);
}

#[test]
fn grid_track_zero_serializes_as_px() {
    // Chrome's computed track list turns a bare zero into 0px, including
    // inside minmax() and repeat(), and folds rem to px. 0fr and 0% stay.
    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "grid-template-columns: minmax(0, 1fr)");
    assert_eq!(s.grid_cols_specified.as_deref(), Some("minmax(0px, 1fr)"));
    apply_declarations(&mut s, "grid-template-columns: 0");
    assert_eq!(s.grid_cols_specified.as_deref(), Some("0px"));
    apply_declarations(&mut s, "grid-template-columns: 0.0");
    assert_eq!(s.grid_cols_specified.as_deref(), Some("0px"));
    apply_declarations(&mut s, "grid-template-columns: 0fr");
    assert_eq!(s.grid_cols_specified.as_deref(), Some("0fr"));
    apply_declarations(&mut s, "grid-template-columns: 0%");
    assert_eq!(s.grid_cols_specified.as_deref(), Some("0%"));
    apply_declarations(&mut s, "grid-template-columns: repeat(2, minmax(0, 1fr))");
    assert_eq!(
        s.grid_cols_specified.as_deref(),
        Some("repeat(2, minmax(0px, 1fr))")
    );
    apply_declarations(&mut s, "grid-template-columns: repeat(4, 1fr)");
    assert_eq!(s.grid_cols_specified.as_deref(), Some("repeat(4, 1fr)"));
    apply_declarations(&mut s, "grid-template-columns: 11.5rem");
    assert_eq!(s.grid_cols_specified.as_deref(), Some("184px"));
    apply_declarations(&mut s, "grid-template-columns: minmax(0, 60rem)");
    assert_eq!(s.grid_cols_specified.as_deref(), Some("minmax(0px, 960px)"));
    apply_declarations(&mut s, "grid-template-columns: Min-Content");
    assert_eq!(s.grid_cols_specified.as_deref(), Some("min-content"));
    apply_declarations(&mut s, "grid-auto-rows: minmax(0, 1fr)");
    assert_eq!(
        s.grid_auto_rows_specified.as_deref(),
        Some("minmax(0px, 1fr)")
    );
    apply_declarations(&mut s, "grid-auto-rows: 10px 0");
    assert_eq!(s.grid_auto_rows_specified.as_deref(), Some("10px 0px"));
    apply_declarations(&mut s, "grid-auto-rows: repeat(2, 10px)");
    assert_eq!(s.grid_auto_rows_specified.as_deref(), Some("10px 0px"));
    apply_declarations(&mut s, "grid: 100px / minmax(0, 1fr)");
    assert_eq!(s.grid_rows_specified.as_deref(), Some("100px"));
    assert_eq!(s.grid_cols_specified.as_deref(), Some("minmax(0px, 1fr)"));
}

#[test]
fn grid_track_em_uses_element_font() {
    // em is this element's font-size. rem is the root. calc of plain
    // lengths folds. Viewport units use the font context's window.
    let fonts = FontCtx {
        own: 20.0,
        root: 32.0,
        ..FontCtx::default()
    };
    let mut s = ComputedStyle::default();
    apply_declarations_with(&mut s, "grid-template-columns: 1em", &fonts);
    assert_eq!(s.grid_cols_specified.as_deref(), Some("20px"));
    apply_declarations_with(&mut s, "grid-template-columns: 1rem", &fonts);
    assert_eq!(s.grid_cols_specified.as_deref(), Some("32px"));
    apply_declarations_with(&mut s, "grid-template-columns: minmax(0, 2em)", &fonts);
    assert_eq!(s.grid_cols_specified.as_deref(), Some("minmax(0px, 40px)"));
    apply_declarations_with(&mut s, "grid-template-columns: calc(10px + 1em)", &fonts);
    assert_eq!(s.grid_cols_specified.as_deref(), Some("30px"));
    apply_declarations_with(&mut s, "grid-template-columns: repeat(2, 1em)", &fonts);
    assert_eq!(s.grid_cols_specified.as_deref(), Some("repeat(2, 20px)"));
    let wide = FontCtx {
        own: 16.0,
        root: 16.0,
        viewport_w: 1000.0,
        viewport_h: 500.0,
    };
    apply_declarations_with(&mut s, "grid-template-columns: 10vw", &wide);
    assert_eq!(s.grid_cols_specified.as_deref(), Some("100px"));
    apply_declarations_with(&mut s, "grid-template-columns: 10vh", &wide);
    assert_eq!(s.grid_cols_specified.as_deref(), Some("50px"));
}

#[test]
fn grid_track_percent_calc_stays_symbolic() {
    // Chrome keeps a percent+px calc, percent term first. A zero px term
    // drops. `+` without whitespace is invalid. em inside the calc folds.
    let fonts = FontCtx {
        own: 20.0,
        ..FontCtx::default()
    };
    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "grid-template-columns: calc(10px + 50%)");
    assert_eq!(s.grid_cols_specified.as_deref(), Some("calc(50% + 10px)"));
    apply_declarations(&mut s, "grid-template-columns: calc(50% - 10px)");
    assert_eq!(s.grid_cols_specified.as_deref(), Some("calc(50% - 10px)"));
    apply_declarations(&mut s, "grid-template-columns: calc(50% + 0px)");
    assert_eq!(s.grid_cols_specified.as_deref(), Some("50%"));
    apply_declarations(&mut s, "grid-template-columns: calc(0% + 10px)");
    assert_eq!(s.grid_cols_specified.as_deref(), Some("calc(0% + 10px)"));
    let mut bare = ComputedStyle::default();
    apply_declarations(&mut bare, "grid-template-columns: calc(50%+10px)");
    assert_eq!(bare.grid_cols_specified, None);
    apply_declarations_with(&mut s, "grid-template-columns: calc(1em + 50%)", &fonts);
    assert_eq!(s.grid_cols_specified.as_deref(), Some("calc(50% + 20px)"));
    apply_declarations(&mut s, "grid-template-columns: minmax(0, calc(50% + 10px))");
    assert_eq!(
        s.grid_cols_specified.as_deref(),
        Some("minmax(0px, calc(50% + 10px))")
    );
}

#[test]
fn grid_track_min_max_keeps_percent() {
    // Mixed min/max/clamp stay in source order. em folds. A pure-length
    // call collapses to px. A missing space after the comma is filled in.
    let fonts = FontCtx {
        own: 20.0,
        ..FontCtx::default()
    };
    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "grid-template-columns: min(40px, 50%)");
    assert_eq!(s.grid_cols_specified.as_deref(), Some("min(40px, 50%)"));
    apply_declarations(&mut s, "grid-template-columns: min(50%,40px)");
    assert_eq!(s.grid_cols_specified.as_deref(), Some("min(50%, 40px)"));
    apply_declarations(&mut s, "grid-template-columns: max(10px, 20%)");
    assert_eq!(s.grid_cols_specified.as_deref(), Some("max(10px, 20%)"));
    apply_declarations_with(&mut s, "grid-template-columns: min(1em, 50%)", &fonts);
    assert_eq!(s.grid_cols_specified.as_deref(), Some("min(20px, 50%)"));
    apply_declarations(&mut s, "grid-template-columns: clamp(10px, 50%, 40px)");
    assert_eq!(
        s.grid_cols_specified.as_deref(),
        Some("clamp(10px, 50%, 40px)")
    );
    apply_declarations(&mut s, "grid-template-columns: min(10px, 20px)");
    assert_eq!(s.grid_cols_specified.as_deref(), Some("10px"));
    apply_declarations(&mut s, "grid-template-columns: clamp(10px, 20px, 40px)");
    assert_eq!(s.grid_cols_specified.as_deref(), Some("20px"));
    apply_declarations(&mut s, "grid-template-columns: minmax(0, min(50%, 40px))");
    assert_eq!(
        s.grid_cols_specified.as_deref(),
        Some("minmax(0px, min(50%, 40px))")
    );
}

#[test]
fn grid_line_names_keep_chrome_spelling() {
    // Line names stay in source order. Empty brackets disappear. Case is
    // kept. span, auto, and CSS-wide keywords drop the declaration.
    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "grid-template-columns: [start] 1fr [end]");
    assert_eq!(s.grid_cols_specified.as_deref(), Some("[start] 1fr [end]"));
    assert_eq!(
        s.grid_template_columns.as_deref(),
        Some(&vec![GridTrack::Fr(1.0)])
    );
    apply_declarations(&mut s, "grid-template-columns: [  start   end  ] 1fr");
    assert_eq!(s.grid_cols_specified.as_deref(), Some("[start end] 1fr"));
    apply_declarations(&mut s, "grid-template-columns: [] 1fr []");
    assert_eq!(s.grid_cols_specified.as_deref(), Some("1fr"));
    apply_declarations(&mut s, "grid-template-columns: [START] 1fr");
    assert_eq!(s.grid_cols_specified.as_deref(), Some("[START] 1fr"));
    apply_declarations(&mut s, "grid-template-columns: [--foo] 1fr");
    assert_eq!(s.grid_cols_specified.as_deref(), Some("[--foo] 1fr"));
    apply_declarations(&mut s, "grid-template-columns: [a]1fr[b]");
    assert_eq!(s.grid_cols_specified.as_deref(), Some("[a] 1fr [b]"));
    apply_declarations(&mut s, "grid-template-columns: [s] 0 [e]");
    assert_eq!(s.grid_cols_specified.as_deref(), Some("[s] 0px [e]"));
    apply_declarations(&mut s, "grid-template-columns: [s] minmax(0, 1fr) [e]");
    assert_eq!(
        s.grid_cols_specified.as_deref(),
        Some("[s] minmax(0px, 1fr) [e]")
    );
    apply_declarations(&mut s, "grid-template-columns: [a\\31] 1fr");
    assert_eq!(s.grid_cols_specified.as_deref(), Some("[a1] 1fr"));
    apply_declarations(&mut s, "grid-template-columns: repeat(2, [a] 1fr [b])");
    assert_eq!(
        s.grid_cols_specified.as_deref(),
        Some("repeat(2, [a] 1fr [b])")
    );
    assert_eq!(
        s.grid_template_columns.as_deref(),
        Some(&vec![GridTrack::Fr(1.0), GridTrack::Fr(1.0)])
    );
    apply_declarations(&mut s, "grid-template-columns: [a] [b] 1fr");
    assert_eq!(
        s.grid_cols_specified.as_deref(),
        Some("repeat(2, [a] 1fr [b])")
    );
    apply_declarations(&mut s, "grid-template-columns: [span] 1fr");
    assert_eq!(
        s.grid_cols_specified.as_deref(),
        Some("repeat(2, [a] 1fr [b])")
    );
    apply_declarations(&mut s, "grid-template-columns: [auto] 1fr");
    assert_eq!(
        s.grid_cols_specified.as_deref(),
        Some("repeat(2, [a] 1fr [b])")
    );
    apply_declarations(&mut s, "grid-auto-rows: [s] 20px");
    assert_eq!(s.grid_auto_rows_specified, None);

    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "grid: [s] 'a a' [e] / 1fr 1fr");
    assert_eq!(s.grid_rows_specified.as_deref(), Some("[s] auto [e]"));
    assert_eq!(s.grid_cols_specified.as_deref(), Some("1fr 1fr"));
    assert_eq!(s.grid_areas_specified.as_deref(), Some("\"a a\""));
    apply_declarations(&mut s, "grid: [s] 'a a' [m] 'b b' [e] / 1fr 1fr");
    assert_eq!(
        s.grid_rows_specified.as_deref(),
        Some("[s] auto [m] auto [e]")
    );
    apply_declarations(
        &mut s,
        "grid-template: [header-top] \"a a a\" [header-bottom] [main-top] \"b b b\" 1fr [main-bottom] / auto 1fr auto",
    );
    assert_eq!(
        s.grid_rows_specified.as_deref(),
        Some("[header-top] auto [header-bottom main-top] 1fr [main-bottom]")
    );
    assert_eq!(s.grid_cols_specified.as_deref(), Some("auto 1fr auto"));
    apply_declarations(&mut s, "grid: [s] 1fr [e] / [c] 2fr [d]");
    assert_eq!(s.grid_rows_specified.as_deref(), Some("[s] 1fr [e]"));
    assert_eq!(s.grid_cols_specified.as_deref(), Some("[c] 2fr [d]"));
    assert_eq!(s.grid_areas_specified, None);
    apply_declarations(&mut s, "grid: auto-flow dense / [c] 100px [d]");
    assert_eq!(s.grid_cols_specified.as_deref(), Some("[c] 100px [d]"));
    assert_eq!(s.grid_auto_flow_specified.as_deref(), Some("dense"));
    apply_declarations(&mut s, "grid: auto-flow [s] 20px / 1fr");
    assert_eq!(s.grid_cols_specified.as_deref(), Some("[c] 100px [d]"));
    assert_eq!(s.grid_auto_flow_specified.as_deref(), Some("dense"));
}

#[test]
fn grid_template_none_and_slash_clear_areas() {
    // `grid-template` owns rows, columns and areas. `none` clears all
    // three. A slash form replaces rows and columns and clears areas.
    // auto-flow and auto-rows stay. A value with no slash is invalid.
    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "grid: 'a a' / 1fr 1fr; grid-template: none");
    assert_eq!(s.grid_rows_specified, None);
    assert_eq!(s.grid_cols_specified, None);
    assert_eq!(s.grid_areas_specified, None);
    assert_eq!(s.grid_template_areas, None);
    apply_declarations(
        &mut s,
        "grid: auto-flow dense / 100px; grid-auto-rows: 10px; grid-template: none",
    );
    assert_eq!(s.grid_auto_flow_specified.as_deref(), Some("dense"));
    assert_eq!(s.grid_auto_rows_specified.as_deref(), Some("10px"));
    assert_eq!(s.grid_cols_specified, None);
    apply_declarations(&mut s, "grid: 'a a' / 1fr 1fr; grid-template: 20px / 30px");
    assert_eq!(s.grid_rows_specified.as_deref(), Some("20px"));
    assert_eq!(s.grid_cols_specified.as_deref(), Some("30px"));
    assert_eq!(s.grid_areas_specified, None);
    assert_eq!(s.grid_template_areas, None);
    apply_declarations(&mut s, "grid-template: none / 1fr");
    assert_eq!(s.grid_rows_specified, None);
    assert_eq!(s.grid_cols_specified.as_deref(), Some("1fr"));
    assert_eq!(s.grid_areas_specified, None);
    apply_declarations(&mut s, "grid-template: 1fr / none");
    assert_eq!(s.grid_rows_specified.as_deref(), Some("1fr"));
    assert_eq!(s.grid_cols_specified, None);
    apply_declarations(
        &mut s,
        "grid-template: 20px / 30px; grid-template: 10px / bogus",
    );
    assert_eq!(s.grid_rows_specified.as_deref(), Some("20px"));
    assert_eq!(s.grid_cols_specified.as_deref(), Some("30px"));
    apply_declarations(&mut s, "grid-template: 100px");
    assert_eq!(s.grid_rows_specified.as_deref(), Some("20px"));
    apply_declarations(&mut s, "grid-template: [s] 10px [e] / [c] 1fr [d]");
    assert_eq!(s.grid_rows_specified.as_deref(), Some("[s] 10px [e]"));
    assert_eq!(s.grid_cols_specified.as_deref(), Some("[c] 1fr [d]"));
    assert_eq!(s.grid_areas_specified, None);
}

#[test]
fn grid_rest_specified_matches_chrome() {
    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "grid-auto-flow: dense column");
    assert_eq!(s.grid_auto_flow_specified.as_deref(), Some("column dense"));
    apply_declarations(&mut s, "grid-auto-flow: row dense");
    assert_eq!(s.grid_auto_flow_specified.as_deref(), Some("dense"));
    apply_declarations(&mut s, "grid-auto-flow: row");
    assert_eq!(s.grid_auto_flow_specified, None);
    apply_declarations(&mut s, "grid-auto-flow: column dense row");
    assert_eq!(s.grid_auto_flow_specified, None);
    apply_declarations(&mut s, "grid-template-columns: fit-content(40px)");
    assert_eq!(s.grid_cols_specified.as_deref(), Some("fit-content(40px)"));
    apply_declarations(&mut s, "grid-template-columns: fit-content(0)");
    assert_eq!(s.grid_cols_specified.as_deref(), Some("fit-content(0px)"));
    apply_declarations(&mut s, "grid-template-columns: 1ch");
    assert_eq!(s.grid_cols_specified.as_deref(), Some("9.6px"));
    apply_declarations(&mut s, "grid-template-columns: 1ex");
    assert_eq!(s.grid_cols_specified.as_deref(), Some("8.272px"));
    apply_declarations(
        &mut s,
        "grid-template-columns: min(50%, 40px, 30%, 80px, 10px)",
    );
    assert_eq!(
        s.grid_cols_specified.as_deref(),
        Some("min(50%, 40px, 30%, 80px, 10px)")
    );
    apply_declarations(&mut s, "grid-template-columns: min(min(50%, 40px), 20px)");
    assert_eq!(
        s.grid_cols_specified.as_deref(),
        Some("min(min(50%, 40px), 20px)")
    );
    apply_declarations(
        &mut s,
        "grid-template-columns: min(10px, 20px, 30px, 40px, 5px)",
    );
    assert_eq!(s.grid_cols_specified.as_deref(), Some("5px"));
    apply_declarations(&mut s, "grid-area: 2 / 1 / 3 / 2");
    assert_eq!(s.grid_area, None);
    assert_eq!(s.grid_row_start.as_deref(), Some("2"));
    assert_eq!(s.grid_column_start.as_deref(), Some("1"));
    assert_eq!(s.grid_row_end.as_deref(), Some("3"));
    assert_eq!(s.grid_column_end.as_deref(), Some("2"));
    apply_declarations(&mut s, "grid-area: main");
    assert_eq!(s.grid_area.as_deref(), Some("main"));
    assert_eq!(s.grid_row_start.as_deref(), Some("main"));
}

#[test]
fn grid_repeat_expands_inline() {
    // The landing-page idiom: repeat(4, 1fr). Before this batch the
    // token failed to parse, the whole declaration dropped, and the
    // grid collapsed to a single auto column.
    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "grid-template-columns: repeat(4, 1fr)");
    assert_eq!(
        s.grid_template_columns.as_deref(),
        Some(&vec![GridTrack::Fr(1.0); 4]),
    );

    // Multi-track lists and minmax nested inside repeat.
    let mut s = ComputedStyle::default();
    apply_declarations(
        &mut s,
        "grid-template-columns: 100px repeat(2, minmax(0, 1fr) 2fr) auto",
    );
    assert_eq!(
        s.grid_template_columns.as_deref(),
        Some(&vec![
            GridTrack::Px(100.0),
            GridTrack::MinMax {
                min: TrackSize::Px(0.0),
                max: TrackSize::Fr(1.0)
            },
            GridTrack::Fr(2.0),
            GridTrack::MinMax {
                min: TrackSize::Px(0.0),
                max: TrackSize::Fr(1.0)
            },
            GridTrack::Fr(2.0),
            GridTrack::Auto,
        ]),
    );

    // auto-fill stays written out. The used count needs the container.
    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "grid-template-columns: repeat(auto-fill, 100px)");
    assert_eq!(
        s.grid_cols_specified.as_deref(),
        Some("repeat(auto-fill, 100px)")
    );
}

#[test]
fn grid_percent_tracks_parse() {
    // The dashboard idiom: `grid-template-columns: 25% 1fr`. Before this
    // batch the % token was rejected, the whole declaration dropped, and
    // the grid collapsed to one auto column.
    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "grid-template-columns: 25% 1fr");
    assert_eq!(
        s.grid_template_columns.as_deref(),
        Some(&vec![GridTrack::Percent(25.0), GridTrack::Fr(1.0)]),
    );

    // Percent rides through repeat and minmax like any other sizing.
    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "grid-template-columns: repeat(2, 50%)");
    assert_eq!(
        s.grid_template_columns.as_deref(),
        Some(&vec![GridTrack::Percent(50.0); 2])
    );

    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "grid-template-columns: minmax(10%, 1fr) 200px");
    assert_eq!(
        s.grid_template_columns.as_deref(),
        Some(&vec![
            GridTrack::MinMax {
                min: TrackSize::Percent(10.0),
                max: TrackSize::Fr(1.0)
            },
            GridTrack::Px(200.0),
        ]),
    );

    // A malformed token still aborts the whole declaration — no half-parse.
    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "grid-template-columns: 25% nonsense");
    assert_eq!(s.grid_template_columns, None);
}

#[test]
fn display_inline_block_parses_and_serializes() {
    let mut s = ComputedStyle::default();
    assert!(
        apply_declarations(&mut s, "display: inline-block"),
        "inline-block must not be dropped by the cascade"
    );
    assert_eq!(s.display, Some(Display::InlineBlock));
    // @supports already claimed inline-block; now the claim is truthful.
    assert!(supports_declaration("display", "inline-block"));
}

/// #107: Fusion's .next-input is `display: inline-flex` and sizes its bare
/// input children purely from flex layout. The declaration used to be
/// dropped wholesale, zeroing 32 inputs on the Tmall publish page.
#[test]
fn display_inline_flex_and_grid_parse() {
    let mut s = ComputedStyle::default();
    assert!(
        apply_declarations(&mut s, "display: inline-flex"),
        "inline-flex must not be dropped by the cascade (#107)"
    );
    assert_eq!(s.display, Some(Display::Flex));
    assert!(
        apply_declarations(&mut s, "display: inline-grid"),
        "inline-grid must not be dropped by the cascade (#107)"
    );
    assert_eq!(s.display, Some(Display::Grid));
}

/// inline-table is the value Fusion's `.next-input` actually declares
/// (`display: inline-table; width: 200px`): it used to hit the drop arm, the
/// span collapsed to plain inline, and `.next-input input { width: 100% }`
/// resolved against nothing — 32 zero-width inputs on the Tmall publish
/// page. It maps onto the table container mode like inline-flex rides Flex.
#[test]
fn display_inline_table_parses() {
    let mut s = ComputedStyle::default();
    assert!(
        apply_declarations(&mut s, "display: inline-table"),
        "inline-table must not be dropped by the cascade (tmall .next-input)"
    );
    assert_eq!(s.display, Some(Display::Table));
    // The probe table must claim exactly what apply_one accepts — and must
    // NOT claim `contents`, which has no box-skipping implementation
    // behind it (claiming support while dropping the declaration is the
    // worse lie for an @supports feature branch).
    assert!(supports_declaration("display", "inline-table"));
    assert!(supports_declaration("display", "inline-flex"));
    assert!(supports_declaration("display", "table-cell"));
    assert!(!supports_declaration("display", "contents"));
    assert!(!supports_declaration("display", "inline-tablee"));
}

// ---- animation batch A/B: opacity + transform ----

/// The exact inline strings GSAP's tween engine writes on a diting-driven
/// page (spike-captured ground truth): from() initial, mid-tween, and the
/// completion write. All three must land in Transform2D or the frame
/// snaps to end-state mid-animation (the 300-identical-frames bug).
#[test]
fn parse_transform_gsap_ground_truth() {
    let t = parse_transform("translate3d(-185.3719px, 0px, 0px)").unwrap();
    assert_eq!(
        t,
        Transform2D {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            tx: Length::Px(-185.3719),
            ty: Length::Px(0.0),
        }
    );
    let t = parse_transform("translate(-200px, 0px)").unwrap();
    assert_eq!(t.tx, Length::Px(-200.0));
    // Completion write uses bare 0 lengths.
    let t = parse_transform("translate(0, 0)").unwrap();
    assert_eq!((t.tx, t.ty), (Length::Px(0.0), Length::Px(0.0)));
    // translate3d's z must parse (finite) even though 3D flattens away.
    assert!(parse_transform("translate3d(10px, 20px, 30px)").is_some());
    assert!(parse_transform("translate3d(10px, 20px, bad)").is_none());
}

/// Scale family plus the composition-order contract: walking the list
/// left-to-right, each new function is innermost, so a translate added
/// AFTER a scale composes scaled — `scale(2) translate(100px)` maps
/// p → p·2 + 200, while `translate(100px) scale(2)` maps p → p·2 + 100.
#[test]
fn parse_transform_scales_and_composition_order() {
    let t = parse_transform("scale(0.5)").unwrap();
    assert_eq!((t.a, t.d), (0.5, 0.5));
    let t = parse_transform("scale(2, 3)").unwrap();
    assert_eq!((t.a, t.d), (2.0, 3.0));
    let t = parse_transform("scaleX(2)").unwrap();
    assert_eq!((t.a, t.d), (2.0, 1.0));
    let t = parse_transform("scaleY(4)").unwrap();
    assert_eq!((t.a, t.d), (1.0, 4.0));

    let t = parse_transform("scale(2) translate(100px)").unwrap();
    assert_eq!(t.tx, Length::Px(200.0));
    assert_eq!(t.a, 2.0);
    let t = parse_transform("translate(100px) scale(2)").unwrap();
    assert_eq!(t.tx, Length::Px(100.0));
    assert_eq!(t.a, 2.0);

    // Scales multiply through a percent translate: w·0.5·2 == Percent(50·2).
    let t = parse_transform("scale(2) translate(50%)").unwrap();
    assert_eq!(t.tx, Length::Percent(100.0));

    let t = parse_transform("translateX(12px) translateY(34px)").unwrap();
    assert_eq!((t.tx, t.ty), (Length::Px(12.0), Length::Px(34.0)));
}

/// CSS Transforms L2 individual properties (#140): parse, and the
/// concatenation order `translate ∘ rotate ∘ scale ∘ transform` — the
/// individual props wrap the transform list (applied AFTER it), which is
/// what separates them from just spelling the functions inside the list.
#[test]
fn individual_translate_rotate_scale_parse_and_compose() {
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(
        &mut s,
        "translate: 10px 20px; rotate: 45deg; scale: 2 3"
    ));
    assert_eq!(
        s.translate_prop.as_deref(),
        Some(&(Length::Px(10.0), Length::Px(20.0)))
    );
    assert_eq!(s.rotate_prop, Some(45.0));
    assert_eq!(s.scale_prop, Some((2.0, 3.0)));

    // Single-value spellings: y defaults (0 / uniform).
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "translate: 8px; scale: 2"));
    assert_eq!(
        s.translate_prop.as_deref(),
        Some(&(Length::Px(8.0), Length::Px(0.0)))
    );
    assert_eq!(s.scale_prop, Some((2.0, 2.0)));

    // 3D forms drop the declaration (same 2D posture as the list) —
    // rejected, and the slot stays at its prior value (none).
    let mut s = ComputedStyle::default();
    assert!(!apply_declarations(&mut s, "translate: 1px 2px 3px"));
    assert_eq!(s.translate_prop, None);
    assert!(!apply_declarations(&mut s, "rotate: x 45deg"));
    assert_eq!(s.rotate_prop, None);

    // Individual props alone (no transform list) still produce a matrix.
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "translate: 4px"));
    let t = s.effective_transform().unwrap();
    assert_eq!(t.tx, Length::Px(4.0));
    assert_eq!(t.a, 1.0);

    // Order: scale wraps the list — its translate slot rides the scale.
    // `scale: 2` around `translateX(10px)` moves the box 20px; the outer
    // `translate: 5px` adds without passing through the linear part.
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(
        &mut s,
        "transform: translateX(10px); scale: 2; translate: 5px"
    ));
    let t = s.effective_transform().unwrap();
    assert_eq!(t.a, 2.0);
    assert_eq!(
        t.tx,
        Length::Px(25.0),
        "10·2 (inner, scaled) + 5 (outer, added)"
    );
    // Inside the list the order is the reverse spelling — same geometric
    // result as `scale(2) translateX(10px)`, pinned above.
    let t = parse_transform("scale(2) translateX(10px)").unwrap();
    assert_eq!(t.tx, Length::Px(20.0));

    // Rotate wraps the list's translate: 90° sends +x to +y (y-down).
    // cos(π/2) leaves a float tail (~1e-7) — compare with tolerance.
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(
        &mut s,
        "transform: translateX(10px); rotate: 90deg"
    ));
    let t = s.effective_transform().unwrap();
    match (t.tx, t.ty) {
        (Length::Px(x), Length::Px(y)) => {
            assert!(x.abs() < 1e-5, "tx {x}");
            assert!((y - 10.0).abs() < 1e-5, "ty {y}");
        }
        other => panic!("expected px slots, got {other:?}"),
    }

    // The stacking/containing-block predicates see the folded matrix: an
    // element with only individual props is still "transformed".
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "scale: 2"));
    assert!(s.effective_transform().is_some());
    assert!(
        s.transform.is_none(),
        "the raw list stays empty for reflection"
    );
}

/// Spec rule: one unknown function invalidates the whole declaration —
/// functions this engine has no axis for (3D), bad arity, and unitless
/// nonzero angles yield None (the element renders untransformed), as do
/// `none` (the initial value) and garbage.
#[test]
fn parse_transform_rejects_unknown_functions() {
    assert!(parse_transform("translateZ(10px)").is_none());
    assert!(parse_transform("rotate3d(1, 1, 1, 45deg)").is_none());
    assert!(parse_transform("matrix(1, 2)").is_none());
    assert!(
        parse_transform("rotate(45)").is_none(),
        "unitless nonzero angle is invalid CSS"
    );
    assert!(parse_transform("scale(banana)").is_none());
    assert!(parse_transform("none").is_none());
    assert!(parse_transform("").is_none());
    assert!(parse_transform("translate(50%, 10%)").is_some());
    assert!(
        parse_transform("translate(100px) rotate(10deg)").is_some(),
        "rotate joins the composition now"
    );
}

/// rotate/skew/matrix vectors, checked against the CSS matrix
/// convention x' = a·x + c·y + e, y' = b·x + d·y + f: rotate(θ) is
/// (cos, sin, −sin, cos), skewX bends y into x (c = tan), and a
/// translate AFTER a rotation composes rotated (the vector maps
/// through the accumulated linear part).
#[test]
fn parse_transform_rotate_skew_matrix_ground_truth() {
    let close = |t: &Transform2D, want: (f32, f32, f32, f32)| {
        let got = (t.a, t.b, t.c, t.d);
        let ok = [got.0, got.1, got.2, got.3]
            .into_iter()
            .zip([want.0, want.1, want.2, want.3])
            .all(|(g, w)| (g - w).abs() < 1e-5);
        assert!(ok, "got {got:?} want {want:?}");
    };

    let t = parse_transform("rotate(90deg)").unwrap();
    close(&t, (0.0, 1.0, -1.0, 0.0));
    assert!(!t.is_axis_aligned());
    let t = parse_transform("rotate(45deg)").unwrap();
    close(
        &t,
        (
            std::f32::consts::FRAC_1_SQRT_2,
            std::f32::consts::FRAC_1_SQRT_2,
            -std::f32::consts::FRAC_1_SQRT_2,
            std::f32::consts::FRAC_1_SQRT_2,
        ),
    );
    // Angle units: 0.25 turn and ~π/2 rad are both 90°.
    let t = parse_transform("rotate(0.25turn)").unwrap();
    close(&t, (0.0, 1.0, -1.0, 0.0));
    let t = parse_transform("rotate(1.5707963rad)").unwrap();
    close(&t, (0.0, 1.0, -1.0, 0.0));

    let t = parse_transform("skewX(45deg)").unwrap();
    close(&t, (1.0, 0.0, 1.0, 1.0));
    let t = parse_transform("skewY(45deg)").unwrap();
    close(&t, (1.0, 1.0, 0.0, 1.0));

    let t = parse_transform("matrix(1, 0, 0, 1, 10, 20)").unwrap();
    close(&t, (1.0, 0.0, 0.0, 1.0));
    assert_eq!((t.tx, t.ty), (Length::Px(10.0), Length::Px(20.0)));
    // e/f are numbers that map through the OLD linear: matrix(2,0,0,2,10,0)
    // keeps tx=10 (Chrome maps the origin to (10,0), not (20,0)).
    let t = parse_transform("matrix(2, 0, 0, 2, 10, 0)").unwrap();
    assert_eq!(t.tx, Length::Px(10.0));
    close(&t, (2.0, 0.0, 0.0, 2.0));

    // A translate AFTER a rotation composes rotated; BEFORE it, the
    // slots ride untouched (rotate never touches the translate). The
    // rotated tx carries cos(90°) f32 noise (≈ −4.4e-7), which is the
    // same "0" every downstream rasterizer sees — snap it in the assert.
    let t = parse_transform("rotate(90deg) translate(10px)").unwrap();
    let (Length::Px(tx), Length::Px(ty)) = (t.tx, t.ty) else {
        panic!("rotate+translate must stay px-resolved");
    };
    assert!(
        (tx - 0.0).abs() < 1e-5,
        "cos(90°) noise collapses to 0: {tx}"
    );
    assert_eq!(ty, 10.0);
    let t = parse_transform("translate(10px) rotate(90deg)").unwrap();
    assert_eq!((t.tx, t.ty), (Length::Px(10.0), Length::Px(0.0)));

    // Percent translate survives only while the accumulated linear is
    // diagonal: an outermost percent is fine, a percent under rotation
    // can't compose (the vector map mixes axes) and dies with the list.
    let t = parse_transform("translate(50%) rotate(10deg)").unwrap();
    assert_eq!(t.tx, Length::Percent(50.0));
    assert!(parse_transform("rotate(10deg) translate(50%)").is_none());

    // The diagonal cases keep the pre-baked geometry path.
    assert!(
        parse_transform("translate(10px, 20px)")
            .unwrap()
            .is_axis_aligned()
    );
    assert!(parse_transform("scale(2)").unwrap().is_axis_aligned());
}

/// opacity parses through the same declaration pipeline the cascade uses,
/// clamps into [0,1], and rejects non-finite/out-of-range values.
#[test]
fn opacity_parses_clamps_and_validates() {
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "opacity: 0.5781"));
    assert_eq!(s.opacity, Some(0.5781));
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "opacity: 0"));
    assert_eq!(s.opacity, Some(0.0));
    // Out-of-range clamps toward the nearest bound (Chrome clamps used
    // values; parse keeps the clamp so paint never sees alpha > 1).
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "opacity: 2"));
    assert_eq!(s.opacity, Some(1.0));
    assert!(!supports_declaration("opacity", "1.5x"));
    assert!(supports_declaration("opacity", "0.25"));
    // Undeclared stays None — the caller's default chain answers "1".
    assert_eq!(ComputedStyle::default().opacity, None);
}

#[test]
fn vector_2022_minified_media_rule_reaches_computed_style() {
    // Byte-for-byte excerpt of the live load.php payload (minified, no
    // spaces after colons, the grid rule media-gated at 1120px). The
    // scaffold only applies on wide viewports — narrow ones must not
    // see it either.
    let css = concat!(
        "@media screen and (min-width:1680px){.mw-page-container{padding-left:3.25rem}}",
        "@media screen and (min-width:1120px){.mw-page-container-inner{",
        "display:grid;column-gap:24px;",
        "grid-template:min-content 1fr min-content / 12.25rem minmax(0,1fr);",
        "grid-template-areas:'siteNotice siteNotice' 'columnStart pageContent' 'footer footer'}}",
        ".mw-body .vector-page-titlebar{grid-area:titlebar}",
    );
    let rules = parse_stylesheet_for(css, (1440.0, 900.0), CssMediaType::Screen);
    let inner = rules
        .iter()
        .find(|r| r.selector == ".mw-page-container-inner")
        .expect("media-gated grid rule must survive parsing at 1440px");
    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, &inner.declarations);
    assert_eq!(
        s.grid_template_areas.as_deref(),
        Some(&vec![
            vec!["siteNotice".into(), "siteNotice".into()],
            vec!["columnStart".into(), "pageContent".into()],
            vec!["footer".into(), "footer".into()],
        ]),
    );
    assert_eq!(
        s.grid_template_columns.as_deref(),
        Some(&vec![
            GridTrack::Px(196.0),
            GridTrack::MinMax {
                min: TrackSize::Px(0.0),
                max: TrackSize::Fr(1.0)
            },
        ]),
    );
    let titlebar = rules
        .iter()
        .find(|r| r.selector == ".mw-body .vector-page-titlebar")
        .unwrap();
    let mut t = ComputedStyle::default();
    apply_declarations(&mut t, &titlebar.declarations);
    assert_eq!(t.grid_area, Some("titlebar".into()));

    // Same sheet below the breakpoint: the scaffold stays out.
    let narrow = parse_stylesheet_for(css, (375.0, 700.0), CssMediaType::Screen);
    assert!(
        !narrow
            .iter()
            .any(|r| r.selector == ".mw-page-container-inner")
    );
}

#[test]
fn float_and_clear_parse_into_style() {
    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "float: left");
    assert_eq!(s.float_side, Some(FloatSide::Left));
    assert_eq!(s.clear_side, None);

    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "float: right; clear: both");
    assert_eq!(s.float_side, Some(FloatSide::Right));
    assert_eq!(s.clear_side, Some(ClearSide::Both));

    // Explicit initial values compute to None.
    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "float: none; clear: none");
    assert_eq!(s.float_side, None);
    assert_eq!(s.clear_side, None);

    // Logical keywords (CSS Logical Properties) parse; layout resolves
    // them against LTR (inline-start = left).
    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "clear: inline-start");
    assert_eq!(s.clear_side, Some(ClearSide::InlineStart));
    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "clear: inline-end");
    assert_eq!(s.clear_side, Some(ClearSide::InlineEnd));

    // Invalid values drop the declaration (style stays default).
    let mut s = ComputedStyle::default();
    assert!(!apply_declarations(&mut s, "float: top"));
    assert!(!apply_declarations(&mut s, "clear: all"));
    assert_eq!(s, ComputedStyle::default());
}

#[test]
fn float_clear_probe_matches_grammar() {
    assert!(supports_declaration("float", "left"));
    assert!(supports_declaration("float", "right"));
    assert!(supports_declaration("float", "none"));
    assert!(!supports_declaration("float", "top"));
    assert!(supports_declaration("clear", "both"));
    assert!(
        supports_declaration("clear", "inline-start"),
        "logical keyword (LTR-resolved)"
    );
    assert!(supports_declaration("clear", "inline-end"));
    // `0` passes the probe's shared unitless-zero gate (the same wildcard
    // every keyword property gets); the value parser itself declines it.
}

#[test]
fn parse_color_rgb_function_forms() {
    assert_eq!(
        parse_color("rgb(198, 40, 40)"),
        Some(Color(198, 40, 40, 255))
    );
    assert_eq!(
        parse_color("rgb(198 40 40)"),
        Some(Color(198, 40, 40, 255)),
        "space-separated"
    );
    assert_eq!(
        parse_color("rgba(198,40,40,0.5)"),
        Some(Color(198, 40, 40, 128))
    );
    assert_eq!(
        parse_color("RGB(50%, 0%, 0%)"),
        Some(Color(128, 0, 0, 255)),
        "percent + case-insensitive"
    );
    assert_eq!(parse_color("rgb(1,2)"), None, "wrong arity");
}

#[test]
fn parse_color_hsl_function_forms() {
    // #136 (obscura #1085): hsl()/hsla() parse to the same sRGB values as
    // the rgb() arm — comma/space separated, deg/turn/bare hue, % or bare
    // s/l on the same 0-100 scale, alpha 0-1 or %.
    assert_eq!(
        parse_color("hsl(0, 100%, 50%)"),
        Some(Color(255, 0, 0, 255))
    );
    assert_eq!(
        parse_color("hsl(120 100% 25%)"),
        Some(Color(0, 128, 0, 255)),
        "space-separated"
    );
    assert_eq!(
        parse_color("hsl(240deg, 100%, 50%)"),
        Some(Color(0, 0, 255, 255)),
        "deg hue"
    );
    assert_eq!(
        parse_color("hsl(0.5turn, 100%, 50%)"),
        Some(Color(0, 255, 255, 255)),
        "turn hue = 180° cyan"
    );
    assert_eq!(
        parse_color("hsl(-120, 100%, 50%)"),
        Some(Color(0, 0, 255, 255)),
        "negative hue wraps"
    );
    assert_eq!(
        parse_color("hsl(30, 50%, 50%)"),
        Some(Color(191, 128, 64, 255)),
        "Chrome-parity spot value"
    );
    assert_eq!(
        parse_color("hsl(30, 50, 50)"),
        Some(Color(191, 128, 64, 255)),
        "bare s/l read on the % scale"
    );
    assert_eq!(
        parse_color("hsla(0, 100%, 50%, 0.5)"),
        Some(Color(255, 0, 0, 128))
    );
    assert_eq!(
        parse_color("hsl(0, 100%, 50%, 50%)"),
        Some(Color(255, 0, 0, 128)),
        "percent alpha"
    );
    assert_eq!(
        parse_color("hsl(0, 0%, 100%)"),
        Some(Color(255, 255, 255, 255))
    );
    assert_eq!(parse_color("hsl(1, 2)"), None, "wrong arity");
}

#[test]
fn linear_gradient_135deg_two_stops() {
    let g =
        parse_linear_gradient("linear-gradient(135deg, #2c3e50 0%, #fd79a8 100%)").expect("parses");
    assert_eq!(g.css_deg, 135.0);
    assert_eq!(
        g.stops,
        vec![
            (0.0, Color(0x2c, 0x3e, 0x50, 255)),
            (1.0, Color(0xfd, 0x79, 0xa8, 255))
        ]
    );
}

#[test]
fn linear_gradient_direction_keywords_and_default() {
    assert_eq!(
        parse_linear_gradient("linear-gradient(to right, red, blue)")
            .unwrap()
            .css_deg,
        90.0
    );
    assert_eq!(
        parse_linear_gradient("linear-gradient(to top, red, blue)")
            .unwrap()
            .css_deg,
        0.0
    );
    assert_eq!(
        parse_linear_gradient("linear-gradient(red, blue)")
            .unwrap()
            .css_deg,
        180.0,
        "no spec = to bottom"
    );
    assert!(
        parse_linear_gradient("linear-gradient(to top left, red, blue)").is_none(),
        "corner keywords stay unparsed (v1), callers keep their fallback"
    );
}

#[test]
fn linear_gradient_missing_positions_distribute_evenly() {
    let g = parse_linear_gradient("linear-gradient(red, lime, blue)").expect("parses");
    assert_eq!(g.stops[0].0, 0.0);
    assert_eq!(g.stops[1].0, 0.5);
    assert_eq!(g.stops[2].0, 1.0);
}

#[test]
fn linear_gradient_rgb_function_stops() {
    let g = parse_linear_gradient(
        "linear-gradient(90deg, rgb(93, 58, 176) 0%, rgba(213, 0, 114, 0.5) 100%)",
    )
    .expect("parses");
    assert_eq!(g.stops[0].1, Color(93, 58, 176, 255));
    assert_eq!(g.stops[1].1, Color(213, 0, 114, 128));
}

#[test]
fn linear_gradient_out_of_order_stops_sort() {
    let g = parse_linear_gradient("linear-gradient(90deg, red 100%, blue 0%)").expect("parses");
    // Authored reversed; raster needs ascending, equal-position hard
    // lines survive as-is.
    assert!(g.stops[0].0 <= g.stops[1].0);
    assert_eq!(g.stops[0].1, Color(0, 0, 255, 255));
}

#[test]
fn non_gradients_rejected() {
    assert!(parse_linear_gradient("none").is_none());
    assert!(parse_linear_gradient("url(https://x/y.png)").is_none());
    assert!(parse_linear_gradient("radial-gradient(red, blue)").is_none());
    assert!(parse_linear_gradient("linear-gradient(90deg, red)").is_none());
}

/// The `background` shorthand is how real sheets declare gradients —
/// the longhand-only v1 left those declarations dropped on the floor.
#[test]
fn background_shorthand_expands_gradient_and_color() {
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(
        &mut s,
        "background: linear-gradient(135deg, red, blue)"
    ));
    assert_eq!(
        s.background_image.as_deref(),
        Some("linear-gradient(135deg, red, blue)"),
        "the whole gradient function is one paren-aware token"
    );
    assert_eq!(s.background_color, None, "no color token in the shorthand");

    // Full layer: color + gradient + repeat, order-free.
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(
        &mut s,
        "background: #fff linear-gradient(to right, red, blue) no-repeat"
    ));
    assert_eq!(s.background_color, Some(Color(255, 255, 255, 255)));
    assert_eq!(
        s.background_image.as_deref(),
        Some("linear-gradient(to right, red, blue)")
    );

    // Shorthand RESETS the image longhand (CSS semantics): a plain
    // color later in the cascade clears an earlier gradient.
    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "background-image: linear-gradient(red, blue)");
    assert!(apply_declarations(&mut s, "background: #f0f0f0"));
    assert_eq!(s.background_image, None);
    assert_eq!(s.background_color, Some(Color(240, 240, 240, 255)));

    // ... and the color longhand: `background: none` after
    // `background-color: red` must land transparent (the classic
    // button/link reset pattern), while a later longhand still wins.
    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "background-color: red");
    assert!(apply_declarations(&mut s, "background: none"));
    assert_eq!(s.background_color, None, "shorthand resets color too");
    assert_eq!(s.background_image, None);

    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "background: none"));
    apply_declarations(&mut s, "background-color: red");
    assert_eq!(s.background_color, Some(Color(255, 0, 0, 255)));

    // Function colors stay inside their token; rgb() shorthand still
    // lands as a color (the pre-shorthand-rework behavior).
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "background: rgb(20, 60, 200)"));
    assert_eq!(s.background_color, Some(Color(20, 60, 200, 255)));
    assert_eq!(s.background_image, None);
}

#[test]
fn border_shorthand_and_longhands_parse() {
    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "border: 6px solid rgb(20,60,200)");
    assert_eq!(s.border_width.top, Some(Length::Px(6.0)));
    assert_eq!(s.border_width.left, Some(Length::Px(6.0)));
    assert_eq!(s.border_style, Some(BorderStyle::Solid));
    assert_eq!(s.border_color, Some(Color(20, 60, 200, 255)));

    // Order-free shorthand + width keywords.
    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "border: red thin dashed");
    assert_eq!(s.border_width.left, Some(Length::Px(1.0)));
    assert_eq!(s.border_color, Some(Color(255, 0, 0, 255)));
    assert_eq!(s.border_style, Some(BorderStyle::Dashed));

    // Longhands, incl. the 2-value side expansion.
    let mut s = ComputedStyle::default();
    apply_declarations(
        &mut s,
        "border-width: 2px 4px; border-style: solid; border-color: blue",
    );
    assert_eq!(s.border_width.top, Some(Length::Px(2.0)));
    assert_eq!(s.border_width.left, Some(Length::Px(4.0)));
    assert_eq!(s.border_style, Some(BorderStyle::Solid));
    assert_eq!(s.border_color, Some(Color(0, 0, 255, 255)));

    // `none` computes any widths away (CSS initial style).
    apply_declarations(&mut s, "border-style: none");
    assert_eq!(s.border_style, None);

    // Per-side width longhands narrow one side of a shorthand border
    // without touching the rest (blitz#837 repro shape: 0 kills the top
    // side only). Unitless zero is the canonical form there.
    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "border: 1px solid #ff0000");
    assert!(apply_declarations(&mut s, "border-top-width: 0"));
    assert_eq!(s.border_width.top, Some(Length::Px(0.0)));
    assert_eq!(s.border_width.right, Some(Length::Px(1.0)));
    assert_eq!(s.border_width.bottom, Some(Length::Px(1.0)));
    assert_eq!(s.border_width.left, Some(Length::Px(1.0)));
    assert!(apply_declarations(&mut s, "border-left-width: thick"));
    assert_eq!(s.border_width.left, Some(Length::Px(5.0)));
    assert!(!apply_declarations(&mut s, "border-right-width: bogus"));

    // Garbage token drops the whole shorthand declaration.
    let mut s = ComputedStyle::default();
    assert!(!apply_declarations(&mut s, "border: solid wat"));
    assert_eq!(s.border_style, None);
}

#[test]
fn parse_rules_comments_and_nested_braces() {
    let css = r#"/* header */
        a { color: red; }
        div { background: url("a{b}.png"); color: blue; }
    "#;
    let rules = parse_stylesheet(css);
    assert_eq!(rules.len(), 2, "{rules:?}");
    assert_eq!(rules[0].selector, "a");
    assert_eq!(rules[0].declarations, "color: red;");
    assert_eq!(rules[1].selector, "div");
    // Braces inside quoted strings must not confuse the block counter.
    assert!(
        rules[1].declarations.contains(r#"url("a{b}.png")"#),
        "{rules:?}"
    );
}

#[test]
fn stray_close_brace_resyncs_parsing() {
    // Upstream: remoteok.com ships an unbalanced top-level `}` mid-sheet;
    // browsers recover and keep the rest of the sheet usable.
    let css = "a { color: red; } } p { color: blue; }";
    let rules = parse_stylesheet(css);
    assert_eq!(rules.len(), 2, "{rules:?}");
    assert_eq!(rules[1].selector, "p");
}

#[test]
fn media_queries_gate_inner_rules() {
    let css = r#"
        @media (min-width: 768px) { .desktop { display: flex; } }
        @media (max-width: 500px) { .mobile { display: none; } }
        @media screen and (min-width: 100px) { .both { color: red; } }
        @media print { .paper { color: blue; } }
    "#;

    let desktop = parse_stylesheet_for(css, (1280.0, 720.0), CssMediaType::Screen);
    let sels: Vec<&str> = desktop.iter().map(|r| r.selector.as_str()).collect();
    assert!(sels.contains(&".desktop"), "{sels:?}");
    assert!(sels.contains(&".both"), "{sels:?}");
    assert!(!sels.contains(&".mobile"), "{sels:?}");
    assert!(!sels.contains(&".paper"), "{sels:?}");

    let narrow = parse_stylesheet_for(css, (400.0, 720.0), CssMediaType::Screen);
    let sels: Vec<&str> = narrow.iter().map(|r| r.selector.as_str()).collect();
    assert!(sels.contains(&".mobile"), "{sels:?}");
    assert!(!sels.contains(&".desktop"), "{sels:?}");

    let print = parse_stylesheet_for(css, (1280.0, 720.0), CssMediaType::Print);
    let sels: Vec<&str> = print.iter().map(|r| r.selector.as_str()).collect();
    assert!(sels.contains(&".paper"), "{sels:?}");
    // A bare feature query implies media type `all`, so it applies under
    // print too — that's spec behavior, lock it as such.
    assert!(sels.contains(&".desktop"), "bare feature = all: {sels:?}");
    assert!(
        !sels.contains(&".both"),
        "`screen and …` must not apply in print: {sels:?}"
    );
}

#[test]
fn media_list_is_or_and_function_commas_survive() {
    assert!(media_query_applies(
        "not print, (min-width: 10px)",
        (1280.0, 720.0),
        CssMediaType::Screen
    ));
    assert!(!media_query_applies(
        "(min-width: 99999px)",
        (1280.0, 720.0),
        CssMediaType::Screen
    ));
    // Comma inside a function is not a list separator.
    assert!(media_query_applies(
        "(width: 1280px)",
        (1280.0, 720.0),
        CssMediaType::Screen
    ));
}

#[test]
fn media_level4_range_syntax_and_rem_em_units() {
    // Tailwind v4 compiles `md:` / `lg:` to `@media (width >= 48rem)` (768px) / `64rem` (1024px).
    assert!(media_query_applies(
        "(width >= 48rem)",
        (1280.0, 720.0),
        CssMediaType::Screen
    ));
    assert!(!media_query_applies(
        "(width >= 48rem)",
        (767.0, 720.0),
        CssMediaType::Screen
    ));
    assert!(media_query_applies(
        "(width < 48rem)",
        (767.0, 720.0),
        CssMediaType::Screen
    ));
    assert!(!media_query_applies(
        "(width < 48rem)",
        (768.0, 720.0),
        CssMediaType::Screen
    ));
    // Reversed & double-bounded ranges with em/rem/px.
    assert!(media_query_applies(
        "(48em <= width < 90em)",
        (1280.0, 720.0),
        CssMediaType::Screen
    ));
    assert!(!media_query_applies(
        "(48em <= width < 64em)",
        (1280.0, 720.0),
        CssMediaType::Screen
    ));
    assert!(media_query_applies(
        "(min-width: 62.5em)",
        (1000.0, 720.0),
        CssMediaType::Screen
    ));
    assert!(!media_query_applies(
        "(min-width: 62.5em)",
        (999.0, 720.0),
        CssMediaType::Screen
    ));
    // Mismatched range directions must fail per CSS MQ4.
    assert!(!media_query_applies(
        "(48rem <= width >= 64rem)",
        (1280.0, 720.0),
        CssMediaType::Screen
    ));
    // Negated parenthesized range + desktop hover/pointer defaults.
    assert!(media_query_applies(
        "(not (width < 48rem)) and (hover: hover) and (pointer: fine)",
        (1280.0, 720.0),
        CssMediaType::Screen
    ));
    assert!(!media_query_applies(
        "(pointer: coarse)",
        (1280.0, 720.0),
        CssMediaType::Screen
    ));
}

/// `(orientation: …)` is the viewport's shape, and a square hangs
/// portrait — the height is not below the width. Chrome 158 answers
/// portrait at 100x100 and at 50x50; the cascade had no `orientation`
/// at all, so rules under it never applied while `matchMedia` said they
/// did.
#[test]
fn media_orientation_reads_the_viewport_shape() {
    for (viewport, portrait, landscape) in [
        ((500.0, 900.0), true, false),
        ((900.0, 500.0), false, true),
        ((500.0, 500.0), true, false),
        ((50.0, 50.0), true, false),
        ((500.0, 499.0), false, true),
    ] {
        for (query, answer) in [
            ("(orientation: portrait)", portrait),
            ("(ORIENTATION: LANDSCAPE)", landscape),
        ] {
            assert_eq!(
                media_query_applies(query, viewport, CssMediaType::Screen),
                answer,
                "{query} at {viewport:?}"
            );
        }
    }
    // In a list, under a negation, behind a media type — the usual places.
    assert!(media_query_applies(
        "(orientation: portrait), (min-width: 10000px)",
        (500.0, 900.0),
        CssMediaType::Screen
    ));
    assert!(!media_query_applies(
        "not (orientation: portrait)",
        (500.0, 900.0),
        CssMediaType::Screen
    ));
    assert!(media_query_applies(
        "screen and (orientation: landscape)",
        (900.0, 500.0),
        CssMediaType::Screen
    ));
    // A value the feature does not have is not a match.
    assert!(!media_query_applies(
        "(orientation: square)",
        (500.0, 500.0),
        CssMediaType::Screen
    ));
}

/// Issue #29: `Emulation.setEmulatedMedia` features replace the
/// prefers-* truth tables wholesale — matching arms must start (and
/// stop) applying through the override path.
#[test]
fn emulated_media_features_flip_media_arms() {
    let css = r#"
        @media (prefers-color-scheme: dark) { .dark { color: blue; } }
        @media (prefers-reduced-motion: reduce) { .rm { display: none; } }
    "#;
    let base = parse_stylesheet_for(css, (1280.0, 720.0), CssMediaType::Screen);
    assert!(base.is_empty(), "no emulation → persona defaults: {base:?}");

    let emu = MediaOverrides {
        features: vec![
            ("prefers-color-scheme".into(), "dark".into()),
            ("prefers-reduced-motion".into(), "reduce".into()),
        ],
    };
    let rules = parse_stylesheet_timed_with(css, (1280.0, 720.0), CssMediaType::Screen, &emu).0;
    let sels: Vec<&str> = rules.iter().map(|r| r.selector.as_str()).collect();
    assert!(sels.contains(&".dark"), "{sels:?}");
    assert!(sels.contains(&".rm"), "{sels:?}");

    // An emulated value only satisfies the matching value, not any value.
    let dark = MediaOverrides {
        features: vec![("prefers-color-scheme".into(), "dark".into())],
    };
    let rules = parse_stylesheet_timed_with(
        "@media (prefers-color-scheme: light) { .light { color: red; } }",
        (1280.0, 720.0),
        CssMediaType::Screen,
        &dark,
    )
    .0;
    assert!(rules.is_empty(), "emulated dark ≠ light: {rules:?}");
}

/// Issue #29: emulating the media TYPE keeps `all` arms and drops
/// `screen` arms, while feature overrides still apply under print.
#[test]
fn emulated_print_media_type_and_all_token() {
    let css = r#"
        @media print { .paper { color: black; } }
        @media screen { .ui { color: blue; } }
        @media all { .every { color: green; } }
        @media (prefers-reduced-motion: no-preference) { .anim { color: red; } }
    "#;
    let emu = MediaOverrides {
        features: vec![("prefers-reduced-motion".into(), "reduce".into())],
    };
    let rules = parse_stylesheet_timed_with(css, (1280.0, 720.0), CssMediaType::Print, &emu).0;
    let sels: Vec<&str> = rules.iter().map(|r| r.selector.as_str()).collect();
    assert!(sels.contains(&".paper"), "{sels:?}");
    assert!(!sels.contains(&".ui"), "{sels:?}");
    assert!(
        sels.contains(&".every"),
        "`all` applies under print: {sels:?}"
    );
    assert!(
        !sels.contains(&".anim"),
        "emulated reduce ≠ no-preference: {sels:?}"
    );
}

#[test]
fn supports_conditions_evaluate() {
    let css = r#"
        @supports (display: grid) { .g { display: grid; } }
        @supports not (display: nonexistent-thing) { .n { color: red; } }
        @supports ((display: grid) and (display: flex)) { .af { color: blue; } }
        @supports (display: totally-bogus-value-is-still-a-declaration-probe-false) { .x { color: green; } }
    "#;
    let rules = parse_stylesheet(css);
    let sels: Vec<&str> = rules.iter().map(|r| r.selector.as_str()).collect();
    assert!(sels.contains(&".g"), "{sels:?}");
    assert!(sels.contains(&".n"), "{sels:?}");
    assert!(sels.contains(&".af"), "{sels:?}");
    assert!(!sels.contains(&".x"), "{sels:?}");
}

#[test]
fn supports_157_retruth_extras_and_20_families() {
    // #25: names probed true on real Chrome 157.0.8103.38 over the 750-name
    // enumeration land in CHROME_EXTRA_PROPS; the no-layout-behind families
    // (#20) stay false so feature detection takes fallback paths.
    let css = r#"
        @supports (text-fit: auto) { .tf { color: red; } }
        @supports (window-drag: drag) { .wd { color: red; } }
        @supports (column-rule: 1px solid red) { .cr { color: red; } }
        @supports (x: 10px) { .svgx { color: red; } }
        @supports (text-fit: subgrid) { .sub { color: red; } }
        @supports (anchor-name: --a) { .an { color: red; } }
        @supports (position-anchor: --a) { .pa { color: red; } }
        @supports (scroll-timeline-name: --t) { .st { color: red; } }
        @supports (animation-timeline: --t) { .at { color: red; } }
        @supports (timeline-trigger-name: --t) { .tt { color: red; } }
        @supports (interest-delay: 1s) { .id { color: red; } }
        @supports (scroll-marker-group: after) { .sm { color: red; } }
    "#;
    let rules = parse_stylesheet(css);
    let sels: Vec<&str> = rules.iter().map(|r| r.selector.as_str()).collect();
    for present in [".tf", ".wd", ".cr", ".svgx"] {
        assert!(sels.contains(&present), "157 extra must be true: {sels:?}");
    }
    for absent in [".sub", ".an", ".pa", ".st", ".at", ".tt", ".id", ".sm"] {
        assert!(
            !sels.contains(&absent),
            "#20/no-layout family must stay false: {sels:?}"
        );
    }
}

#[test]
fn layer_bodies_flatten_and_font_face_dropped() {
    let css = r#"
        @layer base { .in-layer { color: red; } }
        @font-face { font-family: X; src: url(x.ttf); }
        @import url(other.css);
        .top { color: blue; }
    "#;
    let rules = parse_stylesheet(css);
    let sels: Vec<&str> = rules.iter().map(|r| r.selector.as_str()).collect();
    assert!(sels.contains(&".in-layer"), "{sels:?}");
    assert!(sels.contains(&".top"), "{sels:?}");
    assert_eq!(rules.len(), 2, "@font-face/@import must drop: {sels:?}");
}

#[test]
fn keyframes_and_import_do_not_bleed_into_next_selector() {
    let css = "@keyframes spin { from { opacity: 0; } } .after { color: red; }";
    let rules = parse_stylesheet(css);
    assert_eq!(rules.len(), 1, "{rules:?}");
    assert_eq!(rules[0].selector, ".after");
}

#[test]
fn collect_selector_attr_names_extracts_bracket_idents() {
    let rules = vec![
        ParsedRule::new("[data-x]".into(), String::new(), 0),
        ParsedRule::new(".a[aria-expanded=\"true\"]:hover".into(), String::new(), 0),
        ParsedRule::new("[TabIndex]".into(), String::new(), 0),
        ParsedRule::new("[lang|=en]".into(), String::new(), 0),
        ParsedRule::new(".plain > #id".into(), String::new(), 0),
    ];
    let names = collect_selector_attr_names(&rules);
    assert!(names.contains("data-x"), "{names:?}");
    assert!(names.contains("aria-expanded"), "{names:?}");
    assert!(names.contains("tabindex"), "lowercased: {names:?}");
    assert!(names.contains("lang"), "{names:?}");
    assert!(!names.contains("true"), "value is not a name: {names:?}");
    assert_eq!(names.len(), 4, "{names:?}");
    assert!(collect_selector_attr_names(&[]).is_empty());
}

// ---- declarations & computed style ----

#[test]
fn declaration_splitting_handles_quotes_and_nested_blocks() {
    let decls =
        r#"content: "a;b"; background: url(x(1;2).png); width: 4px; & :hover { color: red; }"#;
    let parsed = split_declarations(decls);
    let names: Vec<&str> = parsed.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, vec!["content", "background", "width"], "{parsed:?}");
    // The nested block is one dropped chunk (unparseable as declarations).
}

#[test]
fn shorthand_expansion_four_value_forms() {
    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "margin: 1px 2px 3px 4px; padding: 8px");
    assert_eq!(s.margin.top, Some(Length::Px(1.0)));
    assert_eq!(s.margin.right, Some(Length::Px(2.0)));
    assert_eq!(s.margin.bottom, Some(Length::Px(3.0)));
    assert_eq!(s.margin.left, Some(Length::Px(4.0)));
    assert_eq!(s.padding.top, Some(Length::Px(8.0)));
    assert_eq!(s.padding.left, Some(Length::Px(8.0)));

    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "margin: 5px 6px");
    assert_eq!(
        (s.margin.top, s.margin.bottom),
        (Some(Length::Px(5.0)), Some(Length::Px(5.0)))
    );
    assert_eq!(
        (s.margin.right, s.margin.left),
        (Some(Length::Px(6.0)), Some(Length::Px(6.0)))
    );

    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "margin: 7px 8px 9px");
    assert_eq!(s.margin.bottom, Some(Length::Px(9.0)));
    assert_eq!(
        s.margin.left,
        Some(Length::Px(8.0)),
        "3-value form mirrors right to left"
    );
}

#[test]
fn colors_parse_named_hex_short_hex() {
    assert_eq!(parse_color("red"), Some(Color(255, 0, 0, 255)));
    assert_eq!(parse_color("#00ff00"), Some(Color(0, 255, 0, 255)));
    assert_eq!(parse_color("#f00"), Some(Color(255, 0, 0, 255)));
    assert_eq!(parse_color("#ff000080").map(|c| c.3), Some(128));
    // rgb()/rgba() absorbed in batch 4a (was "out of slice scope").
    assert_eq!(parse_color("rgb(1,2,3)"), Some(Color(1, 2, 3, 255)));
}

#[test]
fn unitless_nonzero_lengths_rejected() {
    let mut s = ComputedStyle::default();
    apply_declarations(
        &mut s,
        "margin-top: 0; margin-bottom: 12; padding-left: 3px",
    );
    assert_eq!(
        s.margin.top,
        Some(Length::Px(0.0)),
        "zero is a valid unitless length"
    );
    assert_eq!(
        s.margin.bottom, None,
        "nonzero unitless length is invalid CSS"
    );
    assert_eq!(s.padding.left, Some(Length::Px(3.0)));
}

// ---- cascade ----

#[test]
fn cascade_specificity_then_source_order_then_inline() {
    let tree = diting_dom::tree_sink::parse_html(
        r#"<p id="main" class="intro" style="color: green">x</p>"#,
    );
    let node = tree.get_element_by_id("main").unwrap();

    let rules = [
        ParsedRule::new("p".into(), "color: #111111".into(), 0),
        ParsedRule::new(".intro".into(), "color: #222222".into(), 0),
        ParsedRule::new("#main".into(), "color: #333333".into(), 0),
    ];
    // Compile through our own diting_dom selectors for specificity truth.
    let matched: Vec<(&ParsedRule, u32)> = rules
        .iter()
        .filter_map(|rule| {
            tree.compile_rule_selector(&rule.selector)
                .map(|compiled| (rule, compiled.specificity()))
        })
        .collect();
    assert_eq!(matched.len(), 3);

    let computed = cascade_element(
        "p",
        &tree,
        node,
        &matched,
        None,
        Some("background-color: #abcdef"),
        DEFAULT_ROOT_FONT_SIZE,
        (1280.0, 720.0),
    );
    assert_eq!(
        computed.color,
        Some(Color(0x33, 0x33, 0x33, 0xff)),
        "id specificity beats class beats tag: {computed:?}"
    );
    assert_eq!(
        computed.background_color,
        Some(Color(0xab, 0xcd, 0xef, 0xff)),
        "inline style applies last"
    );
}

/// transform viewport units (the deck/carousel idiom): `translateX(100vw)`
/// at an 800px viewport is 800px — before this the whole declaration was
/// dropped and every slide of such a deck rendered un-transformed. The
/// unitless entry point keeps folding against DEFAULT_VIEWPORT.
#[test]
fn parse_transform_folds_vw_vh_against_viewport() {
    let t = parse_transform_with_vp("translateX(100vw)", 800.0, 600.0).expect("vw parses");
    assert_eq!(t.tx, Length::Px(800.0));
    let t = parse_transform_with_vp("translateY(50vh)", 800.0, 600.0).expect("vh parses");
    assert_eq!(t.ty, Length::Px(300.0));
    let t =
        parse_transform_with_vp("translate(25vw, 10px)", 800.0, 600.0).expect("two-arg translate");
    assert_eq!((t.tx, t.ty), (Length::Px(200.0), Length::Px(10.0)));
    let t = parse_transform("translateX(100vw)").expect("default-viewport path parses");
    assert_eq!(t.tx, Length::Px(DEFAULT_VIEWPORT.0));
}

/// CSS 2.1 §6.4.1: author `!important` beats inline *normal*, and inline
/// `!important` beats author `!important` back. The deck case is the
/// first half — a stylesheet `transform: none !important` (in an
/// `@media print` un-stack block) must clear the inline
/// `translateX(100vw)` the carousel script wrote; without importance
/// handling the raw value reached the parser with the suffix attached
/// and the declaration was silently dropped.
#[test]
fn cascade_important_beats_inline_and_important_inline_wins() {
    let tree = diting_dom::tree_sink::parse_html(r#"<p id="main" class="slide">x</p>"#);
    let node = tree.get_element_by_id("main").unwrap();
    let rules = [ParsedRule::new(
        ".slide".into(),
        "margin-top: 1px !important; transform: none !important".into(),
        0,
    )];
    let matched: Vec<(&ParsedRule, u32)> = rules
        .iter()
        .filter_map(|rule| {
            tree.compile_rule_selector(&rule.selector)
                .map(|compiled| (rule, compiled.specificity()))
        })
        .collect();

    let computed = cascade_element(
        "p",
        &tree,
        node,
        &matched,
        None,
        Some("margin-top: 9px; transform: translateY(100vh)"),
        DEFAULT_ROOT_FONT_SIZE,
        (800.0, 600.0),
    );
    assert_eq!(
        computed.margin.top,
        Some(Length::Px(1.0)),
        "author !important beats inline normal"
    );
    assert_eq!(
        computed.transform, None,
        "transform:none !important clears the inline transform"
    );

    // And the top tier: inline !important flips it back (case-insensitive
    // suffix — strip_important matches lowercased).
    let computed = cascade_element(
        "p",
        &tree,
        node,
        &matched,
        None,
        Some("margin-top: 4px !IMPORTANT"),
        DEFAULT_ROOT_FONT_SIZE,
        (800.0, 600.0),
    );
    assert_eq!(
        computed.margin.top,
        Some(Length::Px(4.0)),
        "inline !important beats author !important"
    );
}

#[test]
fn inheritance_flows_from_parent_and_author_overrides() {
    let tree = diting_dom::tree_sink::parse_html(r#"<section><p>x</p><em>y</em></section>"#);
    let section = tree.query_selector("section").unwrap().unwrap();
    let em = tree.query_selector("em").unwrap().unwrap();

    let parent = ComputedStyle {
        color: Some(Color(51, 51, 51, 255)),
        font_size: Some(18.0),
        text_align: Some(TextAlign::Center),
        ..Default::default()
    };
    // No matched author rules for <em>: pure inheritance + UA defaults.
    let child = cascade_element(
        "em",
        &tree,
        em,
        &[],
        Some(&parent),
        None,
        DEFAULT_ROOT_FONT_SIZE,
        (1280.0, 720.0),
    );
    assert_eq!(child.color, parent.color, "color inherits");
    assert_eq!(child.font_size, parent.font_size, "font-size inherits");
    assert_eq!(child.text_align, parent.text_align, "text-align inherits");
    assert_eq!(child.display, Some(Display::Inline), "UA default for <em>");

    // Author rule on the child overrides the inherited color only.
    let rule = ParsedRule::new("em".into(), "color: red".into(), 0);
    let spec = tree.compile_rule_selector("em").unwrap().specificity();
    let overridden = cascade_element(
        "em",
        &tree,
        em,
        &[(&rule, spec)],
        Some(&parent),
        None,
        DEFAULT_ROOT_FONT_SIZE,
        (1280.0, 720.0),
    );
    assert_eq!(overridden.color, Some(Color(255, 0, 0, 255)));
    assert_eq!(
        overridden.font_size, parent.font_size,
        "unmentioned props still inherit"
    );

    // Section itself: block UA default even with no author CSS.
    let block = cascade_element(
        "section",
        &tree,
        section,
        &[],
        None,
        None,
        DEFAULT_ROOT_FONT_SIZE,
        (1280.0, 720.0),
    );
    assert_eq!(block.display, Some(Display::Block));
}

/// blitz#940: form controls carry their OWN UA font and do not inherit the
/// page's — absolute 13.3333px (not parent-folded), sans family (monospace
/// for textarea), weight 400 (a <b> wrapper must not bold the label), and
/// line-height normal (the form paint centers runs as (h − lh)/2, so an
/// inherited line-height:3 pushes the text out of the ~22px box). Author
/// declarations override every slot — the `input { font: inherit }` reset
/// contract.
#[test]
fn form_controls_carry_ua_font_not_inherited() {
    let tree =
        diting_dom::tree_sink::parse_html(r#"<div><input><textarea></textarea><em>x</em></div>"#);
    let input = tree.query_selector("input").unwrap().unwrap();
    let textarea = tree.query_selector("textarea").unwrap().unwrap();
    let em = tree.query_selector("em").unwrap().unwrap();

    // A loud parent: everything a form control must NOT take from the page.
    let parent = ComputedStyle {
        font_size: Some(24.0),
        font_family: Some("monospace".into()),
        font_weight: Some(700),
        line_height: Some(LineHeightSpec::Number(3.0)),
        ..Default::default()
    };
    let cs = cascade_element(
        "input",
        &tree,
        input,
        &[],
        Some(&parent),
        None,
        DEFAULT_ROOT_FONT_SIZE,
        (1280.0, 720.0),
    );
    assert_eq!(
        cs.font_size,
        Some(13.3333),
        "absolute UA size, not parent-folded"
    );
    assert_eq!(
        cs.font_family.as_deref(),
        Some("sans-serif"),
        "UA sans, not inherited mono"
    );
    assert_eq!(cs.font_weight, Some(400), "UA reset beats inherited bold");
    assert_eq!(
        cs.line_height,
        Some(LineHeightSpec::Normal),
        "UA normal beats inherited 3"
    );

    let t_cs = cascade_element(
        "textarea",
        &tree,
        textarea,
        &[],
        Some(&parent),
        None,
        DEFAULT_ROOT_FONT_SIZE,
        (1280.0, 720.0),
    );
    assert_eq!(
        t_cs.font_family.as_deref(),
        Some("monospace"),
        "textarea is the mono member"
    );
    assert_eq!(t_cs.font_size, Some(13.3333));

    // Plain tags keep inheriting every slot — only the control family opts out.
    let e_cs = cascade_element(
        "em",
        &tree,
        em,
        &[],
        Some(&parent),
        None,
        DEFAULT_ROOT_FONT_SIZE,
        (1280.0, 720.0),
    );
    assert_eq!(e_cs.font_size, Some(24.0));
    assert_eq!(e_cs.font_family.as_deref(), Some("monospace"));
    assert_eq!(e_cs.font_weight, Some(700));
    assert_eq!(e_cs.line_height, Some(LineHeightSpec::Number(3.0)));

    // The reset contract: author declarations override every UA slot, and an
    // author em still folds against the parent (the UA row is absolute only).
    let rule = ParsedRule::new(
        "input".into(),
        "font-size: 2em; font-family: serif; font-weight: 700; line-height: 2".into(),
        0,
    );
    let spec = tree.compile_rule_selector("input").unwrap().specificity();
    let authored = cascade_element(
        "input",
        &tree,
        input,
        &[(&rule, spec)],
        Some(&parent),
        None,
        DEFAULT_ROOT_FONT_SIZE,
        (1280.0, 720.0),
    );
    assert_eq!(
        authored.font_size,
        Some(48.0),
        "2em folds against the 24px parent"
    );
    assert_eq!(authored.font_family.as_deref(), Some("serif"));
    assert_eq!(authored.font_weight, Some(700));
    assert_eq!(authored.line_height, Some(LineHeightSpec::Number(2.0)));
}

#[test]
fn th_centers_by_default_and_beats_an_inherited_align() {
    let tree = diting_dom::tree_sink::parse_html(
        r#"<table><tr><th>x</th><td><em>z</em></td></tr></table>"#,
    );
    let th = tree.query_selector("th").unwrap().unwrap();
    let td = tree.query_selector("td").unwrap().unwrap();
    let em = tree.query_selector("em").unwrap().unwrap();

    let th_cs = cascade_element(
        "th",
        &tree,
        th,
        &[],
        None,
        None,
        DEFAULT_ROOT_FONT_SIZE,
        (1280.0, 720.0),
    );
    assert_eq!(th_cs.text_align, Some(TextAlign::Center), "UA center on th");
    let td_cs = cascade_element(
        "td",
        &tree,
        td,
        &[],
        None,
        None,
        DEFAULT_ROOT_FONT_SIZE,
        (1280.0, 720.0),
    );
    assert_eq!(td_cs.text_align, None, "td stays start-aligned");

    // The element's own UA declaration beats an inherited value: a th
    // stays centered inside a right-aligned ancestor, plain tags inherit.
    let parent = ComputedStyle {
        text_align: Some(TextAlign::Right),
        ..Default::default()
    };
    let centered = cascade_element(
        "th",
        &tree,
        th,
        &[],
        Some(&parent),
        None,
        DEFAULT_ROOT_FONT_SIZE,
        (1280.0, 720.0),
    );
    assert_eq!(centered.text_align, Some(TextAlign::Center));
    let right = cascade_element(
        "em",
        &tree,
        em,
        &[],
        Some(&parent),
        None,
        DEFAULT_ROOT_FONT_SIZE,
        (1280.0, 720.0),
    );
    assert_eq!(right.text_align, Some(TextAlign::Right));
}

#[test]
fn table_height_attribute_is_a_presentational_hint() {
    let tree = diting_dom::tree_sink::parse_html(
        r#"<table><tr height="30"><td height="55">x</td><td style="height:10px">y</td></tr></table>"#,
    );
    let td1 = tree.query_selector("td").unwrap().unwrap();
    let td2 = tree.query_selector("td[style]").unwrap().unwrap();
    let tr = tree.query_selector("tr").unwrap().unwrap();

    let cs = cascade_element(
        "td",
        &tree,
        td1,
        &[],
        None,
        None,
        DEFAULT_ROOT_FONT_SIZE,
        (1280.0, 720.0),
    );
    assert_eq!(cs.height, Some(Length::Px(55.0)), "attr height lands as px");
    // Inline style applies after the hint and wins.
    let authored = cascade_element(
        "td",
        &tree,
        td2,
        &[],
        None,
        Some("height:10px"),
        DEFAULT_ROOT_FONT_SIZE,
        (1280.0, 720.0),
    );
    assert_eq!(authored.height, Some(Length::Px(10.0)));
    let tr_cs = cascade_element(
        "tr",
        &tree,
        tr,
        &[],
        None,
        None,
        DEFAULT_ROOT_FONT_SIZE,
        (1280.0, 720.0),
    );
    assert_eq!(tr_cs.height, Some(Length::Px(30.0)));
    // Non-table tags ignore the attribute entirely.
    let plain = cascade_element(
        "div",
        &tree,
        td1,
        &[],
        None,
        None,
        DEFAULT_ROOT_FONT_SIZE,
        (1280.0, 720.0),
    );
    assert_eq!(plain.height, None, "height attr is table-cell/row only");
}

#[test]
fn td_nowrap_attribute_is_a_presentational_hint() {
    // #135 (blitz#931): td[nowrap]/th[nowrap] reads as white-space: nowrap,
    // presence-based, slotted below every author declaration.
    let tree = diting_dom::tree_sink::parse_html(
        r#"<table><tr><td nowrap>x</td><td style="white-space:normal" nowrap>y</td></tr></table>"#,
    );
    let td1 = tree.query_selector("td").unwrap().unwrap();
    let td2 = tree.query_selector("td[style]").unwrap().unwrap();

    let cs = cascade_element(
        "td",
        &tree,
        td1,
        &[],
        None,
        None,
        DEFAULT_ROOT_FONT_SIZE,
        (1280.0, 720.0),
    );
    assert_eq!(
        cs.white_space,
        Some(WhiteSpace::Nowrap),
        "attr nowrap lands as white-space: nowrap"
    );
    // Inline style applies after the hint and wins.
    let authored = cascade_element(
        "td",
        &tree,
        td2,
        &[],
        None,
        Some("white-space:normal"),
        DEFAULT_ROOT_FONT_SIZE,
        (1280.0, 720.0),
    );
    assert_eq!(
        authored.white_space,
        Some(WhiteSpace::Normal),
        "author white-space outranks the hint"
    );
    // Non-table tags ignore the attribute entirely.
    let plain = cascade_element(
        "div",
        &tree,
        td1,
        &[],
        None,
        None,
        DEFAULT_ROOT_FONT_SIZE,
        (1280.0, 720.0),
    );
    assert_eq!(plain.white_space, None, "nowrap attr is table-cell only");
}

#[test]
fn var_substitutes_from_custom_properties_and_inherits() {
    let tree = diting_dom::tree_sink::parse_html(r#"<section><p>x</p><span>y</span></section>"#);
    let section = tree.query_selector("section").unwrap().unwrap();
    let span = tree.query_selector("span").unwrap().unwrap();

    let root_rule = ParsedRule::new(
        "section".into(),
        "--main-color: #ff0000; color: var(--main-color)".into(),
        0,
    );
    let spec = tree.compile_rule_selector("section").unwrap().specificity();
    let parent = cascade_element(
        "section",
        &tree,
        section,
        &[(&root_rule, spec)],
        None,
        None,
        DEFAULT_ROOT_FONT_SIZE,
        (1280.0, 720.0),
    );
    assert_eq!(
        parent.color,
        Some(Color(255, 0, 0, 255)),
        "var() resolves against same-element custom property"
    );
    assert_eq!(
        parent.custom.get("--main-color").map(String::as_str),
        Some("#ff0000")
    );

    // Child with no rules: custom map inherits (and would feed its own var()s).
    let child = cascade_element(
        "span",
        &tree,
        span,
        &[],
        Some(&parent),
        None,
        DEFAULT_ROOT_FONT_SIZE,
        (1280.0, 720.0),
    );
    assert_eq!(
        child.custom.get("--main-color").map(String::as_str),
        Some("#ff0000"),
        "custom properties inherit"
    );

    // Child rule USING the inherited custom property.
    let use_rule = ParsedRule::new("span".into(), "color: var(--main-color)".into(), 0);
    let use_spec = tree.compile_rule_selector("span").unwrap().specificity();
    let styled = cascade_element(
        "span",
        &tree,
        span,
        &[(&use_rule, use_spec)],
        Some(&parent),
        None,
        DEFAULT_ROOT_FONT_SIZE,
        (1280.0, 720.0),
    );
    assert_eq!(
        styled.color,
        Some(Color(255, 0, 0, 255)),
        "var() resolves against inherited custom property"
    );
}

#[test]
fn var_fallback_and_unresolved_behavior() {
    let tree = diting_dom::tree_sink::parse_html(r#"<p>x</p>"#);
    let p = tree.query_selector("p").unwrap().unwrap();

    let rule = ParsedRule::new(
        "p".into(),
        "color: var(--missing, rgb(0, 0, 255)); background-color: var(--missing)".into(),
        0,
    );
    let spec = tree.compile_rule_selector("p").unwrap().specificity();

    let parent = ComputedStyle {
        color: Some(Color(1, 2, 3, 255)),
        ..Default::default()
    };
    let cs = cascade_element(
        "p",
        &tree,
        p,
        &[(&rule, spec)],
        Some(&parent),
        None,
        DEFAULT_ROOT_FONT_SIZE,
        (1280.0, 720.0),
    );
    // Fallback may contain commas (rgb) — split_top_comma keeps it whole.
    assert_eq!(
        cs.color,
        Some(Color(0, 0, 255, 255)),
        "fallback (with commas) substitutes"
    );
    // Unresolved without fallback: declaration dropped, inherited value survives (IACVT approximation).
    assert_eq!(
        cs.background_color, None,
        "unresolved var() drops the declaration"
    );
}

#[test]
fn var_in_dimensions_and_chained_custom_properties() {
    let tree = diting_dom::tree_sink::parse_html(r#"<div>x</div>"#);
    let div = tree.query_selector("div").unwrap().unwrap();

    let rule = ParsedRule::new(
        "div".into(),
        "--w: 100px; width: var(--w); --a: var(--b); --b: 10px; padding-top: var(--a)".into(),
        0,
    );
    let spec = tree.compile_rule_selector("div").unwrap().specificity();
    let cs = cascade_element(
        "div",
        &tree,
        div,
        &[(&rule, spec)],
        None,
        None,
        DEFAULT_ROOT_FONT_SIZE,
        (1280.0, 720.0),
    );
    assert_eq!(
        cs.width,
        Some(Length::Px(100.0)),
        "var() resolves in dimensions"
    );
    // --a references --b (declared earlier in the list): stored raw and
    // substituted when `padding-top` uses --a, so chains resolve.
    assert_eq!(
        cs.padding.top,
        Some(Length::Px(10.0)),
        "chained custom properties resolve at use time"
    );
}

#[test]
fn custom_property_names_are_case_sensitive() {
    let mut s = ComputedStyle::default();
    let fonts = FontCtx::default();
    assert!(apply_declarations_with(
        &mut s,
        "--Main: 5px; width: var(--Main)",
        &fonts
    ));
    assert_eq!(
        s.width,
        Some(Length::Px(5.0)),
        "--Main round-trips case-sensitively"
    );

    let mut s2 = ComputedStyle::default();
    apply_declarations_with(&mut s2, "--Main: 5px; width: var(--main, 9px)", &fonts);
    assert_eq!(
        s2.width,
        Some(Length::Px(9.0)),
        "--main does NOT match --Main (case-sensitive)"
    );
}

// ---- line-height + UA box defaults (§49 parity fixes) ----

#[test]
fn line_height_parses_all_forms_and_inherits_as_number() {
    let tree =
        diting_dom::tree_sink::parse_html(r#"<div id="outer"><div id="inner">x</div></div>"#);
    let outer = tree.query_selector("#outer").unwrap().unwrap();
    let inner = tree.query_selector("#inner").unwrap().unwrap();

    let rule = ParsedRule::new("#outer".into(), "line-height: 1.6".into(), 0);
    let spec = tree.compile_rule_selector("#outer").unwrap().specificity();
    let parent = cascade_element(
        "div",
        &tree,
        outer,
        &[(&rule, spec)],
        None,
        None,
        DEFAULT_ROOT_FONT_SIZE,
        (1280.0, 720.0),
    );
    assert_eq!(parent.line_height, Some(LineHeightSpec::Number(1.6)));

    // The child inherits the NUMBER (spec computed value) — it scales
    // against whichever font-size the text actually uses.
    let child = cascade_element(
        "div",
        &tree,
        inner,
        &[],
        Some(&parent),
        None,
        DEFAULT_ROOT_FONT_SIZE,
        (1280.0, 720.0),
    );
    assert_eq!(child.line_height, Some(LineHeightSpec::Number(1.6)));

    // Length forms collapse to absolute px (em against own font-size).
    let px_rule = ParsedRule::new(
        "#inner".into(),
        "font-size: 20px; line-height: 1.5em".into(),
        0,
    );
    let spec2 = tree.compile_rule_selector("#inner").unwrap().specificity();
    let sized = cascade_element(
        "div",
        &tree,
        inner,
        &[(&px_rule, spec2)],
        None,
        None,
        DEFAULT_ROOT_FONT_SIZE,
        (1280.0, 720.0),
    );
    assert_eq!(sized.line_height, Some(LineHeightSpec::Px(30.0)));
    assert_eq!(sized.font_size, Some(20.0));

    // `normal` and percentages fold to their canonical forms.
    let mut s = ComputedStyle::default();
    assert!(apply_one(
        &mut s,
        "line-height",
        "normal",
        &FontCtx::default()
    ));
    assert_eq!(s.line_height, Some(LineHeightSpec::Normal));
    assert!(apply_one(
        &mut s,
        "line-height",
        "150%",
        &FontCtx::default()
    ));
    assert_eq!(s.line_height, Some(LineHeightSpec::Number(1.5)));
    assert!(!apply_one(
        &mut s,
        "line-height",
        "nonsense",
        &FontCtx::default()
    ));
    // Unitless numbers are legal ONLY here: `1.6` parses, `1.6px`-shaped
    // junk and negative values don't.
    assert!(apply_one(&mut s, "line-height", "1.6", &FontCtx::default()));
    assert!(!apply_one(
        &mut s,
        "line-height",
        "-1.2",
        &FontCtx::default()
    ));
}

#[test]
fn font_shorthand_grammar() {
    let f = FontCtx::default();
    // Bare size+family: weight defaults 400, no line-height given.
    let p = parse_font_shorthand("20px monospace", &f).unwrap();
    assert_eq!(p.weight, 400);
    assert_eq!(p.size_px, Some(20.0));
    assert_eq!(p.line_height, None);
    assert_eq!(p.family, "monospace");

    // Front-walk consumes style+weight in any order; em size folds
    // against the context; em line-height folds against the NEW size.
    let p = parse_font_shorthand("italic bold 1.5em/1.5em serif", &f).unwrap();
    assert_eq!(p.weight, 700);
    assert_eq!(p.size_px, Some(24.0));
    assert_eq!(p.line_height, Some(LineHeightSpec::Px(36.0)));
    assert_eq!(p.family, "serif");

    // Attached /line-height (px), quoted family stays verbatim.
    let p = parse_font_shorthand("12px/18px \"Times New Roman\", serif", &f).unwrap();
    assert_eq!(p.line_height, Some(LineHeightSpec::Px(18.0)));
    assert_eq!(p.family, "\"Times New Roman\", serif");

    // Detached slash forms + % lh behaves like a multiplier.
    assert_eq!(
        parse_font_shorthand("20px / 1.5 serif", &f)
            .unwrap()
            .line_height,
        Some(LineHeightSpec::Number(1.5))
    );
    assert_eq!(
        parse_font_shorthand("20px /1.5 serif", &f)
            .unwrap()
            .line_height,
        Some(LineHeightSpec::Number(1.5))
    );
    assert_eq!(
        parse_font_shorthand("20px/120% serif", &f)
            .unwrap()
            .line_height,
        Some(LineHeightSpec::Number(1.2))
    );

    // System font keywords and global keywords are not modeled.
    for kw in ["caption", "status-bar", "inherit", "initial"] {
        assert!(parse_font_shorthand(kw, &f).is_none(), "{kw}");
    }
    // Size and family are both mandatory; a bad size kills the whole
    // shorthand (no partial application).
    assert!(parse_font_shorthand("20px", &f).is_none());
    assert!(parse_font_shorthand("20orpx serif", &f).is_none());

    // apply_one wiring: size/family/weight land, and line-height resets
    // to normal when the shorthand carries none (shorthand semantics).
    let mut s = ComputedStyle::default();
    assert!(apply_one(&mut s, "font", "bold 20px monospace", &f));
    assert_eq!(s.font_size, Some(20.0));
    assert_eq!(s.font_family.as_deref(), Some("monospace"));
    assert_eq!(s.font_weight, Some(700));
    assert_eq!(s.line_height, Some(LineHeightSpec::Normal));
    assert!(!apply_one(&mut s, "font", "caption", &f));
}

#[test]
fn text_decoration_grammar() {
    let f = FontCtx::default();
    let mut s = ComputedStyle::default();
    assert!(apply_one(&mut s, "text-decoration", "underline", &f));
    assert_eq!(
        s.text_decoration_line,
        Some(TextDecorations {
            underline: true,
            overline: false,
            line_through: false,
            pierce: false
        })
    );
    // Multi-line longhand unions.
    assert!(apply_one(
        &mut s,
        "text-decoration-line",
        "underline line-through",
        &f
    ));
    assert_eq!(
        s.text_decoration_line,
        Some(TextDecorations {
            underline: true,
            overline: false,
            line_through: true,
            pierce: false
        })
    );
    // Style, color, and thickness are stored with the line.
    assert!(apply_one(
        &mut s,
        "text-decoration",
        "underline wavy red 2px",
        &f
    ));
    assert_eq!(
        s.text_decoration_line,
        Some(TextDecorations {
            underline: true,
            overline: false,
            line_through: false,
            pierce: false
        })
    );
    // `none` is a real declaration (kills UA decorations); overline alone
    // is legal; garbage invalidates the whole declaration.
    assert!(apply_one(&mut s, "text-decoration", "none", &f));
    assert_eq!(s.text_decoration_line, Some(TextDecorations::default()));
    assert!(apply_one(&mut s, "text-decoration-line", "overline", &f));
    assert_eq!(
        s.text_decoration_line,
        Some(TextDecorations {
            underline: false,
            overline: true,
            line_through: false,
            pierce: false
        })
    );
    assert!(!apply_one(&mut s, "text-decoration", "sideways", &f));
    assert!(!apply_one(&mut s, "text-decoration-line", "wavy", &f));
    // Style alone is a real shorthand: the line resets to none, solid is
    // the initial style.
    assert!(apply_one(&mut s, "text-decoration", "solid", &f));
    assert!(s.text_decoration_line.unwrap().is_empty());
    assert!(s.text_decoration_style.is_none());
    assert!(apply_one(
        &mut s,
        "text-decoration",
        "underline wavy red",
        &f
    ));
    assert_eq!(s.text_decoration_style, Some(DecoStyle::Wavy));
    assert_eq!(s.text_decoration_color, Some(Color(255, 0, 0, 255)));
}

#[test]
fn outline_grammar_matches_chrome() {
    let f = FontCtx::default();
    let mut s = ComputedStyle::default();
    assert!(apply_one(&mut s, "outline", "2px dashed blue", &f));
    assert_eq!(s.outline_style, Some(OutlineStyle::Dashed));
    assert_eq!(s.outline_color, Some(Color(0, 0, 255, 255)));
    assert_eq!(s.outline_width, Some(Length::Px(2.0)));
    // A repeated leg drops the whole declaration; the previous one stays.
    assert!(!apply_one(&mut s, "outline", "solid dashed", &f));
    assert_eq!(s.outline_style, Some(OutlineStyle::Dashed));
    assert!(!apply_one(&mut s, "outline", "red blue", &f));
    assert!(!apply_one(&mut s, "outline", "1px 2px", &f));
    assert!(!apply_one(&mut s, "outline-color", "invert", &f));
    assert!(!apply_one(&mut s, "outline-width", "-1px", &f));
    assert!(!apply_one(&mut s, "outline-width", "10%", &f));
    assert!(!apply_one(&mut s, "outline-offset", "10%", &f));
    assert!(!apply_one(&mut s, "outline-style", "wavy", &f));
    // hidden computes to none. auto stays. Omitted legs reset to initial.
    assert!(apply_one(&mut s, "outline", "hidden", &f));
    assert!(s.outline_style.is_none());
    assert!(s.outline_color.is_none());
    assert!(s.outline_width.is_none());
    assert!(apply_one(&mut s, "outline-style", "auto", &f));
    assert_eq!(s.outline_style, Some(OutlineStyle::Auto));
    assert!(apply_one(&mut s, "outline-width", "calc(4px + 1px)", &f));
    assert_eq!(s.outline_width, Some(Length::Px(5.0)));
    assert!(apply_one(&mut s, "outline-offset", "-2px", &f));
    assert_eq!(s.outline_offset, Some(Length::Px(-2.0)));
    let wide = FontCtx {
        own: 20.0,
        ..FontCtx::default()
    };
    assert!(apply_one(&mut s, "outline-width", "2em", &wide));
    assert_eq!(s.outline_width, Some(Length::Px(40.0)));
    // The shorthand resets width/style/color and leaves the offset alone.
    assert!(apply_one(&mut s, "outline", "solid", &f));
    assert_eq!(s.outline_style, Some(OutlineStyle::Solid));
    assert!(s.outline_width.is_none());
    assert_eq!(s.outline_offset, Some(Length::Px(-2.0)));
    assert!(apply_declarations(&mut s, "outline: initial"));
    assert!(s.outline_style.is_none());
    assert_eq!(s.outline_offset, Some(Length::Px(-2.0)));
    // Sub-pixel lengths snap the way Chrome 157 spells them.
    assert_eq!(outline_px_css(Some(Length::Px(1.6)), "3px"), "1px");
    assert_eq!(outline_px_css(Some(Length::Px(2.01)), "3px"), "2px");
    assert_eq!(outline_px_css(Some(Length::Px(0.0)), "3px"), "0px");
    assert_eq!(outline_px_css(Some(Length::Px(-0.4)), "0px"), "-1px");
    assert_eq!(outline_px_css(Some(Length::Px(-2.1)), "0px"), "-2px");
    assert_eq!(outline_px_css(None, "3px"), "3px");
}

#[test]
fn transform_origin_z_matches_chrome() {
    let f = FontCtx::default();
    let mut s = ComputedStyle::default();
    assert!(apply_one(&mut s, "transform-origin", "10px 20px 5px", &f));
    assert_eq!(
        s.transform_origin,
        Some((Length::Px(10.0), Length::Px(20.0), Length::Px(5.0)))
    );
    assert!(apply_one(&mut s, "transform-origin", "10px 20px 0", &f));
    assert_eq!(
        s.transform_origin,
        Some((Length::Px(10.0), Length::Px(20.0), Length::Px(0.0)))
    );
    // A percent z, a fourth token, or a y-keyword before a length drops.
    assert!(!apply_one(&mut s, "transform-origin", "10px 20px 5%", &f));
    assert!(!apply_one(
        &mut s,
        "transform-origin",
        "10px 20px 5px 1px",
        &f
    ));
    assert!(!apply_one(&mut s, "transform-origin", "top 10px", &f));
    assert!(!apply_one(
        &mut s,
        "transform-origin",
        "left top center",
        &f
    ));
    assert_eq!(
        s.transform_origin,
        Some((Length::Px(10.0), Length::Px(20.0), Length::Px(0.0)))
    );
    assert!(apply_one(&mut s, "transform-origin", "10px top", &f));
    assert_eq!(
        s.transform_origin,
        Some((Length::Px(10.0), Length::Percent(0.0), Length::Px(0.0)))
    );
    assert!(apply_one(&mut s, "transform-origin", "center left", &f));
    assert_eq!(
        s.transform_origin,
        Some((Length::Percent(0.0), Length::Percent(50.0), Length::Px(0.0)))
    );
    assert!(apply_one(&mut s, "transform-origin", "left top 5px", &f));
    assert_eq!(
        s.transform_origin,
        Some((Length::Percent(0.0), Length::Percent(0.0), Length::Px(5.0)))
    );
    let wide = FontCtx {
        own: 20.0,
        ..FontCtx::default()
    };
    assert!(apply_one(
        &mut s,
        "transform-origin",
        "1em 2em 0.5em",
        &wide
    ));
    assert_eq!(
        s.transform_origin,
        Some((Length::Px(20.0), Length::Px(40.0), Length::Px(10.0)))
    );
    assert!(apply_one(
        &mut s,
        "transform-origin",
        "10px 20px calc(4px + 1px)",
        &f
    ));
    assert_eq!(
        s.transform_origin,
        Some((Length::Px(10.0), Length::Px(20.0), Length::Px(5.0)))
    );
}

#[test]
fn columns_grammar_matches_chrome() {
    let f = FontCtx::default();
    let mut s = ComputedStyle::default();
    assert!(apply_one(&mut s, "columns", "200px 3", &f));
    assert_eq!(s.column_width, Some(Length::Px(200.0)));
    assert_eq!(s.column_count, Some(3));
    // Either order. A repeated leg drops the declaration.
    assert!(apply_one(&mut s, "columns", "3 12em", &f));
    assert_eq!(s.column_width, Some(Length::Px(192.0)));
    assert_eq!(s.column_count, Some(3));
    assert!(!apply_one(&mut s, "columns", "200px 100px", &f));
    assert!(!apply_one(&mut s, "columns", "2 3", &f));
    assert_eq!(s.column_count, Some(3));
    // Unitless 0 is a width. Count 0 and percents are invalid.
    assert!(apply_one(&mut s, "columns", "0", &f));
    assert_eq!(s.column_width, Some(Length::Px(0.0)));
    assert!(s.column_count.is_none());
    assert!(!apply_one(&mut s, "column-count", "0", &f));
    assert!(!apply_one(&mut s, "column-width", "10%", &f));
    assert!(!apply_one(&mut s, "column-width", "-10px", &f));
    assert!(apply_one(&mut s, "column-count", "+3", &f));
    assert_eq!(s.column_count, Some(3));
    assert!(apply_one(&mut s, "column-width", "calc(10px + 2px)", &f));
    assert_eq!(s.column_width, Some(Length::Px(12.0)));
    assert!(apply_one(&mut s, "columns", "auto auto", &f));
    assert!(s.column_width.is_none());
    assert!(s.column_count.is_none());
    let wide = FontCtx {
        own: 20.0,
        viewport_w: 800.0,
        ..FontCtx::default()
    };
    assert!(apply_one(&mut s, "columns", "12em", &wide));
    assert_eq!(s.column_width, Some(Length::Px(240.0)));
    assert!(s.column_count.is_none());
    assert!(apply_one(&mut s, "column-width", "10vw", &wide));
    assert_eq!(s.column_width, Some(Length::Px(80.0)));
    // The shorthand resets the count the longhand just set.
    assert!(apply_one(&mut s, "column-count", "4", &f));
    assert!(apply_one(&mut s, "columns", "100px", &f));
    assert_eq!(s.column_width, Some(Length::Px(100.0)));
    assert!(s.column_count.is_none());
    assert_eq!(column_width_css(Some(Length::Px(1.5))), "1.5px");
    assert_eq!(column_width_css(None), "auto");
    assert_eq!(column_count_css(Some(3)), "3");
    assert_eq!(column_count_css(None), "auto");
}

#[test]
fn ua_text_decoration_tags() {
    let u = Some(TextDecorations {
        underline: true,
        ..Default::default()
    });
    let lt = Some(TextDecorations {
        line_through: true,
        ..Default::default()
    });
    let deco_of = |html: &str, sel: &str, tag: &str| {
        let tree = diting_dom::tree_sink::parse_html(html);
        let id = tree.query_selector(sel).unwrap().unwrap();
        cascade_element(
            tag,
            &tree,
            id,
            &[],
            None,
            None,
            DEFAULT_ROOT_FONT_SIZE,
            (1280.0, 720.0),
        )
        .text_decoration_line
    };
    assert_eq!(deco_of("<body><u>x</u></body>", "u", "u"), u);
    assert_eq!(deco_of("<body><ins>x</ins></body>", "ins", "ins"), u);
    assert_eq!(deco_of("<body><s>x</s></body>", "s", "s"), lt);
    assert_eq!(deco_of("<body><del>x</del></body>", "del", "del"), lt);
    assert_eq!(
        deco_of("<body><strike>x</strike></body>", "strike", "strike"),
        lt
    );
    // The link gate: href → underline (any-link); bare <a> stays plain.
    assert_eq!(
        deco_of(r#"<body><a href="https://x">l</a></body>"#, "a", "a"),
        u
    );
    assert_eq!(deco_of("<body><a>n</a></body>", "a", "a"), None);
    // Author `none` on a u kills the UA underline.
    let tree =
        diting_dom::tree_sink::parse_html(r#"<body><u style="text-decoration:none">x</u></body>"#);
    let id = tree.query_selector("u").unwrap().unwrap();
    let inline: Option<String> = tree
        .with_node(id, |n| n.get_attribute("style").map(str::to_string))
        .flatten();
    assert_eq!(
        cascade_element(
            "u",
            &tree,
            id,
            &[],
            None,
            inline.as_deref(),
            DEFAULT_ROOT_FONT_SIZE,
            (1280.0, 720.0)
        )
        .text_decoration_line,
        Some(TextDecorations::default())
    );
}

#[test]
fn ua_sub_sup_baseline_shift_declares() {
    let va_of = |html: &str, sel: &str, tag: &str| {
        let tree = diting_dom::tree_sink::parse_html(html);
        let id = tree.query_selector(sel).unwrap().unwrap();
        cascade_element(
            tag,
            &tree,
            id,
            &[],
            None,
            None,
            DEFAULT_ROOT_FONT_SIZE,
            (1280.0, 720.0),
        )
        .vertical_align
    };
    assert_eq!(
        va_of("<body><sup>x</sup></body>", "sup", "sup"),
        Some(VerticalAlign::Super)
    );
    assert_eq!(
        va_of("<body><sub>x</sub></body>", "sub", "sub"),
        Some(VerticalAlign::Sub)
    );
    // Plain inline and font-size:smaller cousin stay baseline-aligned.
    assert_eq!(va_of("<body><span>x</span></body>", "span", "span"), None);
    assert_eq!(va_of("<body><big>x</big></body>", "big", "big"), None);

    // Author declarations override the UA shift.
    let tree = diting_dom::tree_sink::parse_html(
        r#"<body><sup style="vertical-align:baseline">x</sup></body>"#,
    );
    let id = tree.query_selector("sup").unwrap().unwrap();
    let inline: Option<String> = tree
        .with_node(id, |n| n.get_attribute("style").map(str::to_string))
        .flatten();
    assert_eq!(
        cascade_element(
            "sup",
            &tree,
            id,
            &[],
            None,
            inline.as_deref(),
            DEFAULT_ROOT_FONT_SIZE,
            (1280.0, 720.0)
        )
        .vertical_align,
        Some(VerticalAlign::Baseline)
    );

    // Keyword surface: all six spell through the same slot.
    let mut s = ComputedStyle::default();
    for (kw, want) in [
        ("baseline", VerticalAlign::Baseline),
        ("sub", VerticalAlign::Sub),
        ("super", VerticalAlign::Super),
        ("top", VerticalAlign::Top),
        ("middle", VerticalAlign::Middle),
        ("bottom", VerticalAlign::Bottom),
    ] {
        apply_declarations(&mut s, &format!("vertical-align: {kw}"));
        assert_eq!(s.vertical_align, Some(want), "keyword {kw}");
    }
    // Length/percentage shifts model through the same slot: px lands
    // absolute, em folds against the element's own font-size (the test
    // cascade's own fs = DEFAULT_ROOT_FONT_SIZE), % keeps its shape for
    // the layout side, `0` is the unitless zero, junk is rejected.
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "vertical-align: 3px"));
    assert_eq!(s.vertical_align, Some(VerticalAlign::Length(3.0)));
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "vertical-align: -10px"));
    assert_eq!(s.vertical_align, Some(VerticalAlign::Length(-10.0)));
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "vertical-align: 0.5em"));
    assert_eq!(
        s.vertical_align,
        Some(VerticalAlign::Length(0.5 * DEFAULT_ROOT_FONT_SIZE))
    );
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "vertical-align: 0"));
    assert_eq!(s.vertical_align, Some(VerticalAlign::Length(0.0)));
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "vertical-align: 50%"));
    assert_eq!(s.vertical_align, Some(VerticalAlign::Percent(50.0)));
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "vertical-align: 2vw"));
    assert_eq!(
        s.vertical_align,
        Some(VerticalAlign::Length(2.0 * DEFAULT_VIEWPORT.0 / 100.0))
    );
}

// ---- batch 162: viewport units (vw/vh) + inset shorthand ----

#[test]
fn vw_vh_resolve_against_viewport() {
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "width: 50vw; height: 50vh"));
    assert_eq!(s.width, Some(Length::Px(0.5 * DEFAULT_VIEWPORT.0)));
    assert_eq!(s.height, Some(Length::Px(0.5 * DEFAULT_VIEWPORT.1)));

    let vp = FontCtx {
        own: 16.0,
        root: 16.0,
        viewport_w: 800.0,
        viewport_h: 600.0,
    };
    let mut s = ComputedStyle::default();
    assert!(apply_declarations_with(
        &mut s,
        "width: 50vw; margin: 10vw",
        &vp
    ));
    assert_eq!(s.width, Some(Length::Px(400.0)), "50vw of 800");
    assert_eq!(s.margin.top, Some(Length::Px(80.0)), "10vw of 800");
}

#[test]
fn vw_inside_calc_resolves_per_viewport() {
    let wide = FontCtx {
        own: 16.0,
        root: 16.0,
        viewport_w: 800.0,
        viewport_h: 600.0,
    };
    let mut s = ComputedStyle::default();
    assert!(apply_declarations_with(
        &mut s,
        "width: calc(100vw - 20px)",
        &wide
    ));
    assert_eq!(s.width, Some(Length::Px(780.0)));
    // Same declaration re-resolved under a different viewport must differ —
    // this is what bake-at-parse could never give us.
    let narrow = FontCtx {
        own: 16.0,
        root: 16.0,
        viewport_w: 400.0,
        viewport_h: 600.0,
    };
    let mut s2 = ComputedStyle::default();
    assert!(apply_declarations_with(
        &mut s2,
        "width: calc(100vw - 20px)",
        &narrow
    ));
    assert_eq!(s2.width, Some(Length::Px(380.0)));
}

#[test]
fn inset_shorthand_expansion_and_auto_reset() {
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "inset: 8px"));
    assert_eq!(
        (s.top, s.right, s.bottom, s.left),
        (
            Some(Length::Px(8.0)),
            Some(Length::Px(8.0)),
            Some(Length::Px(8.0)),
            Some(Length::Px(8.0))
        )
    );
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "inset: 1px 2px"));
    assert_eq!(
        (s.top, s.right, s.bottom, s.left),
        (
            Some(Length::Px(1.0)),
            Some(Length::Px(2.0)),
            Some(Length::Px(1.0)),
            Some(Length::Px(2.0))
        )
    );
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "inset: 1px 2px 3px"));
    assert_eq!(
        (s.top, s.right, s.bottom, s.left),
        (
            Some(Length::Px(1.0)),
            Some(Length::Px(2.0)),
            Some(Length::Px(3.0)),
            Some(Length::Px(2.0))
        )
    );
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "inset: 1px 2px 3px 4px"));
    assert_eq!(
        (s.top, s.right, s.bottom, s.left),
        (
            Some(Length::Px(1.0)),
            Some(Length::Px(2.0)),
            Some(Length::Px(3.0)),
            Some(Length::Px(4.0))
        )
    );
    // auto is the property initial here: None slots, not Length::Auto.
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "inset: 0 auto"));
    assert_eq!(s.top, Some(Length::Px(0.0)));
    assert_eq!(s.right, None, "auto folds to the None initial");
    // inset: auto resets all four, overriding earlier singles.
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(
        &mut s,
        "top: 5px; left: 6px; inset: auto"
    ));
    assert_eq!((s.top, s.right, s.bottom, s.left), (None, None, None, None));
}

#[test]
fn closed_dialog_is_display_none_until_it_opens() {
    let tree = diting_dom::tree_sink::parse_html(
        r#"<body><dialog id="c">closed</dialog><dialog id="o" open>open</dialog></body>"#,
    );
    let closed = tree.query_selector("#c").unwrap().unwrap();
    let open = tree.query_selector("#o").unwrap().unwrap();
    let closed_style = cascade_element(
        "dialog",
        &tree,
        closed,
        &[],
        None,
        None,
        DEFAULT_ROOT_FONT_SIZE,
        (1280.0, 720.0),
    );
    assert_eq!(closed_style.display, Some(Display::None));
    assert!(closed_style.display_from_ua);
    let open_style = cascade_element(
        "dialog",
        &tree,
        open,
        &[],
        None,
        None,
        DEFAULT_ROOT_FONT_SIZE,
        (1280.0, 720.0),
    );
    assert_eq!(open_style.display, Some(Display::Block));
    let overridden = cascade_element(
        "dialog",
        &tree,
        closed,
        &[],
        None,
        Some("display: block"),
        DEFAULT_ROOT_FONT_SIZE,
        (1280.0, 720.0),
    );
    assert_eq!(overridden.display, Some(Display::Block));
    assert!(!overridden.display_from_ua);
}

#[test]
fn ua_box_defaults_match_browser_sheet() {
    let tree =
        diting_dom::tree_sink::parse_html(r#"<body><h1>t</h1><p>p</p><ul><li>l</li></ul></body>"#);
    let body = tree.query_selector("body").unwrap().unwrap();
    let h1 = tree.query_selector("h1").unwrap().unwrap();
    let p = tree.query_selector("p").unwrap().unwrap();
    let ul = tree.query_selector("ul").unwrap().unwrap();

    let body_style = cascade_element(
        "body",
        &tree,
        body,
        &[],
        None,
        None,
        DEFAULT_ROOT_FONT_SIZE,
        (1280.0, 720.0),
    );
    for side in [
        body_style.margin.top,
        body_style.margin.right,
        body_style.margin.bottom,
        body_style.margin.left,
    ] {
        assert_eq!(side, Some(Length::Px(8.0)), "body 8px UA margin");
    }

    // h1: 2em font-size + bold + .67em margins AGAINST ITS OWN 2em size.
    let h1_style = cascade_element(
        "h1",
        &tree,
        h1,
        &[],
        None,
        None,
        DEFAULT_ROOT_FONT_SIZE,
        (1280.0, 720.0),
    );
    assert_eq!(h1_style.font_size, Some(32.0), "h1 UA size 2em of 16");
    assert_eq!(h1_style.font_weight, Some(700), "h1 UA bold");
    let em67 = Length::Px((0.67f32 * 32.0 * 100.0).round() / 100.0);
    assert_eq!(
        h1_style.margin.top,
        Some(em67),
        "h1 .67em of its own 2em size"
    );
    assert_eq!(h1_style.margin.bottom, Some(em67));

    let p_style = cascade_element(
        "p",
        &tree,
        p,
        &[],
        None,
        None,
        DEFAULT_ROOT_FONT_SIZE,
        (1280.0, 720.0),
    );
    assert_eq!(
        p_style.margin.top,
        Some(Length::Px(16.0)),
        "p 1em block margin"
    );

    let ul_style = cascade_element(
        "ul",
        &tree,
        ul,
        &[],
        None,
        None,
        DEFAULT_ROOT_FONT_SIZE,
        (1280.0, 720.0),
    );
    assert_eq!(
        ul_style.margin.top,
        Some(Length::Px(16.0)),
        "ul 1em block margin"
    );
    assert_eq!(
        ul_style.padding.left,
        Some(Length::Px(40.0)),
        "ul 40px inline-start padding"
    );

    // Author margin overrides per side.
    let rule = ParsedRule::new("p".into(), "margin-top: 0".into(), 0);
    let spec = tree.compile_rule_selector("p").unwrap().specificity();
    let authored = cascade_element(
        "p",
        &tree,
        p,
        &[(&rule, spec)],
        None,
        None,
        DEFAULT_ROOT_FONT_SIZE,
        (1280.0, 720.0),
    );
    assert_eq!(
        authored.margin.top,
        Some(Length::Px(0.0)),
        "author margin-top wins"
    );
    assert_eq!(
        authored.margin.bottom,
        Some(Length::Px(16.0)),
        "UA bottom margin survives"
    );
}

// ---- batch 2e: em/rem/% lengths ----

#[test]
fn em_rem_and_percent_parse_and_resolve() {
    let mut s = ComputedStyle::default();
    let fonts = FontCtx {
        own: 20.0,
        root: 32.0,
        viewport_w: DEFAULT_VIEWPORT.0,
        viewport_h: DEFAULT_VIEWPORT.1,
    };
    apply_declarations_with(
        &mut s,
        "width: 10em; height: 2.5rem; margin: 5% 1px",
        &fonts,
    );
    assert_eq!(s.width, Some(Length::Px(200.0)), "em folds against own fs");
    assert_eq!(
        s.height,
        Some(Length::Px(80.0)),
        "rem folds against root fs"
    );
    assert_eq!(s.margin.top, Some(Length::Percent(5.0)), "% stays symbolic");
    assert_eq!(s.margin.left, Some(Length::Px(1.0)));
}

#[test]
fn font_size_em_percent_against_parent_rem_against_root() {
    let tree = diting_dom::tree_sink::parse_html(r#"<div><p>x</p></div>"#);
    let p = tree.query_selector("p").unwrap().unwrap();
    let parent = ComputedStyle {
        font_size: Some(20.0),
        ..Default::default()
    };

    // 1.5em of 20 → 30; 150% of 20 → 30; 1.25rem of root 24 → 30.
    let mk = |decl: &str, root: f32| {
        cascade_element(
            "p",
            &tree,
            p,
            &[(&ParsedRule::new("p".into(), decl.into(), 0), 1)],
            Some(&parent),
            None,
            root,
            (1280.0, 720.0),
        )
    };
    assert_eq!(
        mk("font-size: 1.5em", 16.0).font_size,
        Some(30.0),
        "em against parent"
    );
    assert_eq!(
        mk("font-size: 150%", 16.0).font_size,
        Some(30.0),
        "% against parent"
    );
    assert_eq!(
        mk("font-size: 1.25rem", 24.0).font_size,
        Some(30.0),
        "rem against root"
    );
    assert_eq!(
        mk("color: red", 16.0).font_size,
        Some(20.0),
        "inherits parent"
    );
}

#[test]
fn font_size_relative_keywords_larger_smaller() {
    // inline `font-size: smaller/larger` used to be dropped as an
    // unparseable keyword (element kept the inherited 16px). They fold
    // against the parent with the 1.2 ladder — same treatment the UA
    // sheet gives the <small>/<big> tags.
    let tree = diting_dom::tree_sink::parse_html(r#"<div><p>x</p></div>"#);
    let p = tree.query_selector("p").unwrap().unwrap();
    let parent = ComputedStyle {
        font_size: Some(20.0),
        ..Default::default()
    };
    let mk = |decl: &str, parent: &ComputedStyle| {
        cascade_element(
            "p",
            &tree,
            p,
            &[],
            Some(parent),
            Some(decl),
            DEFAULT_ROOT_FONT_SIZE,
            (1280.0, 720.0),
        )
    };
    assert_eq!(
        mk("font-size: smaller", &parent).font_size,
        Some(20.0 / 1.2),
        "smaller = parent / 1.2"
    );
    assert_eq!(
        mk("font-size: larger", &parent).font_size,
        Some(24.0),
        "larger = parent * 1.2"
    );
    let default = ComputedStyle::default();
    assert_eq!(
        mk("font-size: smaller", &default).font_size,
        Some(16.0 / 1.2),
        "16px base: 13.33"
    );
    assert_eq!(
        mk("font-size: larger", &default).font_size,
        Some(19.2),
        "16px base: 19.2"
    );
    // Compound declarations still work — the keyword is one token among
    // the rest of the block.
    let cs = cascade_element(
        "p",
        &tree,
        p,
        &[],
        Some(&default),
        Some("color: red; font-size: larger; width: 10em"),
        DEFAULT_ROOT_FONT_SIZE,
        (1280.0, 720.0),
    );
    assert_eq!(cs.font_size, Some(19.2));
    assert_eq!(
        cs.width,
        Some(Length::Px(192.0)),
        "width em folds against the keyword result"
    );
}

#[test]
fn font_size_computes_before_em_lengths_same_block() {
    // Declaration order inside one block must not matter: font-size is
    // computed first, then width's em folds against it (CSS spec order).
    let tree = diting_dom::tree_sink::parse_html("<div><p>x</p></div>");
    let p = tree.query_selector("p").unwrap().unwrap();
    let cs = cascade_element(
        "p",
        &tree,
        p,
        &[(
            &ParsedRule::new("p".into(), "width: 10em; font-size: 24px".into(), 0),
            1,
        )],
        None,
        None,
        DEFAULT_ROOT_FONT_SIZE,
        (1280.0, 720.0),
    );
    assert_eq!(cs.font_size, Some(24.0));
    assert_eq!(
        cs.width,
        Some(Length::Px(240.0)),
        "10em of the same block's font-size"
    );
}

#[test]
fn cascade_font_size_wins_by_specificity_not_prepass_order() {
    // The pre-pass must respect cascade order: the id rule's font-size
    // beats the later-parsed class rule, and width's em folds against
    // the WINNER.
    let tree = diting_dom::tree_sink::parse_html(r#"<p id="m" class="c">x</p>"#);
    let p = tree.get_element_by_id("m").unwrap();
    let rules = [
        ParsedRule::new("p.c".into(), "font-size: 10px; width: 2em".into(), 0),
        ParsedRule::new("#m".into(), "font-size: 30px".into(), 0),
    ];
    let matched: Vec<(&ParsedRule, u32)> = rules
        .iter()
        .filter_map(|r| {
            tree.compile_rule_selector(&r.selector)
                .map(|c| (r, c.specificity()))
        })
        .collect();
    let cs = cascade_element(
        "p",
        &tree,
        p,
        &matched,
        None,
        None,
        DEFAULT_ROOT_FONT_SIZE,
        (1280.0, 720.0),
    );
    assert_eq!(cs.font_size, Some(30.0), "id specificity wins font-size");
    assert_eq!(cs.width, Some(Length::Px(60.0)), "2em of 30, not of 10");
}

#[test]
fn end_to_end_stylesheet_through_dom_matching() {
    // The batch's headline integration: parse a real-shaped sheet with
    // this module, match its selectors with OUR diting_dom engine
    // (including :where() from batch −1), cascade the winners.
    let html = r#"<html><body>
        <nav class="menu"><a href="/x">link</a></nav>
        <article><p class="lead">text</p></article>
    </body></html>"#;
    let tree = diting_dom::tree_sink::parse_html(html);

    let sheet = r#"
        body { margin: 0; }
        .menu a { text-align: center; }
        :where(article) { padding: 12px; }
        article .lead { font-weight: bold; }
    "#;
    let rules = parse_stylesheet(sheet);
    assert_eq!(rules.len(), 4, "{rules:?}");

    let lead = tree.query_selector(".lead").unwrap().unwrap();
    let matched: Vec<(&ParsedRule, u32)> = rules
        .iter()
        .enumerate()
        .filter_map(|(order, rule)| {
            // Match against the element per querySelector semantics.
            let hits = tree
                .query_selector_all_from(tree.document(), &rule.selector)
                .ok()?;
            if order == usize::MAX || !hits.contains(&lead) {
                return None;
            }
            let compiled = tree.compile_rule_selector(&rule.selector)?;
            Some((rule, compiled.specificity()))
        })
        .collect();
    // `.menu a` does not hit .lead; `article .lead` does. `:where(article)`
    // matches the <article> element, not its child .lead.
    assert_eq!(matched.len(), 1, "{matched:?}");

    let computed = cascade_element(
        "p",
        &tree,
        lead,
        &matched,
        None,
        None,
        DEFAULT_ROOT_FONT_SIZE,
        (1280.0, 720.0),
    );
    assert_eq!(computed.font_weight, Some(700), "author bold applies");
    assert_eq!(computed.text_align, None, ".menu a never touched .lead");

    // The :where rule applies to the article element itself.
    let article = tree.query_selector("article").unwrap().unwrap();
    let art_matched: Vec<(&ParsedRule, u32)> = rules
        .iter()
        .filter_map(|rule| {
            let hits = tree
                .query_selector_all_from(tree.document(), &rule.selector)
                .ok()?;
            if !hits.contains(&article) {
                return None;
            }
            let compiled = tree.compile_rule_selector(&rule.selector)?;
            Some((rule, compiled.specificity()))
        })
        .collect();
    assert_eq!(art_matched.len(), 1, "{art_matched:?}");
    let art_computed = cascade_element(
        "article",
        &tree,
        article,
        &art_matched,
        None,
        None,
        DEFAULT_ROOT_FONT_SIZE,
        (1280.0, 720.0),
    );
    assert_eq!(
        art_computed.padding.top,
        Some(Length::Px(12.0)),
        ":where(article) padding applies"
    );
}

// ---- calc() (obscura#767) ----

#[test]
fn calc_folds_to_px_percent_or_mixed() {
    let f = FontCtx::default();
    // Pure px arithmetic folds at parse time — never reaches layout.
    assert_eq!(eval_calc("100px + 50px", &f), Some(Length::Px(150.0)));
    assert_eq!(eval_calc("calc(60px - 10.5px)", &f), Some(Length::Px(49.5)));
    assert_eq!(eval_calc("2 * 25px", &f), Some(Length::Px(50.0)));
    assert_eq!(eval_calc("100px / 4", &f), Some(Length::Px(25.0)));
    // Percent-only folds to Percent.
    assert_eq!(eval_calc("100% - 50%", &f), Some(Length::Percent(50.0)));
    assert_eq!(eval_calc("50%", &f), Some(Length::Percent(50.0)));
    // Mixed stays symbolic: percent in CSS 0-100 scale, px exact.
    assert_eq!(
        eval_calc("100% - 30px", &f),
        Some(Length::Calc {
            percent: 100.0,
            px: -30.0
        })
    );
    assert_eq!(
        eval_calc("50% + 10px", &f),
        Some(Length::Calc {
            percent: 50.0,
            px: 10.0
        })
    );
    // em folds against the font context like bare declarations.
    let big = FontCtx {
        own: 20.0,
        root: 16.0,
        viewport_w: DEFAULT_VIEWPORT.0,
        viewport_h: DEFAULT_VIEWPORT.1,
    };
    assert_eq!(eval_calc("1em + 4px", &big), Some(Length::Px(24.0)));
    // Parentheses and nested calc() group.
    assert_eq!(
        eval_calc("(100% - 30px) / 2", &f),
        Some(Length::Calc {
            percent: 50.0,
            px: -15.0
        })
    );
    assert_eq!(
        eval_calc("CALC(100% - calc(10px + 5px))", &f),
        Some(Length::Calc {
            percent: 100.0,
            px: -15.0
        })
    );
    // Signed operand right after the operator lexes as one token.
    assert_eq!(eval_calc("10px + -2px", &f), Some(Length::Px(8.0)));
}

#[test]
fn calc_rejects_invalid_grammar() {
    let f = FontCtx::default();
    // A bare number is not a length without a unit context.
    assert_eq!(eval_calc("5", &f), None);
    // + / - between a number and a length is invalid CSS.
    assert_eq!(eval_calc("100px + 5", &f), None);
    assert_eq!(eval_calc("5 + 100px", &f), None);
    // Division by zero.
    assert_eq!(eval_calc("100px / 0", &f), None);
    // Trailing garbage after a complete expression.
    assert_eq!(eval_calc("100px + 5px )", &f), None);
    assert_eq!(eval_calc("100px + 5px extra", &f), None);
    // Unbalanced parens.
    assert_eq!(eval_calc("(100px", &f), None);
    assert_eq!(eval_calc("100px)", &f), None);
    // * / with two length operands is invalid.
    assert_eq!(eval_calc("10px * 2px", &f), None);
    assert_eq!(eval_calc("10px / 2px", &f), None);
}

#[test]
fn calc_width_min_max_and_sides_parse() {
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "width: calc(100% - 30px)"));
    assert_eq!(
        s.width,
        Some(Length::Calc {
            percent: 100.0,
            px: -30.0
        })
    );
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(
        &mut s,
        "min-width: calc(50% + 10px); max-width: calc(100% - 2em)"
    ));
    assert_eq!(
        s.min_width,
        Some(Length::Calc {
            percent: 50.0,
            px: 10.0
        })
    );
    assert_eq!(
        s.max_width,
        Some(Length::Calc {
            percent: 100.0,
            px: -32.0
        })
    );

    // expand_sides keeps calc() tokens whole across the whitespace split.
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "padding: calc(100% - 30px) 5px"));
    assert_eq!(
        s.padding.top,
        Some(Length::Calc {
            percent: 100.0,
            px: -30.0
        })
    );
    assert_eq!(s.padding.right, Some(Length::Px(5.0)));
    assert_eq!(
        s.padding.bottom,
        Some(Length::Calc {
            percent: 100.0,
            px: -30.0
        })
    );
    assert_eq!(s.padding.left, Some(Length::Px(5.0)));

    // Inline styles share the grammar.
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "margin-left: calc(2 * 8px)"));
    assert_eq!(s.margin.left, Some(Length::Px(16.0)));
}

// ---- min()/max()/clamp() ----

#[test]
fn math_calls_pick_and_clamp_one_unit_family() {
    let f = FontCtx::default();
    // min/max fold to the extreme operand.
    assert_eq!(
        eval_math_call("min(100px, 50px)", &f),
        Some(Length::Px(50.0))
    );
    // Arithmetic inside an argument folds before the comparison.
    assert_eq!(
        eval_math_call("max(100px, 50px + 60px)", &f),
        Some(Length::Px(110.0))
    );
    // clamp = max(MIN, min(VAL, MAX)); pinned on each edge and in the middle.
    assert_eq!(
        eval_math_call("clamp(10px, 5px, 100px)", &f),
        Some(Length::Px(10.0))
    );
    assert_eq!(
        eval_math_call("clamp(10px, 50px, 100px)", &f),
        Some(Length::Px(50.0))
    );
    assert_eq!(
        eval_math_call("clamp(10px, 500px, 100px)", &f),
        Some(Length::Px(100.0))
    );
    // Percent-only family folds to Percent.
    assert_eq!(
        eval_math_call("min(50%, 80%)", &f),
        Some(Length::Percent(50.0))
    );
    // Mixed px with percent is unorderable at parse time — drop whole call.
    assert_eq!(eval_math_call("min(50%, 50px)", &f), None);
    assert_eq!(eval_math_call("clamp(10px, 50%, 100px)", &f), None);
    // Nesting goes through the same factor path as calc().
    assert_eq!(
        eval_math_call("min(100px, max(20px, 3 * 10px))", &f),
        Some(Length::Px(30.0))
    );
    // Function names are ASCII-case-insensitive; whitespace is optional.
    assert_eq!(
        eval_math_call("MIN(100px, 50px)", &f),
        Some(Length::Px(50.0))
    );
    assert_eq!(
        eval_math_call("min( 100px ,50px )", &f),
        Some(Length::Px(50.0))
    );
    // clamp arity is exactly three.
    assert_eq!(eval_math_call("clamp(10px, 50px)", &f), None);
    assert_eq!(eval_math_call("clamp(10px, 50px, 100px, 200px)", &f), None);
    // Not a math call at all.
    assert_eq!(eval_math_call("auto", &f), None);
    assert_eq!(eval_math_call("min-content", &f), None);
}

#[test]
fn math_calls_flow_through_declarations_and_sides() {
    let f = FontCtx::default();
    // calc() prefix keeps working through the shared entry.
    assert_eq!(
        eval_math_call("calc(100px + 50px)", &f),
        Some(Length::Px(150.0))
    );
    // Property-level bare call, same posture as calc().
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "width: min(400px, 500px)"));
    assert_eq!(s.width, Some(Length::Px(400.0)));
    // Percent-only call keeps the percent.
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "width: min(50%, 80%)"));
    assert_eq!(s.width, Some(Length::Percent(50.0)));
    // Mixed px with percent cannot be ordered here: the declaration is kept
    // as a placeholder plus an expression layout evaluates against the
    // containing block (Chrome resolves it too, it does not drop it).
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "width: min(400px, 90%)"));
    assert!(matches!(s.width, Some(Length::Calc { .. })));
    assert_eq!(
        eval_width_expr(s.width_expr.as_deref().unwrap(), 1000.0),
        Some(400.0)
    );
    assert_eq!(
        eval_width_expr(s.width_expr.as_deref().unwrap(), 300.0),
        Some(270.0)
    );
    // expand_sides keeps call tokens whole across the whitespace split.
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(
        &mut s,
        "padding: max(4px, 2px) min(8px, 6px)"
    ));
    assert_eq!(s.padding.top, Some(Length::Px(4.0)));
    assert_eq!(s.padding.right, Some(Length::Px(6.0)));
    assert_eq!(s.padding.bottom, Some(Length::Px(4.0)));
    assert_eq!(s.padding.left, Some(Length::Px(6.0)));
    // Shadow lengths go through the px-only view.
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(
        &mut s,
        "box-shadow: 2px 2px max(4px, 1px) #000"
    ));
    assert_eq!(s.box_shadow.as_ref().map(|sh| sh[0].blur), Some(4.0));
}

#[test]
fn flex_basis_and_gap_length_percentage() {
    // Resolved-value slots (flex-basis, gap) carry lengths and percents
    // (taffy resolves them at layout time); `auto` is flex-basis's
    // initial and stays None, gap has no auto and drops the declaration.
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "flex-basis: calc(60px + 40px)"));
    assert_eq!(s.flex_basis, Some(Length::Px(100.0)));
    let mut s = ComputedStyle::default();
    assert!(!apply_declarations(&mut s, "flex-basis: auto"));
    assert_eq!(s.flex_basis, None);
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "flex-basis: 50%"));
    assert_eq!(s.flex_basis, Some(Length::Percent(50.0)));
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "flex-basis: calc(50% + 10px)"));
    assert_eq!(
        s.flex_basis,
        Some(Length::Calc {
            percent: 50.0,
            px: 10.0
        })
    );

    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "gap: calc(8px + 4px)"));
    assert_eq!(s.column_gap, Some(Length::Px(12.0)));
    assert_eq!(s.row_gap, Some(Length::Px(12.0)));
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "column-gap: calc(24px - 4px)"));
    assert_eq!(s.column_gap, Some(Length::Px(20.0)));
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "gap: 50% 8px"));
    assert_eq!(s.row_gap, Some(Length::Percent(50.0)));
    assert_eq!(s.column_gap, Some(Length::Px(8.0)));
    let mut s = ComputedStyle::default();
    // Gap grammar has no auto: the whole declaration drops, no partial
    // application.
    assert!(!apply_declarations(&mut s, "gap: auto 8px"));
    assert_eq!(s.column_gap, None);
    assert_eq!(s.row_gap, None);
}

#[test]
fn flex_shorthand_expands_with_shorthand_initials() {
    // css-flexbox-1 §7.1.1: omitted components take the SHORTHAND's
    // initials (1 / 1 / 0%), not the longhands' (0 / 1 / auto) — the
    // deck idiom `flex: 0 0 100vw` needs the third slot (#61).
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "flex: 0 0 400px"));
    assert_eq!(s.flex_grow, Some(0.0));
    assert_eq!(s.flex_shrink, Some(0.0));
    assert_eq!(s.flex_basis, Some(Length::Px(400.0)));

    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "flex: 1"));
    assert_eq!(s.flex_grow, Some(1.0));
    assert_eq!(s.flex_shrink, Some(1.0));
    // 0% — NOT auto: equal-grow cards align regardless of content.
    assert_eq!(s.flex_basis, Some(Length::Percent(0.0)));

    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "flex: 2 3"));
    assert_eq!(s.flex_grow, Some(2.0));
    assert_eq!(s.flex_shrink, Some(3.0));
    assert_eq!(s.flex_basis, Some(Length::Percent(0.0)));

    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "flex: 0 0 100vw"));
    // vw folds against the default 1280px ICB at parse time (batch 162).
    assert_eq!(s.flex_grow, Some(0.0));
    assert_eq!(s.flex_shrink, Some(0.0));
    assert_eq!(s.flex_basis, Some(Length::Px(1280.0)));

    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "flex: 1 1 auto"));
    assert_eq!(s.flex_grow, Some(1.0));
    assert_eq!(s.flex_shrink, Some(1.0));
    // Explicit auto survives — never swapped for the 0% initial.
    assert_eq!(s.flex_basis, None);

    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "flex: 0 auto"));
    assert_eq!(s.flex_grow, Some(0.0));
    assert_eq!(s.flex_shrink, Some(1.0));
    assert_eq!(s.flex_basis, None);

    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "flex: none"));
    assert_eq!(s.flex_grow, Some(0.0));
    assert_eq!(s.flex_shrink, Some(0.0));
    assert_eq!(s.flex_basis, None);

    // Minified unitless zero basis (`flex: 1 1 0`) and keyword shorthands (`auto`, `initial`).
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "flex: 1 1 0"));
    assert_eq!(s.flex_grow, Some(1.0));
    assert_eq!(s.flex_shrink, Some(1.0));
    assert_eq!(s.flex_basis, Some(Length::Px(0.0)));

    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "flex: auto"));
    assert_eq!(s.flex_grow, Some(1.0));
    assert_eq!(s.flex_shrink, Some(1.0));
    assert_eq!(s.flex_basis, None);

    // CSS-wide `initial` resets all three flex longhands to initial (None).
    assert!(apply_declarations(&mut s, "flex: initial"));
    assert_eq!(s.flex_grow, None);
    assert_eq!(s.flex_shrink, None);
    assert_eq!(s.flex_basis, None);

    // `||` order freedom: basis before the numbers is valid CSS.
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "flex: 100px 2"));
    assert_eq!(s.flex_grow, Some(2.0));
    assert_eq!(s.flex_basis, Some(Length::Px(100.0)));

    // The shorthand RESETS earlier longhand writes (all three slots).
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "flex-basis: 200px"));
    assert!(apply_declarations(&mut s, "flex-grow: 5"));
    assert!(apply_declarations(&mut s, "flex: 1"));
    assert_eq!(s.flex_grow, Some(1.0));
    assert_eq!(s.flex_basis, Some(Length::Percent(0.0)));

    // Junk drops the whole declaration: no partial application.
    let mut s = ComputedStyle::default();
    assert!(!apply_declarations(&mut s, "flex: 1 2 3"));
    assert_eq!(s.flex_grow, None);
    assert!(!apply_declarations(&mut s, "flex: 10px"));
}

#[test]
fn box_sizing_parses_both_keywords() {
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "box-sizing: border-box"));
    assert_eq!(s.box_sizing, Some(BoxSizing::BorderBox));
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "box-sizing: content-box"));
    assert_eq!(s.box_sizing, Some(BoxSizing::ContentBox));
    // Undeclared stays None (the CSS initial content-box applies downstream).
    assert_eq!(ComputedStyle::default().box_sizing, None);
    // Unknown keywords drop the declaration like any invalid value.
    let mut s = ComputedStyle::default();
    assert!(!apply_declarations(&mut s, "box-sizing: padding-box"));
    assert_eq!(s.box_sizing, None);
}

#[test]
fn background_clip_parses_text_and_box_keywords() {
    // The -webkit- alias is what real pages ship; it must land in the
    // same field.
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "-webkit-background-clip: text"));
    assert!(s.is_background_clip_text());
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "background-clip: border-box"));
    assert_eq!(s.background_clip, Some(BackgroundClip::BorderBox));
    assert!(!s.is_background_clip_text());
    assert!(!ComputedStyle::default().is_background_clip_text());
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "background-clip: padding-box"));
    assert_eq!(s.background_clip, Some(BackgroundClip::PaddingBox));
    let mut s = ComputedStyle::default();
    assert!(!apply_declarations(&mut s, "background-clip: no-box"));
    assert!(!s.is_background_clip_text());
}

// ---- CSS animation: shorthand, keyframes, sampler ----

#[test]
fn animation_shorthand_time_order_keywords_and_bezier() {
    let a = parse_animation_shorthand("agxIn 1.2s cubic-bezier(.2,.7,.2,1) .35s forwards").unwrap();
    assert_eq!(a.name, "agxIn");
    assert_eq!(a.duration, 1.2);
    assert_eq!(a.delay, 0.35);
    assert!(a.fill_forwards);
    assert_eq!(a.easing, Easing::CubicBezier(0.2, 0.7, 0.2, 1.0));

    // First time token is duration, second is delay (CSS order).
    let a = parse_animation_shorthand(".5s 2s agxDraw linear").unwrap();
    assert_eq!((a.duration, a.delay), (0.5, 2.0));
    assert_eq!(a.easing, Easing::Linear);

    // Keywords map to canonical beziers; `both` counts as forwards.
    let a = parse_animation_shorthand("ease-in-out .8s both x").unwrap();
    assert_eq!(a.easing, Easing::CubicBezier(0.42, 0.0, 0.58, 1.0));
    assert!(a.fill_forwards);

    // ms suffix, defaults (duration 0 = snap, no fill), `none` kills it.
    let a = parse_animation_shorthand("400ms agxFade").unwrap();
    assert_eq!(a.duration, 0.4);
    assert_eq!(a.delay, 0.0);
    assert!(!a.fill_forwards);
    assert_eq!(parse_animation_shorthand("none"), None);
    assert_eq!(parse_animation_shorthand("1s steps(0) x"), None);
    let st = parse_animation_shorthand("1s steps(3) x").unwrap();
    assert_eq!(st.easing, Easing::Steps(3, StepPos::End));
}

#[test]
fn keyframes_table_parses_stops_offsets_and_percent_selectors() {
    let css = "@keyframes agxIn { from { opacity: 0 } 40% { opacity: .4 } to { opacity: 1 } } \
               .a { animation: agxIn 1s }";
    let (rules, kf) = parse_stylesheet_timed(css, (1280.0, 720.0), CssMediaType::Screen);
    assert_eq!(rules.len(), 1, "{rules:?}");
    let kf = kf.get("agxIn").expect("keyframes captured");
    let offsets: Vec<f32> = kf.stops.iter().map(|s| s.offset).collect();
    assert_eq!(offsets, vec![0.0, 0.4, 1.0]);
    assert!(
        kf.stops[2]
            .decls
            .iter()
            .any(|(k, v)| k == "opacity" && v.trim() == "1")
    );
    // Unsorted source still lands sorted.
    let (_, kf) = parse_stylesheet_timed(
        "@keyframes r { to { opacity: 1 } from { opacity: 0 } }",
        (1280.0, 720.0),
        CssMediaType::Screen,
    );
    let kf = kf.get("r").unwrap();
    assert!(kf.stops[0].offset < kf.stops[1].offset);
    // Names are case-sensitive and separate entries.
    let (_, kf) = parse_stylesheet_timed(
        "@keyframes A { from { opacity: 0 } } @keyframes a { from { opacity: 1 } }",
        (1280.0, 720.0),
        CssMediaType::Screen,
    );
    assert_eq!(kf.len(), 2);
}

/// Style with `animation: name dur [delay] [fill]` on it, ready for
/// sampling against `keyframes`.
fn animated_style(decls: &str) -> ComputedStyle {
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, decls), "declaration parse");
    s
}

fn one_keyframes(body: &str) -> KeyframesMap {
    let (_, kf) = parse_stylesheet_timed(
        &format!("@keyframes k {{ {body} }}"),
        (1280.0, 720.0),
        CssMediaType::Screen,
    );
    assert_eq!(kf.len(), 1, "keyframes body must parse: {body}");
    kf
}

#[test]
fn sampler_before_delay_holds_underlying_value() {
    let kf = one_keyframes("from { opacity: 0 } to { opacity: 1 }");
    // Cascade 1 vs from-stop 0 — the boundary only shows when the two
    // differ (an underlying 0 would pass vacuously either way).
    let mut s = animated_style("opacity: 1; animation: k 2s 1s");
    sample_css_animation(&mut s, &kf, Some(0.5));
    assert_eq!(s.opacity, Some(1.0), "delay window shows cascade value");
    // Exactly at delay start = first frame of the active phase: the
    // from-stop applies, not the cascade value.
    sample_css_animation(&mut s, &kf, Some(1.0));
    assert_eq!(s.opacity, Some(0.0));
}

#[test]
fn sampler_forwards_holds_to_stop_and_none_reverts() {
    let kf = one_keyframes("from { opacity: 0 } to { opacity: 1 }");
    let mut fwd = animated_style("opacity: 0; animation: k 1s forwards");
    sample_css_animation(&mut fwd, &kf, Some(5.0));
    assert_eq!(fwd.opacity, Some(1.0), "fill: forwards pins the to stop");
    // t=None (static render) samples the same end state.
    sample_css_animation(&mut fwd, &kf, None);
    assert_eq!(fwd.opacity, Some(1.0));

    let mut nofill = animated_style("opacity: 0; animation: k 1s");
    sample_css_animation(&mut nofill, &kf, Some(5.0));
    assert_eq!(
        nofill.opacity,
        Some(0.0),
        "fill: none falls back to cascade"
    );
}

#[test]
fn sampler_interpolates_mid_flight_with_linear_and_bezier() {
    let kf = one_keyframes("from { opacity: 0 } to { opacity: 1 }");
    let mut s = animated_style("opacity: 0; animation: k 2s linear");
    sample_css_animation(&mut s, &kf, Some(1.0));
    assert!((s.opacity.unwrap() - 0.5).abs() < 1e-4);

    // ease-in-out at p=.5 is symmetric around the diagonal: y(.5)=.5.
    let mut s = animated_style("opacity: 0; animation: k 2s ease-in-out");
    sample_css_animation(&mut s, &kf, Some(1.0));
    assert!((s.opacity.unwrap() - 0.5).abs() < 1e-3);
}

#[test]
fn transition_shorthand_and_longhands_parse() {
    let s = animated_style("transition: opacity 0.3s ease 0.2s");
    let t = s.transition.as_ref().expect("shorthand parses");
    assert_eq!(t.property.as_deref(), Some("opacity"));
    assert!((t.duration - 0.3).abs() < 1e-5);
    assert!(
        (t.delay - 0.2).abs() < 1e-5,
        "second time token is the delay"
    );
    assert_eq!(t.easing, Easing::CubicBezier(0.25, 0.1, 0.25, 1.0));

    // ms folds to seconds; `all` is a property token like any other.
    let t = animated_style("transition: color 200ms linear")
        .transition
        .expect("ms shorthand parses");
    assert_eq!(t.property.as_deref(), Some("color"));
    assert!((t.duration - 0.2).abs() < 1e-5);
    assert_eq!(t.delay, 0.0);
    assert_eq!(t.easing, Easing::Linear);

    // `none` disables outright; a curve we don't evaluate kills the
    // whole declaration (the shorthand arm reports the decl rejected).
    let mut s = ComputedStyle::default();
    assert!(!apply_declarations(&mut s, "transition: none"));
    assert!(s.transition.is_none());
    let mut s = ComputedStyle::default();
    assert!(!apply_declarations(
        &mut s,
        "transition: opacity 1s steps(0)"
    ));
    assert!(s.transition.is_none());
    let s_steps = animated_style("transition: opacity 1s steps(4, start)");
    assert_eq!(
        s_steps.transition.unwrap().easing,
        Easing::Steps(4, StepPos::Start)
    );

    // Longhands re-create the spec with the initial values for the
    // parts they don't carry (property "all", 0s delay, `ease`).
    let s = animated_style("transition-property: background-color; transition-duration: 1.5s");
    let t = s.transition.as_ref().expect("longhands build the spec");
    assert_eq!(t.property.as_deref(), Some("background-color"));
    assert!((t.duration - 1.5).abs() < 1e-5);
    assert_eq!(t.delay, 0.0);
    // `none` longhand drops the spec entirely.
    let mut s2 = animated_style("transition: opacity 1s");
    assert!(apply_declarations(&mut s2, "transition-property: none"));
    assert!(s2.transition.is_none());
}

#[test]
fn transition_sampler_overrides_values_along_the_clock() {
    let mut list = vec![CssTransition {
        nid: 7,
        property: "opacity".into(),
        from: TransitionValue::Opacity(0.0),
        to: TransitionValue::Opacity(1.0),
        start: 0.0,
        duration: 1.0,
        delay: 0.0,
        easing: Easing::Linear,
    }];
    // A registration pointing at a detached node (99) is skipped, not
    // a panic — the page can drop the element between the register op
    // and the next style pass.
    let stale = list[0].clone();
    list.push(CssTransition { nid: 99, ..stale });

    let mut styles = std::collections::HashMap::new();
    let cs = ComputedStyle {
        opacity: Some(1.0),
        ..Default::default()
    };
    styles.insert(diting_dom::NodeId(7), cs);

    sample_css_transitions(&list, None, &mut styles);
    assert_eq!(
        styles[&diting_dom::NodeId(7)].opacity,
        Some(1.0),
        "t=None is the live path: the style write already carries the end state"
    );

    sample_css_transitions(&list, Some(0.5), &mut styles);
    assert!((styles[&diting_dom::NodeId(7)].opacity.unwrap() - 0.5).abs() < 1e-4);
    sample_css_transitions(&list, Some(9.0), &mut styles);
    assert_eq!(
        styles[&diting_dom::NodeId(7)].opacity,
        Some(1.0),
        "past the active window clamps at `to`"
    );

    // The delay window holds the from value; a nonzero start shifts it.
    let mut delayed = list[0].clone();
    delayed.delay = 0.5;
    let mut styles = std::collections::HashMap::new();
    styles.insert(diting_dom::NodeId(7), ComputedStyle::default());
    sample_css_transitions(&[delayed], Some(0.25), &mut styles);
    assert_eq!(styles[&diting_dom::NodeId(7)].opacity, Some(0.0));

    let mut shifted = list[0].clone();
    shifted.start = 2.0;
    sample_css_transitions(&[shifted], Some(2.5), &mut styles);
    assert!((styles[&diting_dom::NodeId(7)].opacity.unwrap() - 0.5).abs() < 1e-4);
}

#[test]
fn transition_sampler_lerps_colors_and_kind_mismatch_keeps_cascade() {
    let base = CssTransition {
        nid: 3,
        property: "color".into(),
        from: TransitionValue::Color([255.0, 0.0, 0.0, 255.0]),
        to: TransitionValue::Color([0.0, 0.0, 255.0, 255.0]),
        start: 0.0,
        duration: 1.0,
        delay: 0.0,
        easing: Easing::Linear,
    };
    let mut styles = std::collections::HashMap::new();
    styles.insert(diting_dom::NodeId(3), ComputedStyle::default());
    sample_css_transitions(std::slice::from_ref(&base), Some(0.5), &mut styles);
    let c = styles[&diting_dom::NodeId(3)]
        .color
        .expect("color overridden");
    assert_eq!(
        (c.0, c.1, c.2, c.3),
        (128, 0, 128, 255),
        "red→blue midpoint is purple (127.5 rounds to 128)"
    );

    // A from/to whose kind doesn't match the property name is never
    // produced by the register op; if it ever shows up the sampler
    // falls through and the cascade value stands.
    let bad = CssTransition {
        from: TransitionValue::Opacity(1.0),
        to: TransitionValue::Opacity(0.0),
        ..base
    };
    let cs = ComputedStyle {
        color: Some(Color(9, 9, 9, 255)),
        ..Default::default()
    };
    let mut styles = std::collections::HashMap::new();
    styles.insert(diting_dom::NodeId(3), cs);
    sample_css_transitions(&[bad], Some(0.5), &mut styles);
    assert_eq!(
        styles[&diting_dom::NodeId(3)].color,
        Some(Color(9, 9, 9, 255))
    );
}

#[test]
fn transition_sampler_lerps_transform_components() {
    let mk = |from: Option<Transform2D>, to: Option<Transform2D>| CssTransition {
        nid: 5,
        property: "transform".into(),
        from: TransitionValue::Transform(from),
        to: TransitionValue::Transform(to),
        start: 0.0,
        duration: 1.0,
        delay: 0.0,
        easing: Easing::Linear,
    };
    let mut styles = std::collections::HashMap::new();
    styles.insert(diting_dom::NodeId(5), ComputedStyle::default());

    // Two full affines lerp componentwise, translate included.
    let a = parse_transform("translate(200px, 40px) scale(2)").unwrap();
    let b = parse_transform("translate(0px, 0px)").unwrap();
    sample_css_transitions(&[mk(Some(a), Some(b))], Some(0.5), &mut styles);
    let t = styles[&diting_dom::NodeId(5)]
        .transform
        .expect("transform overridden");
    match (t.tx, t.ty, t.a) {
        (Length::Px(tx), Length::Px(ty), a) => {
            assert!((tx - 100.0).abs() < 1e-3 && (ty - 20.0).abs() < 1e-3);
            assert!((a - 1.5).abs() < 1e-4, "scale lerps 2→1 midpoint 1.5");
        }
        _ => panic!("expected px translate and scale"),
    }

    // `none` on a side is identity for the mix (computed snapshot of an
    // untransformed element), so none→matrix still interpolates.
    let to = parse_transform("translate(100px, 0px)").unwrap();
    let mut styles = std::collections::HashMap::new();
    styles.insert(diting_dom::NodeId(5), ComputedStyle::default());
    sample_css_transitions(&[mk(None, Some(to))], Some(0.25), &mut styles);
    match styles[&diting_dom::NodeId(5)]
        .transform
        .expect("none→T mix")
        .tx
    {
        Length::Px(tx) => assert!((tx - 25.0).abs() < 1e-3),
        _ => panic!("expected px"),
    }

    // A property/value kind mismatch (never produced by the register
    // op) falls through and the cascade transform stands.
    let bad = CssTransition {
        property: "transform".into(),
        from: TransitionValue::Opacity(1.0),
        to: TransitionValue::Opacity(0.0),
        ..mk(None, None)
    };
    let mut styles = std::collections::HashMap::new();
    styles.insert(diting_dom::NodeId(5), ComputedStyle::default());
    sample_css_transitions(&[bad], Some(0.5), &mut styles);
    let cs = &styles[&diting_dom::NodeId(5)];
    assert!(cs.transform.is_none(), "mismatch keeps cascade");
}

#[test]
fn sampler_multi_iteration_cycles_and_fills() {
    let kf = one_keyframes("from { opacity: 0 } to { opacity: 1 }");
    // Mid-second-cycle of a 3-count run: progress is cycle-local, so
    // 25% into cycle 2 samples like 25% into cycle 1.
    let mut s = animated_style("animation: k 2s 3 linear");
    sample_css_animation(&mut s, &kf, Some(2.5));
    assert!((s.opacity.unwrap() - 0.25).abs() < 1e-4);

    // Easing restarts each cycle: `ease` at cycle-local 0 maps to 0.
    let mut s = animated_style("animation: k 2s 2 ease");
    sample_css_animation(&mut s, &kf, Some(2.0));
    assert!(s.opacity.unwrap() < 1e-3, "cycle 2 opens at the from stop");

    // Exactly at the end of the active duration without fill reverts.
    let mut s = animated_style("opacity: 0.5; animation: k 2s 2 linear");
    sample_css_animation(&mut s, &kf, Some(4.0));
    assert_eq!(
        s.opacity,
        Some(0.5),
        "active duration over, no fill: cascade"
    );

    // Whole-count forwards fill holds the to stop.
    let mut s = animated_style("animation: k 2s 3 linear forwards");
    sample_css_animation(&mut s, &kf, Some(100.0));
    assert_eq!(s.opacity, Some(1.0));

    // Fractional count (2.5) freezes mid-flight at the fractional part.
    let mut s = animated_style("animation: k 2s 2.5 linear forwards");
    sample_css_animation(&mut s, &kf, Some(100.0));
    assert!((s.opacity.unwrap() - 0.5).abs() < 1e-4);

    // Zero count never enters the active phase: fill holds the from stop.
    let mut s = animated_style("opacity: 1; animation: k 2s 0 forwards");
    sample_css_animation(&mut s, &kf, Some(100.0));
    assert_eq!(s.opacity, Some(0.0));

    // Infinite keeps cycling no matter how far out t goes.
    let mut s = animated_style("animation: k 2s infinite linear");
    sample_css_animation(&mut s, &kf, Some(2.0 * 7.0 + 1.5));
    assert!((s.opacity.unwrap() - 0.75).abs() < 1e-4);
}

#[test]
fn sampler_substitutes_custom_properties_in_stops() {
    // The generated declarative SVGs write `to { opacity: var(--o) }`.
    let kf = one_keyframes("from { opacity: 0 } to { opacity: var(--o) }");
    // No easing token = CSS default `ease`, so pin linear for exact math.
    let mut s = animated_style("--o: 0.8; opacity: 0; animation: k 1s linear forwards");
    sample_css_animation(&mut s, &kf, Some(0.5));
    assert!(
        (s.opacity.unwrap() - 0.4).abs() < 1e-4,
        "var(--o) resolved mid-lerp"
    );
    sample_css_animation(&mut s, &kf, None);
    assert!((s.opacity.unwrap() - 0.8).abs() < 1e-4);
}

#[test]
fn sampler_lerps_transform_and_treats_none_as_identity() {
    let kf = one_keyframes("from { transform: translateY(40px) } to { transform: none }");
    let mut s = animated_style("animation: k 1s linear");
    sample_css_animation(&mut s, &kf, Some(0.5));
    let t = s.transform.as_ref().expect("transform applied");
    let m = t.to_matrix_with(0.0, 0.0);
    assert!(
        (m[5] - 20.0).abs() < 1e-3,
        "translateY 40→0 at midpoint: {m:?}"
    );
    assert_eq!(m[0], 1.0);

    // Missing transform in a stop falls back to the underlying cascade
    // transform (missing-keyframe semantics), not to identity.
    let kf = one_keyframes("50% { opacity: 1 } to { transform: translateX(10px) }");
    let mut s = animated_style("transform: translateX(30px); animation: k 2s linear");
    sample_css_animation(&mut s, &kf, Some(0.25));
    // 0→50% span: both stops lack transform → underlying stays.
    let m = s.transform.as_ref().unwrap().to_matrix_with(0.0, 0.0);
    assert!((m[4] - 30.0).abs() < 1e-3);
}

#[test]
fn sampler_stroke_dashoffset_self_draw_grammar() {
    // Self-draw: dasharray 1 + pathLength 1, offset 1→0.
    let kf = one_keyframes("from { stroke-dashoffset: 1 } to { stroke-dashoffset: 0 }");
    let mut s = animated_style(
        "stroke-dasharray: 1; stroke-dashoffset: 1; animation: k 1s linear forwards",
    );
    sample_css_animation(&mut s, &kf, Some(0.25));
    assert!((s.svg_dashoffset.unwrap() - 0.75).abs() < 1e-4);
    sample_css_animation(&mut s, &kf, None);
    assert_eq!(
        s.svg_dashoffset,
        Some(0.0),
        "static render shows the drawn state"
    );
}

#[test]
fn bezier_easing_endpoints_and_monotone_interior() {
    let e = Easing::CubicBezier(0.25, 0.1, 0.25, 1.0);
    assert!((e.map(0.0) - 0.0).abs() < 1e-5);
    assert!((e.map(1.0) - 1.0).abs() < 1e-5);
    // Monotone curve: 100 interior samples never decrease.
    let mut prev = 0.0f32;
    for i in 1..100 {
        let y = e.map(i as f32 / 100.0);
        assert!(y >= prev - 1e-5, "non-monotone at {i}: {prev} → {y}");
        prev = y;
    }
    // Degenerate control points (x flat in a region) must still solve via
    // the bisection fallback rather than NaN out.
    let flat = Easing::CubicBezier(0.0, 0.0, 1.0, 1.0);
    let y = flat.map(0.37);
    assert!(y.is_finite() && (0.0..=1.0).contains(&y));
}

#[test]
fn to_matrix_with_resolves_percent_translation_against_reference() {
    let t = parse_transform("translate(10%, 25%)").unwrap();
    let m = t.to_matrix_with(200.0, 100.0);
    assert!((m[4] - 20.0).abs() < 1e-4, "10% of 200");
    assert!((m[5] - 25.0).abs() < 1e-4, "25% of 100");
}

/// white-space parses the full normal/nowrap/pre family, text-overflow
/// parses clip/ellipsis; white-space inherits, text-overflow does not
/// (CSS UI §5.2).
#[test]
fn white_space_and_text_overflow_parse_and_inherit() {
    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "white-space: nowrap; text-overflow: ellipsis");
    assert_eq!(s.white_space, Some(WhiteSpace::Nowrap));
    assert_eq!(s.text_overflow, Some(TextOverflow::Ellipsis));

    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "white-space: normal; text-overflow: clip");
    assert_eq!(s.white_space, Some(WhiteSpace::Normal));
    assert_eq!(s.text_overflow, Some(TextOverflow::Clip));

    // The preserve modes all parse (the pre family — batch 106).
    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "white-space: pre");
    assert_eq!(s.white_space, Some(WhiteSpace::Pre));
    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "white-space: pre-wrap");
    assert_eq!(s.white_space, Some(WhiteSpace::PreWrap));
    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "white-space: pre-line");
    assert_eq!(s.white_space, Some(WhiteSpace::PreLine));
    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "white-space: break-spaces");
    assert_eq!(s.white_space, Some(WhiteSpace::BreakSpaces));

    // Unknown values drop the whole declaration.
    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "white-space: nowrapish; text-overflow: '…'");
    assert_eq!(s.white_space, None);
    assert_eq!(s.text_overflow, None);

    let tree = diting_dom::tree_sink::parse_html(r#"<div><p>x</p></div>"#);
    let p = tree.query_selector("p").unwrap().unwrap();
    let parent = ComputedStyle {
        white_space: Some(WhiteSpace::Nowrap),
        text_overflow: Some(TextOverflow::Ellipsis),
        ..Default::default()
    };
    let child = cascade_element(
        "p",
        &tree,
        p,
        &[],
        Some(&parent),
        None,
        DEFAULT_ROOT_FONT_SIZE,
        (1280.0, 720.0),
    );
    assert_eq!(
        child.white_space,
        Some(WhiteSpace::Nowrap),
        "white-space inherits"
    );
    assert_eq!(child.text_overflow, None, "text-overflow does not inherit");
}

/// line-clamp / -webkit-line-clamp (#271): both spellings write the one
/// slot, `none` resets it, the standard form's `/ <ellipsis>` tail parses,
/// and 0/negative/garbage drop the declaration per spec.
#[test]
fn line_clamp_parses_both_spellings_and_does_not_inherit() {
    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "-webkit-line-clamp: 2");
    assert_eq!(s.line_clamp, Some(2));
    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "line-clamp: 3 / \"…\"");
    assert_eq!(
        s.line_clamp,
        Some(3),
        "the standard form's block-ellipsis tail parses and is ignored"
    );
    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "-webkit-line-clamp: 2; line-clamp: none");
    assert_eq!(s.line_clamp, None, "a later none resets the prefixed set");

    let mut s = ComputedStyle::default();
    apply_declarations(
        &mut s,
        "line-clamp: 0; -webkit-line-clamp: -1; line-clamp: 1.5; line-clamp: two",
    );
    assert_eq!(
        s.line_clamp, None,
        "0, negatives, fractions and keywords drop"
    );

    let tree = diting_dom::tree_sink::parse_html(r#"<div><p>x</p></div>"#);
    let p = tree.query_selector("p").unwrap().unwrap();
    let parent = ComputedStyle {
        line_clamp: Some(2),
        ..Default::default()
    };
    let child = cascade_element(
        "p",
        &tree,
        p,
        &[],
        Some(&parent),
        None,
        DEFAULT_ROOT_FONT_SIZE,
        (1280.0, 720.0),
    );
    assert_eq!(child.line_clamp, None, "line-clamp does not inherit");
}

// ---- box-shadow (blitz#349 family, v1) ----

fn shadow(v: &str) -> Option<Vec<BoxShadow>> {
    let mut s = ComputedStyle {
        color: Some(Color(10, 20, 30, 255)),
        ..Default::default()
    };
    apply_declarations(&mut s, &format!("box-shadow: {v}"));
    s.box_shadow.map(|b| *b)
}

#[test]
fn box_shadow_two_lengths_fold_current_color() {
    let layers = shadow("2px 3px").unwrap();
    assert_eq!(
        layers,
        vec![BoxShadow {
            dx: 2.0,
            dy: 3.0,
            blur: 0.0,
            spread: 0.0,
            color: Color(10, 20, 30, 255),
            inset: false
        }],
    );
}

#[test]
fn box_shadow_four_lengths_and_color_on_either_side() {
    for v in ["red 4px 5px 6px 7px", "4px 5px 6px 7px red"] {
        assert_eq!(
            shadow(v).unwrap(),
            vec![BoxShadow {
                dx: 4.0,
                dy: 5.0,
                blur: 6.0,
                spread: 7.0,
                color: Color(255, 0, 0, 255),
                inset: false
            }],
            "{v}"
        );
    }
}

#[test]
fn box_shadow_layers_and_inset_parse() {
    let layers = shadow("2px 2px rgba(0, 0, 0, 0.5), inset 0 1px red").unwrap();
    assert_eq!(layers.len(), 2);
    assert!(!layers[0].inset);
    assert_eq!(layers[0].color, Color(0, 0, 0, 128));
    assert_eq!(
        layers[1],
        BoxShadow {
            dx: 0.0,
            dy: 1.0,
            blur: 0.0,
            spread: 0.0,
            color: Color(255, 0, 0, 255),
            inset: true
        }
    );
}

#[test]
fn box_shadow_rejections_and_reset() {
    assert!(shadow("50% 50%").is_none(), "% needs the receiver box");
    assert!(shadow("2px 2px -1px").is_none(), "negative blur invalid");
    assert!(shadow("red").is_none(), "one length is not a shadow");
    assert!(shadow("1px 1px 2px 3px 4px").is_none(), "five lengths");
    assert!(shadow("1px 1px red red").is_none(), "two colors");
    assert_eq!(shadow("none"), None);
    // `none` clears a prior value; an invalid re-declaration must not.
    let mut s = ComputedStyle {
        color: Some(Color(0, 0, 0, 255)),
        ..Default::default()
    };
    apply_declarations(&mut s, "box-shadow: 1px 1px red; box-shadow: none");
    assert_eq!(s.box_shadow, None, "none clears");
    apply_declarations(&mut s, "box-shadow: 1px 1px red; box-shadow: blue blue");
    assert!(
        s.box_shadow.is_some(),
        "invalid re-declaration keeps the prior value"
    );
}

// ---- backdrop-filter (blitz#901 family) ----

fn backdrop(v: &str) -> Option<f32> {
    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, &format!("backdrop-filter: {v}"));
    s.backdrop_blur
}

#[test]
fn backdrop_filter_blur_only_v1() {
    assert_eq!(backdrop("blur(12px)"), Some(12.0));
    assert_eq!(
        backdrop("BLUR(2.5px)"),
        Some(2.5),
        "function name case-insensitive"
    );
    assert!(backdrop("blur(0.5em)").is_some(), "em resolves via fonts");
    assert_eq!(backdrop("none"), None);
}

#[test]
fn backdrop_filter_rejections_and_reset() {
    assert!(backdrop("brightness(0.5)").is_none(), "no blur() in list");
    assert!(
        backdrop("blur(4px) blur(4px)").is_some_and(|v| (v - (32.0f32).sqrt()).abs() < 1e-4),
        "compound blur() calls combine via Gaussian convolution sqrt(sum(r^2))"
    );
    assert_eq!(
        backdrop("blur(3px) blur(4px)"),
        Some(5.0),
        "3-4-5 Gaussian convolution"
    );
    assert_eq!(
        backdrop("blur( 18px ) saturate(180%) brightness(1.05)"),
        Some(18.0),
        "compound filter list extracts blur radius and trims inner whitespace"
    );
    assert!(
        backdrop("blur(18px) bogus(1)").is_none(),
        "unknown filter function invalidates list"
    );
    assert!(backdrop("blur(-3px)").is_none(), "negative blur invalid");
    assert!(backdrop("blur(50%)").is_none(), "% needs the receiver box");
    assert!(backdrop("blur").is_none(), "missing arguments");
    // `-webkit-backdrop-filter` aliases `backdrop-filter`.
    let mut ws = ComputedStyle::default();
    apply_declarations(
        &mut ws,
        "-webkit-backdrop-filter: blur(18px) saturate(180%)",
    );
    assert_eq!(ws.backdrop_blur, Some(18.0));
    apply_declarations(&mut ws, "-webkit-backdrop-filter: none");
    assert_eq!(ws.backdrop_blur, None);
    // `none` clears a prior value; an invalid re-declaration must not.
    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "backdrop-filter: blur(8px); backdrop-filter: none");
    assert_eq!(s.backdrop_blur, None, "none clears");
    apply_declarations(
        &mut s,
        "backdrop-filter: blur(8px); backdrop-filter: invert(1)",
    );
    assert_eq!(
        s.backdrop_blur,
        Some(8.0),
        "invalid re-declaration keeps the prior value"
    );
}

#[test]
fn ua_button_text_align_centers_and_author_overrides() {
    let tree = diting_dom::tree_sink::parse_html(
        r#"<div style="text-align: right"><button id="a">OK</button><button id="b" style="text-align: left">L</button></div>"#,
    );
    let a = tree.query_selector("#a").unwrap().unwrap();
    let b = tree.query_selector("#b").unwrap().unwrap();
    let parent = ComputedStyle {
        text_align: Some(TextAlign::Right),
        ..Default::default()
    };
    let sa = cascade_element(
        "button",
        &tree,
        a,
        &[],
        Some(&parent),
        None,
        DEFAULT_ROOT_FONT_SIZE,
        (1280.0, 720.0),
    );
    assert_eq!(sa.text_align, Some(TextAlign::Center));
    let sb = cascade_element(
        "button",
        &tree,
        b,
        &[],
        Some(&parent),
        Some("text-align: left"),
        DEFAULT_ROOT_FONT_SIZE,
        (1280.0, 720.0),
    );
    assert_eq!(sb.text_align, Some(TextAlign::Left));
}

#[test]
fn backdrop_filter_does_not_inherit() {
    let tree = diting_dom::tree_sink::parse_html(r#"<div><p>x</p></div>"#);
    let p = tree.query_selector("p").unwrap().unwrap();
    let parent = ComputedStyle {
        backdrop_blur: Some(6.0),
        ..Default::default()
    };
    let child = cascade_element(
        "p",
        &tree,
        p,
        &[],
        Some(&parent),
        None,
        DEFAULT_ROOT_FONT_SIZE,
        (1280.0, 720.0),
    );
    assert_eq!(
        child.backdrop_blur, None,
        "backdrop-filter is non-inherited"
    );
}

// ---- text-shadow (blitz#271 family) ----

fn tshadow(v: &str) -> Option<Vec<TextShadow>> {
    let mut s = ComputedStyle {
        color: Some(Color(10, 20, 30, 255)),
        ..Default::default()
    };
    apply_declarations(&mut s, &format!("text-shadow: {v}"));
    s.text_shadow.as_deref().cloned()
}

#[test]
fn text_shadow_two_lengths_fold_current_color() {
    assert_eq!(
        tshadow("2px 3px").unwrap(),
        vec![TextShadow {
            dx: 2.0,
            dy: 3.0,
            blur: 0.0,
            color: Color(10, 20, 30, 255)
        }],
    );
}

#[test]
fn text_shadow_color_on_either_side_and_blur() {
    for v in ["red 4px 5px 6px", "4px 5px 6px red"] {
        assert_eq!(
            tshadow(v).unwrap(),
            vec![TextShadow {
                dx: 4.0,
                dy: 5.0,
                blur: 6.0,
                color: Color(255, 0, 0, 255)
            }],
            "{v}"
        );
    }
}

#[test]
fn text_shadow_layers_parse_in_order() {
    let layers = tshadow("1px 1px 2px red, 0 0 4px rgba(0, 0, 0, 0.5)").unwrap();
    assert_eq!(layers.len(), 2);
    assert_eq!(
        layers[0],
        TextShadow {
            dx: 1.0,
            dy: 1.0,
            blur: 2.0,
            color: Color(255, 0, 0, 255)
        }
    );
    assert_eq!(
        layers[1],
        TextShadow {
            dx: 0.0,
            dy: 0.0,
            blur: 4.0,
            color: Color(0, 0, 0, 128)
        }
    );
}

#[test]
fn text_shadow_rejections_and_reset() {
    assert!(
        tshadow("inset 1px 1px").is_none(),
        "inset is not a text-shadow keyword"
    );
    assert!(tshadow("red").is_none(), "one length is not a shadow");
    assert!(tshadow("2px 2px -1px").is_none(), "negative blur invalid");
    assert!(tshadow("1px 1px 2px 3px").is_none(), "no spread length");
    assert!(tshadow("red 1px 1px red").is_none(), "two colors");
    assert_eq!(tshadow("none"), None);
    // `none` clears a prior value; an invalid re-declaration must not.
    let mut s = ComputedStyle {
        color: Some(Color(0, 0, 0, 255)),
        ..Default::default()
    };
    apply_declarations(&mut s, "text-shadow: 1px 1px red; text-shadow: none");
    assert_eq!(s.text_shadow, None, "none clears");
    apply_declarations(&mut s, "text-shadow: 1px 1px red; text-shadow: blue blue");
    assert!(
        s.text_shadow.is_some(),
        "invalid re-declaration keeps the prior value"
    );
}

#[test]
fn text_shadow_inherits_like_color() {
    let tree = diting_dom::tree_sink::parse_html(r#"<div><p>x</p></div>"#);
    let p = tree.query_selector("p").unwrap().unwrap();
    let parent = ComputedStyle {
        text_shadow: Some(std::sync::Arc::new(vec![TextShadow {
            dx: 1.0,
            dy: 1.0,
            blur: 2.0,
            color: Color(9, 9, 9, 255),
        }])),
        ..Default::default()
    };
    let child = cascade_element(
        "p",
        &tree,
        p,
        &[],
        Some(&parent),
        None,
        DEFAULT_ROOT_FONT_SIZE,
        (1280.0, 720.0),
    );
    assert_eq!(
        child.text_shadow, parent.text_shadow,
        "text-shadow inherits"
    );
    // An explicit `none` on the child stops the inheritance.
    let tree2 = diting_dom::tree_sink::parse_html(r#"<p>x</p>"#);
    let p2 = tree2.query_selector("p").unwrap().unwrap();
    let child2 = cascade_element(
        "p",
        &tree2,
        p2,
        &[],
        Some(&parent),
        Some("text-shadow: none"),
        DEFAULT_ROOT_FONT_SIZE,
        (1280.0, 720.0),
    );
    assert_eq!(child2.text_shadow, None, "author `none` beats inheritance");
}

#[test]
fn overflow_shorthand_and_longhands() {
    // Single-keyword shorthand writes both axes.
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "overflow: hidden"));
    assert_eq!(s.overflow_x, Some(Overflow::Hidden));
    assert_eq!(s.overflow_y, Some(Overflow::Hidden));

    // Two-value form: first token = x, second = y (css-overflow-3 §3.1).
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "overflow: hidden auto"));
    assert_eq!(s.overflow_x, Some(Overflow::Hidden));
    assert_eq!(s.overflow_y, Some(Overflow::Auto));

    // Longhands survive shorthand clobbering and partial declarations.
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "overflow-x: clip"));
    assert_eq!(s.overflow_x, Some(Overflow::Clip));
    assert_eq!(s.overflow_y, None, "the other axis stays undeclared");
    assert!(apply_declarations(&mut s, "overflow: scroll"));
    assert_eq!(
        (s.overflow_x, s.overflow_y),
        (Some(Overflow::Scroll), Some(Overflow::Scroll)),
        "shorthand clobbers prior longhands like a real shorthand"
    );

    // Bogus forms drop the whole declaration.
    let mut s = ComputedStyle::default();
    assert!(!apply_declarations(&mut s, "overflow: hidden auto scroll"));
    assert!(!apply_declarations(&mut s, "overflow: elbow"));
    assert!(!apply_declarations(&mut s, "overflow-x: elbow"));
    assert_eq!(s, ComputedStyle::default());
}

#[test]
fn overflow_pair_coercion_and_merge() {
    // §3.1: visible paired with non-(visible|clip) coerces visible -> auto,
    // clip paired with non-(visible|clip) coerces clip -> hidden,
    // while visible + clip keeps both axes uncoerced.
    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "overflow-x: hidden");
    assert_eq!(s.resolved_overflow(), (Overflow::Hidden, Overflow::Auto));
    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "overflow-y: clip");
    assert_eq!(s.resolved_overflow(), (Overflow::Visible, Overflow::Clip));
    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "overflow: hidden clip");
    assert_eq!(s.resolved_overflow(), (Overflow::Hidden, Overflow::Hidden));
    // Both visible (or undeclared) stays visible; both non-visible passes through.
    assert_eq!(
        ComputedStyle::default().resolved_overflow(),
        (Overflow::Visible, Overflow::Visible)
    );
    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "overflow: hidden scroll");
    assert_eq!(s.resolved_overflow(), (Overflow::Hidden, Overflow::Scroll));

    // The coarse merge picks the strongest axis; no declaration = visible.
    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "overflow: hidden auto");
    assert_eq!(
        s.effective_overflow(),
        Overflow::Auto,
        "the scrollable axis is the strongest"
    );
    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "overflow-x: scroll");
    assert_eq!(s.effective_overflow(), Overflow::Scroll);
    assert_eq!(
        ComputedStyle::default().effective_overflow(),
        Overflow::Visible
    );
    // clips_descendants gates the paint clip: clip/hidden count, plain visible doesn't.
    assert!(s.clips_descendants());
    assert!(!ComputedStyle::default().clips_descendants());
}

#[test]
fn overflow_supports_probe_grammar() {
    assert!(supports_declaration("overflow", "hidden"));
    assert!(supports_declaration("overflow", "hidden auto"));
    assert!(supports_declaration("overflow-x", "clip"));
    assert!(supports_declaration("overflow-y", "scroll"));
    assert!(
        !supports_declaration("overflow", "hidden auto scroll"),
        "three keywords are invalid"
    );
    assert!(
        !supports_declaration("overflow-x", "hidden auto"),
        "longhand takes one keyword"
    );
    assert!(!supports_declaration("overflow", "elbow"));
}

// ---- generated content (::before/::after v1) ----

#[test]
fn parse_content_value_forms() {
    // Plain string, either quote style.
    assert_eq!(
        parse_content_value(r#""• ""#),
        Some(ContentValue::Str("• ".into())),
    );
    assert_eq!(
        parse_content_value("'X'"),
        Some(ContentValue::Str("X".into())),
    );
    // Quoted-empty must produce a box: the clearfix idiom is
    // `content: ""` — only the UNQUOTED empty token is invalid.
    assert_eq!(
        parse_content_value(r#""""#),
        Some(ContentValue::Str("".into()))
    );
    // CSS escapes: hex codepoints (\e116 → U+E116, Bootstrap
    // glyphicons) and the one-whitespace terminator (\41 bc → "Abc").
    assert_eq!(
        parse_content_value(r#""\e116""#),
        Some(ContentValue::Str("\u{e116}".into())),
    );
    assert_eq!(
        parse_content_value(r#""\41 bc""#),
        Some(ContentValue::Str("Abc".into())),
    );
    assert_eq!(
        parse_content_value("attr(data-tip)"),
        Some(ContentValue::Attr("data-tip".into())),
    );
    // none/normal and the unquoted empty token produce no box.
    assert_eq!(parse_content_value("none"), None);
    assert_eq!(parse_content_value("normal"), None);
    assert_eq!(parse_content_value(""), None);
    assert_eq!(parse_content_value("unquoted"), None);
    // Counter forms.
    assert_eq!(
        parse_content_value("counter(x)"),
        Some(ContentValue::Counter {
            name: "x".into(),
            style: CounterStyle::Decimal,
        }),
    );
    assert_eq!(
        parse_content_value("counter(item, lower-roman)"),
        Some(ContentValue::Counter {
            name: "item".into(),
            style: CounterStyle::LowerRoman,
        }),
    );
    assert_eq!(
        parse_content_value(r#"counters(sec, ".")"#),
        Some(ContentValue::Counters {
            name: "sec".into(),
            sep: ".".into(),
            style: CounterStyle::Decimal,
        }),
    );
    assert_eq!(
        parse_content_value(r#"counters(x, "-", upper-alpha)"#),
        Some(ContentValue::Counters {
            name: "x".into(),
            sep: "-".into(),
            style: CounterStyle::UpperAlpha,
        }),
    );
    // Quote keywords.
    assert_eq!(
        parse_content_value("open-quote"),
        Some(ContentValue::OpenQuote)
    );
    assert_eq!(
        parse_content_value("Close-Quote"),
        Some(ContentValue::CloseQuote)
    );
    assert_eq!(
        parse_content_value("no-open-quote"),
        Some(ContentValue::NoQuote { close: false }),
    );
    // A real-world list: mixed strings and functions.
    assert_eq!(
        parse_content_value(r#""§ " counter(sec) ": ""#),
        Some(ContentValue::List(
            vec![
                ContentValue::Str("§ ".into()),
                ContentValue::Counter {
                    name: "sec".into(),
                    style: CounterStyle::Decimal
                },
                ContentValue::Str(": ".into()),
            ]
            .into_boxed_slice(),
        )),
    );
    // Malformed forms fail closed.
    assert_eq!(parse_content_value("counter()"), None);
    assert_eq!(parse_content_value("attr()"), None);
    assert_eq!(parse_content_value(r#""unterminated"#), None);
    assert_eq!(parse_content_value("url(x)"), None);
}

#[test]
fn counter_modifier_parsing() {
    assert_eq!(parse_counter_modifiers("none", false), Some(vec![]));
    assert_eq!(
        parse_counter_modifiers("item", true),
        Some(vec![("item".into(), 1)])
    );
    assert_eq!(
        parse_counter_modifiers("x 5", false),
        Some(vec![("x".into(), 5)]),
    );
    assert_eq!(
        parse_counter_modifiers("a b 2", true),
        Some(vec![("a".into(), 1), ("b".into(), 2)]),
    );
    assert_eq!(
        parse_counter_modifiers("a -1", true),
        Some(vec![("a".into(), -1)])
    );
    // Malformed: bare integer, trailing junk.
    assert_eq!(parse_counter_modifiers("5", false), None);
    // Bare names at reset are spec-valid (`counter-reset: item` = 0);
    // only increments get the implicit +1.
    assert_eq!(
        parse_counter_modifiers("a b", false),
        Some(vec![("a".into(), 0), ("b".into(), 0)])
    );
    assert_eq!(parse_counter_modifiers("", false), None);
}

#[test]
fn quotes_parsing_and_counter_formatting() {
    assert_eq!(parse_quotes("none"), Some(vec![]));
    assert_eq!(
        parse_quotes(r#""«" "»""#),
        Some(vec!["«".into(), "»".into()]),
    );
    assert_eq!(parse_quotes(r#""«""#), None, "unpaired value drops");
    assert_eq!(format_counter_value(4, CounterStyle::LowerRoman), "iv",);
    assert_eq!(
        format_counter_value(1994, CounterStyle::UpperRoman),
        "MCMXCIV"
    );
    assert_eq!(
        format_counter_value(0, CounterStyle::LowerRoman),
        "0",
        "outside range falls back to decimal"
    );
    assert_eq!(format_counter_value(28, CounterStyle::LowerAlpha), "ab");
    assert_eq!(format_counter_value(28, CounterStyle::UpperAlpha), "AB");
    assert_eq!(
        format_counter_value(7, CounterStyle::DecimalLeadingZero),
        "07"
    );
    assert_eq!(format_counter_value(-3, CounterStyle::LowerAlpha), "-3");
}

#[test]
fn content_declaration_lands_in_computed_style() {
    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, r#"content: "X""#);
    assert_eq!(s.content, Some(ContentValue::Str("X".into())));
    // Default stays unset — the getComputedStyle face maps it to "normal".
    assert_eq!(ComputedStyle::default().content, None);
}

#[test]
fn nonfinite_numbers_drop_declarations() {
    // #129: page JS can compute a NaN and write `style.left = 'NaNpx'`.
    // Rust's float grammar accepts `NaN`/`inf`/`Infinity`; CSS's does not —
    // Chrome drops the whole declaration, and a stored NaN poisons the
    // layout solve (tmall's 选择视频 dialog collapsed to 100x20).
    let mut s = ComputedStyle::default();
    assert!(
        !apply_declarations(&mut s, "left: NaNpx"),
        "NaNpx must be an invalid <length>"
    );
    assert!(!apply_declarations(&mut s, "top: Infinitypx"));
    assert!(!apply_declarations(&mut s, "width: -infpx"));
    // The margin family's arm reports success unconditionally (its None
    // side resolves to 0, same computed value as Chrome's dropped
    // declaration) — so the contract to pin here is that the NaN lands
    // nowhere, not the arm's return value.
    apply_declarations(&mut s, "margin-left: nan px".replace(' ', "").as_str());
    assert_eq!(
        s,
        ComputedStyle::default(),
        "no non-finite value may land in a slot"
    );

    // A finite sibling declaration in the same block still applies.
    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "left: 40px; top: NaNpx; right: 10px");
    assert_eq!(s.left, Some(Length::Px(40.0)));
    assert_eq!(s.top, None, "the NaN declaration drops, the rest survive");
    assert_eq!(s.right, Some(Length::Px(10.0)));

    // Numbers without units follow the same grammar (z-index: NaN).
    let mut s = ComputedStyle::default();
    assert!(!apply_declarations(&mut s, "z-index: NaN"));
    assert_eq!(s, ComputedStyle::default());

    // `auto` is the one non-length that IS legal on a box offset: it must
    // apply (resetting the slot), unlike a dropped NaN declaration.
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "left: 40px"));
    assert!(apply_declarations(&mut s, "left: auto"));
    assert_eq!(s.left, None, "left: auto resets the slot");
    assert!(!apply_declarations(&mut s, "left: NaNpx"));
    assert_eq!(s.left, None);
}

/// 批240 / blitz#924: `text-transform` parses the four keywords (and
/// nothing else), landing in its own declared-only slot like white-space.
#[test]
fn text_transform_parses_keyword_family() {
    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "text-transform: uppercase");
    assert_eq!(s.text_transform, Some(TextTransform::Uppercase));
    apply_declarations(&mut s, "text-transform: capitalize");
    assert_eq!(s.text_transform, Some(TextTransform::Capitalize));
    apply_declarations(&mut s, "text-transform: lowercase");
    assert_eq!(s.text_transform, Some(TextTransform::Lowercase));
    apply_declarations(&mut s, "text-transform: none");
    assert_eq!(s.text_transform, Some(TextTransform::None));
    // Unparsable values drop without touching the slot.
    apply_declarations(&mut s, "text-transform: small-caps");
    assert_eq!(
        s.text_transform,
        Some(TextTransform::None),
        "last valid value stays"
    );
    let mut s = ComputedStyle::default();
    assert!(!apply_declarations(&mut s, "text-transform: full-width"));
    assert_eq!(s.text_transform, None);
}

#[test]
fn at_property_initial_value_inherits_flag_and_syntax_validation() {
    // Chrome truth (headless Chrome, 2026-10-22): initial-value is the
    // fallback for var(); inherits:false stops the copy-down; a value that
    // fails a data-type syntax is ignored (initial wins); calc(0px) is a
    // valid zero length.
    let (rules, _) = parse_stylesheet_timed(
        r#"@property --bs { syntax: "*"; inherits: false; initial-value: solid; }
           @property --len { syntax: "<length>"; inherits: false; initial-value: 7px; }
           @property --inh { syntax: "<length>"; inherits: true; initial-value: 3px; }
           @property --bad { syntax: "<length>"; inherits: false; }
           .p { --len: 40px; --inh: 20px; --free: 5px; }
           .a { border-style: var(--bs); width: var(--len); }
           .bad { --len: red; width: var(--len); }
           .z { width: calc(0 * 10px); }"#,
        (1280.0, 720.0),
        CssMediaType::Screen,
    );
    let tree = diting_dom::tree_sink::parse_html(
        r#"<div class="a p"><div class="a" id="c">c</div></div><div class="bad" id="bad">b</div><div class="z" id="z">z</div>"#,
    );
    let style_of = |sel: &str, parent: Option<&ComputedStyle>| {
        let id = tree.query_selector(sel).unwrap().unwrap();
        let matched: Vec<(&ParsedRule, _)> = rules
            .iter()
            .filter(|r| tree.matches_selector(id, &r.selector).unwrap_or(false))
            .map(|r| {
                (
                    r,
                    tree.compile_rule_selector(&r.selector)
                        .unwrap()
                        .specificity(),
                )
            })
            .collect();
        cascade_element(
            "div",
            &tree,
            id,
            &matched,
            parent,
            None,
            DEFAULT_ROOT_FONT_SIZE,
            (1280.0, 720.0),
        )
    };
    let outer = style_of(".p", None);
    assert_eq!(
        outer.border_style,
        Some(BorderStyle::Solid),
        "initial-value feeds var()"
    );
    assert_eq!(
        outer.width,
        Some(Length::Px(40.0)),
        "the element's own value beats the initial"
    );
    let inner = style_of("#c", Some(&outer));
    assert_eq!(
        inner.width,
        Some(Length::Px(7.0)),
        "inherits:false: --len does not copy down, initial applies"
    );
    assert_eq!(
        inner.custom.get("--inh").map(String::as_str),
        Some("20px"),
        "inherits:true copies down"
    );
    assert_eq!(
        inner.custom.get("--free").map(String::as_str),
        Some("5px"),
        "unregistered properties inherit"
    );
    let bad = style_of("#bad", None);
    assert_eq!(
        bad.width,
        Some(Length::Px(7.0)),
        "a value failing the syntax is ignored"
    );
    assert_eq!(
        style_of("#z", None).width,
        Some(Length::Px(0.0)),
        "calc(0 * 10px) is 0px, not invalid"
    );
    assert!(!props::value_acceptable("--len", "red") && props::value_acceptable("--len", "2in"));
    assert!(
        props::lookup(&Default::default(), "--bad").is_none(),
        "a rule without initial-value is invalid for <length>"
    );
}

#[test]
fn four_digit_hex_colors_parse() {
    assert_eq!(parse_color("#0000"), Some(Color(0, 0, 0, 0)));
    assert_eq!(parse_color("#f008"), Some(Color(255, 0, 0, 136)));
    assert_eq!(parse_color("#12"), None);
}

#[test]
fn layers_and_nesting_follow_chrome_cascade() {
    // Chrome truth (headless Chrome, 2026-10-22): layer order, unlayered
    // beats layered, !important inverts, nested layers, anonymous layers,
    // and CSS nesting resolve to these colours.
    let (rules, _) = parse_stylesheet_timed(
        r#"@layer a,b;
           @layer b{#p1{color:red}}
           @layer a{#p1{color:blue}}
           @layer l{#p2{color:red}}
           #p2{color:blue}
           @layer a2,b2;
           @layer a2{#p3{color:red!important}}
           @layer b2{#p3{color:blue!important}}
           @layer x{@layer inner{#p4{color:red}} #p4{color:green}}
           @layer {#p5{color:red}}
           .n{color:blue;& .m{color:red}}
           .n2{color:blue;.m2{color:red} &:hover{color:green}}
           .n3{color:blue; @media (min-width:100px){color:red}}
           .n4,.n5{& > span{color:red}}"#,
        (1280.0, 720.0),
        CssMediaType::Screen,
    );
    let tree = diting_dom::tree_sink::parse_html(
        r#"<p id=p1>1</p><p id=p2>2</p><p id=p3>3</p><p id=p4>4</p><p id=p5>5</p>
           <div class=n><p class=m id=m1>m</p></div><div class=n2><p class=m2 id=m2>m</p></div>
           <div class=n3 id=m3>x</div><div class=n5><span id=m5>s</span></div>"#,
    );
    let color_of = |sel: &str| {
        let id = tree.query_selector(sel).unwrap().unwrap();
        let matched: Vec<(&ParsedRule, u32)> = rules
            .iter()
            .filter(|r| tree.matches_selector(id, &r.selector).unwrap_or(false))
            .map(|r| {
                (
                    r,
                    tree.compile_rule_selector(&r.selector)
                        .unwrap()
                        .specificity(),
                )
            })
            .collect();
        cascade_element(
            "p",
            &tree,
            id,
            &matched,
            None,
            None,
            DEFAULT_ROOT_FONT_SIZE,
            (1280.0, 720.0),
        )
        .color
    };
    let red = Some(Color(255, 0, 0, 255));
    let blue = Some(Color(0, 0, 255, 255));
    assert_eq!(color_of("#p1"), red, "later layer beats earlier");
    assert_eq!(color_of("#p2"), blue, "unlayered beats layered");
    assert_eq!(color_of("#p3"), red, "!important: earlier layer wins");
    assert_eq!(
        color_of("#p4"),
        Some(Color(0, 128, 0, 255)),
        "a layer's own rules beat its sub-layers"
    );
    assert_eq!(color_of("#p5"), red, "anonymous layer");
    for id in ["#m1", "#m2", "#m3", "#m5"] {
        assert_eq!(color_of(id), red, "nested rule {id}");
    }
}

#[test]
fn math_functions_units_and_percent_expressions() {
    // Chrome truth (headless Chrome, 2026-10-22).
    let fonts = FontCtx::default();
    let px = |s: &str| match eval_math_call(s, &fonts) {
        Some(Length::Px(v)) => Some((v * 100.0).round() / 100.0),
        _ => None,
    };
    assert_eq!(px("round(up, 10.5px, 5px)"), Some(15.0));
    assert_eq!(
        px("round(10.5px, 5px)"),
        Some(10.0),
        "nearest, ties up handled by f32 rounding"
    );
    assert_eq!(px("mod(7px, 3px)"), Some(1.0));
    assert_eq!(px("rem(-7px, 3px)"), Some(-1.0));
    assert_eq!(px("calc(sin(90deg) * 10px)"), Some(10.0));
    assert_eq!(px("abs(-4px)"), Some(4.0));
    assert_eq!(px("calc(0 * 10px)"), Some(0.0));
    assert_eq!(px("hypot(3px, 4px)"), Some(5.0));
    // Units: viewport variants and absolute lengths.
    for (decl, want) in [
        ("50dvh", 360.0),
        ("10svw", 128.0),
        ("2vmin", 14.4),
        ("1vmax", 12.8),
        ("1in", 96.0),
        ("12pt", 16.0),
        ("2.54cm", 96.0),
    ] {
        let mut s = ComputedStyle::default();
        apply_declarations_with(
            &mut s,
            &format!("margin-left: {decl}"),
            &FontCtx {
                own: 16.0,
                root: 16.0,
                viewport_w: 1280.0,
                viewport_h: 720.0,
            },
        );
        match s.margin.left {
            Some(Length::Px(v)) => assert!((v - want).abs() < 0.01, "{decl} -> {v}, want {want}"),
            other => panic!("{decl} -> {other:?}"),
        }
    }
    // Percent mixed into min/max/clamp resolves once the containing block is known.
    let (_, expr) = calc::pct_math("clamp(300px, 50%, 800px)", &fonts).expect("valid percent math");
    assert_eq!(eval_width_expr(&expr, 1000.0), Some(500.0));
    assert_eq!(eval_width_expr(&expr, 400.0), Some(300.0));
    assert_eq!(eval_width_expr(&expr, 3000.0), Some(800.0));
    let (_, min_expr) = calc::pct_math("min(100%, 250px)", &fonts).unwrap();
    assert_eq!(eval_width_expr(&min_expr, 600.0), Some(250.0));
    assert_eq!(eval_width_expr(&min_expr, 100.0), Some(100.0));
}

/// #334: Chrome 157 sqrt() dimension algebra, pinned 2026-11-08. Chrome
/// accepts same-channel squared dimensions under sqrt (`sqrt(16px * 4px)` →
/// 8px; `sqrt(100%)` → 10% — percentages sqrt as numbers-with-unit) and
/// rejects first-power lengths, odd exponents, mixed channels, negatives,
/// and squared dimensions anywhere else (`width: calc(16px * 4px)`,
/// `hypot(9px * 1px, 16px)`, `pow(4px, 2)` all drop).
#[test]
fn sqrt_squared_dimensions_match_chrome() {
    let fonts = FontCtx::default();
    let px = |s: &str| match eval_math_call(s, &fonts) {
        Some(Length::Px(v)) => Some((v * 100.0).round() / 100.0),
        _ => None,
    };
    assert_eq!(px("sqrt(16px * 4px)"), Some(8.0));
    assert_eq!(px("sqrt((16px * 4px + 9px * 9px))"), Some(12.04));
    assert_eq!(px("calc(sqrt(16px * 4px) + 2px)"), Some(10.0));
    assert_eq!(
        eval_math_call("sqrt(100%)", &fonts),
        Some(Length::Percent(10.0))
    );
    assert_eq!(px("sqrt(16px)"), None, "px^0.5 is not a type");
    assert_eq!(px("sqrt(2px * 8px * 2px)"), None, "px^1.5 is not a type");
    assert_eq!(px("sqrt(-4px * 1px)"), None, "negative under sqrt");
    assert_eq!(px("sqrt(4px * 25%)"), None, "mixed channels");
    assert_eq!(px("calc(16px * 4px)"), None, "px^2 is not a length");
    assert_eq!(px("pow(4px, 2)"), None, "pow stays number-domain");
    assert_eq!(px("hypot(9px * 1px, 16px)"), None, "px^2 vs px mismatch");
    assert_eq!(px("sqrt(256)"), None, "a bare number is not a width");
}

/// #334: the width slot survives a garbage declaration and honors `auto` —
/// Chrome drops bad values at parse time (earlier cascade stands) and takes
/// `auto` as the legal reset to the initial value.
#[test]
fn width_drops_garbage_and_applies_auto() {
    let mut s = ComputedStyle::default();
    let fonts = FontCtx::default();
    apply_declarations_with(&mut s, "width: 100px", &fonts);
    apply_declarations_with(&mut s, "width: sign(-5px)", &fonts);
    assert_eq!(s.width, Some(Length::Px(100.0)), "garbage keeps the slot");
    apply_declarations_with(&mut s, "width: sqrt(16px)", &fonts);
    assert_eq!(s.width, Some(Length::Px(100.0)), "px^0.5 keeps the slot");
    apply_declarations_with(&mut s, "width: sqrt(16px * 4px)", &fonts);
    assert_eq!(s.width, Some(Length::Px(8.0)));
    apply_declarations_with(&mut s, "width: auto", &fonts);
    assert_eq!(s.width, None, "auto is the legal reset");
}

#[test]
fn modern_colors_match_chrome_pixels() {
    // Chrome truth: canvas fillStyle -> getImageData on headless Chrome
    // (sRGB, out-of-gamut clipped). +-1 per channel absorbs float rounding.
    type Rgba8 = (i32, i32, i32, i32);
    let cases: &[(&str, Rgba8)] = &[
        ("rgb(0 0 0 / 50%)", (0, 0, 0, 128)),
        ("rgb(255 0 0 / 0.5)", (255, 0, 0, 128)),
        ("rgba(255,0,0,.5)", (255, 0, 0, 128)),
        ("hsl(120 100% 25% / 0.5)", (0, 128, 0, 128)),
        ("hsl(120, 100%, 25%)", (0, 128, 0, 255)),
        ("hwb(120 0% 0%)", (0, 255, 0, 255)),
        ("hwb(200 20% 30%)", (51, 136, 179, 255)),
        ("lab(50% 40 59.5)", (191, 87, 0, 255)),
        ("lch(50% 40 50)", (169, 101, 68, 255)),
        ("oklab(0.7 0.1 0.1)", (229, 127, 78, 255)),
        ("oklch(0.7 0.1 200)", (64, 177, 183, 255)),
        ("oklch(63.7% 0.237 25.331)", (251, 44, 54, 255)),
        ("oklch(97% 0.014 254.604)", (239, 246, 255, 255)),
        ("color(srgb 1 0 0)", (255, 0, 0, 255)),
        ("color(display-p3 1 0 0)", (255, 0, 0, 255)),
        ("color(srgb-linear 0.5 0.5 0.5)", (188, 188, 188, 255)),
        ("color(xyz-d65 0.3 0.4 0.5)", (92, 184, 181, 255)),
        ("color-mix(in srgb, red 50%, blue)", (128, 0, 128, 255)),
        ("color-mix(in oklab, red, blue)", (140, 83, 162, 255)),
        ("color-mix(in oklch, red, blue)", (186, 0, 194, 255)),
        ("color-mix(in hsl, red, blue 25%)", (255, 0, 128, 255)),
        ("color-mix(in srgb, #000 50%, transparent)", (0, 0, 0, 128)),
        (
            "color-mix(in oklab, oklch(0.5 0.2 30) 30%, white)",
            (243, 192, 183, 255),
        ),
        ("rgb(from red r g 255)", (255, 0, 255, 255)),
        ("hsl(from #336699 h s calc(l + 20))", (102, 153, 204, 255)),
        (
            "oklch(from oklch(0.5 0.2 30) l c calc(h + 90))",
            (87, 112, 0, 255),
        ),
        (
            "rgb(from rgb(10 20 30 / 0.5) r g b / alpha)",
            (10, 20, 30, 128),
        ),
        ("orange", (255, 165, 0, 255)),
        ("rebeccapurple", (102, 51, 153, 255)),
        ("navy", (0, 0, 128, 255)),
        ("LightGoldenRodYellow", (250, 250, 210, 255)),
        ("transparent", (0, 0, 0, 0)),
        ("#0000", (0, 0, 0, 0)),
        ("#f008", (255, 0, 0, 136)),
        ("rgb(100% 0% 0%)", (255, 0, 0, 255)),
        ("hsl(0deg 100% 50%)", (255, 0, 0, 255)),
        ("hsl(0.5turn 100% 50%)", (0, 255, 255, 255)),
    ];
    let mut bad = Vec::new();
    for (css, (r, g, b, a)) in cases {
        match parse_color(css) {
            Some(Color(pr, pg, pb, pa)) => {
                let d = |x: u8, y: i32| (x as i32 - y).abs();
                if d(pr, *r) > 1 || d(pg, *g) > 1 || d(pb, *b) > 1 || d(pa, *a) > 1 {
                    bad.push(format!(
                        "{css}: got {pr},{pg},{pb},{pa} want {r},{g},{b},{a}"
                    ));
                }
            }
            None => bad.push(format!("{css}: unparsed")),
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
    assert_eq!(
        parse_color("light-dark(red, blue)"),
        Some(Color(255, 0, 0, 255)),
        "light scheme"
    );
}

#[test]
fn modern_colors_work_inside_shorthands_and_gradients() {
    // Space-separated colour functions must survive shorthand tokenising.
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(
        &mut s,
        "border: 2px solid oklch(63.7% 0.237 25.331)"
    ));
    assert_eq!(s.border_color, Some(Color(251, 44, 54, 255)));
    assert_eq!(s.border_width.top, Some(Length::Px(2.0)));
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(
        &mut s,
        "border-left: 4px solid rgb(0 0 0 / 50%)"
    ));
    assert_eq!(s.border_color, Some(Color(0, 0, 0, 128)));
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(
        &mut s,
        "padding-inline: clamp(1rem, 5px, 3rem) 2px"
    ));
    assert_eq!(s.padding.left, Some(Length::Px(16.0)));
    let g = parse_linear_gradient("linear-gradient(to right, oklch(0.7 0.1 200), orange)")
        .expect("gradient parses");
    assert_eq!(g.stops.len(), 2);
    assert_eq!(g.stops[0].1, Color(64, 177, 183, 255));
    assert_eq!(g.stops[1].1, Color(255, 165, 0, 255));
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(
        &mut s,
        "box-shadow: 0 1px 3px 0 rgb(0 0 0 / 0.1), 0 1px 2px -1px color-mix(in srgb, red 50%, blue)"
    ));
    assert_eq!(s.box_shadow.as_ref().map(|v| v.len()), Some(2));
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(
        &mut s,
        "text-shadow: 1px 1px 2px oklch(0.5 0.2 30)"
    ));
}

// ---- mix-blend-mode (#222) ----

fn blend_mode(v: &str) -> Option<MixBlendMode> {
    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, &format!("mix-blend-mode: {v}"));
    s.mix_blend_mode
}

#[test]
fn mix_blend_mode_keyword_table() {
    assert_eq!(blend_mode("normal"), Some(MixBlendMode::Normal));
    assert_eq!(blend_mode("multiply"), Some(MixBlendMode::Multiply));
    assert_eq!(blend_mode("screen"), Some(MixBlendMode::Screen));
    assert_eq!(blend_mode("overlay"), Some(MixBlendMode::Overlay));
    assert_eq!(blend_mode("darken"), Some(MixBlendMode::Darken));
    assert_eq!(blend_mode("lighten"), Some(MixBlendMode::Lighten));
    assert_eq!(blend_mode("color-dodge"), Some(MixBlendMode::ColorDodge));
    assert_eq!(blend_mode("color-burn"), Some(MixBlendMode::ColorBurn));
    assert_eq!(blend_mode("hard-light"), Some(MixBlendMode::HardLight));
    assert_eq!(blend_mode("soft-light"), Some(MixBlendMode::SoftLight));
    assert_eq!(blend_mode("difference"), Some(MixBlendMode::Difference));
    assert_eq!(blend_mode("exclusion"), Some(MixBlendMode::Exclusion));
    assert_eq!(blend_mode("hue"), Some(MixBlendMode::Hue));
    assert_eq!(blend_mode("saturation"), Some(MixBlendMode::Saturation));
    assert_eq!(blend_mode("color"), Some(MixBlendMode::Color));
    assert_eq!(blend_mode("luminosity"), Some(MixBlendMode::Luminosity));
}

#[test]
fn mix_blend_mode_rejections_and_persistence() {
    assert_eq!(
        blend_mode("plus-lighter"),
        None,
        "needs a second source plane"
    );
    assert_eq!(blend_mode("MULTIPLY"), None, "keywords are case-sensitive");
    assert_eq!(blend_mode(""), None);
    // An invalid re-declaration keeps the prior value (same rule as
    // backdrop-filter).
    let mut s = ComputedStyle::default();
    apply_declarations(&mut s, "mix-blend-mode: multiply; mix-blend-mode: bogus");
    assert_eq!(s.mix_blend_mode, Some(MixBlendMode::Multiply));
    // css-wide reset round-trips through the longhand table.
    apply_declarations(&mut s, "mix-blend-mode: screen; mix-blend-mode: unset");
    assert_eq!(
        s.mix_blend_mode, None,
        "unset falls back to the initial (non-inherited)"
    );
}

#[test]
fn mix_blend_mode_does_not_inherit() {
    let tree = diting_dom::tree_sink::parse_html(r#"<div><p>x</p></div>"#);
    let p = tree.query_selector("p").unwrap().unwrap();
    let parent = ComputedStyle {
        mix_blend_mode: Some(MixBlendMode::Multiply),
        ..Default::default()
    };
    let child = cascade_element(
        "p",
        &tree,
        p,
        &[],
        Some(&parent),
        None,
        DEFAULT_ROOT_FONT_SIZE,
        (1280.0, 720.0),
    );
    assert_eq!(
        child.mix_blend_mode, None,
        "mix-blend-mode is non-inherited"
    );
}

#[test]
fn ua_link_color_default_blue_for_href_anchors() {
    let color_of = |html: &str| {
        let tree = diting_dom::tree_sink::parse_html(html);
        let id = tree.query_selector("a").unwrap().unwrap();
        cascade_element(
            "a",
            &tree,
            id,
            &[],
            None,
            None,
            DEFAULT_ROOT_FONT_SIZE,
            (1280.0, 720.0),
        )
        .color
    };
    // href → Chromium -webkit-link blue; bare anchor stays unstyled.
    assert_eq!(
        color_of(r#"<body><a href="https://x">l</a></body>"#),
        Some(Color(0, 0, 238, 255))
    );
    assert_eq!(color_of("<body><a>n</a></body>"), None);
    // Author color wins over the UA default.
    let tree = diting_dom::tree_sink::parse_html(
        r#"<body><a href="https://x" style="color:green">l</a></body>"#,
    );
    let id = tree.query_selector("a").unwrap().unwrap();
    let inline: Option<String> = tree
        .with_node(id, |n| n.get_attribute("style").map(str::to_string))
        .flatten();
    assert_eq!(
        cascade_element(
            "a",
            &tree,
            id,
            &[],
            None,
            inline.as_deref(),
            DEFAULT_ROOT_FONT_SIZE,
            (1280.0, 720.0)
        )
        .color,
        Some(Color(0, 128, 0, 255))
    );
}

// ---- #17: computed colour serialisation keeps the authored space ----
// Chrome truth probed 2026-11-06 (headless --dump-dom, base64 channel):
// legacy sources (keywords/hex/rgb()/hsl()/hwb()) collapse to rgb()/rgba();
// modern functions (color(), oklch(), oklab(), lab(), lch(), color-mix(),
// relative `from` syntax) re-serialize in their authored space, %.6g numbers,
// `none` channels verbatim, `/ a` only when alpha < 1.

#[test]
fn parse_color_with_origin_tags_modern_functions() {
    use super::color::parse_color_with_scheme;
    // Modern: the twin slot fills, sRGB Color still parses for paint.
    let (c, m) = parse_color_with_scheme("oklch(70% 0.1 200)", false).unwrap();
    assert!(c.3 > 0, "paint colour still resolves");
    assert_eq!(m.map(|x| x.to_css()).as_deref(), Some("oklch(0.7 0.1 200)"));

    let (_, m) = parse_color_with_scheme("rgb(from red r g 255)", false).unwrap();
    assert_eq!(m.map(|x| x.to_css()).as_deref(), Some("color(srgb 1 0 1)"));

    let (_, m) = parse_color_with_scheme("color-mix(in srgb, red 50%, blue)", false).unwrap();
    assert_eq!(
        m.map(|x| x.to_css()).as_deref(),
        Some("color(srgb 0.5 0 0.5)")
    );

    let (_, m) = parse_color_with_scheme("lab(50% 20 -30)", false).unwrap();
    assert_eq!(m.map(|x| x.to_css()).as_deref(), Some("lab(50 20 -30)"));

    // `none` channels survive verbatim.
    let (_, m) = parse_color_with_scheme("oklch(none 0.1 200)", false).unwrap();
    assert_eq!(
        m.map(|x| x.to_css()).as_deref(),
        Some("oklch(none 0.1 200)")
    );

    // Alpha < 1 appends the slash form; 70% L normalises to 0.7.
    let (_, m) = parse_color_with_scheme("oklch(70% 0.1 200 / 0.5)", false).unwrap();
    assert_eq!(
        m.map(|x| x.to_css()).as_deref(),
        Some("oklch(0.7 0.1 200 / 0.5)")
    );

    // Legacy: every form tags None (they serialize rgb()/rgba()).
    for legacy in [
        "#f00",
        "red",
        "rgb(255 0 0)",
        "rgba(0,0,0,.5)",
        "hsl(120 100% 25%)",
    ] {
        let (_, m) = parse_color_with_scheme(legacy, false).unwrap();
        assert!(m.is_none(), "{legacy} should not tag modern");
    }
}

#[test]
fn rgb_css_legacy_spellings() {
    assert_eq!(color::rgb_css(&Color(255, 0, 0, 255)), "rgb(255, 0, 0)");
    assert_eq!(color::rgb_css(&Color(0, 0, 0, 0)), "rgba(0, 0, 0, 0)");
    // 26/255 serializes as 0.1 (two decimals round-trip the 8-bit alpha).
    assert_eq!(color::rgb_css(&Color(0, 0, 0, 26)), "rgba(0, 0, 0, 0.1)");
    // 129/255 needs three decimals (0.506 ≠ 0.51×255 rounding).
    assert_eq!(color::rgb_css(&Color(0, 0, 0, 129)), "rgba(0, 0, 0, 0.506)");
}

#[test]
fn computed_style_modern_twin_slots_cascade() {
    // Direct colour longhand fills both slots.
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "color: oklch(0.7 0.1 200)"));
    assert_eq!(
        s.color_modern.map(|m| m.to_css()).as_deref(),
        Some("oklch(0.7 0.1 200)")
    );
    // A later legacy value clears the twin (no stale authored space).
    assert!(apply_declarations(&mut s, "color: red"));
    assert_eq!(s.color_modern, None);
    assert_eq!(s.color, Some(Color(255, 0, 0, 255)));

    // background shorthand: modern color + gradient in one declaration.
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(
        &mut s,
        "background: linear-gradient(#0f0, oklch(0.7 0.1 200)) padding-box"
    ));
    assert_eq!(s.background_color, None);
    assert_eq!(s.background_color_modern, None);
    assert!(apply_declarations(
        &mut s,
        "background-color: color-mix(in srgb, red 50%, blue)"
    ));
    assert_eq!(
        s.background_color_modern.map(|m| m.to_css()).as_deref(),
        Some("color(srgb 0.5 0 0.5)")
    );

    // border shorthand carries the modern colour through to the twin.
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(
        &mut s,
        "border: 1px solid oklch(0.7 0.1 200)"
    ));
    assert_eq!(
        s.border_color_modern.map(|m| m.to_css()).as_deref(),
        Some("oklch(0.7 0.1 200)")
    );

    // css-wide keywords copy the twin along with the primary.
    let mut src = ComputedStyle::default();
    assert!(apply_declarations(&mut src, "color: oklch(0.7 0.1 200)"));
    let mut dst = ComputedStyle::default();
    css_wide_copy_field(&mut dst, &src, "color");
    assert_eq!(dst.color_modern, src.color_modern);
}

#[test]
fn computed_image_text_rewrites_stops_chrome_style() {
    // Probed Chrome 2026-11-06: legacy stops re-serialize rgb()/rgba(),
    // modern stops keep their function, separators normalize to ", ".
    assert_eq!(
        computed_image_text(
            "linear-gradient(#0f0, rgb(0 0 255 / .5), oklch(0.7 0.1 200), hsl(120 100% 25%), transparent)"
        ),
        "linear-gradient(rgb(0, 255, 0), rgba(0, 0, 255, 0.5), oklch(0.7 0.1 200), rgb(0, 128, 0), rgba(0, 0, 0, 0))"
    );
    assert_eq!(
        computed_image_text("conic-gradient(red,blue)"),
        "conic-gradient(rgb(255, 0, 0), rgb(0, 0, 255))"
    );
    // url() payloads at paren depth 2 keep their commas verbatim.
    assert_eq!(
        computed_image_text("url(\"a,b.png\"), linear-gradient(red, blue)"),
        "url(\"a,b.png\"), linear-gradient(rgb(255, 0, 0), rgb(0, 0, 255))"
    );
}

// ---- #18: color-scheme + light-dark() branch resolution ----
// Chrome 145 truth (probed 2026-11-06): own tokens decide — dark WITHOUT
// light renders dark, everything else declared (light-only / both / normal)
// renders light under the persona's prefers-color-scheme=light; undeclared
// walks the ancestor chain; the page default is LIGHT (prefers-color-scheme
// never reaches a `normal` page).

#[test]
fn color_scheme_parses_and_normalizes() {
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(&mut s, "color-scheme: Light DARK"));
    assert_eq!(s.color_scheme.as_deref(), Some("light dark"), "lowercased");
    assert!(apply_declarations(&mut s, "color-scheme: normal"));
    assert_eq!(s.color_scheme, None, "normal == undeclared");
    let mut s = ComputedStyle::default();
    assert!(
        !apply_declarations(&mut s, "color-scheme: only light"),
        "`only` fails closed in v1"
    );
    assert_eq!(s.color_scheme, None);
}

#[test]
fn light_dark_branches_by_own_and_inherited_scheme() {
    let color_of = |parent: Option<&ComputedStyle>, inline: &str| {
        let tree = diting_dom::tree_sink::parse_html(&format!(
            r#"<body><p style="{inline}">x</p></body>"#
        ));
        let id = tree.query_selector("p").unwrap().unwrap();
        let attr: Option<String> = tree
            .with_node(id, |n| n.get_attribute("style").map(str::to_string))
            .flatten();
        cascade_element(
            "p",
            &tree,
            id,
            &[],
            parent,
            attr.as_deref(),
            DEFAULT_ROOT_FONT_SIZE,
            (1280.0, 720.0),
        )
    };

    // Page default: no scheme anywhere → LIGHT (Chrome probed; prefers
    // never reaches a normal page).
    assert_eq!(
        color_of(None, "color:light-dark(red,blue)").color,
        Some(Color(255, 0, 0, 255))
    );
    // Ancestor walk: root dark flips descendants.
    let mut dark_root = ComputedStyle::default();
    apply_declarations(&mut dark_root, "color-scheme: dark");
    assert_eq!(
        color_of(Some(&dark_root), "color:light-dark(red,blue)").color,
        Some(Color(0, 0, 255, 255)),
        "undeclared inherits the root's dark"
    );
    // Own declarations: only-dark wins even inside a light-declaring tree.
    assert_eq!(
        color_of(
            Some(&dark_root),
            "color-scheme:light;color:light-dark(red,blue)"
        )
        .color,
        Some(Color(255, 0, 0, 255))
    );
    assert_eq!(
        color_of(None, "color-scheme:normal;color:light-dark(red,blue)").color,
        Some(Color(255, 0, 0, 255)),
        "normal behaves like undeclared → page default light"
    );
    assert_eq!(
        color_of(None, "color-scheme:light dark;color:light-dark(red,blue)").color,
        Some(Color(255, 0, 0, 255)),
        "both allowed → persona prefers light"
    );
    // The chosen branch's OWN spelling is what serializes (#17 + #18):
    // light branch oklch under color-scheme:light.
    let s = color_of(
        None,
        "color-scheme:light;color:light-dark(oklch(0.7 0.1 200), red)",
    );
    assert_eq!(
        s.color_modern.map(|m| m.to_css()).as_deref(),
        Some("oklch(0.7 0.1 200)")
    );
    // ... and the dark branch under dark.
    let s = color_of(
        None,
        "color-scheme:dark;color:light-dark(oklch(0.7 0.1 200), red)",
    );
    assert_eq!(s.color_modern, None, "chosen branch red is legacy");
    assert_eq!(s.color, Some(Color(255, 0, 0, 255)));
    // light-dark nested in color-mix resolves the same way (probed face:
    // dark branch blue mixes to zero red channel).
    let s = color_of(
        None,
        "color-scheme:dark;color:color-mix(in srgb, light-dark(red,blue), lime)",
    );
    let Some(c) = s.color else {
        panic!("mix parses")
    };
    assert_eq!(c.0, 0, "dark branch (blue) mixed, not red");
    assert!(c.1 > 0 && c.2 > 0, "blue + lime mix");
}

#[test]
fn ua_hidden_attrs_logical_sizing_visibility_revert_and_cached_layers() {
    let tree = diting_dom::tree_sink::parse_html(
        r#"<body>
            <div id="h" hidden>secret</div>
            <div id="uf" hidden="until-found">searchable</div>
            <input id="ih" type="hidden" style="display:block">
            <audio id="au" style="display:inline"></audio>
            <audio id="auc" controls></audio>
            <div id="p"></div>
        </body>"#,
    );
    let vp = (1280.0, 720.0);
    let h = tree.query_selector("#h").unwrap().unwrap();
    let uf = tree.query_selector("#uf").unwrap().unwrap();
    let ih = tree.query_selector("#ih").unwrap().unwrap();
    let au = tree.query_selector("#au").unwrap().unwrap();
    let auc = tree.query_selector("#auc").unwrap().unwrap();
    let p = tree.query_selector("#p").unwrap().unwrap();

    let hs = cascade_element("div", &tree, h, &[], None, None, DEFAULT_ROOT_FONT_SIZE, vp);
    assert_eq!(hs.display, Some(Display::None));
    let hs_override = cascade_element(
        "div",
        &tree,
        h,
        &[],
        None,
        Some("display: flow-root"),
        DEFAULT_ROOT_FONT_SIZE,
        vp,
    );
    assert_eq!(hs_override.display, Some(Display::Block));

    let ufs = cascade_element(
        "div",
        &tree,
        uf,
        &[],
        None,
        None,
        DEFAULT_ROOT_FONT_SIZE,
        vp,
    );
    assert_eq!(
        ufs.content_visibility,
        Some(crate::style_kw::ContentVisibility::Hidden)
    );

    let ihs = cascade_element(
        "input",
        &tree,
        ih,
        &[],
        None,
        Some("display: block"),
        DEFAULT_ROOT_FONT_SIZE,
        vp,
    );
    assert_eq!(ihs.display, Some(Display::None));

    let aus = cascade_element(
        "audio",
        &tree,
        au,
        &[],
        None,
        Some("display: inline"),
        DEFAULT_ROOT_FONT_SIZE,
        vp,
    );
    assert_eq!(aus.display, Some(Display::None));
    let aucs = cascade_element(
        "audio",
        &tree,
        auc,
        &[],
        None,
        None,
        DEFAULT_ROOT_FONT_SIZE,
        vp,
    );
    assert_eq!(aucs.display, Some(Display::Inline));

    // Logical sizing, logical insets, clip, clip-path rect(), display: contents / inline list-item.
    let mut s = ComputedStyle::default();
    assert!(apply_declarations(
        &mut s,
        "inline-size: 1px; block-size: 2px; min-inline-size: 3px; max-block-size: 4px; \
         inset-block: 5px 6px; inset-inline: 7px; clip: rect(0 0 0 0); \
         clip-path: rect(0 0 0 0); display: contents;"
    ));
    assert_eq!(s.width, Some(Length::Px(1.0)));
    assert_eq!(s.height, Some(Length::Px(2.0)));
    assert_eq!(s.min_width, Some(Length::Px(3.0)));
    assert_eq!(s.max_height, Some(Length::Px(4.0)));
    assert_eq!(s.top, Some(Length::Px(5.0)));
    assert_eq!(s.bottom, Some(Length::Px(6.0)));
    assert_eq!(s.left, Some(Length::Px(7.0)));
    assert_eq!(s.right, Some(Length::Px(7.0)));
    assert_eq!(s.clip.as_deref(), Some("rect(0 0 0 0)"));
    assert_eq!(s.clip_path.as_deref(), Some("rect(0 0 0 0)"));
    assert!(s.display_contents);

    // Guaranteed-invalid custom property falls back to outer var() fallback,
    // and IACVT / revert / revert-layer clears visibility_declared.
    let parent = cascade_element(
        "body",
        &tree,
        p,
        &[],
        None,
        Some("visibility: hidden"),
        DEFAULT_ROOT_FONT_SIZE,
        vp,
    );
    let child_iacvt = cascade_element(
        "div",
        &tree,
        p,
        &[],
        Some(&parent),
        Some("visibility: visible; visibility: var(--missing)"),
        DEFAULT_ROOT_FONT_SIZE,
        vp,
    );
    assert_eq!(
        child_iacvt.visibility,
        Some(crate::style_kw::Visibility::Hidden)
    );
    assert!(!child_iacvt.visibility_declared);

    let child_fallback = cascade_element(
        "div",
        &tree,
        p,
        &[],
        Some(&parent),
        Some("--bad: var(--missing); visibility: var(--bad, visible)"),
        DEFAULT_ROOT_FONT_SIZE,
        vp,
    );
    assert_eq!(
        child_fallback.visibility,
        Some(crate::style_kw::Visibility::Visible)
    );
    assert!(child_fallback.visibility_declared);

    // Cached @layer ranks survive a later stylesheet parse on the same thread.
    let sheet_a = parse_stylesheet_for(
        "@layer a, b; @layer b { #p { width: 20px } } @layer a { #p { width: 10px } }",
        vp,
        CssMediaType::Screen,
    );
    let _sheet_b = parse_stylesheet_for("#p { width: 99px }", vp, CssMediaType::Screen);
    let matched: Vec<(&ParsedRule, u32)> = sheet_a.iter().map(|r| (r, 100)).collect();
    let layered = cascade_element(
        "div",
        &tree,
        p,
        &matched,
        None,
        None,
        DEFAULT_ROOT_FONT_SIZE,
        vp,
    );
    assert_eq!(
        layered.width,
        Some(Length::Px(20.0)),
        "later @layer b must still beat earlier @layer a after interleaved parse"
    );
}

#[test]
fn round19_quote_escape_scanner_and_3d_transform_recovery() {
    // 1. Quoted `{`, `}`, `;`, `/*`, `\"` and backslash-escaped selector tokens (`\.`, `\:`)
    // must not split rules, corrupt comments, or drop declarations with `{ }` in strings.
    let css = r#"
        .sm\:w-1\/2\.5::before {
            content: "a { b } ; /* not comment */ \"end\"";
            color: rgb(10, 20, 30);
        }
        [data-tpl="{foo: 'bar;baz'}"] {
            width: 42px;
        }
    "#;
    let rules = parse_stylesheet(css);
    assert_eq!(
        rules.len(),
        2,
        "quoted braces must not desync rule scanner: {rules:?}"
    );
    let decls = split_declarations(&rules[0].declarations);
    assert_eq!(
        decls.len(),
        2,
        "content string with braces must survive split_declarations: {decls:?}"
    );
    assert_eq!(decls[0].0, "content");
    assert_eq!(decls[1].0, "color");
    let mut cs0 = ComputedStyle::default();
    apply_declarations(&mut cs0, &rules[0].declarations);
    assert_eq!(cs0.color, Some(Color(10, 20, 30, 255)));

    // 2. Planar 3D/compound transform functions + nested calc()/rem/% + non-destructive error recovery.
    let mut cs = ComputedStyle::default();
    apply_declarations(
        &mut cs,
        "transform: translate(calc(10px + 1rem), 25%) translateZ(0) scale3d(2, 1.5, 1) rotateZ(0deg) skew(0deg, 0deg) perspective(none)",
    );
    let xf = cs.transform.expect("compound 2D+3D transform parses");
    assert_eq!(xf.tx, Length::Px(26.0));
    assert_eq!(xf.ty, Length::Percent(25.0));
    assert!((xf.a - 2.0).abs() < 1e-4);
    assert!((xf.d - 1.5).abs() < 1e-4);
    let mat = xf.to_matrix_with(200.0, 100.0);
    assert!((mat[4] - 26.0).abs() < 1e-4 && (mat[5] - 25.0).abs() < 1e-4);

    // Invalid subsequent transform declaration must NOT destroy the prior valid value.
    apply_declarations(&mut cs, "transform: translateX(bogus)");
    assert_eq!(cs.transform.map(|t| t.tx), Some(Length::Px(26.0)));

    // `transform: none` clears the transform and `@supports (transform: none)` is true.
    apply_declarations(&mut cs, "transform: none");
    assert_eq!(cs.transform, None);
    let sup = parse_stylesheet(
        "@supports (transform: none) and (translate: 1rem 2rem 0px) { .ok { width: 9px } }",
    );
    assert_eq!(sup.len(), 1);
}

#[test]
fn supports_webkit_blink_properties_and_compound_queries() {
    let css = r#"
        @supports ((-webkit-text-fill-color:transparent) and ((-webkit-background-clip:text) or (background-clip:text))) {
            .search3__input:placeholder-shown + .search3__placeholder { visibility: visible; }
        }
        @supports (-webkit-line-clamp: 2) { .clamp { display: -webkit-box; } }
        @supports (-webkit-backdrop-filter: blur(8px)) { .blur { opacity: 0.9; } }
        @supports (-webkit-touch-callout: none) { .safari-only { display: none; } }
    "#;
    let rules = parse_stylesheet(css);
    let sels: Vec<&str> = rules.iter().map(|r| r.selector.as_str()).collect();
    assert!(
        sels.contains(&".search3__input:placeholder-shown + .search3__placeholder"),
        "compound -webkit-text-fill-color / -webkit-background-clip @supports must pass: {sels:?}"
    );
    assert!(sels.contains(&".clamp"), "{sels:?}");
    assert!(sels.contains(&".blur"), "{sels:?}");
    assert!(
        !sels.contains(&".safari-only"),
        "Safari-only -webkit-touch-callout must stay false in Chrome/Blink posture: {sels:?}"
    );
}

#[test]
fn adversarial_css_utf8_nested_repeat_media_and_color_depth_guards() {
    // 1. Non-ASCII CJK / emoji @container preludes previously panicked on UTF-8 char boundaries in split_top_level_and.
    let css = r#"
        @container 你好 (min-width: 100px) and (max-width: 500px) { .a { color: red; } }
        @container 😀 (min-width: 100px) { .b { color: blue; } }
        @container (min-width: 100px) 你好 and (max-width: 500px) { .c { color: green; } }
    "#;
    let (_plain, _kf, containers) = parse_stylesheet_full(
        css,
        (1000.0, 800.0),
        CssMediaType::Screen,
        &MediaOverrides::default(),
    );
    assert_eq!(containers.len(), 1);
    assert_eq!(containers[0].name.as_deref(), Some("你好"));
    assert_eq!(containers[0].condition.as_ref().unwrap().0.len(), 2);

    // 2. Nested repeat() is invalid per CSS Grid §7.2.3.1 (previously caused 1-billion-track OOM).
    let mut s = ComputedStyle::default();
    assert!(!apply_declarations(
        &mut s,
        "grid-template-columns: repeat(1000, repeat(1000, repeat(1000, 1fr)))"
    ));
    assert!(s.grid_template_columns.is_none());

    // 3. Deeply nested @media not(...) previously overflowed the native stack.
    let deep_mq = format!("{}min-width: 0px{}", "not(".repeat(1000), ")".repeat(1000));
    let _ = media_query_applies(&deep_mq, (1280.0, 800.0), CssMediaType::Screen);

    // 4. Deeply nested light-dark / color-mix / relative-color / channel calc parens must fail cleanly.
    let deep_ld = format!("{}red{}", "light-dark(".repeat(200), ", blue)".repeat(200));
    assert!(parse_color(&deep_ld).is_none());
    let deep_mix = format!(
        "{}red{}",
        "color-mix(in srgb, ".repeat(200),
        ", blue)".repeat(200)
    );
    assert!(parse_color(&deep_mix).is_none());
    let deep_rel = format!("{}red{}", "rgb(from ".repeat(200), " r g b)".repeat(200));
    assert!(parse_color(&deep_rel).is_none());
    let deep_expr = format!(
        "rgb(from red calc({}1{}) 0 0)",
        "(".repeat(200),
        ")".repeat(200)
    );
    assert!(parse_color(&deep_expr).is_none());

    // 5. Non-ASCII CJK/emoji CSS values & @font-face rules must neither panic on UTF-8 boundaries nor mojibake.
    let ff_css = r#"@a你你你 @font-face { font-family: "微软雅黑"; src: url("字体.woff2"); }"#;
    let ff_rules = parse_font_face_rules(ff_css);
    assert_eq!(ff_rules.len(), 1);
    assert_eq!(ff_rules[0].family, "微软雅黑");
    assert!(
        ff_rules[0].src.contains("字体.woff2"),
        "{:?}",
        ff_rules[0].src
    );

    let mut s2 = ComputedStyle::default();
    assert!(!apply_declarations(&mut s2, "grid-template-columns: 你好"));
    assert!(!apply_declarations(
        &mut s2,
        "grid-template-columns: a你好(1)"
    ));
    let _ = parse_stylesheet(
        r#"@property --u { syntax: "<url>"; inherits: false; initial-value: a😀(); }"#,
    );
}

#[test]
fn round26_css_nesting_scope_expr_and_grid_dos_guards() {
    // 1. Registered custom property ExprParser must reject deeply nested parens / calc()
    // without native stack overflow or O(N^2) allocation, and reject overflowed non-finite values.
    let deep_calc = format!("calc({}1px{})", "(".repeat(2_000), ")".repeat(2_000));
    let prop_css = format!(
        "@property --len {{ syntax: \"<length>\"; inherits: false; initial-value: 10px; }} \
         #p {{ --len: {deep_calc}; }}"
    );
    let prop_rules = parse_stylesheet(&prop_css);
    let ptree = diting_dom::tree_sink::parse_html("<div id=p></div>");
    let pid = ptree.get_element_by_id("p").unwrap();
    let matched: Vec<(&ParsedRule, u32)> = prop_rules.iter().map(|r| (r, 100)).collect();
    let _ = cascade_element(
        "div",
        &ptree,
        pid,
        &matched,
        None,
        None,
        DEFAULT_ROOT_FONT_SIZE,
        (1280.0, 720.0),
    );
    let inf_prop =
        "@property --inf { syntax: \"<length>\"; inherits: false; initial-value: 1e309px; }";
    let _ = parse_stylesheet(inf_prop);

    // 2. Exponential CSS nesting selector bomb (`a { && { && { ... } } }`, 30 levels = 2^30 copies)
    // must terminate quickly without OOM.
    let mut nest_bomb = String::from("a { ");
    for _ in 0..30 {
        nest_bomb.push_str("&& { ");
    }
    nest_bomb.push_str("color: red;");
    for _ in 0..31 {
        nest_bomb.push_str(" }");
    }
    let nest_rules = parse_stylesheet(&nest_bomb);
    assert!(
        nest_rules.iter().all(|r| r.selector.len() <= 32_768),
        "nested selector exceeded cap"
    );

    // 3. Exponential `@scope (:scope :scope)` bomb (30 levels = 2^30 copies) must terminate
    // quickly without OOM.
    let mut scope_bomb = String::new();
    for _ in 0..30 {
        scope_bomb.push_str("@scope (:scope :scope) { ");
    }
    scope_bomb.push_str("p { color: red; }");
    for _ in 0..30 {
        scope_bomb.push_str(" }");
    }
    let scope_rules = parse_stylesheet(&scope_bomb);
    assert!(
        scope_rules.iter().all(|r| r.selector.len() <= 32_768),
        "scoped selector exceeded cap"
    );

    // 4. Deep/wide grid track min() tree mixing `%` and `px` must bail out at 8 MathNodes
    // in `push_math` instead of parsing/allocating the entire exponential tree.
    let mut math_tree = String::from("min(1%, 1px)");
    for _ in 0..10 {
        math_tree = format!("min({math_tree}, {math_tree})");
    }
    let mut gs = ComputedStyle::default();
    assert!(!apply_declarations(
        &mut gs,
        &format!("grid-template-columns: {math_tree}")
    ));

    // 5. Grid track & line-name caps must bound both unrepeated Single tracks and repeated line names.
    let many_tracks = "1px ".repeat(12_000);
    assert!(!apply_declarations(
        &mut gs,
        &format!("grid-template-columns: {many_tracks}")
    ));
    let many_names = format!("[{}]", "a ".repeat(100));
    assert!(!apply_declarations(
        &mut gs,
        &format!("grid-template-columns: repeat(10000, {many_names} 1px)")
    ));

    // 6. Modern color overflow channel must not produce invalid `inf` serialization.
    let (_, modern) = crate::color::parse_color_with_scheme("oklch(1e38 1e38 0)", false).unwrap();
    let css_out = modern.unwrap().to_css();
    assert!(!css_out.contains("inf"), "serialized inf: {css_out}");
}

#[test]
fn round38_calc_color_anim_and_case_insensitive_at_rules() {
    let f = FontCtx::default();

    // 1. calc(): reject number/length division and overflowing non-finite results;
    // allow pure number subexpressions inside length expressions.
    assert_eq!(eval_calc("10 / 2px", &f), None);
    assert_eq!(eval_calc("1e38px * 1e35", &f), None);
    assert_eq!(eval_calc("1e38px * 1e35 - 1e38px * 1e35", &f), None);
    assert_eq!(eval_calc("5 + 2", &f), None);
    assert_eq!(eval_calc("10px * (2 + 3)", &f), Some(Length::Px(50.0)));
    assert_eq!(eval_calc("10px * (2 * 3)", &f), Some(Length::Px(60.0)));
    assert_eq!(
        eval_math_call("calc(sin(pi / 2) * 10px)", &f),
        Some(Length::Px(10.0))
    );

    // 2. Modern color parser rejects NaN/Inf channels, trailing slash / extra
    // alpha tokens, and out-of-range / NaN color-mix percentages.
    assert_eq!(parse_color("rgb(NaN 0 0)"), None);
    assert_eq!(parse_color("rgb(inf 0 0)"), None);
    assert_eq!(parse_color("rgb(255 0 0 /)"), None);
    assert_eq!(parse_color("rgb(255 0 0 / 0.5 extra)"), None);
    assert_eq!(parse_color("color(srgb 1 0 0 /)"), None);
    assert_eq!(parse_color("color-mix(in srgb, red NaN%, blue)"), None);
    assert_eq!(parse_color("color-mix(in srgb, red 150%, blue 50%)"), None);

    // 3. sample_css_animation with 0s infinite forwards or NaN timestamp must never emit NaN.
    let (rules, kfs) = parse_stylesheet_timed(
        "@KEYFRAMES fade { FROM { opacity: 0; } TO { opacity: 1; } } \
         @MEDIA (min-width: 100px) { .m { color: red; } } \
         @SUPPORTS (display: grid) AND (color: red) { .s { color: blue; } }",
        (1280.0, 720.0),
        CssMediaType::Screen,
    );
    assert!(
        kfs.contains_key("fade"),
        "uppercase @KEYFRAMES/FROM/TO parsed"
    );
    assert!(
        rules.iter().any(|r| r.selector == ".m"),
        "uppercase @MEDIA parsed"
    );
    assert!(
        rules.iter().any(|r| r.selector == ".s"),
        "uppercase @SUPPORTS AND parsed"
    );
    let mut style = ComputedStyle::default();
    apply_declarations(
        &mut style,
        "opacity: 0.25; animation: fade 0s infinite forwards;",
    );
    sample_css_animation(&mut style, &kfs, Some(1.0));
    assert_eq!(style.opacity, Some(1.0));
    sample_css_animation(&mut style, &kfs, Some(f64::NAN));
    assert!(style.opacity.unwrap().is_finite());
}

#[test]
fn round58_css_extreme_values_and_deep_custom_chain_bounds() {
    // 1. Deep acyclic custom-property chain (2,000 levels) must never stack-overflow.
    let mut raw_custom = std::collections::HashMap::new();
    raw_custom.insert("--v0".to_string(), "10px".to_string());
    for i in 1..=2_000 {
        raw_custom.insert(format!("--v{i}"), format!("var(--v{})", i - 1));
    }
    let mut cs = ComputedStyle::default();
    crate::vars::resolve_custom_properties(&mut cs, &raw_custom, &FontCtx::default(), None);
    assert_eq!(cs.custom.get("--v0").map(String::as_str), Some("10px"));
    assert_eq!(cs.custom.get("--v50").map(String::as_str), Some("10px"));
    // Beyond MAX_CUSTOM_CHAIN_DEPTH (128), resolution gracefully yields IACVT (absent) without overflow.
    assert!(cs.custom.get("--v2000").is_none());

    // 2. box-shadow & text-shadow reject >128 layers, accept normal counts.
    let fonts = FontCtx::default();
    let too_many_shadows = vec!["1px 1px 2px red"; 129].join(", ");
    assert!(crate::shadow_parse::parse_box_shadow(&too_many_shadows, None, &fonts).is_none());
    assert!(crate::shadow_parse::parse_text_shadow(&too_many_shadows, None, &fonts).is_none());
    let ok_shadows = ["1px 1px 2px red"; 8].join(", ");
    assert_eq!(
        crate::shadow_parse::parse_box_shadow(&ok_shadows, None, &fonts)
            .unwrap()
            .len(),
        8
    );

    // 3. linear-gradient rejects non-finite angle and >256 stops.
    assert!(parse_linear_gradient("linear-gradient(NaNdeg, red, blue)").is_none());
    assert!(parse_linear_gradient("linear-gradient(infdeg, red, blue)").is_none());
    let many_stops = format!("linear-gradient({})", vec!["red"; 260].join(", "));
    assert!(parse_linear_gradient(&many_stops).is_none());
    assert!(parse_linear_gradient("linear-gradient(45deg, red 0%, blue 100%)").is_some());

    // 4. transform rejects composed matrix overflow and >256 functions, handles long whitespace fast.
    assert!(parse_transform(&"scale(1e30) ".repeat(6)).is_none());
    let many_xf = "translateX(1px) ".repeat(260);
    assert!(parse_transform(&many_xf).is_none());
    let ws_args = format!("translate(10px{}20px)", " ".repeat(5_000));
    assert!(parse_transform(&ws_args).is_some());

    // 5. grid-template-areas rejects oversized row/col/cell counts.
    let mut gs = ComputedStyle::default();
    let wide_row = format!("\"{}\"", vec!["a"; 1_005].join(" "));
    assert!(!apply_declarations(
        &mut gs,
        &format!("grid-template-areas: {wide_row}")
    ));
    let many_rows = vec!["\"a\""; 1_005].join(" ");
    assert!(!apply_declarations(
        &mut gs,
        &format!("grid-template-areas: {many_rows}")
    ));

    // 6. stroke-dasharray rejects >1024 entries.
    let mut svgs = ComputedStyle::default();
    let long_dash = vec!["1"; 1_025].join(" ");
    assert!(!apply_declarations(
        &mut svgs,
        &format!("stroke-dasharray: {long_dash}")
    ));

    // 7. scale_computed_px clamps extreme zoom factors and preserves MAX_FONT_SIZE_PX.
    let mut zs = ComputedStyle::default();
    apply_declarations(&mut zs, "font-size: 5000px; width: 1e35px; margin: 1e35px;");
    scale_computed_px(&mut zs, 1e10);
    assert!(zs.font_size.unwrap().is_finite());
    assert!(zs.font_size.unwrap() <= 10_000.0);
    if let Some(Length::Px(w)) = zs.width {
        assert!(w.is_finite());
    }
    scale_computed_px(&mut zs, f32::INFINITY);
    assert!(zs.font_size.unwrap().is_finite());
}

#[test]
fn extreme_css_values_and_list_caps_stay_bounded() {
    let fonts = FontCtx {
        own: 10_000.0,
        root: 10_000.0,
        viewport_w: 1280.0,
        viewport_h: 720.0,
    };

    // 1. Grid repeat(999999, 1px) is rejected cleanly; repeat(1000, 1px) works.
    let mut gs = ComputedStyle::default();
    assert!(!apply_one(
        &mut gs,
        "grid-template-columns",
        "repeat(999999, 1px)",
        &fonts
    ));
    assert!(gs.grid_template_columns.is_none());
    assert!(apply_one(
        &mut gs,
        "grid-template-columns",
        "repeat(1000, 1px)",
        &fonts
    ));
    assert_eq!(gs.grid_template_columns.as_ref().unwrap().len(), 1000);

    // 2. Grid line indices clamp safely to [-10_000, 10_000].
    let mut ga = ComputedStyle::default();
    assert!(apply_one(
        &mut ga,
        "grid-area",
        "999999999 / -999999999 / span 999999999 / span 500000",
        &fonts
    ));
    assert_eq!(ga.grid_row_start.as_deref(), Some("10000"));
    assert_eq!(ga.grid_column_start.as_deref(), Some("-10000"));
    assert_eq!(ga.grid_row_end.as_deref(), Some("span 10000"));
    assert_eq!(ga.grid_column_end.as_deref(), Some("span 10000"));

    // 3. Multi-entry image/gradient/filter lists reject > cap cleanly without OOM.
    let mut img = ComputedStyle::default();
    let many_bg_layers = vec!["linear-gradient(red, blue)"; 200].join(", ");
    assert!(!apply_one(
        &mut img,
        "background-image",
        &many_bg_layers,
        &fonts
    ));
    let many_radial_stops = format!("radial-gradient({})", vec!["red"; 1000].join(", "));
    assert!(!apply_one(
        &mut img,
        "background-image",
        &many_radial_stops,
        &fonts
    ));
    let many_conic_stops = format!("conic-gradient({})", vec!["blue"; 1000].join(", "));
    assert!(!apply_one(
        &mut img,
        "mask-image",
        &many_conic_stops,
        &fonts
    ));
    let many_filters = "blur(1px) ".repeat(500);
    assert!(!apply_one(&mut img, "filter", &many_filters, &fonts));
    // Valid multi-layer background and url() with embedded commas still pass.
    assert!(apply_one(
        &mut img,
        "background-image",
        "url(data:image/png;base64,a,b,c,d), linear-gradient(red, blue)",
        &fonts
    ));

    // 4. Unclosed nested color-fn strings in computed_image_text stay linear-time (no O(N^2)).
    let unclosed = "rgb(".repeat(4000);
    let rewritten = crate::computed_image_text(&unclosed);
    assert_eq!(rewritten, unclosed);

    // 5. Extreme numeric values clamp cleanly to LayoutUnit bounds (no Inf / NaN).
    let mut ex = ComputedStyle::default();
    assert!(apply_one(&mut ex, "font-size", "1e30px", &fonts));
    assert!(ex.font_size.unwrap().is_finite() && ex.font_size.unwrap() <= 10_000.0);
    assert!(apply_one(
        &mut ex,
        "line-height",
        "99999999999999999999999999999999999999",
        &fonts
    ));
    match ex.line_height {
        Some(LineHeightSpec::Number(n)) => assert!(n.is_finite() && n <= 33_554_432.0),
        other => panic!("unexpected line-height: {other:?}"),
    }
    assert!(apply_one(&mut ex, "width", "33554432em", &fonts));
    match ex.width {
        Some(Length::Px(px)) => assert!(px.is_finite() && px <= 33_554_432.0),
        other => panic!("unexpected width: {other:?}"),
    }
    assert!(apply_one(&mut ex, "width", "calc(1e30 * 1px)", &fonts));
    match ex.width {
        Some(Length::Px(px)) => assert!(px.is_finite() && px <= 33_554_432.0),
        other => panic!("unexpected calc width: {other:?}"),
    }
    assert!(apply_one(&mut ex, "stroke-width", "1e30", &fonts));
    assert!(ex.svg_stroke_width.unwrap() <= 33_554_432.0);
    assert!(apply_one(&mut ex, "border-radius", "1e30px", &fonts));
    assert!(apply_one(&mut ex, "word-spacing", "1e30em", &fonts));
    assert!(ex.word_spacing.unwrap().is_finite() && ex.word_spacing.unwrap() <= 33_554_432.0);

    // 6. calc() argument count cap rejects thousands of min() args cleanly.
    let many_min = format!("min({})", vec!["1px"; 2000].join(", "));
    assert!(crate::calc::eval_math_call(&many_min, &fonts).is_none());
}

#[test]
fn parsed_rule_flags_avoid_var_false_positives_and_match_raw_apply() {
    // 1. Rules referencing var(--token) MUST NOT set has_custom_prop_decl().
    let consumer = ParsedRule::new(
        ".btn".into(),
        "color: var(--fg, rgb(1, 2, 3)); background-color: var(--bg)".into(),
        0,
    );
    assert!(
        !consumer.has_custom_prop_decl(),
        "var(--token) consumer must not trigger custom-property declaration pass"
    );
    assert!(consumer.has_var_ref());
    assert!(!consumer.has_important());

    // 2. Rules declaring a --* property DO set has_custom_prop_decl().
    let declarer = ParsedRule::new(
        ":root".into(),
        "--Empty: ; --bare:; --spaced:  10px  20px  ! IMPORTANT; --braces: { a: 1 }; color: red !important".into(),
        0,
    );
    assert!(declarer.has_custom_prop_decl());
    assert!(declarer.has_important());
    assert!(!declarer.has_var_ref());
    let decls = declarer.parsed_decls();
    assert_eq!(decls.len(), 5);
    assert_eq!(decls[0].name, "--Empty");
    assert_eq!(decls[0].value, " ");
    assert!(decls[0].is_custom && !decls[0].important);
    assert_eq!(decls[1].name, "--bare");
    assert_eq!(decls[1].value, " ");
    assert!(decls[1].is_custom && !decls[1].important);
    assert_eq!(decls[2].name, "--spaced");
    assert_eq!(decls[2].value, "10px  20px");
    assert!(decls[2].is_custom && decls[2].important);
    assert_eq!(decls[3].name, "--braces");
    assert_eq!(decls[3].value, "{ a: 1 }");
    assert!(decls[3].is_custom && !decls[3].important);
    assert_eq!(decls[4].name, "color");
    assert_eq!(decls[4].value, "red");
    assert!(!decls[4].is_custom && decls[4].important);

    // 3. Edge cases: escaped semicolons, quoted strings/URLs with `;`/`:`,
    // nested var() with fallback commas/colons, `! important` whitespace,
    // quoted braces kept, unquoted nested braces dropped.
    let tricky = concat!(
        r#"content: "a;b:c { d }"; "#,
        r#"background-image: url("https://example.test/x;y:z.png"); "#,
        r#"font-family: foo\;bar, sans-serif; "#,
        r#"color: var(--missing, var(--also-missing, rgb(12, 34, 56))) ! important; "#,
        r#"padding-left: 14px !IMPORTANT; "#,
        r#"&:hover { color: green; }; "#,
        r#"margin-top: 8px"#,
    );
    let rule = ParsedRule::new("div".into(), tricky.into(), 0);
    assert!(!rule.has_custom_prop_decl());
    assert!(rule.has_var_ref());
    assert!(rule.has_important());
    assert_eq!(rule.parsed_decls().len(), 6);
    assert_eq!(rule.parsed_decls()[0].name, "content");
    assert_eq!(rule.parsed_decls()[0].value, r#""a;b:c { d }""#);
    assert_eq!(rule.parsed_decls()[2].name, "font-family");
    assert_eq!(rule.parsed_decls()[2].value, r#"foo\;bar, sans-serif"#);
    assert_eq!(rule.parsed_decls()[3].name, "color");
    assert_eq!(
        rule.parsed_decls()[3].value,
        "var(--missing, var(--also-missing, rgb(12, 34, 56)))"
    );
    assert!(rule.parsed_decls()[3].important);

    // 4. Compare pre-parsed cascade output against raw apply_declarations.
    let tree = diting_dom::parse_html("<div>hi</div>");
    let div = tree.query_selector("div").unwrap().unwrap();
    let cascaded = cascade_element(
        "div",
        &tree,
        div,
        &[(&rule, 1)],
        None,
        None,
        DEFAULT_ROOT_FONT_SIZE,
        DEFAULT_VIEWPORT,
    );
    let mut raw = ComputedStyle::default();
    apply_declarations(&mut raw, tricky);
    assert_eq!(cascaded.color, raw.color);
    assert_eq!(cascaded.color, Some(Color(12, 34, 56, 255)));
    assert_eq!(cascaded.padding.left, raw.padding.left);
    assert_eq!(cascaded.padding.left, Some(Length::Px(14.0)));
    assert_eq!(cascaded.margin.top, raw.margin.top);
    assert_eq!(cascaded.margin.top, Some(Length::Px(8.0)));
    assert_eq!(cascaded.font_family, raw.font_family);
    assert_eq!(cascaded.background_image, raw.background_image);

    // 5. with_declarations re-parses declarations cleanly (container-unit bake).
    let baked = consumer.with_declarations("--baked: 42px; width: 42px".into());
    assert!(baked.has_custom_prop_decl());
    assert!(!baked.has_var_ref());
    assert_eq!(baked.parsed_decls().len(), 2);
}

#[test]
fn b4_at_property_calc_relative_color_cycles_borders_and_gradients() {
    // 1. `@property` 2025 defaults + block-preserving `initial-value: foo(){}` + dimensional calc.
    let css = r#"
        @property --blk { syntax: "*"; inherits: false; initial-value: foo(){}; }
        @property --dim { syntax: "<length>"; inherits: false; initial-value: calc(5px * 3px / 6px); }
        @property --col { syntax: "<color>"; inherits: false; initial-value: rgb(0, 0, 0); }
        #t {
            --col: color(from lime srgb g g g);
            --a: var(--b, fa);
            --b: var(--c, fb);
            --c: var(--d, fc) var(--a, fc2);
            --d: var(--b, fd);
            --x: var(--a, fx);
            border: 2px solid rgb(1, 2, 3);
            border-left: 4px dashed rgb(10, 20, 30);
            background-clip: content-box;
            background-image: linear-gradient(to bottom, red, blue);
        }
    "#;
    let rules = parse_stylesheet(css);
    let tree = diting_dom::parse_html(r#"<div id="t">x</div>"#);
    let node = tree.get_element_by_id("t").unwrap();
    let matched: Vec<(&ParsedRule, u32)> = rules
        .iter()
        .filter_map(|r| {
            tree.compile_rule_selector(&r.selector)
                .map(|c| (r, c.specificity()))
        })
        .collect();
    let cs = cascade_element(
        "div",
        &tree,
        node,
        &matched,
        None,
        None,
        DEFAULT_ROOT_FONT_SIZE,
        DEFAULT_VIEWPORT,
    );
    let fonts = FontCtx::default();
    assert_eq!(
        crate::props::initial_with_fonts("--blk", &fonts).as_deref(),
        Some("foo(){}")
    );
    assert_eq!(
        crate::props::initial_with_fonts("--dim", &fonts).as_deref(),
        Some("2.5px")
    );
    assert_eq!(
        cs.custom.get("--col").map(String::as_str),
        Some("color(srgb 1 1 1)")
    );
    // Overlapping cycles (--a/--b/--c/--d) are all guaranteed-invalid; feeder --x uses fallback.
    assert_eq!(cs.custom.get("--a"), None);
    assert_eq!(cs.custom.get("--b"), None);
    assert_eq!(cs.custom.get("--c"), None);
    assert_eq!(cs.custom.get("--d"), None);
    assert_eq!(cs.custom.get("--x").map(String::as_str), Some("fx"));
    // Per-side border storage keeps top/right/bottom untouched when border-left overrides.
    assert_eq!(cs.border_style_side(0), Some(BorderStyle::Solid));
    assert_eq!(cs.border_style_side(3), Some(BorderStyle::Dashed));
    assert_eq!(cs.border_color_side(0).0, Some(Color(1, 2, 3, 255)));
    assert_eq!(cs.border_color_side(3).0, Some(Color(10, 20, 30, 255)));
    assert_eq!(cs.border_width.left, Some(Length::Px(4.0)));
    assert_eq!(cs.border_width.top, Some(Length::Px(2.0)));
    // 4-variant background-clip + gradient default elision (`to bottom` elided).
    assert_eq!(cs.background_clip, Some(BackgroundClip::ContentBox));
    assert_eq!(
        crate::computed_image_text("linear-gradient(to bottom, red, blue)"),
        "linear-gradient(rgb(255, 0, 0), rgb(0, 0, 255))"
    );
    assert_eq!(
        crate::computed_image_text("radial-gradient(ellipse farthest-corner, red, blue)"),
        "radial-gradient(rgb(255, 0, 0), rgb(0, 0, 255))"
    );
}
