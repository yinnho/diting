use crate::{output::Output, writer::is_space, Dom, NodeKind};
use std::collections::VecDeque;

pub(crate) struct Cell<Id> {
    pub(crate) node: Id,
    pub(crate) depth: usize,
    pub(crate) row: Option<Id>,
}

pub(crate) struct Table<Id> {
    captions: Vec<Cell<Id>>,
    cells: std::vec::IntoIter<Cell<Id>>,
    content: Vec<Output>,
    in_cell: bool,
    rows: Vec<usize>,
    separators: Vec<&'static str>,
    has_header: bool,
    targets: VecDeque<(usize, Id)>,
}

pub(crate) fn is_presentational<D: Dom + ?Sized>(dom: &D, node: D::NodeId) -> bool {
    dom.attribute(node, "role").is_some_and(|role| {
        let role = role.trim_matches(is_space);
        role.eq_ignore_ascii_case("presentation") || role.eq_ignore_ascii_case("none")
    })
}

pub(crate) fn is_aria_table<D: Dom + ?Sized>(dom: &D, node: D::NodeId) -> bool {
    dom.attribute(node, "role").is_some_and(|role| {
        let role = role.trim_matches(is_space);
        role.eq_ignore_ascii_case("table")
            || role.eq_ignore_ascii_case("grid")
            || role.eq_ignore_ascii_case("treegrid")
    })
}

fn is_aria_row<D: Dom + ?Sized>(dom: &D, node: D::NodeId) -> bool {
    dom.attribute(node, "role")
        .is_some_and(|role| role.trim_matches(is_space).eq_ignore_ascii_case("row"))
}

fn aria_cell_kind<D: Dom + ?Sized>(dom: &D, node: D::NodeId) -> Option<bool> {
    let role = dom.attribute(node, "role")?.trim_matches(is_space);
    if role.eq_ignore_ascii_case("columnheader") {
        Some(true)
    } else if role.eq_ignore_ascii_case("cell") || role.eq_ignore_ascii_case("gridcell") {
        Some(false)
    } else {
        None
    }
}

impl<Id: Copy> Table<Id> {
    pub(crate) fn from_dom<D: Dom<NodeId = Id> + ?Sized>(
        dom: &D,
        node: Id,
        depth: usize,
        max_depth: usize,
    ) -> Option<Self> {
        if is_presentational(dom, node) {
            return None;
        }
        if is_aria_table(dom, node) {
            return Self::from_aria_dom(dom, node, depth, max_depth);
        }
        let mut table = Self {
            captions: Vec::new(),
            cells: Vec::new().into_iter(),
            content: Vec::new(),
            in_cell: false,
            rows: Vec::new(),
            separators: Vec::new(),
            has_header: false,
            targets: VecDeque::new(),
        };
        let mut cells = Vec::new();
        for node in dom.children(node).take_while(|_| depth + 1 < max_depth) {
            match dom.node_kind(node) {
                NodeKind::Element("caption") if table.rows.is_empty() => {
                    table.captions.push(Cell {
                        node,
                        depth: depth + 1,
                        row: None,
                    });
                }
                NodeKind::Element("tr") => {
                    table.add_row(dom, node, depth + 1, max_depth, "table", &mut cells)?;
                }
                NodeKind::Element(tag @ ("thead" | "tbody" | "tfoot")) => {
                    table.defer_target(dom, node, cells.len());
                    for node in dom.children(node).take_while(|_| depth + 2 < max_depth) {
                        match dom.node_kind(node) {
                            NodeKind::Element("tr") => {
                                table.add_row(dom, node, depth + 2, max_depth, tag, &mut cells)?
                            }
                            kind if ignorable(kind) => {}
                            _ => return None,
                        }
                    }
                }
                NodeKind::Element(tag @ ("colgroup" | "col")) => {
                    table.defer_target(dom, node, cells.len());
                    if tag == "colgroup" {
                        for node in dom.children(node).take_while(|_| depth + 2 < max_depth) {
                            table.defer_target(dom, node, cells.len());
                        }
                    }
                }
                kind if ignorable(kind) => {}
                _ => return None,
            }
        }
        if table.rows.is_empty() {
            return None;
        }
        table.cells = cells.into_iter();
        Some(table)
    }

    fn from_aria_dom<D: Dom<NodeId = Id> + ?Sized>(
        dom: &D,
        root: Id,
        depth: usize,
        max_depth: usize,
    ) -> Option<Self> {
        let mut table = Self {
            captions: Vec::new(),
            cells: Vec::new().into_iter(),
            content: Vec::new(),
            in_cell: false,
            rows: Vec::new(),
            separators: Vec::new(),
            has_header: false,
            targets: VecDeque::new(),
        };
        let mut row_nodes = Vec::new();
        collect_aria_rows(dom, root, depth + 1, max_depth, &mut row_nodes);
        if row_nodes.is_empty() {
            return None;
        }
        let mut cells = Vec::new();
        for (rnode, rdepth) in row_nodes {
            let start = cells.len();
            let mut cell_nodes = Vec::new();
            collect_aria_cells(dom, rnode, rdepth + 1, max_depth, &mut cell_nodes);
            let mut all_headers = !cell_nodes.is_empty();
            for (cnode, cdepth, is_header) in cell_nodes {
                all_headers &= is_header;
                cells.push(Cell {
                    node: cnode,
                    depth: cdepth,
                    row: (cells.len() == start).then_some(rnode),
                });
                if !table.has_header && cells.len() - start > table.separators.len() {
                    table.separators.push("---");
                }
            }
            let count = cells.len() - start;
            if count > 0 {
                if table.rows.is_empty() {
                    table.has_header = all_headers;
                }
                table.rows.push(count);
            }
        }
        if table.rows.is_empty() {
            return None;
        }
        table.cells = cells.into_iter();
        Some(table)
    }

    fn add_row<D: Dom<NodeId = Id> + ?Sized>(
        &mut self,
        dom: &D,
        node: Id,
        depth: usize,
        max_depth: usize,
        section: &str,
        cells: &mut Vec<Cell<Id>>,
    ) -> Option<()> {
        let row_node = node;
        let start = cells.len();
        let mut all_headers = true;
        for node in dom.children(node).take_while(|_| depth + 1 < max_depth) {
            match dom.node_kind(node) {
                NodeKind::Element(tag @ ("th" | "td")) => {
                    if ["colspan", "rowspan"].iter().any(|name| {
                        dom.attribute(node, name)
                            .is_some_and(|span| has_cell_span(name, span))
                    }) {
                        return None;
                    }
                    all_headers &= tag == "th";
                    cells.push(Cell {
                        node,
                        depth: depth + 1,
                        row: (cells.len() == start).then_some(row_node),
                    });
                    if !self.has_header && cells.len() - start > self.separators.len() {
                        let align = dom.attribute(node, "align").unwrap_or_default().trim();
                        self.separators.push(if align.eq_ignore_ascii_case("left") {
                            ":---"
                        } else if align.eq_ignore_ascii_case("right") {
                            "---:"
                        } else if align.eq_ignore_ascii_case("center") {
                            ":---:"
                        } else {
                            "---"
                        });
                    }
                }
                kind if ignorable(kind) => {}
                _ => return None,
            }
        }
        let count = cells.len() - start;
        if count == 0 {
            self.defer_target(dom, row_node, cells.len());
            return Some(());
        }
        if self.rows.is_empty() {
            self.has_header = section == "thead" || (section != "tfoot" && all_headers);
        } else if section == "thead" || (self.has_header && count > self.separators.len()) {
            return None;
        }
        self.rows.push(count);
        Some(())
    }

    pub(crate) fn take_captions(&mut self) -> Vec<Cell<Id>> {
        std::mem::take(&mut self.captions)
    }

    fn defer_target<D: Dom<NodeId = Id> + ?Sized>(&mut self, dom: &D, node: Id, cell: usize) {
        if dom.attribute(node, "id").is_some() {
            self.targets.push_back((cell, node));
        }
    }

    pub(crate) fn next_target(&mut self) -> Option<Id> {
        if self
            .targets
            .front()
            .is_some_and(|(cell, _)| *cell <= self.content.len())
        {
            self.targets.pop_front().map(|(_, node)| node)
        } else {
            None
        }
    }

    pub(crate) fn next_cell(&mut self) -> Option<Cell<Id>> {
        debug_assert!(
            !self.in_cell,
            "finish the current cell before starting another"
        );
        let cell = self.cells.next()?;
        self.in_cell = true;
        Some(cell)
    }

    pub(crate) fn finish_cell(&mut self, content: Output) {
        debug_assert!(self.in_cell, "cell conversion must be active");
        self.content.push(content);
        self.in_cell = false;
    }

    pub(crate) fn finish(self) -> Output {
        if self.content.iter().all(Output::is_empty) {
            return Output::default();
        }
        let mut output = String::new();
        if !self.has_header {
            output.push('|');
            for _ in &self.separators {
                output.push_str("  |");
            }
            separator_row(&mut output, &self.separators);
        }
        let mut content = self.content.into_iter();
        for (row, count) in self.rows.into_iter().enumerate() {
            if !output.is_empty() {
                output.push('\n');
            }
            output.push('|');
            for _ in 0..count {
                output.push(' ');
                let cell = content
                    .next()
                    .expect("every table cell was converted")
                    .into_string();
                for (line, text) in cell.split('\n').enumerate() {
                    if line > 0 {
                        output.push_str("<br>");
                    }
                    for ch in text.trim_end_matches(is_space).chars() {
                        if ch == '|' {
                            output.push('\\');
                        }
                        output.push(ch);
                    }
                }
                output.push_str(" |");
            }
            if row == 0 && self.has_header {
                separator_row(&mut output, &self.separators);
            }
        }
        output.into()
    }
}

fn collect_aria_rows<D: Dom + ?Sized>(
    dom: &D,
    root: D::NodeId,
    depth: usize,
    max_depth: usize,
    out: &mut Vec<(D::NodeId, usize)>,
) {
    if depth >= max_depth {
        return;
    }
    for child in dom.children(root) {
        if matches!(dom.node_kind(child), NodeKind::Element(tag) if tag == "table" || is_aria_table(dom, child))
        {
            continue;
        }
        if is_aria_row(dom, child) {
            out.push((child, depth));
            continue;
        }
        if matches!(dom.node_kind(child), NodeKind::Element(_)) {
            collect_aria_rows(dom, child, depth + 1, max_depth, out);
        }
    }
}

fn collect_aria_cells<D: Dom + ?Sized>(
    dom: &D,
    row: D::NodeId,
    depth: usize,
    max_depth: usize,
    out: &mut Vec<(D::NodeId, usize, bool)>,
) {
    if depth >= max_depth {
        return;
    }
    for child in dom.children(row) {
        if matches!(dom.node_kind(child), NodeKind::Element(tag) if tag == "table" || is_aria_table(dom, child))
        {
            continue;
        }
        if let Some(is_header) = aria_cell_kind(dom, child) {
            out.push((child, depth, is_header));
            continue;
        }
        if matches!(dom.node_kind(child), NodeKind::Element(_)) {
            collect_aria_cells(dom, child, depth + 1, max_depth, out);
        }
    }
}

fn separator_row(output: &mut String, separators: &[&str]) {
    output.push_str("\n|");
    for separator in separators {
        output.push(' ');
        output.push_str(separator);
        output.push_str(" |");
    }
}

fn ignorable(kind: NodeKind<'_>) -> bool {
    match kind {
        NodeKind::Other | NodeKind::Element("script" | "style" | "noscript" | "template") => true,
        NodeKind::Text(text) => text.chars().all(is_space),
        _ => false,
    }
}

pub(crate) fn has_cell_span(name: &str, value: &str) -> bool {
    let value = value.trim_start_matches(|c: char| c.is_ascii_whitespace());
    let value = value.strip_prefix('+').unwrap_or(value);
    let mut digits = value.bytes().take_while(u8::is_ascii_digit).peekable();
    if digits.peek().is_none() {
        return false;
    }
    let count = digits.fold(0u32, |count, digit| {
        count
            .saturating_mul(10)
            .saturating_add(u32::from(digit - b'0'))
    });
    count > 1 || (name == "rowspan" && count == 0)
}
