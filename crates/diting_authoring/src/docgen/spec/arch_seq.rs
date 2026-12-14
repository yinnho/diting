//! Architecture & sequence diagram specs plus East-Asian text width estimation.
//!
//! Split out of `docgen/spec.rs` so each diagram-spec module stays comfortably
//! below the 1,500-line module cap.

use serde::Deserialize;

use super::{
    check_sides_and_variant, valid_id, MAX_DIAGRAM_EDGES, MAX_DIAGRAM_NODES, MESSAGE_VARIANTS,
    PARTICIPANT_KINDS,
};

// ---------------------------------------------------------------------------
// architecture family
//
// The deployment-view contract: a grid lattice (row/col cells, reference
// defaults 4×N with 130×64 slots) plus containment boundaries computed
// from `wraps` member lists and orthogonal connections. Authored `pos`
// and `size` are deliberately NOT part of our contract — the zero-
// coordinate rule wins over the reference's free-placement escape hatch.
// ---------------------------------------------------------------------------

/// Route presets a connection may request.
pub const ARCHITECTURE_ROUTES: [&str; 4] = ["auto", "straight", "orthogonal-h", "orthogonal-v"];

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArchitectureSpec {
    pub title: String,
    #[serde(default)]
    pub layout: Option<ArchLayout>,
    pub components: Vec<ArchComponent>,
    #[serde(default)]
    pub boundaries: Vec<ArchBoundary>,
    #[serde(default)]
    pub connections: Vec<ArchConnection>,
}

/// Grid knobs (all optional, reference defaults apply). `origin` is not
/// offered — the engine owns placement.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ArchLayout {
    #[serde(default)]
    pub cols: Option<u8>,
    #[serde(default)]
    pub gap_x: Option<i32>,
    #[serde(default)]
    pub gap_y: Option<i32>,
    #[serde(default)]
    pub cell_w: Option<i32>,
    #[serde(default)]
    pub cell_h: Option<i32>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArchComponent {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub label: String,
    pub row: u8,
    pub col: u8,
    #[serde(default)]
    pub sublabel: Option<String>,
    #[serde(default)]
    pub tag: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArchBoundary {
    pub kind: String,
    pub label: String,
    pub wraps: Vec<String>,
    #[serde(default)]
    pub pad: Option<i32>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ArchConnection {
    #[serde(default)]
    pub id: Option<String>,
    pub from: String,
    pub to: String,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub variant: Option<String>,
    #[serde(default)]
    pub route: Option<String>,
    #[serde(default)]
    pub from_side: Option<String>,
    #[serde(default)]
    pub to_side: Option<String>,
}

/// Effective column count (reference default 4).
pub fn arch_cols(layout: &Option<ArchLayout>) -> u8 {
    layout.as_ref().and_then(|l| l.cols).unwrap_or(4)
}

pub fn validate_architecture(spec: &ArchitectureSpec) -> Vec<String> {
    let mut problems = Vec::new();
    if spec.title.trim().is_empty() {
        problems.push("title must not be empty".to_string());
    }
    if spec.components.is_empty() {
        problems.push("an architecture needs at least 1 component".to_string());
    } else if spec.components.len() > MAX_DIAGRAM_NODES {
        problems.push(format!(
            "too many architecture components ({} > max {MAX_DIAGRAM_NODES})",
            spec.components.len()
        ));
        return problems;
    }
    if spec.boundaries.len() > MAX_DIAGRAM_NODES || spec.connections.len() > MAX_DIAGRAM_EDGES {
        problems.push(format!(
            "too many architecture boundaries/connections (max {MAX_DIAGRAM_NODES}/{MAX_DIAGRAM_EDGES})"
        ));
        return problems;
    }

    if let Some(layout) = &spec.layout {
        let cols = layout.cols.unwrap_or(4);
        if !(1..=12).contains(&cols) {
            problems.push(format!("layout.cols must be 1..=12, got {cols}"));
        }
        for (name, value, min, max) in [
            ("layout.gapX", layout.gap_x, 0, 2_000),
            ("layout.gapY", layout.gap_y, 0, 2_000),
            ("layout.cellW", layout.cell_w, 40, 4_000),
            ("layout.cellH", layout.cell_h, 24, 4_000),
        ] {
            if let Some(v) = value {
                if v < min || v > max {
                    problems.push(format!("{name} must be in {min}..={max}, got {v}"));
                }
            }
        }
    }

    let cols = arch_cols(&spec.layout);
    let mut component_ids = std::collections::HashSet::new();
    let mut cells: std::collections::HashMap<(u8, u8), &str> = std::collections::HashMap::new();
    for component in &spec.components {
        if !valid_id(&component.id) {
            problems.push(format!(
                "component id \"{}\" must match [a-zA-Z][a-zA-Z0-9_-]*",
                component.id
            ));
        }
        if !component_ids.insert(component.id.as_str()) {
            problems.push(format!("component id \"{}\" is used twice", component.id));
        }
        if !PARTICIPANT_KINDS.contains(&component.kind.as_str()) {
            problems.push(format!(
                "component \"{}\" has unknown type \"{}\" (one of: {})",
                component.id,
                component.kind,
                PARTICIPANT_KINDS.join(", ")
            ));
        }
        if component.label.trim().is_empty() {
            problems.push(format!("component \"{}\" must have a label", component.id));
        }
        if component.col >= cols {
            problems.push(format!(
                "component \"{}\" col {} exceeds layout.cols {cols} (valid: 0..={})",
                component.id,
                component.col,
                cols - 1
            ));
        }
        if let Some(prev) = cells.insert((component.row, component.col), component.id.as_str()) {
            problems.push(format!(
                "components \"{prev}\" and \"{}\" share grid cell row {} col {}",
                component.id, component.row, component.col
            ));
        }
    }

    for boundary in &spec.boundaries {
        if boundary.kind != "region" && boundary.kind != "security-group" {
            problems.push(format!(
                "boundary \"{}\" has unknown kind \"{}\" (\"region\" or \"security-group\")",
                boundary.label, boundary.kind
            ));
        }
        if boundary.label.trim().is_empty() {
            problems.push(format!("boundary \"{}\" must have a label", boundary.label));
        }
        if boundary.wraps.is_empty() {
            problems.push(format!(
                "boundary \"{}\" wraps nothing — name at least one component id",
                boundary.label
            ));
        }
        for id in &boundary.wraps {
            if !component_ids.contains(id.as_str()) {
                problems.push(format!(
                    "boundary \"{}\" wraps unknown component \"{}\"",
                    boundary.label, id
                ));
            }
        }
        if let Some(pad) = boundary.pad {
            if !(0..=1_000).contains(&pad) {
                problems.push(format!(
                    "boundary \"{}\" pad must be in 0..=1000, got {pad}",
                    boundary.label
                ));
            }
        }
    }

    for connection in &spec.connections {
        let name = connection
            .id
            .clone()
            .unwrap_or_else(|| format!("{}->{}", connection.from, connection.to));
        if !component_ids.contains(connection.from.as_str()) {
            problems.push(format!(
                "connection \"{name}\" starts at unknown component \"{}\"",
                connection.from
            ));
        }
        if !component_ids.contains(connection.to.as_str()) {
            problems.push(format!(
                "connection \"{name}\" ends at unknown component \"{}\"",
                connection.to
            ));
        }
        if let Some(label) = &connection.label {
            if label.trim().is_empty() {
                problems.push(format!("connection \"{name}\" has an empty label",));
            }
        }
        if let Some(route) = &connection.route {
            if !ARCHITECTURE_ROUTES.contains(&route.as_str()) {
                problems.push(format!(
                    "connection \"{name}\" has unknown route \"{route}\" (one of: {})",
                    ARCHITECTURE_ROUTES.join(", ")
                ));
            }
        }
        check_sides_and_variant(
            &mut problems,
            "connection",
            &name,
            &connection.from_side,
            &connection.to_side,
            connection.variant.as_deref(),
        );
    }
    problems
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SequenceSpec {
    pub title: String,
    pub participants: Vec<Participant>,
    pub messages: Vec<Message>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Participant {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub label: String,
    #[serde(default)]
    pub sublabel: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Message {
    pub from: String,
    pub to: String,
    pub label: String,
    #[serde(default)]
    pub variant: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
}

/// Validate a parsed spec into an ordered problem list. Empty = clean.
/// Deterministic order: structure first, then participants in order, then
/// messages in order — so the same input always yields the same receipt.
pub fn validate_sequence(spec: &SequenceSpec) -> Vec<String> {
    let mut problems = Vec::new();
    if spec.title.trim().is_empty() {
        problems.push("title must not be empty".to_string());
    }
    if spec.participants.len() < 2 {
        problems.push(format!(
            "a sequence diagram needs at least 2 participants, got {}",
            spec.participants.len()
        ));
    } else if spec.participants.len() > MAX_DIAGRAM_NODES {
        problems.push(format!(
            "too many sequence participants ({} > max {MAX_DIAGRAM_NODES})",
            spec.participants.len()
        ));
        return problems;
    }
    if spec.messages.is_empty() {
        problems.push("a sequence diagram needs at least 1 message".to_string());
    } else if spec.messages.len() > MAX_DIAGRAM_EDGES {
        problems.push(format!(
            "too many sequence messages ({} > max {MAX_DIAGRAM_EDGES})",
            spec.messages.len()
        ));
        return problems;
    }

    let mut seen = std::collections::HashSet::new();
    for p in &spec.participants {
        if !valid_id(&p.id) {
            problems.push(format!(
                "participant id \"{}\" must match [a-zA-Z][a-zA-Z0-9_-]*",
                p.id
            ));
        }
        if !seen.insert(p.id.as_str()) {
            problems.push(format!("participant id \"{}\" is used twice", p.id));
        }
        if !PARTICIPANT_KINDS.contains(&p.kind.as_str()) {
            problems.push(format!(
                "participant \"{}\" has unknown type \"{}\" (one of: {})",
                p.id,
                p.kind,
                PARTICIPANT_KINDS.join(", ")
            ));
        }
        if p.label.trim().is_empty() {
            problems.push(format!("participant \"{}\" must have a label", p.id));
        }
    }

    for m in &spec.messages {
        if !seen.contains(m.from.as_str()) {
            problems.push(format!(
                "message \"{}\" references unknown source \"{}\"",
                m.label, m.from
            ));
        }
        if !seen.contains(m.to.as_str()) {
            problems.push(format!(
                "message \"{}\" references unknown target \"{}\"",
                m.label, m.to
            ));
        }
        if m.from == m.to {
            problems.push(format!(
                "message \"{}\" is a self-call — route it through another participant or fold it into a note (self-loops are not laid out yet)",
                m.label
            ));
        }
        if m.label.trim().is_empty() {
            problems.push("message labels must not be empty".to_string());
        }
        if let Some(v) = &m.variant {
            if !MESSAGE_VARIANTS.contains(&v.as_str()) {
                problems.push(format!(
                    "message \"{}\" has unknown variant \"{}\" (one of: {})",
                    m.label,
                    v,
                    MESSAGE_VARIANTS.join(", ")
                ));
            }
        }
    }
    problems
}

/// Text width in abstract units: fullwidth/East-Asian glyphs count 2, the
/// rest 1, variation selectors count 0. Same model as archify's textUnits —
/// a monospace-ish advance estimate good enough for shrink-to-fit decisions.
pub fn text_units(text: &str) -> usize {
    let mut units = 0usize;
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i] as u32;
        if (0xfe00..=0xfe0f).contains(&c) {
            i += 1;
            continue;
        }
        units += if is_fullwidth(c) { 2 } else { 1 };
        i += 1;
    }
    units.max(1)
}

/// East-Asian wide/emoji code point ranges (archify's FULLWIDTH_RE, plus the
/// surrogate-pair extensions it reaches via codePointAt).
fn is_fullwidth(c: u32) -> bool {
    matches!(c,
        0x1100..=0x115F
        | 0x231A..=0x231B
        | 0x2329..=0x232A
        | 0x23E9..=0x23EC
        | 0x23F0 | 0x23F3
        | 0x25FD..=0x25FE
        | 0x2614..=0x2615
        | 0x2630..=0x2637
        | 0x2648..=0x2653
        | 0x267F | 0x268A..=0x268F
        | 0x2693 | 0x26A1
        | 0x26AA..=0x26AB
        | 0x26BD..=0x26BE
        | 0x26C4..=0x26C5
        | 0x26CE | 0x26D4 | 0x26EA
        | 0x26F2..=0x26F3 | 0x26F5 | 0x26FA | 0x26FD
        | 0x2705 | 0x270A..=0x270B
        | 0x2728 | 0x274C | 0x274E
        | 0x2753..=0x2755 | 0x2757
        | 0x2795..=0x2797 | 0x27B0 | 0x27BF
        | 0x2B1B..=0x2B1C | 0x2B50 | 0x2B55
        | 0x2E80..=0xA4CF
        | 0xA960..=0xA97F
        | 0xAC00..=0xD7A3
        | 0xF900..=0xFAFF
        | 0xFE10..=0xFE19
        | 0xFE30..=0xFE6F
        | 0xFF01..=0xFF60
        | 0xFFE0..=0xFFE6
        | 0x16FE0..=0x18DFF
        | 0x1AFF0..=0x1AFFF
        | 0x1B000..=0x1B2FF
        | 0x1F000..=0x1FAFF
        | 0x20000..=0x3FFFD)
}
