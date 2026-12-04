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
    rows: Vec<(usize, bool)>,
    separators: Vec<&'static str>,
    has_header: bool,
    targets: VecDeque<(usize, Id)>,
}

pub(crate) fn is_presentational<D: Dom + ?Sized>(dom: &D, node: D::NodeId) -> bool {
    let explicit_presentation = dom.attribute(node, "role").is_some_and(|role| {
        let role = role.trim_matches(is_space);
        role.eq_ignore_ascii_case("presentation") || role.eq_ignore_ascii_case("none")
    });
    if !explicit_presentation {
        return false;
    }
    // Split-DOM ARIA data grids (Syncfusion EJ2, Kendo, AG Grid) place
    // `role="grid"` on a wrapper `<div>` and `role="presentation"` on the
    // inner header/body `<table>`s while giving their `<tr>`/`<th>`/`<td>`
    // explicit ARIA table roles (`row`, `gridcell`, `columnheader`,
    // `rowheader`, `cell`). Those carry real tabular semantics and must
    // render as tables rather than flattened paragraphs.
    !has_aria_table_semantics(dom, node)
}

fn has_aria_table_semantics<D: Dom + ?Sized>(dom: &D, table: D::NodeId) -> bool {
    let is_aria_row_or_cell = |n: D::NodeId| {
        dom.attribute(n, "role").is_some_and(|role| {
            let role = role.trim_matches(is_space);
            role.eq_ignore_ascii_case("row")
                || role.eq_ignore_ascii_case("gridcell")
                || role.eq_ignore_ascii_case("columnheader")
                || role.eq_ignore_ascii_case("rowheader")
                || role.eq_ignore_ascii_case("cell")
        })
    };
    for child in dom.children(table) {
        match dom.node_kind(child) {
            NodeKind::Element("tr") => {
                if is_aria_row_or_cell(child) || dom.children(child).any(is_aria_row_or_cell) {
                    return true;
                }
            }
            NodeKind::Element("thead" | "tbody" | "tfoot") => {
                for row in dom.children(child) {
                    if dom.node_kind(row) == NodeKind::Element("tr")
                        && (is_aria_row_or_cell(row) || dom.children(row).any(is_aria_row_or_cell))
                    {
                        return true;
                    }
                }
            }
            _ => {}
        }
    }
    false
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
        let mut row_cells: Vec<(Id, bool, bool)> = Vec::new();
        for node in dom.children(node).take_while(|_| depth + 1 < max_depth) {
            match dom.node_kind(node) {
                NodeKind::Element(tag @ ("th" | "td")) => {
                    let has_colspan = dom
                        .attribute(node, "colspan")
                        .is_some_and(|span| has_cell_span("colspan", span));
                    let has_rowspan = dom
                        .attribute(node, "rowspan")
                        .is_some_and(|span| has_cell_span("rowspan", span));
                    if has_rowspan {
                        return None;
                    }
                    row_cells.push((node, tag == "th", has_colspan));
                }
                kind if ignorable(kind) => {}
                _ => return None,
            }
        }
        // Virtual-scroll / layout spacer rows (e.g. Quasar's `<td colspan="100"></td>`)
        // carry a single empty cell solely to reserve vertical height. Skip them
        // instead of aborting the entire table to raw HTML.
        if row_cells.len() == 1
            && !row_cells[0].1
            && row_cells[0].2
            && is_empty_cell(dom, row_cells[0].0)
        {
            self.defer_target(dom, row_node, cells.len());
            return Some(());
        }
        for (node, is_th, has_colspan) in row_cells {
            if has_colspan {
                return None;
            }
            all_headers &= is_th;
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
        let row_aria_hidden = dom
            .attribute(row_node, "aria-hidden")
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"));
        self.rows.push((count, row_aria_hidden));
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
        for (row, (count, row_aria_hidden)) in self.rows.into_iter().enumerate() {
            let mut rendered = Vec::with_capacity(count);
            for _ in 0..count {
                rendered.push(
                    content
                        .next()
                        .expect("every table cell was converted")
                        .into_string(),
                );
            }
            if row_aria_hidden
                && !(row == 0 && self.has_header)
                && rendered.iter().all(|c| c.trim().is_empty())
            {
                continue;
            }
            if !output.is_empty() {
                output.push('\n');
            }
            output.push('|');
            for cell in rendered {
                output.push(' ');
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

fn separator_row(output: &mut String, separators: &[&str]) {
    output.push_str("\n|");
    for separator in separators {
        output.push(' ');
        output.push_str(separator);
        output.push_str(" |");
    }
}

/// True when `tr` is a pure virtual-scroll / layout spacer row: a single empty
/// `<td>` with `colspan` (and no `rowspan > 1`) carrying no non-whitespace
/// content or child elements.
pub(crate) fn is_empty_spacer_row<D: Dom + ?Sized>(dom: &D, row: D::NodeId) -> bool {
    let mut cell = None;
    for child in dom.children(row) {
        match dom.node_kind(child) {
            NodeKind::Element("td") => {
                if cell.is_some() {
                    return false;
                }
                cell = Some(child);
            }
            kind if ignorable(kind) => {}
            _ => return false,
        }
    }
    let Some(td) = cell else {
        return false;
    };
    let has_colspan = dom
        .attribute(td, "colspan")
        .is_some_and(|span| has_cell_span("colspan", span));
    let has_rowspan = dom
        .attribute(td, "rowspan")
        .is_some_and(|span| has_cell_span("rowspan", span));
    has_colspan && !has_rowspan && is_empty_cell(dom, td)
}

fn is_empty_cell<D: Dom + ?Sized>(dom: &D, cell: D::NodeId) -> bool {
    dom.children(cell).all(|child| match dom.node_kind(child) {
        NodeKind::Text(text) => text.trim_matches(is_space).is_empty(),
        NodeKind::Other => true,
        _ => false,
    })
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

/// Merge adjacent split-DOM header + body GFM pipe tables (e.g. Syncfusion
/// EJ2, Ant Design, Element Plus, Kendo split-scroll grids) where a
/// header-only table (`| H1 | H2 |\n| --- | --- |`) is immediately followed by
/// a headerless body table (`|  |  |\n| --- | --- |\n| ... |`) of the exact
/// same column count.
pub(crate) fn merge_split_header_tables(md: String) -> String {
    if !md.contains("\n|  |") {
        return md;
    }
    let lines: Vec<&str> = md.split('\n').collect();
    let mut out: Vec<&str> = Vec::with_capacity(lines.len());
    let mut i = 0;
    while i < lines.len() {
        out.push(lines[i]);
        if i + 1 < lines.len() {
            if let Some(cols) = separator_cols(lines[i + 1]) {
                if pipe_row_cols(lines[i]) == Some(cols) && !is_empty_header_row(lines[i], cols) {
                    out.push(lines[i + 1]);
                    let mut j = i + 2;
                    while j < lines.len() && lines[j].trim().is_empty() {
                        j += 1;
                    }
                    if j + 2 < lines.len()
                        && is_empty_header_row(lines[j], cols)
                        && separator_cols(lines[j + 1]) == Some(cols)
                        && lines[j + 2].starts_with('|')
                    {
                        i = j + 2;
                        continue;
                    }
                    i += 2;
                    continue;
                }
            }
        }
        i += 1;
    }
    out.join("\n")
}

fn pipe_row_cols(line: &str) -> Option<usize> {
    let inner = line.strip_prefix('|')?.strip_suffix('|')?;
    let mut cols = 1usize;
    let mut escaped = false;
    for ch in inner.chars() {
        if escaped {
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '|' {
            cols += 1;
        }
    }
    Some(cols)
}

fn separator_cols(line: &str) -> Option<usize> {
    let inner = line.strip_prefix('|')?.strip_suffix('|')?;
    let mut cols = 0usize;
    for cell in inner.split('|') {
        let t = cell.trim();
        if t.len() < 3 || !t.bytes().all(|b| b == b'-' || b == b':') {
            return None;
        }
        cols += 1;
    }
    (cols > 0).then_some(cols)
}

fn is_empty_header_row(line: &str, expected_cols: usize) -> bool {
    let Some(inner) = line.strip_prefix('|').and_then(|s| s.strip_suffix('|')) else {
        return false;
    };
    let mut cols = 0usize;
    for cell in inner.split('|') {
        if !cell.trim().is_empty() {
            return false;
        }
        cols += 1;
    }
    cols == expected_cols
}
