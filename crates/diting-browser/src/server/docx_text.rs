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
    let mut pos = 0;
    while let Some(at) = find(bytes, pos, b"PK\x03\x04") {
        if at + 30 > bytes.len() {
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
        pos = data_start.max(at + 4);
        let slot = if name.ends_with(b"word/document.xml") || name.ends_with(b"word/document2.xml")
        {
            &mut body
        } else if name.ends_with(b"word/footnotes.xml") {
            &mut footnotes
        } else if name.ends_with(b"word/endnotes.xml") {
            &mut endnotes
        } else {
            continue;
        };
        if slot.is_some() {
            continue;
        }
        let raw = &bytes[data_start.min(bytes.len())..];
        let max_stored = MAX_DOCX_INFLATE_BYTES as usize;
        let xml: Vec<u8> = if csize > 0 && csize <= raw.len() {
            match method {
                0 => {
                    if csize > max_stored {
                        continue;
                    }
                    raw[..csize].to_vec()
                }
                _ => match raw_inflate(&raw[..csize]) {
                    Some(v) => v,
                    None => continue,
                },
            }
        } else {
            // Sizes zeroed (streamed zip): try to the next entry marker.
            let end = find(raw, 0, b"PK\x03\x04")
                .or_else(|| find(raw, 0, b"PK\x01\x02"))
                .unwrap_or(raw.len());
            match method {
                0 => {
                    if end > max_stored {
                        continue;
                    }
                    raw[..end].to_vec()
                }
                _ => match raw_inflate(&raw[..end]) {
                    Some(v) => v,
                    None => continue,
                },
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

/// Raw DEFLATE (zip's method 8 — no zlib wrapper).
fn raw_inflate(raw: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let n = flate2::read::DeflateDecoder::new(raw)
        .take(MAX_DOCX_INFLATE_BYTES + 1)
        .read_to_end(&mut out)
        .ok()?;
    if out.is_empty() || (n as u64) > MAX_DOCX_INFLATE_BYTES {
        None
    } else {
        Some(out)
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
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        let Some(semi) = after.find(';') else {
            out.push_str(&rest[amp..]);
            return out;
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
}
