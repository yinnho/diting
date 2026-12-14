//! Typed diagram specs — the zero-coordinate JSON contract.
//!
//! The agent never writes coordinates. A sequence diagram is participants
//! plus an ordered message list; the adapter derives every x/y from fixed
//! column arithmetic and automatic row stacking (the "technology first"
//! doctrine: geometry belongs to the engine, semantics to the author).
//!
//! Vocabulary (participant kinds, message variants) is adapted from archify
//! (MIT), whose sequence renderer is the reference implementation — minus
//! its explicit `y`/`from`/`to` coordinates, which we compute instead.

use serde::{Deserialize, Serialize};

mod arch_seq;
pub use arch_seq::*;

/// The seven participant kinds archify defines. Order matters only for
/// error messages; lookups are by string.
pub const PARTICIPANT_KINDS: [&str; 7] = [
    "frontend",
    "backend",
    "database",
    "cloud",
    "security",
    "messagebus",
    "external",
];

/// Message arrow variants. `return` renders dashed and muted; `dashed` is
/// the async/trace idiom; `security` tints red; `emphasis` draws heavier.
pub const MESSAGE_VARIANTS: [&str; 5] = ["default", "emphasis", "security", "dashed", "return"];

/// A ```archify fence body: one typed diagram. `diagram_type` routes to the
/// family adapter; v1 implements `sequence`, `workflow`, `dataflow`,
/// `lifecycle`, and `architecture`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiagramSpec {
    #[serde(default)]
    pub diagram_type: Option<String>,
    pub sequence: Option<SequenceSpec>,
    pub workflow: Option<WorkflowSpec>,
    pub dataflow: Option<DataflowSpec>,
    pub lifecycle: Option<LifecycleSpec>,
    pub architecture: Option<ArchitectureSpec>,
    /// Named node subsets the viewer offers as tabs (archify's guided
    /// views). Family-agnostic: `nodes` resolve against the active
    /// family's node ids — participants for sequence, nodes/states/
    /// components for the grid families.
    #[serde(default)]
    pub views: Option<Vec<View>>,
}

/// One guided view: a tab that lights the member nodes plus the routes
/// running between them (subgraph semantics), dimming the rest. `note` is
/// the story layer — one sentence of authored narrative shown as a caption
/// while the view is active (archify's guided-view note).
#[derive(Debug, Deserialize, Serialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct View {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub nodes: Vec<String>,
    #[serde(default)]
    pub note: Option<String>,
}

/// Defensive caps on authored diagram specs so malformed/hostile JSON payloads
/// cannot trigger O(N^2) validation stalls or integer overflow in layout math.
pub(super) const MAX_DIAGRAM_NODES: usize = 256;
pub(super) const MAX_DIAGRAM_EDGES: usize = 512;
pub(super) const MAX_DIAGRAM_VIEWS: usize = 64;
const MAX_Y_OFFSET: i32 = 4_000;

/// Document-order validation of a fence's views against the active
/// family's node-id space. Unknown nodes are a fence-level problem (the
/// document falls back to a code block, same contract as spec problems).
pub fn validate_views(views: &[View], known_ids: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    if views.len() > MAX_DIAGRAM_VIEWS {
        out.push(format!(
            "too many views ({} > max {MAX_DIAGRAM_VIEWS})",
            views.len()
        ));
        return out;
    }
    let known: std::collections::HashSet<&str> = known_ids.iter().copied().collect();
    let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for view in views {
        if !seen.insert(view.id.as_str()) {
            out.push(format!("duplicate view id \"{}\"", view.id));
        }
        if view.nodes.is_empty() {
            out.push(format!("view \"{}\" lists no nodes", view.id));
        } else if view.nodes.len() > MAX_DIAGRAM_NODES {
            out.push(format!(
                "view \"{}\" lists too many nodes ({} > max {MAX_DIAGRAM_NODES})",
                view.id,
                view.nodes.len()
            ));
            continue;
        }
        for node in &view.nodes {
            if !known.contains(node.as_str()) {
                out.push(format!(
                    "view \"{}\" references unknown node \"{node}\"",
                    view.id
                ));
            }
        }
    }
    out
}

/// Advisory note (issue #142, after archify #424): the id charset gate
/// blocks leading-underscore names, but letters-only prototype-chain names
/// (`constructor`, `valueOf`, …) pass validation and are exactly the names
/// a bare `{}` dictionary would shadow. This engine's viewer keeps its
/// dictionaries null-prototype so they stay data, but downstream tooling —
/// a JSON round-trip into `Map`-less JS, cross-system semantic ids — may
/// not extend the same courtesy. Say so once, listing the offenders,
/// instead of rejecting the document.
pub const JS_PROTO_NAMES: [&str; 9] = [
    "__proto__",
    "constructor",
    "prototype",
    "toString",
    "toLocaleString",
    "valueOf",
    "hasOwnProperty",
    "isPrototypeOf",
    "propertyIsEnumerable",
];

pub fn reserved_id_note(ids: &[&str]) -> Option<String> {
    let hits: Vec<&str> = ids
        .iter()
        .copied()
        .filter(|id| JS_PROTO_NAMES.contains(id))
        .collect();
    if hits.is_empty() {
        return None;
    }
    let quoted: Vec<String> = hits.iter().map(|h| format!("\"{h}\"")).collect();
    Some(if hits.len() == 1 {
        format!(
            "note: node id {} collides with a JavaScript prototype-chain name — kept as data \
             here, but avoid it for portability",
            quoted[0]
        )
    } else {
        format!(
            "note: node ids {} collide with JavaScript prototype-chain names — kept as data \
             here, but avoid them for portability",
            quoted.join(", ")
        )
    })
}

/// Edge variants shared by the dataflow/lifecycle/architecture relations
/// (archify's common variant enum — the `return` idiom is sequence/workflow
/// vocabulary and is not offered here).
pub const RELATION_VARIANTS: [&str; 4] = ["default", "emphasis", "security", "dashed"];

// ---------------------------------------------------------------------------
// workflow family
//
// The swimlane contract: lanes stack vertically, columns (0..=5) are ranks
// flowing left to right. Every coordinate is derived — the author writes
// which lane and which rank, the engine solves positions, routes orthogonal
// edges, and places labels. `yOffset` (px, may be negative) is the one
// vertical escape hatch for stacking nodes that share a lane and column.
// ---------------------------------------------------------------------------

/// Route presets an edge may request; `auto` lets the router plan.
pub const EDGE_ROUTES: [&str; 7] = [
    "auto",
    "straight",
    "drop",
    "outside-right",
    "return-left",
    "bottom-channel",
    "up-channel",
];

/// Endpoint sides an edge may author; both default to automatic.
pub const ENDPOINT_SIDES: [&str; 4] = ["left", "right", "top", "bottom"];

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowSpec {
    pub title: String,
    pub lanes: Vec<Lane>,
    pub nodes: Vec<WorkflowNode>,
    pub edges: Vec<WorkflowEdge>,
    #[serde(default)]
    pub phases: Vec<Phase>,
    #[serde(default)]
    pub groups: Vec<NodeGroup>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lane {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub variant: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct WorkflowNode {
    pub id: String,
    pub lane: String,
    pub col: u8,
    pub label: String,
    #[serde(default)]
    pub sublabel: Option<String>,
    #[serde(default)]
    pub tag: Option<String>,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub y_offset: Option<i32>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct WorkflowEdge {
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

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Phase {
    pub id: String,
    pub label: String,
    pub from_col: u8,
    pub to_col: u8,
    #[serde(default)]
    pub variant: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct NodeGroup {
    pub id: String,
    pub lane: String,
    pub label: String,
    pub from_col: u8,
    pub to_col: u8,
    #[serde(default)]
    pub variant: Option<String>,
}

/// Node height model shared by validation and layout: 52px, or 68px when the
/// node carries a tag strip.
pub fn workflow_node_height(node: &WorkflowNode) -> i32 {
    if node.tag.as_deref().is_some_and(|t| !t.trim().is_empty()) {
        68
    } else {
        52
    }
}

/// Do two nodes sharing a lane and column overlap vertically (8px clearance)?
fn vertical_intervals_overlap(a: &WorkflowNode, b: &WorkflowNode, clearance: i32) -> bool {
    let da = i64::from(a.y_offset.unwrap_or(0));
    let db = i64::from(b.y_offset.unwrap_or(0));
    let threshold = i64::from((workflow_node_height(a) + workflow_node_height(b)) / 2 + clearance);
    (da - db).abs() < threshold
}

/// Structural validation in document order. Geometry the solver owns (column
/// widths, route feasibility) is checked later, during layout.
pub fn validate_workflow(spec: &WorkflowSpec) -> Vec<String> {
    let mut problems = Vec::new();
    if spec.title.trim().is_empty() {
        problems.push("title must not be empty".to_string());
    }
    if spec.lanes.is_empty() {
        problems.push("a workflow needs at least 1 lane".to_string());
    } else if spec.lanes.len() > MAX_DIAGRAM_NODES {
        problems.push(format!(
            "too many workflow lanes ({} > max {MAX_DIAGRAM_NODES})",
            spec.lanes.len()
        ));
        return problems;
    }
    if spec.nodes.len() < 2 {
        problems.push(format!(
            "a workflow needs at least 2 nodes, got {}",
            spec.nodes.len()
        ));
    } else if spec.nodes.len() > MAX_DIAGRAM_NODES {
        problems.push(format!(
            "too many workflow nodes ({} > max {MAX_DIAGRAM_NODES})",
            spec.nodes.len()
        ));
        return problems;
    }
    if spec.edges.is_empty() {
        problems.push("a workflow needs at least 1 edge".to_string());
    } else if spec.edges.len() > MAX_DIAGRAM_EDGES {
        problems.push(format!(
            "too many workflow edges ({} > max {MAX_DIAGRAM_EDGES})",
            spec.edges.len()
        ));
        return problems;
    }
    if spec.phases.len() > MAX_DIAGRAM_NODES || spec.groups.len() > MAX_DIAGRAM_NODES {
        problems.push(format!(
            "too many workflow phases/groups (max {MAX_DIAGRAM_NODES})"
        ));
        return problems;
    }

    let mut lanes = std::collections::HashSet::new();
    for lane in &spec.lanes {
        if !valid_id(&lane.id) {
            problems.push(format!(
                "lane id \"{}\" must match [a-zA-Z][a-zA-Z0-9_-]*",
                lane.id
            ));
        }
        if !lanes.insert(lane.id.as_str()) {
            problems.push(format!("lane id \"{}\" is used twice", lane.id));
        }
        if lane.label.trim().is_empty() {
            problems.push(format!("lane \"{}\" must have a label", lane.id));
        }
        if let Some(v) = &lane.variant {
            if v != "exception" {
                problems.push(format!(
                    "lane \"{}\" has unknown variant \"{v}\" (only \"exception\")",
                    lane.id
                ));
            }
        }
    }

    let mut node_ids = std::collections::HashSet::new();
    for node in &spec.nodes {
        if !valid_id(&node.id) {
            problems.push(format!(
                "node id \"{}\" must match [a-zA-Z][a-zA-Z0-9_-]*",
                node.id
            ));
        }
        if !node_ids.insert(node.id.as_str()) {
            problems.push(format!("node id \"{}\" is used twice", node.id));
        }
        if !lanes.contains(node.lane.as_str()) {
            problems.push(format!(
                "node \"{}\" sits in unknown lane \"{}\"",
                node.id, node.lane
            ));
        }
        if node.col > 5 {
            problems.push(format!(
                "node \"{}\" has column {} — ranks are 0..=5",
                node.id, node.col
            ));
        }
        if !PARTICIPANT_KINDS.contains(&node.kind.as_str()) {
            problems.push(format!(
                "node \"{}\" has unknown type \"{}\" (one of: {})",
                node.id,
                node.kind,
                PARTICIPANT_KINDS.join(", ")
            ));
        }
        if node.label.trim().is_empty() {
            problems.push(format!("node \"{}\" must have a label", node.id));
        }
        if let Some(yo) = node.y_offset {
            if !(-MAX_Y_OFFSET..=MAX_Y_OFFSET).contains(&yo) {
                problems.push(format!(
                    "node \"{}\" yOffset {yo} out of range (-{MAX_Y_OFFSET}..={MAX_Y_OFFSET})",
                    node.id
                ));
            }
        }
    }

    // Same-lane same-column collisions only (cross-column separation is the
    // solver's job).
    for (i, a) in spec.nodes.iter().enumerate() {
        for b in &spec.nodes[i + 1..] {
            if a.lane != b.lane || a.col != b.col {
                continue;
            }
            if vertical_intervals_overlap(a, b, 8) {
                problems.push(format!(
                    "nodes \"{}\" and \"{}\" share lane \"{}\" column {} and overlap vertically — separate them with yOffset",
                    a.id, b.id, a.lane, a.col
                ));
            }
        }
    }

    for edge in &spec.edges {
        let name = edge
            .id
            .clone()
            .unwrap_or_else(|| format!("{}->{}", edge.from, edge.to));
        if !node_ids.contains(edge.from.as_str()) {
            problems.push(format!(
                "edge \"{name}\" starts at unknown node \"{}\"",
                edge.from
            ));
        }
        if !node_ids.contains(edge.to.as_str()) {
            problems.push(format!(
                "edge \"{name}\" ends at unknown node \"{}\"",
                edge.to
            ));
        }
        if let Some(route) = &edge.route {
            if !EDGE_ROUTES.contains(&route.as_str()) {
                problems.push(format!(
                    "edge \"{name}\" has unknown route \"{route}\" (one of: {})",
                    EDGE_ROUTES.join(", ")
                ));
            }
        }
        for (field, side) in [("fromSide", &edge.from_side), ("toSide", &edge.to_side)] {
            if let Some(side) = side {
                if !ENDPOINT_SIDES.contains(&side.as_str()) {
                    problems.push(format!(
                        "edge \"{name}\" has unknown {field} \"{side}\" (one of: {})",
                        ENDPOINT_SIDES.join(", ")
                    ));
                }
            }
        }
        if let Some(v) = &edge.variant {
            if !MESSAGE_VARIANTS.contains(&v.as_str()) {
                problems.push(format!(
                    "edge \"{name}\" has unknown variant \"{v}\" (one of: {})",
                    MESSAGE_VARIANTS.join(", ")
                ));
            }
        }
    }

    let mut phase_ids = std::collections::HashSet::new();
    let mut phase_spans: Vec<(u8, u8, &str)> = Vec::new();
    for phase in &spec.phases {
        if !phase_ids.insert(phase.id.as_str()) {
            problems.push(format!("phase id \"{}\" is used twice", phase.id));
        }
        if phase.label.trim().is_empty() {
            problems.push(format!("phase \"{}\" must have a label", phase.id));
        }
        if phase.from_col > 5 || phase.to_col > 5 {
            problems.push(format!(
                "phase \"{}\" columns {}..{} out of range — workflow columns are 0..=5",
                phase.id, phase.from_col, phase.to_col
            ));
        }
        if phase.from_col > phase.to_col {
            problems.push(format!(
                "phase \"{}\" spans columns {}..{} backwards — fromCol must be ≤ toCol",
                phase.id, phase.from_col, phase.to_col
            ));
        }
        phase_spans.push((phase.from_col, phase.to_col, &phase.id));
    }
    phase_spans.sort();
    for pair in phase_spans.windows(2) {
        if pair[0].1 >= pair[1].0 {
            problems.push(format!(
                "phases \"{}\" and \"{}\" overlap in columns",
                pair[0].2, pair[1].2
            ));
        }
    }

    let mut group_ids = std::collections::HashSet::new();
    for group in &spec.groups {
        if !group_ids.insert(group.id.as_str()) {
            problems.push(format!("group id \"{}\" is used twice", group.id));
        }
        if !lanes.contains(group.lane.as_str()) {
            problems.push(format!(
                "group \"{}\" sits in unknown lane \"{}\"",
                group.id, group.lane
            ));
        }
        if group.from_col > 5 || group.to_col > 5 {
            problems.push(format!(
                "group \"{}\" columns {}..{} out of range — workflow columns are 0..=5",
                group.id, group.from_col, group.to_col
            ));
        }
        if group.from_col > group.to_col {
            problems.push(format!(
                "group \"{}\" spans columns {}..{} backwards — fromCol must be ≤ toCol",
                group.id, group.from_col, group.to_col
            ));
        }
        if group.label.trim().is_empty() {
            problems.push(format!("group \"{}\" must have a label", group.id));
        }
        if let Some(v) = &group.variant {
            if v != "security" {
                problems.push(format!(
                    "group \"{}\" has unknown variant \"{v}\" (only \"security\")",
                    group.id
                ));
            }
        }
        let has_member = spec
            .nodes
            .iter()
            .any(|n| n.lane == group.lane && n.col >= group.from_col && n.col <= group.to_col);
        if !has_member {
            problems.push(format!(
                "group \"{}\" contains no nodes — narrow its column range or drop it",
                group.id
            ));
        }
    }
    problems
}

// ---------------------------------------------------------------------------
// dataflow family
//
// The stage-pipeline contract: stages (2..=5) are vertical composition
// frames laid left to right at a fixed pitch; nodes sit on the (stage,
// row) lattice (rows 0..=4); flows connect them. Every coordinate is
// derived — the author writes which stage and which row.
// ---------------------------------------------------------------------------

/// Route presets a flow may request; `auto` lets the router plan.
pub const DATAFLOW_ROUTES: [&str; 5] = [
    "auto",
    "straight",
    "vertical-channel",
    "bottom-channel",
    "top-channel",
];

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DataflowSpec {
    pub title: String,
    pub stages: Vec<DataflowStage>,
    pub nodes: Vec<DataflowNode>,
    pub flows: Vec<DataflowFlow>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DataflowStage {
    pub label: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct DataflowNode {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub label: String,
    pub stage: u8,
    pub row: u8,
    #[serde(default)]
    pub sublabel: Option<String>,
    #[serde(default)]
    pub tag: Option<String>,
    #[serde(default)]
    pub y_offset: Option<i32>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct DataflowFlow {
    #[serde(default)]
    pub id: Option<String>,
    pub from: String,
    pub to: String,
    pub label: String,
    #[serde(default)]
    pub classification: Option<String>,
    #[serde(default)]
    pub variant: Option<String>,
    #[serde(default)]
    pub route: Option<String>,
    #[serde(default)]
    pub from_side: Option<String>,
    #[serde(default)]
    pub to_side: Option<String>,
}

/// Fixed node height — authored sizes are a deliberate v1 divergence
/// (a fixed lattice plus authored sizes would need overlap resolution the
/// engine does not own).
pub fn dataflow_node_height() -> i32 {
    58
}

pub fn validate_dataflow(spec: &DataflowSpec) -> Vec<String> {
    let mut problems = Vec::new();
    if spec.title.trim().is_empty() {
        problems.push("title must not be empty".to_string());
    }
    if !(2..=5).contains(&spec.stages.len()) {
        problems.push(format!(
            "a dataflow needs 2..=5 stages, got {}",
            spec.stages.len()
        ));
    }
    if spec.nodes.len() < 2 {
        problems.push(format!(
            "a dataflow needs at least 2 nodes, got {}",
            spec.nodes.len()
        ));
    } else if spec.nodes.len() > MAX_DIAGRAM_NODES {
        problems.push(format!(
            "too many dataflow nodes ({} > max {MAX_DIAGRAM_NODES})",
            spec.nodes.len()
        ));
        return problems;
    }
    if spec.flows.is_empty() {
        problems.push("a dataflow needs at least 1 flow".to_string());
    } else if spec.flows.len() > MAX_DIAGRAM_EDGES {
        problems.push(format!(
            "too many dataflow flows ({} > max {MAX_DIAGRAM_EDGES})",
            spec.flows.len()
        ));
        return problems;
    }

    for (i, stage) in spec.stages.iter().enumerate() {
        if stage.label.trim().is_empty() {
            problems.push(format!("stage {} must have a label", i + 1));
        }
    }

    let mut node_ids = std::collections::HashSet::new();
    for node in &spec.nodes {
        if !valid_id(&node.id) {
            problems.push(format!(
                "node id \"{}\" must match [a-zA-Z][a-zA-Z0-9_-]*",
                node.id
            ));
        }
        if !node_ids.insert(node.id.as_str()) {
            problems.push(format!("node id \"{}\" is used twice", node.id));
        }
        if node.stage as usize >= spec.stages.len() {
            problems.push(format!(
                "node \"{}\" uses invalid stage {} — valid stages are 0..={}",
                node.id,
                node.stage,
                spec.stages.len().saturating_sub(1)
            ));
        }
        if node.row > 4 {
            problems.push(format!(
                "node \"{}\" uses invalid row {} — valid rows are 0..=4",
                node.id, node.row
            ));
        }
        if !PARTICIPANT_KINDS.contains(&node.kind.as_str()) {
            problems.push(format!(
                "node \"{}\" has unknown type \"{}\" (one of: {})",
                node.id,
                node.kind,
                PARTICIPANT_KINDS.join(", ")
            ));
        }
        if node.label.trim().is_empty() {
            problems.push(format!("node \"{}\" must have a label", node.id));
        }
        if let Some(yo) = node.y_offset {
            if !(-MAX_Y_OFFSET..=MAX_Y_OFFSET).contains(&yo) {
                problems.push(format!(
                    "node \"{}\" yOffset {yo} out of range (-{MAX_Y_OFFSET}..={MAX_Y_OFFSET})",
                    node.id
                ));
            }
        }
    }

    // Same-cell collisions: the lattice pitch is 114px against 58px nodes,
    // so only a shared (stage, row) cell can overlap (8px clearance).
    let h = i64::from(dataflow_node_height());
    for (i, a) in spec.nodes.iter().enumerate() {
        for b in &spec.nodes[i + 1..] {
            if a.stage != b.stage || a.row != b.row {
                continue;
            }
            let da = i64::from(a.y_offset.unwrap_or(0));
            let db = i64::from(b.y_offset.unwrap_or(0));
            if (da - db).abs() < h + 8 {
                problems.push(format!(
                    "nodes \"{}\" and \"{}\" share stage {} row {} and overlap vertically — separate them with yOffset",
                    a.id, b.id, a.stage, a.row
                ));
            }
        }
    }

    for flow in &spec.flows {
        let name = flow
            .id
            .clone()
            .unwrap_or_else(|| format!("{}->{}", flow.from, flow.to));
        if !node_ids.contains(flow.from.as_str()) {
            problems.push(format!(
                "flow \"{name}\" starts at unknown node \"{}\"",
                flow.from
            ));
        }
        if !node_ids.contains(flow.to.as_str()) {
            problems.push(format!(
                "flow \"{name}\" ends at unknown node \"{}\"",
                flow.to
            ));
        }
        if flow.label.trim().is_empty() {
            problems.push(format!("flow \"{name}\" must have a label",));
        }
        if let Some(route) = &flow.route {
            if !DATAFLOW_ROUTES.contains(&route.as_str()) {
                problems.push(format!(
                    "flow \"{name}\" has unknown route \"{route}\" (one of: {})",
                    DATAFLOW_ROUTES.join(", ")
                ));
            }
        }
        check_sides_and_variant(
            &mut problems,
            "flow",
            &name,
            &flow.from_side,
            &flow.to_side,
            flow.variant.as_deref(),
        );
    }
    problems
}

// ---------------------------------------------------------------------------
// lifecycle family
//
// The state-machine contract: three fixed horizontal bands. Lane id "main"
// is reserved for the top phase band (columns 0..=4), "terminal" for the
// bottom outcome band (0..=2); every other lane shares the middle event
// band (0..=2), separated only by yOffset. Bands are dashed reading
// guides, not containers.
// ---------------------------------------------------------------------------

/// Route presets a transition may request.
pub const LIFECYCLE_ROUTES: [&str; 7] = [
    "auto",
    "straight",
    "drop",
    "bottom-channel",
    "top-channel",
    "right-channel",
    "left-channel",
];

/// The eight state kinds.
pub const STATE_TYPES: [&str; 8] = [
    "start", "active", "waiting", "decision", "success", "failure", "neutral", "external",
];

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LifecycleSpec {
    pub title: String,
    pub lanes: Vec<LifecycleLane>,
    pub states: Vec<LifecycleState>,
    pub transitions: Vec<LifecycleTransition>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LifecycleLane {
    pub id: String,
    pub label: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct LifecycleState {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub label: String,
    pub lane: String,
    pub col: u8,
    #[serde(default)]
    pub sublabel: Option<String>,
    #[serde(default)]
    pub tag: Option<String>,
    #[serde(default)]
    pub step: Option<String>,
    #[serde(default)]
    pub y_offset: Option<i32>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct LifecycleTransition {
    #[serde(default)]
    pub id: Option<String>,
    pub from: String,
    pub to: String,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub variant: Option<String>,
    #[serde(default)]
    pub route: Option<String>,
    #[serde(default)]
    pub from_side: Option<String>,
    #[serde(default)]
    pub to_side: Option<String>,
}

/// Which of the three fixed bands a lane renders in.
pub fn lifecycle_band(lane: &str) -> LifecycleBand {
    if lane == "main" {
        LifecycleBand::Phase
    } else if lane == "terminal" {
        LifecycleBand::Outcome
    } else {
        LifecycleBand::Event
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LifecycleBand {
    Phase,
    Event,
    Outcome,
}

impl LifecycleBand {
    /// Fixed band geometry (px): center-y, state width, state height, and
    /// the band's column count.
    pub fn geometry(self) -> (i32, i32, i32, u8) {
        match self {
            LifecycleBand::Phase => (126, 118, 62, 5),
            LifecycleBand::Event => (278, 126, 58, 3),
            LifecycleBand::Outcome => (450, 118, 58, 3),
        }
    }
}

pub fn validate_lifecycle(spec: &LifecycleSpec) -> Vec<String> {
    let mut problems = Vec::new();
    if spec.title.trim().is_empty() {
        problems.push("title must not be empty".to_string());
    }
    if spec.lanes.is_empty() || spec.lanes.len() > 4 {
        problems.push(format!(
            "a lifecycle needs 1..=4 lanes, got {}",
            spec.lanes.len()
        ));
    }
    if !spec.lanes.iter().any(|l| l.id == "main") {
        problems.push(
            "lifecycle diagrams need a lane with id \"main\" (the phase rail) — \"main\" maps to the top phase band, \"terminal\" to the bottom outcome band, other lanes share the middle event band"
                .to_string(),
        );
    }
    if spec.states.len() < 2 {
        problems.push(format!(
            "a lifecycle needs at least 2 states, got {}",
            spec.states.len()
        ));
    } else if spec.states.len() > MAX_DIAGRAM_NODES {
        problems.push(format!(
            "too many lifecycle states ({} > max {MAX_DIAGRAM_NODES})",
            spec.states.len()
        ));
        return problems;
    }
    if spec.transitions.len() > MAX_DIAGRAM_EDGES {
        problems.push(format!(
            "too many lifecycle transitions ({} > max {MAX_DIAGRAM_EDGES})",
            spec.transitions.len()
        ));
        return problems;
    }

    let mut lanes = std::collections::HashSet::new();
    for lane in &spec.lanes {
        if !valid_id(&lane.id) {
            problems.push(format!(
                "lane id \"{}\" must match [a-zA-Z][a-zA-Z0-9_-]*",
                lane.id
            ));
        }
        if !lanes.insert(lane.id.as_str()) {
            problems.push(format!("lane id \"{}\" is used twice", lane.id));
        }
        if lane.label.trim().is_empty() {
            problems.push(format!("lane \"{}\" must have a label", lane.id));
        }
    }

    let mut state_ids = std::collections::HashSet::new();
    for state in &spec.states {
        if !valid_id(&state.id) {
            problems.push(format!(
                "state id \"{}\" must match [a-zA-Z][a-zA-Z0-9_-]*",
                state.id
            ));
        }
        if !state_ids.insert(state.id.as_str()) {
            problems.push(format!("state id \"{}\" is used twice", state.id));
        }
        if !lanes.contains(state.lane.as_str()) {
            problems.push(format!(
                "state \"{}\" sits in unknown lane \"{}\"",
                state.id, state.lane
            ));
            continue;
        }
        let band = lifecycle_band(&state.lane);
        let (band_y, _, state_h, cols) = band.geometry();
        if state.col >= cols {
            problems.push(format!(
                "state \"{}\" uses invalid column {} — the {} band has columns 0..={}",
                state.id,
                state.col,
                match band {
                    LifecycleBand::Phase => "phase",
                    LifecycleBand::Event => "event",
                    LifecycleBand::Outcome => "outcome",
                },
                cols - 1
            ));
        }
        // yOffset must keep the state inside the lifecycle area (64px top,
        // 122px legend reserve at the bottom of the fixed 660px canvas).
        let y = i64::from(band_y) - i64::from(state_h) / 2 + i64::from(state.y_offset.unwrap_or(0));
        if y < 64 || y + i64::from(state_h) > 538 {
            problems.push(format!(
                "state \"{}\" with yOffset {} leaves the lifecycle area — keep it between the band rails",
                state.id,
                state.y_offset.unwrap_or(0)
            ));
        }
        if !STATE_TYPES.contains(&state.kind.as_str()) {
            problems.push(format!(
                "state \"{}\" has unknown type \"{}\" (one of: {})",
                state.id,
                state.kind,
                STATE_TYPES.join(", ")
            ));
        }
        if state.label.trim().is_empty() {
            problems.push(format!("state \"{}\" must have a label", state.id));
        }
    }

    // Event lanes share one band, so the overlap check runs across lanes:
    // with fixed widths only a shared column can collide (10px clearance).
    let rect_h = |s: &LifecycleState| lifecycle_band(&s.lane).geometry().2;
    for (i, a) in spec.states.iter().enumerate() {
        for b in &spec.states[i + 1..] {
            if lifecycle_band(&a.lane) != lifecycle_band(&b.lane) || a.col != b.col {
                continue;
            }
            let da = i64::from(a.y_offset.unwrap_or(0));
            let db = i64::from(b.y_offset.unwrap_or(0));
            if (da - db).abs() < i64::from((rect_h(a) + rect_h(b)) / 2 + 10) {
                problems.push(format!(
                    "states \"{}\" and \"{}\" share band column {} and overlap — move one to another col or separate them with yOffset (lanes other than \"main\"/\"terminal\" share one band)",
                    a.id, b.id, a.col
                ));
            }
        }
    }

    for transition in &spec.transitions {
        let name = transition
            .id
            .clone()
            .unwrap_or_else(|| format!("{}->{}", transition.from, transition.to));
        if !state_ids.contains(transition.from.as_str()) {
            problems.push(format!(
                "transition \"{name}\" starts at unknown state \"{}\"",
                transition.from
            ));
        }
        if !state_ids.contains(transition.to.as_str()) {
            problems.push(format!(
                "transition \"{name}\" ends at unknown state \"{}\"",
                transition.to
            ));
        }
        if let Some(label) = &transition.label {
            if label.trim().is_empty() {
                problems.push(format!("transition \"{name}\" has an empty label",));
            }
        }
        if let Some(route) = &transition.route {
            if !LIFECYCLE_ROUTES.contains(&route.as_str()) {
                problems.push(format!(
                    "transition \"{name}\" has unknown route \"{route}\" (one of: {})",
                    LIFECYCLE_ROUTES.join(", ")
                ));
            }
        }
        check_sides_and_variant(
            &mut problems,
            "transition",
            &name,
            &transition.from_side,
            &transition.to_side,
            transition.variant.as_deref(),
        );
    }
    problems
}

/// Endpoint sides + relation variant, shared by the three relation families.
pub(super) fn check_sides_and_variant(
    problems: &mut Vec<String>,
    relation: &str,
    name: &str,
    from_side: &Option<String>,
    to_side: &Option<String>,
    variant: Option<&str>,
) {
    for (field, side) in [("fromSide", from_side), ("toSide", to_side)] {
        if let Some(side) = side {
            if !ENDPOINT_SIDES.contains(&side.as_str()) {
                problems.push(format!(
                    "{relation} \"{name}\" has unknown {field} \"{side}\" (one of: {})",
                    ENDPOINT_SIDES.join(", ")
                ));
            }
        }
    }
    if let Some(v) = variant {
        if !RELATION_VARIANTS.contains(&v) {
            problems.push(format!(
                "{relation} \"{name}\" has unknown variant \"{v}\" (one of: {})",
                RELATION_VARIANTS.join(", ")
            ));
        }
    }
}

pub(super) fn valid_id(id: &str) -> bool {
    let mut chars = id.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn two_party_spec() -> SequenceSpec {
        serde_json::from_str(
            r#"{
                "title": "T",
                "participants": [
                    {"id": "a", "type": "frontend", "label": "A"},
                    {"id": "b", "type": "backend", "label": "B"}
                ],
                "messages": [
                    {"from": "a", "to": "b", "label": "hi"}
                ]
            }"#,
        )
        .unwrap()
    }

    #[test]
    fn minimal_spec_validates_clean() {
        assert!(validate_sequence(&two_party_spec()).is_empty());
    }

    #[test]
    fn validation_reports_in_document_order() {
        let bad: SequenceSpec = serde_json::from_str(
            r#"{
                "title": "",
                "participants": [
                    {"id": "1bad", "type": "nope", "label": ""},
                    {"id": "b", "type": "backend", "label": "B"}
                ],
                "messages": [
                    {"from": "ghost", "to": "b", "label": "", "variant": "nope"},
                    {"from": "b", "to": "b", "label": "self"}
                ]
            }"#,
        )
        .unwrap();
        let problems = validate_sequence(&bad);
        assert_eq!(problems.len(), 8, "{problems:?}");
        assert!(problems[0].contains("title"));
        assert!(problems[1].contains("1bad"));
        assert!(problems[2].contains("nope"));
    }

    #[test]
    fn unknown_fields_are_rejected() {
        let bad = r#"{"title":"T","participants":[{"id":"a","type":"frontend","label":"A"},
            {"id":"b","type":"backend","label":"B"}],
            "messages":[{"from":"a","to":"b","label":"hi","y":160}]}"#;
        assert!(serde_json::from_str::<SequenceSpec>(bad).is_err());
    }

    #[test]
    fn text_units_counts_fullwidth_as_two() {
        assert_eq!(text_units("abc"), 3);
        assert_eq!(text_units("读取缓存"), 8);
        assert_eq!(text_units("GET /dashboard"), 14);
        // Variation selectors are width-zero.
        assert_eq!(text_units("a\u{FE0F}"), 1);
    }

    #[test]
    fn emoji_presentation_counts_two_and_narrow_neighbours_one() {
        // archify #91: BMP emoji-presentation symbols are East Asian Wide —
        // they render at the same square advance as a CJK glyph.
        assert_eq!(text_units("✅⭐⚡⌛⛔"), 10);
        // …and the narrow neighbours inside the same blocks stay one unit
        // (→ U+2192 arrows, ☎ U+260E telephone, ① U+2460 enclosed).
        assert_eq!(text_units("→☎①"), 3);
        // The Jamo Ext-A tail (U+A97D..A97F) closes the block to its end.
        assert_eq!(text_units("\u{A960}"), 2);
    }

    #[test]
    fn views_validate_against_node_ids() {
        let v = |id: &str, nodes: &[&str]| View {
            id: id.to_string(),
            label: id.to_string(),
            nodes: nodes.iter().map(|s| s.to_string()).collect(),
            note: None,
        };
        assert!(validate_views(&[v("core", &["a", "b"])], &["a", "b"]).is_empty());
        // Duplicate id, empty node list, unknown node — reported in order.
        let problems = validate_views(
            &[v("core", &["a"]), v("core", &[]), v("side", &["z"])],
            &["a", "b"],
        );
        assert_eq!(problems.len(), 3, "{problems:?}");
        assert!(problems[0].contains("duplicate view id \"core\""));
        assert!(problems[1].contains("lists no nodes"));
        assert!(problems[2].contains("unknown node \"z\""));
    }

    #[test]
    fn round59_extreme_y_offset_layout_and_counts_do_not_panic() {
        // Workflow with i32::MIN / i32::MAX yOffset must validate cleanly without overflow panic.
        let wf = WorkflowSpec {
            title: "Overflow".to_string(),
            lanes: vec![Lane {
                id: "main".to_string(),
                label: "Main".to_string(),
                variant: None,
            }],
            nodes: vec![
                WorkflowNode {
                    id: "a".to_string(),
                    lane: "main".to_string(),
                    col: 0,
                    label: "A".to_string(),
                    sublabel: None,
                    tag: None,
                    kind: "backend".to_string(),
                    y_offset: Some(i32::MIN),
                },
                WorkflowNode {
                    id: "b".to_string(),
                    lane: "main".to_string(),
                    col: 0,
                    label: "B".to_string(),
                    sublabel: None,
                    tag: None,
                    kind: "backend".to_string(),
                    y_offset: Some(i32::MAX),
                },
            ],
            edges: vec![WorkflowEdge {
                id: None,
                from: "a".to_string(),
                to: "b".to_string(),
                label: None,
                variant: None,
                route: None,
                from_side: None,
                to_side: None,
            }],
            phases: vec![],
            groups: vec![],
        };
        let wf_probs = validate_workflow(&wf);
        assert!(
            wf_probs.iter().any(|p| p.contains("yOffset")),
            "{wf_probs:?}"
        );

        // Lifecycle with i32::MIN yOffset must not panic on addition or overlap check.
        let lc = LifecycleSpec {
            title: "LC".to_string(),
            lanes: vec![LifecycleLane {
                id: "main".to_string(),
                label: "Main".to_string(),
            }],
            states: vec![
                LifecycleState {
                    id: "s1".to_string(),
                    kind: "start".to_string(),
                    label: "S1".to_string(),
                    lane: "main".to_string(),
                    col: 0,
                    sublabel: None,
                    tag: None,
                    step: None,
                    y_offset: Some(i32::MIN),
                },
                LifecycleState {
                    id: "s2".to_string(),
                    kind: "success".to_string(),
                    label: "S2".to_string(),
                    lane: "main".to_string(),
                    col: 0,
                    sublabel: None,
                    tag: None,
                    step: None,
                    y_offset: Some(i32::MAX),
                },
            ],
            transitions: vec![],
        };
        let lc_probs = validate_lifecycle(&lc);
        assert!(
            lc_probs.iter().any(|p| p.contains("yOffset")),
            "{lc_probs:?}"
        );

        // Architecture with extreme layout dimensions and boundary pad must be rejected.
        let arch = ArchitectureSpec {
            title: "Arch".to_string(),
            layout: Some(ArchLayout {
                cols: Some(4),
                gap_x: Some(i32::MAX),
                gap_y: Some(i32::MAX),
                cell_w: Some(i32::MAX),
                cell_h: Some(i32::MAX),
            }),
            components: vec![ArchComponent {
                id: "c1".to_string(),
                kind: "backend".to_string(),
                label: "C1".to_string(),
                row: 0,
                col: 0,
                sublabel: None,
                tag: None,
            }],
            boundaries: vec![ArchBoundary {
                kind: "region".to_string(),
                label: "VPC".to_string(),
                wraps: vec!["c1".to_string()],
                pad: Some(i32::MAX),
            }],
            connections: vec![],
        };
        let arch_probs = validate_architecture(&arch);
        assert!(arch_probs.len() >= 5, "{arch_probs:?}");

        // fitted_font must not overflow on extreme available width.
        let font = crate::docgen::svgutil::fitted_font("label", i32::MAX, 16, 10);
        assert_eq!(font, 16);
    }

    #[test]
    fn round63_workflow_rejects_out_of_range_phase_and_group_cols() {
        let wf = WorkflowSpec {
            title: "Bounds".to_string(),
            lanes: vec![Lane {
                id: "l1".to_string(),
                label: "L1".to_string(),
                variant: None,
            }],
            nodes: vec![WorkflowNode {
                id: "n1".to_string(),
                kind: "process".to_string(),
                label: "N1".to_string(),
                lane: "l1".to_string(),
                col: 0,
                sublabel: None,
                tag: None,
                y_offset: None,
            }],
            edges: vec![],
            phases: vec![Phase {
                id: "p1".to_string(),
                label: "P1".to_string(),
                from_col: 0,
                to_col: 6,
                variant: None,
            }],
            groups: vec![NodeGroup {
                id: "g1".to_string(),
                label: "G1".to_string(),
                lane: "l1".to_string(),
                from_col: 0,
                to_col: 7,
                variant: None,
            }],
        };
        let probs = validate_workflow(&wf);
        assert!(
            probs
                .iter()
                .any(|p| p.contains("phase \"p1\"") && p.contains("out of range")),
            "expected phase out-of-range problem, got {probs:?}"
        );
        assert!(
            probs
                .iter()
                .any(|p| p.contains("group \"g1\"") && p.contains("out of range")),
            "expected group out-of-range problem, got {probs:?}"
        );
    }
}
