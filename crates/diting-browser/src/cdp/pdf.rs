//! `Page.printToPDF` implementation: validates CDP parameters (`scale`,
//! `paperWidth`, `paperHeight`, `landscape`, `margin*`, `pageRanges`,
//! `transferMode`), delegates rendering through `SessionCommand::PrintToPdf`
//! onto the single `diting_authoring::pages` PDF pipeline (real CSS layout,
//! `@media print`, raster + vector CJK Type0/CIDFontType2 text layer), and
//! returns either `ReturnAsBase64` or an `IO` stream handle (`ReturnAsStream`).

#[cfg(all(feature = "screenshot", feature = "authoring"))]
use base64::Engine as _;
use serde_json::{Value, json};

use super::params::{invalid, optional_boolean, optional_number, optional_string};
#[cfg(all(feature = "screenshot", feature = "authoring"))]
use super::session_msg;
use super::{Failure, Out, SharedHub, ok, page_of};
use crate::session::PrintToPdfError;
#[cfg(all(feature = "screenshot", feature = "authoring"))]
use crate::session::{SessionCommand, send_command};

fn map_pdf_err(err: PrintToPdfError) -> Failure {
    match err {
        PrintToPdfError::InvalidParams(msg) => invalid(&msg),
        PrintToPdfError::Refused(msg) => Failure::Refused(msg),
        #[cfg(all(feature = "screenshot", feature = "authoring"))]
        PrintToPdfError::Failed(msg) => Failure::from(msg),
    }
}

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

    #[cfg(all(feature = "screenshot", feature = "authoring"))]
    {
        let pdf_bytes = send_command(&engine, |reply| SessionCommand::PrintToPdf {
            paper_w_in: w_in,
            paper_h_in: h_in,
            margin_top,
            margin_bottom,
            margin_left,
            margin_right,
            scale,
            page_ranges: page_ranges.to_string(),
            reply,
        })
        .await
        .map_err(|err| Failure::from(session_msg(err)))?
        .map_err(map_pdf_err)?;

        let as_stream = transfer_mode == "ReturnAsStream";
        if as_stream {
            let handle = super::fetch::register_io_stream(&streams, pdf_bytes).await;
            Ok(Out::from_frames(vec![ok(
                id,
                Some(session),
                json!({ "data": "", "stream": handle }),
            )]))
        } else {
            let b64 = tokio::task::spawn_blocking(move || {
                base64::engine::general_purpose::STANDARD.encode(&pdf_bytes)
            })
            .await
            .map_err(|e| Failure::from(format!("PDF base64 encode failed: {e}")))?;
            Ok(Out::from_frames(vec![ok(
                id,
                Some(session),
                json!({ "data": b64 }),
            )]))
        }
    }

    #[cfg(not(all(feature = "screenshot", feature = "authoring")))]
    {
        let _ = (id, &engine, &streams, w_in, h_in, transfer_mode);
        let _ = crate::session::parse_pdf_page_ranges(page_ranges, 1).map_err(map_pdf_err)?;
        let _ = (ok, json!({}));
        Err(Failure::from(
            "Page.printToPDF requires the `screenshot` and `authoring` features",
        ))
    }
}

#[cfg(test)]
mod tests {
    use crate::session::{MAX_PAGE_RANGE_SEGMENTS, parse_pdf_page_ranges};

    #[test]
    fn round50_page_ranges_dedups_and_rejects_excessive_segments() {
        assert_eq!(
            parse_pdf_page_ranges("1-3,2-4", 5).unwrap(),
            vec![1, 2, 3, 4]
        );
        let bomb = "1,".repeat(MAX_PAGE_RANGE_SEGMENTS + 1);
        assert!(parse_pdf_page_ranges(&bomb, 5).is_err());
    }
}
