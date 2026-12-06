use crate::{output::Output, writer::is_space, Dom, NodeKind};
use std::collections::VecDeque;

pub(crate) struct Cell<Id> {
    pub(crate) node: Id,
    pub(crate) depth: usize,
    pub(crate) row: Option<Id>,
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
        // Virtual-scroll / layout spacer rows (e.g. Quasar's `<td colspan="100"></td>`)
        // carry a single empty cell solely to reserve vertical height. Skip them
        // instead of aborting or widening the table to 100 columns.
        if !row_has_active_span && is_empty_spacer_row(dom, row_node) {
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

    pub(crate) fn finish(self) -> Output {
        if self.content.iter().all(Output::is_empty) {
            return Output::default();
        }
        let rendered_cells: Vec<String> =
            self.content.into_iter().map(Output::into_string).collect();
        let num_cols = self.separators.len();
        // Drop leading 1-wide gutter/indent columns (never spanned over by `colspan`)
        // whose cells are empty across every authored row (e.g. Syncfusion group-indent column).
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
        let active_seps = &self.separators[start_col..];
        let mut output = String::new();
        if !self.has_header {
            output.push('|');
            for _ in active_seps {
                output.push_str("  |");
            }
            separator_row(&mut output, active_seps);
        }
        for (row, row_aria_hidden) in self.authored_rows.into_iter().enumerate() {
            let slots = self.grid.get(row);
            let mut rendered = Vec::with_capacity(num_cols - start_col);
            for col in start_col..num_cols {
                let text = slots
                    .and_then(|s| s.get(col))
                    .and_then(|opt| *opt)
                    .map(|idx| rendered_cells[idx].as_str())
                    .unwrap_or("");
                rendered.push(text);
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
                separator_row(&mut output, active_seps);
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

/// Merge adjacent split-DOM header + body GFM pipe tables (e.g. Syncfusion
/// EJ2, Ant Design, Element Plus, Kendo, TDesign split-scroll grids) where a
/// header-only table (`| H1 | H2 |\n| --- | --- |`, optionally with up to 3
/// sub-header rows) is immediately followed by a headerless body table
/// (`|  |  |\n| --- | --- |\n| ... |`) of the exact same column count.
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
                    let mut k = i + 2;
                    while k < lines.len()
                        && k - (i + 2) < 3
                        && pipe_row_cols(lines[k]) == Some(cols)
                    {
                        k += 1;
                    }
                    let mut j = k;
                    while j < lines.len() && lines[j].trim().is_empty() {
                        j += 1;
                    }
                    if j > k
                        && j + 2 < lines.len()
                        && is_empty_header_row(lines[j], cols)
                        && separator_cols(lines[j + 1]) == Some(cols)
                        && lines[j + 2].starts_with('|')
                    {
                        for &hdr_line in &lines[i + 2..k] {
                            out.push(hdr_line);
                        }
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

#[cfg(test)]
mod tests {
    use crate::{convert, Dom, NodeKind};

    struct TestNode {
        kind: Kind,
        attrs: Vec<(&'static str, &'static str)>,
        children: Vec<usize>,
    }

    enum Kind {
        Doc,
        El(&'static str),
        Txt(&'static str),
    }

    struct TestDom {
        nodes: Vec<TestNode>,
    }

    impl TestDom {
        fn new() -> Self {
            Self {
                nodes: vec![TestNode {
                    kind: Kind::Doc,
                    attrs: Vec::new(),
                    children: Vec::new(),
                }],
            }
        }

        fn el(
            &mut self,
            tag: &'static str,
            attrs: &[(&'static str, &'static str)],
            kids: &[usize],
        ) -> usize {
            let id = self.nodes.len();
            self.nodes.push(TestNode {
                kind: Kind::El(tag),
                attrs: attrs.to_vec(),
                children: kids.to_vec(),
            });
            id
        }

        fn txt(&mut self, s: &'static str) -> usize {
            let id = self.nodes.len();
            self.nodes.push(TestNode {
                kind: Kind::Txt(s),
                attrs: Vec::new(),
                children: Vec::new(),
            });
            id
        }
    }

    impl Dom for TestDom {
        type NodeId = usize;

        fn node_kind(&self, node: usize) -> NodeKind<'_> {
            match self.nodes[node].kind {
                Kind::Doc => NodeKind::Document,
                Kind::El(t) => NodeKind::Element(t),
                Kind::Txt(s) => NodeKind::Text(s),
            }
        }

        fn first_child(&self, node: usize) -> Option<usize> {
            self.nodes[node].children.first().copied()
        }

        fn next_sibling(&self, node: usize) -> Option<usize> {
            for parent in &self.nodes {
                if let Some(pos) = parent.children.iter().position(|&c| c == node) {
                    return parent.children.get(pos + 1).copied();
                }
            }
            None
        }

        fn children(&self, node: usize) -> impl Iterator<Item = usize> {
            self.nodes[node].children.clone().into_iter()
        }

        fn attribute(&self, node: usize, name: &str) -> Option<&str> {
            self.nodes[node]
                .attrs
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| *v)
        }
    }

    #[test]
    fn colspan_and_rowspan_expand_to_gfm_pipe_grid() {
        let mut d = TestDom::new();
        // DocBook-style header colspan + links:
        // <tr><th colspan="3">Part I. Tutorial</th></tr>
        // <tr><td>Prev</td><td>Home</td><td><a href="/next">Next</a></td></tr>
        let t_title = d.txt("Part I. Tutorial");
        let th = d.el("th", &[("colspan", "3")], &[t_title]);
        let tr0 = d.el("tr", &[], &[th]);
        let thead = d.el("thead", &[], &[tr0]);

        let t_prev = d.txt("Prev");
        let td0 = d.el("td", &[], &[t_prev]);
        let t_home = d.txt("Home");
        let td1 = d.el("td", &[], &[t_home]);
        let t_next = d.txt("Next");
        let a_next = d.el("a", &[("href", "/next")], &[t_next]);
        let td2 = d.el("td", &[], &[a_next]);
        let tr1 = d.el("tr", &[], &[td0, td1, td2]);
        let empty_spacer = d.el("td", &[("colspan", "100")], &[]);
        let tr_spacer = d.el("tr", &[], &[empty_spacer]);
        let tbody = d.el("tbody", &[], &[tr1, tr_spacer]);

        let tbl = d.el("table", &[], &[thead, tbody]);
        d.nodes[0].children.push(tbl);

        let md = convert(&d, 0);
        assert_eq!(
            md,
            "| Part I. Tutorial |  |  |\n| --- | --- | --- |\n| Prev | Home | [Next](/next) |"
        );
    }

    #[test]
    fn multi_row_thead_and_rowspan_expand_and_merge_split_tables() {
        let mut d = TestDom::new();
        // Header table:
        // <thead>
        //   <tr><th rowspan="2">Name</th><th colspan="2">Metrics</th></tr>
        //   <tr><th>CPU</th><th>RAM</th></tr>
        // </thead>
        let t_name = d.txt("Name");
        let th_name = d.el("th", &[("rowspan", "2")], &[t_name]);
        let t_metrics = d.txt("Metrics");
        let th_metrics = d.el("th", &[("colspan", "2")], &[t_metrics]);
        let h_tr0 = d.el("tr", &[], &[th_name, th_metrics]);

        let t_cpu = d.txt("CPU");
        let th_cpu = d.el("th", &[], &[t_cpu]);
        let t_ram = d.txt("RAM");
        let th_ram = d.el("th", &[], &[t_ram]);
        let h_tr1 = d.el("tr", &[], &[th_cpu, th_ram]);
        let thead = d.el("thead", &[], &[h_tr0, h_tr1]);
        let hdr_tbl = d.el("table", &[], &[thead]);

        // Split body table:
        let t_n1 = d.txt("node-1");
        let td0 = d.el("td", &[], &[t_n1]);
        let t_c1 = d.txt("12%");
        let td1 = d.el("td", &[], &[t_c1]);
        let t_r1 = d.txt("4GB");
        let td2 = d.el("td", &[], &[t_r1]);
        let b_tr0 = d.el("tr", &[], &[td0, td1, td2]);
        let tbody = d.el("tbody", &[], &[b_tr0]);
        let body_tbl = d.el("table", &[], &[tbody]);

        d.nodes[0].children.extend([hdr_tbl, body_tbl]);
        let md = convert(&d, 0);
        assert_eq!(
            md,
            "| Name | Metrics |  |\n| --- | --- | --- |\n|  | CPU | RAM |\n| node-1 | 12% | 4GB |"
        );
    }

    #[test]
    fn rowspan_zero_falls_back_to_html_table() {
        let mut d = TestDom::new();
        let t_a = d.txt("A");
        let td_a = d.el("td", &[("rowspan", "0")], &[t_a]);
        let tr0 = d.el("tr", &[], &[td_a]);
        let tbl = d.el("table", &[], &[tr0]);
        d.nodes[0].children.push(tbl);

        let md = convert(&d, 0);
        assert!(
            md.contains("<table>"),
            "rowspan=0 must fall back to HTML: {md}"
        );
    }
}
