//! Heading-aware Markdown chunking for RAG & LLM context windows.
//!
//! Splits Markdown along ATX heading boundaries while maintaining a live
//! `heading_path` (`["Docs", "Install", "macOS"]`) and never cutting inside a
//! fenced code block. Oversized sections are subdivided along blank-line
//! paragraph boundaries so retrieval chunks stay under `max_chars`.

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
}

/// Default character ceiling per chunk when caller passes `0`.
pub const DEFAULT_CHUNK_MAX_CHARS: usize = 2_000;
const MIN_CHUNK_MAX_CHARS: usize = 200;

/// Split `markdown` into heading-aware chunks capped near `max_chars`.
pub fn chunk_markdown(markdown: &str, max_chars: usize) -> Vec<MarkdownChunk> {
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
            });
        };

        for block in sec.blocks {
            let block_chars = block.chars().count();
            if !buf.is_empty() && buf_chars + 2 + block_chars > limit {
                emit(&mut chunks, &sec.heading_path, std::mem::take(&mut buf));
                buf_chars = 0;
            }
            if block_chars > limit
                && !block.trim_start().starts_with("```")
                && !block.trim_start().starts_with("~~~")
            {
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
}
