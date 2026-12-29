//! Heading-aware Markdown chunking for RAG & LLM context windows.
//!
//! Splits Markdown along ATX heading boundaries while maintaining a live
//! `heading_path` (`["Docs", "Install", "macOS"]`), keeping fenced code blocks
//! intact, splitting oversized GFM pipe tables on row boundaries with repeated
//! headers, and attaching each chunk's referenced `[n]: url` definitions so
//! cited evidence survives retrieval intact.

use std::collections::HashMap;

use crate::citations::{
    CitedMarkdown, LinkReference, collect_citation_ids, format_reference_line,
    parse_reference_def_line,
};

/// One retrieval-ready Markdown chunk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MarkdownChunk {
    /// 0-based sequential chunk index.
    pub index: usize,
    /// Active ATX heading hierarchy at this chunk (outermost → innermost).
    pub heading_path: Vec<String>,
    /// Chunk Markdown text (trimmed).
    pub text: String,
    /// Character count (`text.chars().count()`).
    pub char_count: usize,
    /// Numbered reference definitions cited inside this chunk (when chunking
    /// reference-style / cited Markdown).
    pub references: Vec<LinkReference>,
}

/// Default character ceiling per chunk when caller passes `0`.
pub const DEFAULT_CHUNK_MAX_CHARS: usize = 2_000;
const MIN_CHUNK_MAX_CHARS: usize = 200;

/// Split a [`CitedMarkdown`] document into heading-aware chunks: chunks `body`
/// first and attaches only the `[n]: url` definitions each chunk actually cites
/// (both appended to `chunk.text` and populated in `chunk.references`).
pub fn chunk_cited_markdown(cited: &CitedMarkdown, max_chars: usize) -> Vec<MarkdownChunk> {
    let mut chunks = chunk_markdown_body(&cited.body, max_chars);
    attach_chunk_references(&mut chunks, &cited.references);
    chunks
}

/// Split `markdown` into heading-aware chunks capped near `max_chars`.
///
/// If `markdown` carries a trailing `[1]: url` reference-definition block
/// (as emitted by [`crate::fold_reference_links`]), it is lifted before
/// chunking and each chunk receives only the definitions it actually cites.
pub fn chunk_markdown(markdown: &str, max_chars: usize) -> Vec<MarkdownChunk> {
    let (body, refs) = split_trailing_reference_defs(markdown);
    let mut chunks = chunk_markdown_body(body, max_chars);
    if !refs.is_empty() {
        attach_chunk_references(&mut chunks, &refs);
    }
    chunks
}

fn split_trailing_reference_defs(markdown: &str) -> (&str, Vec<LinkReference>) {
    let trimmed_end = markdown.trim_end_matches(['\n', '\r']);
    if trimmed_end.is_empty() {
        return (markdown, Vec::new());
    }
    // Walk backwards across the final contiguous block of `[N]: url` lines.
    let mut refs_rev: Vec<LinkReference> = Vec::new();
    let mut cut_offset = trimmed_end.len();
    for line in trimmed_end.rsplit('\n') {
        if line.trim().is_empty() {
            if refs_rev.is_empty() {
                cut_offset = cut_offset.saturating_sub(line.len() + 1);
                continue;
            }
            break;
        }
        let Some(def) = parse_reference_def_line(line) else {
            return (markdown, Vec::new());
        };
        refs_rev.push(def);
        cut_offset = cut_offset.saturating_sub(line.len() + 1);
    }
    if refs_rev.is_empty() {
        return (markdown, Vec::new());
    }
    // Require a blank line (or start-of-doc) separating the ref block from prose.
    let body = trimmed_end[..cut_offset].trim_end_matches(['\n', '\r']);
    if body.trim().is_empty() {
        return (markdown, Vec::new());
    }
    refs_rev.reverse();
    (body, refs_rev)
}

fn attach_chunk_references(chunks: &mut [MarkdownChunk], refs: &[LinkReference]) {
    if refs.is_empty() {
        return;
    }
    let by_id: HashMap<usize, &LinkReference> = refs.iter().map(|r| (r.id, r)).collect();
    for chunk in chunks.iter_mut() {
        let used_ids = collect_citation_ids(&chunk.text);
        let mut attached = Vec::new();
        for id in used_ids {
            if let Some(&r) = by_id.get(&id) {
                attached.push(r.clone());
            }
        }
        if !attached.is_empty() {
            chunk.text.push_str("\n\n");
            for (idx, r) in attached.iter().enumerate() {
                if idx > 0 {
                    chunk.text.push('\n');
                }
                chunk.text.push_str(&format_reference_line(r));
            }
            chunk.char_count = chunk.text.chars().count();
            chunk.references = attached;
        }
    }
}

fn chunk_markdown_body(markdown: &str, max_chars: usize) -> Vec<MarkdownChunk> {
    let limit = if max_chars == 0 {
        DEFAULT_CHUNK_MAX_CHARS
    } else {
        max_chars.max(MIN_CHUNK_MAX_CHARS)
    };

    // Pass 1: split into heading-scoped sections while respecting code fences.
    struct Section {
        heading_path: Vec<String>,
        blocks: Vec<String>,
    }

    let mut sections: Vec<Section> = Vec::new();
    let mut stack: Vec<(u8, String)> = Vec::new();
    let mut cur_blocks: Vec<String> = Vec::new();
    let mut cur_block = String::new();
    let mut active_fence: Option<(char, usize)> = None;

    let flush_block = |cur_block: &mut String, cur_blocks: &mut Vec<String>| {
        let trimmed = cur_block.trim();
        if !trimmed.is_empty() {
            cur_blocks.push(trimmed.to_string());
        }
        cur_block.clear();
    };

    let flush_section = |cur_block: &mut String,
                         cur_blocks: &mut Vec<String>,
                         stack: &[(u8, String)],
                         sections: &mut Vec<Section>| {
        flush_block(cur_block, cur_blocks);
        if !cur_blocks.is_empty() {
            sections.push(Section {
                heading_path: stack.iter().map(|(_, t)| t.clone()).collect(),
                blocks: std::mem::take(cur_blocks),
            });
        }
    };

    for raw_line in markdown.lines() {
        let trimmed = raw_line.trim_start_matches([' ', '\t']);
        if let Some((fch, flen)) = active_fence {
            if !cur_block.is_empty() {
                cur_block.push('\n');
            }
            cur_block.push_str(raw_line);
            if is_closing_fence(trimmed, fch, flen) {
                active_fence = None;
            }
            continue;
        }
        if let Some(fence) = parse_opening_fence(trimmed) {
            active_fence = Some(fence);
            if !cur_block.is_empty() {
                cur_block.push('\n');
            }
            cur_block.push_str(raw_line);
            continue;
        }
        if let Some((level, title)) = parse_atx_heading(trimmed) {
            flush_section(&mut cur_block, &mut cur_blocks, &stack, &mut sections);
            while stack.last().is_some_and(|(l, _)| *l >= level) {
                stack.pop();
            }
            stack.push((level, title));
            cur_block.push_str(raw_line);
            flush_block(&mut cur_block, &mut cur_blocks);
            continue;
        }
        if trimmed.is_empty() {
            flush_block(&mut cur_block, &mut cur_blocks);
            continue;
        }
        if !cur_block.is_empty() {
            cur_block.push('\n');
        }
        cur_block.push_str(raw_line);
    }
    flush_section(&mut cur_block, &mut cur_blocks, &stack, &mut sections);

    // Pass 2: pack blocks per section into <= `limit` char chunks.
    let mut chunks: Vec<MarkdownChunk> = Vec::new();
    for sec in sections {
        let mut buf = String::new();
        let mut buf_chars = 0usize;
        let emit = |chunks: &mut Vec<MarkdownChunk>, path: &[String], text: String| {
            let t = text.trim().to_string();
            if t.is_empty() {
                return;
            }
            let cc = t.chars().count();
            chunks.push(MarkdownChunk {
                index: chunks.len(),
                heading_path: path.to_vec(),
                text: t,
                char_count: cc,
                references: Vec::new(),
            });
        };

        for block in sec.blocks {
            let block_chars = block.chars().count();
            let is_fence =
                block.trim_start().starts_with("```") || block.trim_start().starts_with("~~~");

            if block_chars > limit
                && !is_fence
                && let Some((header, sep, rows)) = parse_gfm_table(&block)
            {
                let table_head = format!("{header}\n{sep}");
                let table_head_chars = table_head.chars().count();
                let first_row_chars = rows[0].chars().count();
                let mut cur = String::new();
                let mut cur_chars = 0usize;

                // Keep a short preceding heading/lead-in attached to the first
                // table chunk if at least the header + first row fit under limit.
                if !buf.is_empty() {
                    if buf_chars + 2 + table_head_chars + 1 + first_row_chars <= limit {
                        cur.push_str(&buf);
                        cur.push_str("\n\n");
                        cur.push_str(&table_head);
                        cur_chars = buf_chars + 2 + table_head_chars;
                        buf.clear();
                        buf_chars = 0;
                    } else {
                        emit(&mut chunks, &sec.heading_path, std::mem::take(&mut buf));
                        buf_chars = 0;
                    }
                }
                if cur.is_empty() {
                    cur.push_str(&table_head);
                    cur_chars = table_head_chars;
                }
                let mut has_row = false;
                for row in rows {
                    let row_chars = row.chars().count();
                    if has_row && cur_chars + 1 + row_chars > limit {
                        emit(&mut chunks, &sec.heading_path, std::mem::take(&mut cur));
                        cur.push_str(&table_head);
                        cur_chars = table_head_chars;
                    }
                    cur.push('\n');
                    cur.push_str(row);
                    cur_chars += 1 + row_chars;
                    has_row = true;
                }
                if has_row {
                    emit(&mut chunks, &sec.heading_path, cur);
                }
                continue;
            }

            if !buf.is_empty() && buf_chars + 2 + block_chars > limit {
                emit(&mut chunks, &sec.heading_path, std::mem::take(&mut buf));
                buf_chars = 0;
            }
            if block_chars > limit && !is_fence {
                // Hard-split oversized prose block on char boundaries without splitting inside code fences.
                let mut part = String::new();
                let mut part_chars = 0usize;
                for ch in block.chars() {
                    part.push(ch);
                    part_chars += 1;
                    if part_chars >= limit {
                        emit(&mut chunks, &sec.heading_path, std::mem::take(&mut part));
                        part_chars = 0;
                    }
                }
                if !part.is_empty() {
                    buf = part;
                    buf_chars = part_chars;
                }
            } else {
                if !buf.is_empty() {
                    buf.push_str("\n\n");
                    buf_chars += 2;
                }
                buf.push_str(&block);
                buf_chars += block_chars;
            }
        }
        if !buf.is_empty() {
            emit(&mut chunks, &sec.heading_path, buf);
        }
    }

    chunks
}

/// Detect a GFM pipe table block (`header`, `separator`, and 1+ data rows).
fn parse_gfm_table(block: &str) -> Option<(&str, &str, Vec<&str>)> {
    let mut lines = block.lines();
    let header = lines.next()?;
    let sep = lines.next()?;
    let rows: Vec<&str> = lines.collect();
    if rows.is_empty() || !header.contains('|') || !is_gfm_table_separator(sep) {
        return None;
    }
    Some((header, sep, rows))
}

fn is_gfm_table_separator(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() || !trimmed.contains('-') {
        return false;
    }
    if !trimmed
        .bytes()
        .all(|b| matches!(b, b'|' | b'-' | b':' | b' ' | b'\t'))
    {
        return false;
    }
    let inner = trimmed
        .strip_prefix('|')
        .unwrap_or(trimmed)
        .strip_suffix('|')
        .unwrap_or(trimmed);
    let mut cells = 0usize;
    for cell in inner.split('|') {
        let c = cell.trim();
        let dashes = c
            .strip_prefix(':')
            .unwrap_or(c)
            .strip_suffix(':')
            .unwrap_or(c);
        if dashes.is_empty() || !dashes.bytes().all(|b| b == b'-') {
            return false;
        }
        cells += 1;
    }
    cells >= 1
}

fn parse_atx_heading(trimmed: &str) -> Option<(u8, String)> {
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = &trimmed[hashes..];
    if !rest.is_empty() && !rest.starts_with([' ', '\t']) {
        return None;
    }
    let title = rest.trim().trim_end_matches('#').trim();
    if title.is_empty() {
        return None;
    }
    Some((hashes as u8, title.to_string()))
}

fn parse_opening_fence(trimmed: &str) -> Option<(char, usize)> {
    let first = trimmed.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|&c| c == first).count();
    if count < 3 {
        return None;
    }
    if first == '`' && trimmed[count..].contains('`') {
        return None;
    }
    Some((first, count))
}

fn is_closing_fence(trimmed: &str, ch: char, min_len: usize) -> bool {
    let count = trimmed.chars().take_while(|&c| c == ch).count();
    count >= min_len && trimmed[count..].trim().is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::citations::fold_reference_links;

    #[test]
    fn tracks_heading_hierarchy_and_keeps_code_fences_intact() {
        let md = concat!(
            "# Guide\n\nIntro paragraph.\n\n",
            "## Install\n\n```sh\n# not a heading\ncurl -fsSL https://example.com\n```\n\n",
            "### macOS\n\nRun brew install.\n",
        );
        let chunks = chunk_markdown(md, 1000);
        assert_eq!(chunks.len(), 3);
        assert_eq!(chunks[0].heading_path, vec!["Guide"]);
        assert_eq!(chunks[1].heading_path, vec!["Guide", "Install"]);
        assert!(chunks[1].text.contains("# not a heading"));
        assert_eq!(chunks[2].heading_path, vec!["Guide", "Install", "macOS"]);
        assert_eq!(chunks[2].index, 2);
    }

    #[test]
    fn splits_oversized_section_along_paragraphs() {
        let para = "a".repeat(140);
        let md = format!("# Big\n\n{para}\n\n{para}\n\n{para}\n");
        let chunks = chunk_markdown(&md, 250);
        assert!(chunks.len() >= 2);
        assert!(chunks.iter().all(|c| c.heading_path == vec!["Big"]));
    }

    #[test]
    fn splits_oversized_table_on_row_boundaries_with_repeated_header() {
        let header = "| Endpoint | Region | Rate limit | Burst size |";
        let sep = "| --- | --- | --- | --- |";
        let rows: Vec<String> = (1..=80)
            .map(|n| {
                format!(
                    "| endpoint-{n:03} | region-{} | {} requests per minute | {} MB burst |",
                    n % 5,
                    100 + n,
                    n * 7
                )
            })
            .collect();
        let md = format!(
            "# API limits\n\nIntro.\n\n## Limits\n\n{header}\n{sep}\n{}\n",
            rows.join("\n")
        );

        let chunks = chunk_markdown(&md, 2000);
        let table_chunks: Vec<&MarkdownChunk> = chunks
            .iter()
            .filter(|c| c.text.contains("endpoint-"))
            .collect();
        assert!(
            table_chunks.len() >= 2,
            "80-row table must split into multiple chunks"
        );
        for tc in &table_chunks {
            let lines: Vec<&str> = tc.text.lines().collect();
            assert!(
                lines.contains(&header) && lines.contains(&sep),
                "every table chunk must carry header + separator: {}",
                tc.text
            );
            assert_eq!(tc.heading_path, vec!["API limits", "Limits"]);
        }
        // Every single row must land intact in a chunk alongside the header.
        for row in &rows {
            let found = table_chunks.iter().any(|tc| {
                let lines: Vec<&str> = tc.text.lines().collect();
                lines.contains(&header) && lines.contains(&row.as_str())
            });
            assert!(found, "row missing or split mid-row: {row}");
        }
    }

    #[test]
    fn chunk_cited_markdown_and_chunk_markdown_attach_per_chunk_references() {
        let filler = "Filler sentence about quotas and regions. ".repeat(25);
        let sections: Vec<String> = (1..=12)
            .map(|n| {
                format!(
                    "## Section {n}\n\n{filler}The limit is set in [policy {n}](https://example.com/policy-{n})."
                )
            })
            .collect();
        let raw_md = format!("# Docs\n\n{}\n", sections.join("\n\n"));
        let cited = fold_reference_links(&raw_md);
        assert_eq!(cited.references.len(), 12);

        for (label, chunks) in [
            ("chunk_cited_markdown", chunk_cited_markdown(&cited, 2000)),
            (
                "chunk_markdown_folded",
                chunk_markdown(&cited.markdown, 2000),
            ),
        ] {
            assert!(
                chunks.len() >= 12,
                "{label}: expected >= 12 chunks, got {}",
                chunks.len()
            );
            let mut total_markers = 0usize;
            let mut resolved_markers = 0usize;
            for c in &chunks {
                let ids = collect_citation_ids(&c.text);
                for id in &ids {
                    total_markers += 1;
                    let needle = format!("[{id}]: https://example.com/policy-{id}");
                    if c.text.contains(&needle) {
                        resolved_markers += 1;
                    }
                    assert!(
                        c.references.iter().any(|r| r.id == *id),
                        "{label}: chunk {} missing structured reference [{id}]",
                        c.index
                    );
                }
                // Chunks must NOT carry unrelated reference definitions.
                assert_eq!(
                    c.references.len(),
                    ids.len(),
                    "{label}: chunk {} attached unrelated references",
                    c.index
                );
            }
            assert_eq!(total_markers, 12, "{label}: expected 12 citation markers");
            assert_eq!(
                resolved_markers, 12,
                "{label}: every citation marker must have its URL in the same chunk"
            );
        }
    }
}
