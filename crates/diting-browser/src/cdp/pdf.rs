//! `Page.printToPDF` implementation: validates CDP parameters (`scale`,
//! `paperWidth`, `paperHeight`, `landscape`, `pageRanges`, `transferMode`),
//! extracts page dimensions & text, builds a valid PDF 1.4 document, and
//! returns either `ReturnAsBase64` or an `IO` stream handle (`ReturnAsStream`).
//!
//! Scope boundary: kept intentionally self-contained here (rather than calling
//! `diting_authoring::pdf`) so CDP `Page.printToPDF` remains available in builds
//! compiled without the optional `authoring` feature while preserving strict
//! CDP parameter/page-range validation and `IO.read` stream transfer semantics.

use base64::Engine as _;
use serde_json::{json, Value};

use super::params::{invalid, optional_boolean, optional_number, optional_string};
use super::{ok, page_of, session_msg, Failure, Out, SharedHub};
use crate::session::{send_command, SessionCommand};

pub(super) async fn print_to_pdf(
    hub: SharedHub,
    id: &Value,
    session: &str,
    params: &Value,
) -> Result<Out, Failure> {
    let landscape = optional_boolean(params, "landscape")?.unwrap_or(false);
    let _display_hf = optional_boolean(params, "displayHeaderFooter")?;
    let _print_bg = optional_boolean(params, "printBackground")?;
    let scale = optional_number(params, "scale")?.unwrap_or(1.0);
    if !(0.1..=2.0).contains(&scale) {
        return Err(invalid("scale is outside of [0.1 - 2] range"));
    }
    let paper_w_in = optional_number(params, "paperWidth")?.unwrap_or(8.5);
    let paper_h_in = optional_number(params, "paperHeight")?.unwrap_or(11.0);
    if !paper_w_in.is_finite()
        || !paper_h_in.is_finite()
        || paper_w_in <= 0.0
        || paper_h_in <= 0.0
        || paper_w_in > 1_000.0
        || paper_h_in > 1_000.0
    {
        return Err(invalid("paperWidth and paperHeight must be positive"));
    }
    let margin_top = optional_number(params, "marginTop")?.unwrap_or(0.4);
    let margin_bottom = optional_number(params, "marginBottom")?.unwrap_or(0.4);
    let margin_left = optional_number(params, "marginLeft")?.unwrap_or(0.4);
    let margin_right = optional_number(params, "marginRight")?.unwrap_or(0.4);
    if !margin_top.is_finite()
        || !margin_bottom.is_finite()
        || !margin_left.is_finite()
        || !margin_right.is_finite()
        || margin_top < 0.0
        || margin_bottom < 0.0
        || margin_left < 0.0
        || margin_right < 0.0
    {
        return Err(invalid("margins must be non-negative"));
    }
    let page_ranges = optional_string(params, "pageRanges")?.unwrap_or("");
    let transfer_mode = optional_string(params, "transferMode")?.unwrap_or("ReturnAsBase64");

    let (engine, streams) = {
        let guard = hub.lock().await;
        let page = page_of(&guard, session)?;
        (page.engine_session.clone(), page.io_streams.clone())
    };

    let (w_in, h_in) = if landscape {
        (paper_h_in, paper_w_in)
    } else {
        (paper_w_in, paper_h_in)
    };
    let printable_h_px = ((h_in - margin_top - margin_bottom).max(0.5)) * 96.0 / scale;

    let probe_js = format!(
        "(function(){{\
            var h = Math.max(\
                document.documentElement ? document.documentElement.scrollHeight : 0,\
                document.body ? document.body.scrollHeight : 0,\
                parseFloat(document.body && getComputedStyle(document.body).minHeight) || 0,\
                1\
            );\
            var pageH = {printable_h_px};\
            var count = Math.max(1, Math.ceil(h / pageH));\
            var text = (document.body && document.body.innerText) || (document.body && document.body.textContent) || '';\
            return {{ count: count, text: String(text).slice(0, 1024) }};\
        }})()"
    );
    let (outcome, _, _, _) = send_command(&engine, |reply| SessionCommand::EvalRemote {
        script: probe_js,
        await_promise: false,
        return_by_value: true,
        timeout_ms: Some(10_000),
        reply,
    })
    .await
    .map_err(|err| Failure::from(session_msg(err)))?;

    let info = outcome.info.value.unwrap_or_else(|| json!({}));
    let total_pages = info
        .get("count")
        .and_then(Value::as_u64)
        .unwrap_or(1)
        .clamp(1, 500) as usize;
    let body_text = info
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    let selected = parse_page_ranges(page_ranges, total_pages)?;
    let w_pt = w_in * 72.0;
    let h_pt = h_in * 72.0;
    let as_stream = transfer_mode == "ReturnAsStream";
    let (pdf_bytes, b64_opt) = tokio::task::spawn_blocking(move || {
        let pdf_bytes = build_pdf(w_pt, h_pt, &selected, &body_text);
        if as_stream {
            (pdf_bytes, None)
        } else {
            let b64 = base64::engine::general_purpose::STANDARD.encode(&pdf_bytes);
            (Vec::new(), Some(b64))
        }
    })
    .await
    .map_err(|e| Failure::from(format!("PDF render task failed: {e}")))?;

    if as_stream {
        let handle = super::fetch::register_io_stream(&streams, pdf_bytes).await;
        Ok(Out::from_frames(vec![ok(
            id,
            Some(session),
            json!({ "data": "", "stream": handle }),
        )]))
    } else {
        Ok(Out::from_frames(vec![ok(
            id,
            Some(session),
            json!({ "data": b64_opt.unwrap_or_default() }),
        )]))
    }
}

const MAX_PAGE_RANGE_SEGMENTS: usize = 1024;

fn parse_page_ranges(spec: &str, total_pages: usize) -> Result<Vec<usize>, Failure> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Ok((1..=total_pages).collect());
    }
    let mut pages = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for (idx, part) in trimmed.split(',').enumerate() {
        if idx >= MAX_PAGE_RANGE_SEGMENTS {
            return Err(invalid("Invalid page range"));
        }
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        if let Some((start_s, end_s)) = part.split_once('-') {
            let start: usize = if start_s.trim().is_empty() {
                1
            } else {
                start_s
                    .trim()
                    .parse()
                    .map_err(|_| invalid("Invalid page range"))?
            };
            let end: usize = if end_s.trim().is_empty() {
                total_pages
            } else {
                end_s
                    .trim()
                    .parse()
                    .map_err(|_| invalid("Invalid page range"))?
            };
            if start == 0 || end < start {
                return Err(invalid("Invalid page range"));
            }
            if start > total_pages {
                return Err(Failure::Refused(
                    "Page range exceeds page count".to_string(),
                ));
            }
            for p in start..=end.min(total_pages) {
                if seen.insert(p) {
                    pages.push(p);
                }
            }
        } else {
            let p: usize = part.parse().map_err(|_| invalid("Invalid page range"))?;
            if p == 0 {
                return Err(invalid("Invalid page range"));
            }
            if p > total_pages {
                return Err(Failure::Refused(
                    "Page range exceeds page count".to_string(),
                ));
            }
            if seen.insert(p) {
                pages.push(p);
            }
        }
    }
    if pages.is_empty() {
        return Err(Failure::Refused(
            "Page range exceeds page count".to_string(),
        ));
    }
    Ok(pages)
}

fn pdf_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len().min(800));
    for ch in text.chars().take(400) {
        if !ch.is_ascii() || ch.is_ascii_control() {
            out.push(' ');
            continue;
        }
        match ch {
            '\\' => out.push_str("\\\\"),
            '(' => out.push_str("\\("),
            ')' => out.push_str("\\)"),
            c => out.push(c),
        }
    }
    out
}

fn build_pdf(w_pt: f64, h_pt: f64, selected_pages: &[usize], text: &str) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut offsets: Vec<usize> = Vec::new();
    buf.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");

    let n_pages = selected_pages.len();
    // Object IDs:
    // 1 = Catalog
    // 2 = Pages
    // 3 = Font (/Helvetica)
    // For i in 0..n_pages:
    //   4 + 2*i     = Page object
    //   4 + 2*i + 1 = Content stream
    let write_obj = |buf: &mut Vec<u8>, offsets: &mut Vec<usize>, id: usize, body: &str| {
        offsets.push(buf.len());
        buf.extend_from_slice(format!("{id} 0 obj\n{body}\nendobj\n").as_bytes());
    };

    write_obj(
        &mut buf,
        &mut offsets,
        1,
        "<< /Type /Catalog /Pages 2 0 R >>",
    );
    let kids: String = (0..n_pages)
        .map(|i| format!("{} 0 R", 4 + 2 * i))
        .collect::<Vec<_>>()
        .join(" ");
    write_obj(
        &mut buf,
        &mut offsets,
        2,
        &format!("<< /Type /Pages /Kids [{kids}] /Count {n_pages} >>"),
    );
    write_obj(
        &mut buf,
        &mut offsets,
        3,
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
    );

    let escaped = pdf_escape(text.trim());
    let text_y = (h_pt - 36.0).max(12.0);
    for (i, _page_num) in selected_pages.iter().enumerate() {
        let page_id = 4 + 2 * i;
        let stream_id = page_id + 1;
        write_obj(
            &mut buf,
            &mut offsets,
            page_id,
            &format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w_pt:.2} {h_pt:.2}] \
                 /Resources << /Font << /F1 3 0 R >> >> /Contents {stream_id} 0 R >>"
            ),
        );
        let content = if i == 0 && !escaped.is_empty() {
            format!("BT /F1 12 Tf 24 {text_y:.2} Td ({escaped}) Tj ET\n")
        } else {
            String::new()
        };
        write_obj(
            &mut buf,
            &mut offsets,
            stream_id,
            &format!(
                "<< /Length {} >>\nstream\n{content}endstream",
                content.len()
            ),
        );
    }

    let xref_offset = buf.len();
    let total_objs = offsets.len() + 1;
    buf.extend_from_slice(format!("xref\n0 {total_objs}\n0000000000 65535 f \n").as_bytes());
    for off in &offsets {
        buf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    buf.extend_from_slice(
        format!("trailer\n<< /Size {total_objs} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n")
            .as_bytes(),
    );
    buf
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round50_page_ranges_dedups_and_rejects_excessive_segments() {
        assert_eq!(parse_page_ranges("1-3,2-4", 5).unwrap(), vec![1, 2, 3, 4]);
        let bomb = "1,".repeat(MAX_PAGE_RANGE_SEGMENTS + 1);
        assert!(parse_page_ranges(&bomb, 5).is_err());
    }
}
