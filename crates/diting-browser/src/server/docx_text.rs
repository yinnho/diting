//! DOCX text salvage — the Office cousin of `pdf_text`. A docx is a zip
//! whose `word/document.xml` carries the body as `<w:t>` runs inside
//! `<w:p>` paragraphs; this walks local file headers without trusting the
//! central directory, inflates the one entry worth reading, and strips the
//! XML back to text. Kept beside the PDF extractor (both are binary
//! document salvage behind the same fetch route) but in its own family
//! file: no shared state, only the byte-scan helpers.

use std::io::Read;

use super::pdf_text::{find, normalize};

/// Salvage DOCX text. Local-file-header scan (no central-directory trust),
/// raw-inflate the OOXML text parts (`word/document.xml`, `word/footnotes.xml`,
/// `word/endnotes.xml`), and strip the XML back to text. `None` when no text
/// is present.
pub fn docx_to_text(bytes: &[u8]) -> Option<String> {
    if !bytes.starts_with(b"PK\x03\x04") {
        return None;
    }
    let mut body: Option<String> = None;
    let mut footnotes: Option<String> = None;
    let mut endnotes: Option<String> = None;
    let mut body_attempts = 0usize;
    let mut footnotes_attempts = 0usize;
    let mut endnotes_attempts = 0usize;
    let mut total_work_bytes: u64 = 0;
    const MAX_DOCX_TOTAL_WORK_BYTES: u64 = 32 * 1024 * 1024;
    const MAX_SLOT_ATTEMPTS: usize = 8;
    let mut pos = 0;
    while let Some(at) = find(bytes, pos, b"PK\x03\x04") {
        if total_work_bytes >= MAX_DOCX_TOTAL_WORK_BYTES || at + 30 > bytes.len() {
            break;
        }
        let h = &bytes[at..];
        let method = u16::from_le_bytes([h[8], h[9]]);
        let csize = u32::from_le_bytes([h[18], h[19], h[20], h[21]]) as usize;
        let namelen = u16::from_le_bytes([h[26], h[27]]) as usize;
        let extralen = u16::from_le_bytes([h[28], h[29]]) as usize;
        let name_end = at.saturating_add(30).saturating_add(namelen);
        if name_end > bytes.len() {
            break;
        }
        let name = &bytes[at + 30..name_end];
        let data_start = name_end.saturating_add(extralen);
        let raw = &bytes[data_start.min(bytes.len())..];
        // Advance past the compressed payload when `csize` fits in the remaining
        // buffer so back-to-back overlapping headers cannot force O(N^2) re-scans.
        pos = if csize > 0 && csize <= raw.len() {
            data_start.saturating_add(csize).max(at + 4)
        } else {
            data_start.max(at + 4)
        };
        let (slot, attempts) =
            if name.ends_with(b"word/document.xml") || name.ends_with(b"word/document2.xml") {
                (&mut body, &mut body_attempts)
            } else if name.ends_with(b"word/footnotes.xml") {
                (&mut footnotes, &mut footnotes_attempts)
            } else if name.ends_with(b"word/endnotes.xml") {
                (&mut endnotes, &mut endnotes_attempts)
            } else {
                continue;
            };
        if slot.is_some() || *attempts >= MAX_SLOT_ATTEMPTS {
            continue;
        }
        *attempts += 1;
        let remaining_budget = MAX_DOCX_TOTAL_WORK_BYTES.saturating_sub(total_work_bytes);
        let entry_cap = MAX_DOCX_INFLATE_BYTES.min(remaining_budget);
        if entry_cap == 0 {
            break;
        }
        let max_stored = entry_cap as usize;
        let xml: Vec<u8> = if csize > 0 && csize <= raw.len() {
            match method {
                0 => {
                    if csize > max_stored {
                        total_work_bytes = total_work_bytes.saturating_add(entry_cap);
                        continue;
                    }
                    total_work_bytes = total_work_bytes.saturating_add(csize as u64);
                    raw[..csize].to_vec()
                }
                _ => {
                    let (res, used) = raw_inflate_budgeted(&raw[..csize], entry_cap);
                    total_work_bytes = total_work_bytes.saturating_add(used);
                    match res {
                        Some(v) => v,
                        None => continue,
                    }
                }
            }
        } else {
            // Sizes zeroed (streamed zip): try to the next entry marker.
            let end = find(raw, 0, b"PK\x03\x04")
                .or_else(|| find(raw, 0, b"PK\x01\x02"))
                .unwrap_or(raw.len());
            match method {
                0 => {
                    if end > max_stored {
                        total_work_bytes = total_work_bytes.saturating_add(entry_cap);
                        continue;
                    }
                    total_work_bytes = total_work_bytes.saturating_add(end as u64);
                    raw[..end].to_vec()
                }
                _ => {
                    let (res, used) = raw_inflate_budgeted(&raw[..end], entry_cap);
                    total_work_bytes = total_work_bytes.saturating_add(used);
                    match res {
                        Some(v) => v,
                        None => continue,
                    }
                }
            }
        };
        let text = docx_xml_text(&xml);
        if !text.is_empty() {
            *slot = Some(text);
        }
    }
    let parts: Vec<String> = [body, footnotes, endnotes].into_iter().flatten().collect();
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n\n"))
    }
}

/// Hard cap on any inflated DOCX XML part so a crafted zip-bomb `.docx`
/// cannot OOM the server during `/fetch` text extraction.
const MAX_DOCX_INFLATE_BYTES: u64 = 16 * 1024 * 1024;

/// Raw DEFLATE (zip's method 8 — no zlib wrapper), returning both the inflated
/// buffer (when within `cap`) and the bytes actually decompressed so callers
/// can charge failed zip-bomb attempts against the cumulative file budget.
fn raw_inflate_budgeted(raw: &[u8], cap: u64) -> (Option<Vec<u8>>, u64) {
    let mut out = Vec::new();
    match flate2::read::DeflateDecoder::new(raw)
        .take(cap.saturating_add(1))
        .read_to_end(&mut out)
    {
        Ok(n) => {
            let used = n as u64;
            if out.is_empty() || used > cap {
                (None, used)
            } else {
                (Some(out), used)
            }
        }
        Err(_) => (None, out.len() as u64),
    }
}

/// `<w:t>` runs joined, `</w:p>` → newline, `&…;` unescaped. Compact recall
/// forgives layout; only characters matter.
fn docx_xml_text(xml: &[u8]) -> String {
    let s = String::from_utf8_lossy(xml);
    let mut out = String::with_capacity(s.len() / 2);
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i..].starts_with(b"<w:t")
            && matches!(
                bytes.get(i + 4),
                Some(b'>' | b'/' | b' ' | b'\t' | b'\r' | b'\n')
            )
        {
            let open_end = match find(bytes, i, b">") {
                Some(p) => p + 1,
                None => break,
            };
            // Self-closing empty `<w:t/>` has no text run or `</w:t>` terminator.
            if open_end >= 2 && bytes[open_end - 2] == b'/' {
                i = open_end;
                continue;
            }
            let close = match find(bytes, open_end, b"</w:t>") {
                Some(p) => p,
                None => break,
            };
            let run = &s[open_end..close];
            out.push_str(&xml_unescape(run));
            i = close + 6;
        } else if bytes[i..].starts_with(b"</w:p>") {
            out.push('\n');
            i += 6;
        } else if bytes[i..].starts_with(b"<w:tab")
            && matches!(
                bytes.get(i + 6),
                Some(b'>' | b'/' | b' ' | b'\t' | b'\r' | b'\n')
            )
        {
            out.push('\t');
            i = find(bytes, i + 6, b">").map(|p| p + 1).unwrap_or(i + 6);
        } else {
            i += 1;
        }
    }
    normalize(&out)
}

fn xml_unescape(s: &str) -> String {
    // Longest valid XML entity here is `&#x10FFFF;` (8 bytes between `&` and `;`).
    const MAX_ENTITY_BYTES: usize = 16;
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        let mut scan_end = after.len().min(MAX_ENTITY_BYTES);
        while scan_end > 0 && !after.is_char_boundary(scan_end) {
            scan_end -= 1;
        }
        let window = &after[..scan_end];
        let semi = window.find(';').filter(|&pos| !window[..pos].contains('&'));
        let Some(semi) = semi else {
            out.push('&');
            rest = after;
            continue;
        };
        let ent = &after[..semi];
        let decoded: Option<char> = match ent {
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "amp" => Some('&'),
            _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                u32::from_str_radix(&ent[2..], 16)
                    .ok()
                    .and_then(char::from_u32)
            }
            _ if ent.starts_with('#') => ent[1..].parse::<u32>().ok().and_then(char::from_u32),
            _ => None,
        };
        if let Some(ch) = decoded {
            out.push(ch);
            rest = &after[semi + 1..];
        } else {
            out.push('&');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn docx_xml_text_does_not_misread_tbl_tab_or_self_closing_t() {
        let xml = br#"<w:document><w:body>
            <w:pPr><w:tabs><w:tab w:val="left" w:pos="720"/></w:tabs></w:pPr>
            <w:tbl><w:tr><w:tc><w:p><w:r><w:t>Cell1</w:t><w:tab/><w:t/><w:t xml:space="preserve">Cell2</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
            <w:p><w:r><w:t>Next &amp; &lt;ok&gt;</w:t></w:r></w:p>
        </w:body></w:document>"#;
        let out = docx_xml_text(xml);
        assert!(
            !out.contains("<w:"),
            "raw OOXML tags leaked into extracted text: {out:?}"
        );
        assert!(out.contains("Cell1"), "missing Cell1: {out:?}");
        assert!(out.contains("Cell2"), "missing Cell2: {out:?}");
        assert!(out.contains("Next & <ok>"), "missing second para: {out:?}");
    }

    #[test]
    fn round42_xml_unescape_decodes_numeric_entities_without_double_unescaping() {
        assert_eq!(
            xml_unescape("it&#39;s &#x2014; &amp;lt;ok&gt; &unknown;"),
            "it's \u{2014} &lt;ok> &unknown;"
        );
    }

    #[test]
    fn round60_docx_xml_unescape_linear_and_overlapping_zip_bounded() {
        // 1. Repeated `&` followed by a distant `;` must run in linear time.
        let evil = format!("{};", "&".repeat(100_000));
        let start = std::time::Instant::now();
        let out = xml_unescape(&evil);
        assert_eq!(out.len(), evil.len());
        assert!(
            start.elapsed() < std::time::Duration::from_secs(1),
            "xml_unescape took {:?}",
            start.elapsed()
        );

        // 2. Overlapping stored PK\x03\x04 headers pointing at empty XML must stop fast.
        let mut fake_zip = Vec::new();
        let name = b"word/document.xml";
        for _ in 0..500 {
            fake_zip.extend_from_slice(b"PK\x03\x04");
            fake_zip.extend_from_slice(&[20, 0, 0, 0]);
            fake_zip.extend_from_slice(&0u16.to_le_bytes()); // stored
            fake_zip.extend_from_slice(&[0; 8]);
            fake_zip.extend_from_slice(&(64 * 1024u32).to_le_bytes()); // csize overlapping tail
            fake_zip.extend_from_slice(&(64 * 1024u32).to_le_bytes());
            fake_zip.extend_from_slice(&(name.len() as u16).to_le_bytes());
            fake_zip.extend_from_slice(&0u16.to_le_bytes());
            fake_zip.extend_from_slice(name);
        }
        fake_zip.extend_from_slice(&vec![b' '; 64 * 1024]);
        let start2 = std::time::Instant::now();
        assert!(docx_to_text(&fake_zip).is_none());
        assert!(
            start2.elapsed() < std::time::Duration::from_secs(1),
            "docx_to_text took {:?}",
            start2.elapsed()
        );
    }
}
