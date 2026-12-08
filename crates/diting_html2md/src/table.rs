use crate::{output::Output, writer::is_space, Dom, NodeKind};
use std::collections::VecDeque;

pub(crate) struct Cell<Id> {
    pub(crate) node: Id,
    pub(crate) depth: usize,
    pub(crate) row: Option<Id>,
}

pub(crate) struct PendingTableHeader {
    pub(crate) cells: Vec<String>,
    pub(crate) separators: Vec<&'static str>,
}

impl PendingTableHeader {
    pub(crate) fn into_output(self) -> Output {
        let mut output = String::new();
        write_row_cells(&mut output, self.cells);
        separator_row(&mut output, &self.separators);
        output.into()
    }
}

const MAX_PIPE_COLSPAN: usize = 32;
const MAX_PIPE_ROWSPAN: usize = 64;

pub(crate) struct Table<Id> {
    captions: Vec<Cell<Id>>,
    cells: std::vec::IntoIter<Cell<Id>>,
    content: Vec<Output>,
    in_cell: bool,
    grid: Vec<Vec<Option<usize>>>,
    authored_rows: Vec<bool>,
    occupied: Vec<Vec<bool>>,
    separators: Vec<&'static str>,
    has_header: bool,
    // GFM omits section/column elements; retain their targets at the next cell.
    targets: VecDeque<(usize, Id)>,
}

pub(crate) fn is_presentational<D: Dom + ?Sized>(dom: &D, node: D::NodeId) -> bool {
    let has_presentational_role = dom.attribute(node, "role").is_some_and(|role| {
        let role = role.trim_matches(is_space);
        role.eq_ignore_ascii_case("presentation") || role.eq_ignore_ascii_case("none")
    });
    if !has_presentational_role {
        return false;
    }
    // WAI-ARIA 1.2 §5.2.8.1: split-grid frameworks (Syncfusion, AG Grid, Kendo,
    // etc.) place `role="presentation"` on inner header/body `<table>` wrappers
    // inside an outer `role="grid"` while putting explicit semantic table roles
    // (`rowgroup`, `row`, `columnheader`, `rowheader`, `gridcell`, `cell`) on
    // their sections/rows/cells. Those explicit roles take precedence over the
    // wrapper's presentational hint, so the table remains semantic data.
    !has_explicit_aria_table_semantics(dom, node)
}

fn has_aria_table_role<D: Dom + ?Sized>(dom: &D, node: D::NodeId) -> bool {
    dom.attribute(node, "role").is_some_and(|role| {
        role.split(is_space).any(|tok| {
            matches!(
                tok.to_ascii_lowercase().as_str(),
                "rowgroup" | "row" | "columnheader" | "rowheader" | "gridcell" | "cell"
            )
        })
    })
}

fn row_has_aria_table_semantics<D: Dom + ?Sized>(dom: &D, row: D::NodeId) -> bool {
    has_aria_table_role(dom, row)
        || dom.children(row).any(|c| {
            matches!(dom.node_kind(c), NodeKind::Element("th" | "td"))
                && has_aria_table_role(dom, c)
        })
}

fn has_explicit_aria_table_semantics<D: Dom + ?Sized>(dom: &D, table: D::NodeId) -> bool {
    for child in dom.children(table) {
        match dom.node_kind(child) {
            NodeKind::Element("thead" | "tbody" | "tfoot") => {
                if has_aria_table_role(dom, child)
                    || dom.children(child).any(|row| {
                        dom.node_kind(row) == NodeKind::Element("tr")
                            && row_has_aria_table_semantics(dom, row)
                    })
                {
                    return true;
                }
            }
            NodeKind::Element("tr") if row_has_aria_table_semantics(dom, child) => {
                return true;
            }
            _ => {}
        }
    }
    false
}

impl<Id: Copy> Table<Id> {
    /// Inspect only the table's sections, rows and cells. Cell descendants are
    /// converted by the main task stack, so nested tables never recurse or
    /// repeatedly scan their descendants to decide how to render an ancestor.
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
            grid: Vec::new(),
            authored_rows: Vec::new(),
            occupied: Vec::new(),
            separators: Vec::new(),
            has_header: false,
            targets: VecDeque::new(),
        };
        let mut cells = Vec::new();
        for node in dom.children(node).take_while(|_| depth + 1 < max_depth) {
            match dom.node_kind(node) {
                NodeKind::Element("caption") if table.authored_rows.is_empty() => {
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
        let row_count = table.authored_rows.len();
        if row_count == 0 {
            return None;
        }
        let max_cols = table
            .occupied
            .iter()
            .take(row_count)
            .map(Vec::len)
            .max()
            .unwrap_or(0);
        if max_cols == 0 {
            return None;
        }
        if table.separators.len() < max_cols {
            table.separators.resize(max_cols, "---");
        } else {
            table.separators.truncate(max_cols);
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
        let row_idx = self.authored_rows.len();
        let row_has_active_span = self
            .occupied
            .get(row_idx)
            .is_some_and(|occ| occ.iter().any(|&b| b));
        let is_extra_thead = section == "thead" && row_idx > 0;
        if !row_has_active_span
            && is_empty_colspan_or_aux_thead_row(dom, row_node, depth, max_depth, is_extra_thead)
        {
            self.defer_target(dom, row_node, cells.len());
            return Some(());
        }
        let start = cells.len();
        let mut all_headers = true;
        let mut row_cells: Vec<(Id, bool, usize, usize)> = Vec::new();
        for node in dom.children(node).take_while(|_| depth + 1 < max_depth) {
            match dom.node_kind(node) {
                NodeKind::Element(tag @ ("th" | "td")) => {
                    let colspan = parse_cell_span("colspan", dom.attribute(node, "colspan"))?;
                    let rowspan = parse_cell_span("rowspan", dom.attribute(node, "rowspan"))?;
                    row_cells.push((node, tag == "th", colspan, rowspan));
                }
                kind if ignorable(kind) => {}
                _ => return None,
            }
        }
        let mut col = 0usize;
        for (node, is_th, colspan, rowspan) in row_cells {
            while self
                .occupied
                .get(row_idx)
                .and_then(|occ| occ.get(col))
                .copied()
                .unwrap_or(false)
            {
                col += 1;
            }
            all_headers &= is_th;
            let cell_idx = cells.len();
            cells.push(Cell {
                node,
                depth: depth + 1,
                row: (cell_idx == start).then_some(row_node),
            });
            for dr in 0..rowspan {
                let r = row_idx + dr;
                if self.grid.len() <= r {
                    self.grid.resize_with(r + 1, Vec::new);
                }
                if self.occupied.len() <= r {
                    self.occupied.resize_with(r + 1, Vec::new);
                }
                if self.grid[r].len() < col + colspan {
                    self.grid[r].resize(col + colspan, None);
                }
                if self.occupied[r].len() < col + colspan {
                    self.occupied[r].resize(col + colspan, false);
                }
                for dc in 0..colspan {
                    self.occupied[r][col + dc] = true;
                }
            }
            self.grid[row_idx][col] = Some(cell_idx);
            if row_idx == 0 {
                let align = dom.attribute(node, "align").unwrap_or_default().trim();
                let sep = if align.eq_ignore_ascii_case("left") {
                    ":---"
                } else if align.eq_ignore_ascii_case("right") {
                    "---:"
                } else if align.eq_ignore_ascii_case("center") {
                    ":---:"
                } else {
                    "---"
                };
                if self.separators.len() < col {
                    self.separators.resize(col, "---");
                }
                while self.separators.len() < col + colspan {
                    self.separators.push(sep);
                }
            }
            col += colspan;
        }
        let count = cells.len() - start;
        if count == 0 && !row_has_active_span {
            self.defer_target(dom, row_node, cells.len());
            return Some(());
        }
        if count == 0 {
            self.defer_target(dom, row_node, cells.len());
        }
        if row_idx == 0 {
            // Recognize explicit headings as in Turndown's GFM plugin. When
            // absent, synthesize empty headings without consuming a data row.
            self.has_header =
                section == "thead" || (section != "tfoot" && (count > 0 && all_headers));
        }
        let row_aria_hidden = dom
            .attribute(row_node, "aria-hidden")
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"));
        self.authored_rows.push(row_aria_hidden);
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

    pub(crate) fn finish_or_defer(
        self,
        pending: &mut Option<PendingTableHeader>,
        allow_defer: bool,
    ) -> (Option<Output>, Option<Output>) {
        if self.content.iter().all(Output::is_empty) {
            return (None, None);
        }
        let has_header = self.has_header;
        let rendered_cells: Vec<String> =
            self.content.into_iter().map(Output::into_string).collect();
        let num_cols = self.separators.len();
        // Drop leading 1-wide gutter/indent columns (never spanned over by
        // `colspan`) whose cells are empty across every authored row (e.g.
        // grouped data-grid indent gutter).
        let mut start_col = 0usize;
        while start_col + 1 < num_cols {
            let all_empty_gutter = (0..self.authored_rows.len()).all(|r| {
                match self.grid.get(r).and_then(|s| s.get(start_col)) {
                    Some(Some(idx)) => rendered_cells[*idx].trim().is_empty(),
                    _ => false,
                }
            });
            if all_empty_gutter {
                start_col += 1;
            } else {
                break;
            }
        }
        let separators: Vec<&'static str> = self.separators[start_col..].to_vec();
        let mut visible_rows: Vec<Vec<String>> = Vec::with_capacity(self.authored_rows.len());
        for (row, row_aria_hidden) in self.authored_rows.into_iter().enumerate() {
            let slots = self.grid.get(row);
            let row_cells: Vec<String> = (start_col..num_cols)
                .map(|col| {
                    slots
                        .and_then(|s| s.get(col))
                        .and_then(|opt| *opt)
                        .map(|idx| rendered_cells[idx].clone())
                        .unwrap_or_default()
                })
                .collect();
            if row_aria_hidden
                && !(row == 0 && has_header)
                && row_cells.iter().all(|c| c.trim().is_empty())
            {
                continue;
            }
            visible_rows.push(row_cells);
        }
        if visible_rows.is_empty() {
            return (None, None);
        }
        // Split-header grid wrappers often keep a blank `<tbody><tr><td></td>…</tr></tbody>`
        // column-sizing row underneath `<thead>` without `aria-hidden="true"`.
        // When every non-header row is completely empty, treat the table as a
        // header-only table so it can defer and join with the sibling body table.
        if has_header
            && visible_rows.len() > 1
            && visible_rows[1..]
                .iter()
                .all(|row| row.iter().all(|c| c.trim().is_empty()))
        {
            visible_rows.truncate(1);
        }
        if allow_defer && has_header && visible_rows.len() == 1 && !separators.is_empty() {
            let flushed_prev = pending.take().map(PendingTableHeader::into_output);
            let cells = visible_rows.pop().expect("single header row present");
            *pending = Some(PendingTableHeader { cells, separators });
            return (flushed_prev, None);
        }
        if !has_header
            && pending
                .as_ref()
                .is_some_and(|hdr| hdr.separators.len() == separators.len())
        {
            let hdr = pending.take().expect("checked Some above");
            let mut output = String::new();
            write_row_cells(&mut output, hdr.cells);
            separator_row(&mut output, &hdr.separators);
            for row_cells in visible_rows {
                output.push('\n');
                write_row_cells(&mut output, row_cells);
            }
            return (None, Some(output.into()));
        }
        let flushed_prev = pending.take().map(PendingTableHeader::into_output);
        let mut output = String::new();
        if !has_header {
            output.push('|');
            for _ in &separators {
                output.push_str("  |");
            }
            separator_row(&mut output, &separators);
        }
        for (idx, row_cells) in visible_rows.into_iter().enumerate() {
            if !output.is_empty() {
                output.push('\n');
            }
            write_row_cells(&mut output, row_cells);
            if idx == 0 && has_header {
                separator_row(&mut output, &separators);
            }
        }
        (flushed_prev, Some(output.into()))
    }
}

fn write_row_cells(output: &mut String, row_cells: Vec<String>) {
    output.push('|');
    // GFM supplies missing trailing cells. Keeping short rows short
    // avoids expanding sparse input to rows * header width bytes.
    for cell in row_cells {
        output.push(' ');
        for (line, text) in cell.split('\n').enumerate() {
            if line > 0 {
                output.push_str("<br>");
            }
            for ch in text.trim_end_matches(is_space).chars() {
                if ch == '|' {
                    // GFM removes this escape before parsing inline
                    // content, including code spans and link URLs.
                    output.push('\\');
                }
                output.push(ch);
            }
        }
        output.push_str(" |");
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

/// True when `row_node` is a horizontal decorative/progress/measure `<tr>`
/// (with `colspan > 1` and no `rowspan`, or a secondary `<tr>` in `<thead>`)
/// whose cells contain zero perceptible Markdown content.
pub(crate) fn is_empty_colspan_or_aux_thead_row<D: Dom + ?Sized>(
    dom: &D,
    row_node: D::NodeId,
    depth: usize,
    limit: usize,
    is_extra_thead_row: bool,
) -> bool {
    if depth + 1 >= limit {
        return false;
    }
    let mut cell_count = 0usize;
    let mut any_colspan = false;
    let mut cells = Vec::new();
    for child in dom.children(row_node) {
        match dom.node_kind(child) {
            NodeKind::Element("th" | "td") => {
                if dom
                    .attribute(child, "rowspan")
                    .is_some_and(|span| has_cell_span("rowspan", span))
                {
                    return false;
                }
                if dom
                    .attribute(child, "colspan")
                    .is_some_and(|span| has_cell_span("colspan", span))
                {
                    any_colspan = true;
                }
                cell_count += 1;
                cells.push(child);
            }
            kind if ignorable(kind) => {}
            _ => return false,
        }
    }
    if cell_count == 0 || (!any_colspan && !is_extra_thead_row) {
        return false;
    }
    let row_aria_hidden = dom
        .attribute(row_node, "aria-hidden")
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"));
    let cell_limit = limit.saturating_sub(depth + 1);
    cells
        .into_iter()
        .all(|cell| !cell_has_perceptible_content(dom, cell, cell_limit, row_aria_hidden))
}

fn cell_has_perceptible_content<D: Dom + ?Sized>(
    dom: &D,
    cell: D::NodeId,
    remaining_limit: usize,
    inherited_aria_hidden: bool,
) -> bool {
    if remaining_limit == 0 {
        return false;
    }
    let cell_aria_hidden = inherited_aria_hidden
        || dom
            .attribute(cell, "aria-hidden")
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"));
    if !cell_aria_hidden && crate::content::fallback_text(dom, cell, remaining_limit).is_some() {
        return true;
    }
    let mut stack = vec![(dom.children(cell), 1usize, cell_aria_hidden)];
    while let Some((mut children, depth, aria_hidden)) = stack.pop() {
        if depth >= remaining_limit {
            continue;
        }
        let Some(node) = children.next() else {
            continue;
        };
        stack.push((children, depth, aria_hidden));
        if crate::visibility::nonrendered_serialized_state(dom, node) {
            continue;
        }
        match dom.node_kind(node) {
            NodeKind::Text(text) => {
                if !text.chars().all(is_space) {
                    return true;
                }
            }
            NodeKind::Other
            | NodeKind::Element("head" | "script" | "style" | "noscript" | "template") => {}
            NodeKind::Element(tag) => {
                let node_aria_hidden = aria_hidden
                    || dom
                        .attribute(node, "aria-hidden")
                        .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"));
                if matches!(
                    tag,
                    "img" | "math" | "hr" | "iframe" | "video" | "audio" | "select" | "textarea"
                ) {
                    return true;
                }
                if tag == "input" && crate::form::input_text(dom, node).is_some() {
                    return true;
                }
                if tag == "a" && crate::media::link_href(dom, node).is_some() {
                    return true;
                }
                if !node_aria_hidden
                    && crate::content::fallback_text(
                        dom,
                        node,
                        remaining_limit.saturating_sub(depth),
                    )
                    .is_some()
                {
                    return true;
                }
                stack.push((dom.children(node), depth + 1, node_aria_hidden));
            }
            NodeKind::Document => {
                stack.push((dom.children(node), depth + 1, aria_hidden));
            }
        }
    }
    false
}

fn parse_span_digits(value: &str) -> Option<u32> {
    let value = value.trim_start_matches(|c: char| c.is_ascii_whitespace());
    let value = value.strip_prefix('+').unwrap_or(value);
    let mut digits = value.bytes().take_while(u8::is_ascii_digit).peekable();
    digits.peek()?;
    Some(digits.fold(0u32, |count, digit| {
        count
            .saturating_mul(10)
            .saturating_add(u32::from(digit - b'0'))
    }))
}

/// HTML non-negative-integer parsing: invalid spans default to one; rowspan
/// zero extends to the end of the row group. Do not allocate from this value.
pub(crate) fn has_cell_span(name: &str, value: &str) -> bool {
    let Some(count) = parse_span_digits(value) else {
        return false;
    };
    count > 1 || (name == "rowspan" && count == 0)
}

/// True when a `colspan` / `rowspan` attribute cannot be expanded into a
/// bounded 2D GFM pipe grid (`rowspan="0"` or span above cap).
pub(crate) fn needs_span_fallback(name: &str, value: &str) -> bool {
    parse_cell_span(name, Some(value)).is_none()
}

fn parse_cell_span(name: &str, value: Option<&str>) -> Option<usize> {
    let Some(raw) = value else {
        return Some(1);
    };
    let Some(count) = parse_span_digits(raw) else {
        return Some(1);
    };
    let count = count as usize;
    if name == "rowspan" {
        if count == 0 || count > MAX_PIPE_ROWSPAN {
            None
        } else {
            Some(count)
        }
    } else if count == 0 {
        Some(1)
    } else if count > MAX_PIPE_COLSPAN {
        None
    } else {
        Some(count)
    }
}
