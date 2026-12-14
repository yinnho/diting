//! Compression Streams (`CompressionStream` / `DecompressionStream`) native
//! streaming codecs supporting `gzip`, `deflate`, `deflate-raw`, and `brotli`.
//!
//! Stateful per-isolate codec handles emit output incrementally on every
//! `transform()` write (never stalling streaming readers before `writer.close()`),
//! validate RFC 1950/1951/1952/7932 framing/checksums/trailing junk, and enforce
//! a strict 64 MiB cumulative output budget per stream to defeat zip bombs.

use std::collections::HashMap;
use std::io::Write as _;

use base64::Engine as _;
use diting_ops::diting_op;
use diting_runtime::state::OpState;
use flate2::read::{DeflateDecoder, GzDecoder, ZlibDecoder};
use flate2::write::{DeflateEncoder, GzEncoder, ZlibEncoder};
use flate2::{Compression, Crc, Decompress, FlushDecompress, Status};
use std::io::Read as _;

use super::state::SharedState;

/// Cumulative per-stream output ceiling (64 MiB) to stop decompression bombs.
const MAX_CODEC_OUT: u64 = 64 * 1024 * 1024;
const MAX_INFLATE_IN_B64: usize = 88 * 1024 * 1024;
/// Maximum simultaneously live streaming codec handles per isolate.
const MAX_ACTIVE_CODECS: usize = 256;

#[derive(Default)]
pub(crate) struct CodecRegistry {
    handles: HashMap<i32, CodecEntry>,
    next_id: i32,
}

struct CodecEntry {
    kind: CodecKind,
    total_out: u64,
}

enum CodecKind {
    GzipEnc(GzEncoder<Vec<u8>>),
    ZlibEnc(ZlibEncoder<Vec<u8>>),
    RawEnc(DeflateEncoder<Vec<u8>>),
    BrotliEnc(Box<brotli::CompressorWriter<Vec<u8>>>),
    GzipDec(GzipStreamDecoder),
    ZlibDec {
        dec: Decompress,
        finished: bool,
    },
    RawDec {
        dec: Decompress,
        finished: bool,
    },
    BrotliDec {
        state: Box<
            brotli::BrotliState<
                brotli::HeapAlloc<u8>,
                brotli::HeapAlloc<u32>,
                brotli::HeapAlloc<brotli::HuffmanCode>,
            >,
        >,
        finished: bool,
    },
}

enum StepOutcome {
    Ok(Vec<u8>),
    /// Valid decompressed bytes were emitted AND trailing extra bytes were
    /// detected after stream end: caller must enqueue `Vec<u8>` then error.
    ErrAfter(Vec<u8>),
    Err,
}

// =========================================================================
// RFC 1952 incremental gzip stream decoder (strict header + CRC32 + ISIZE)
// =========================================================================

enum GzipPhase {
    FixedHeader,
    ExtraLen,
    ExtraData(usize),
    Fname,
    Fcomment,
    Fhcrc,
    Body,
    Trailer,
    Done,
}

struct GzipStreamDecoder {
    phase: GzipPhase,
    flags: u8,
    buf: Vec<u8>,
    header_crc: Crc,
    body_crc: Crc,
    dec: Decompress,
}

impl GzipStreamDecoder {
    fn new() -> Self {
        Self {
            phase: GzipPhase::FixedHeader,
            flags: 0,
            buf: Vec::new(),
            header_crc: Crc::new(),
            body_crc: Crc::new(),
            dec: Decompress::new(false),
        }
    }

    fn advance_after_header_stage(&mut self, stage: u8) {
        if stage < 1 && (self.flags & 0x04) != 0 {
            self.phase = GzipPhase::ExtraLen;
        } else if stage < 2 && (self.flags & 0x08) != 0 {
            self.phase = GzipPhase::Fname;
        } else if stage < 3 && (self.flags & 0x10) != 0 {
            self.phase = GzipPhase::Fcomment;
        } else if stage < 4 && (self.flags & 0x02) != 0 {
            self.phase = GzipPhase::Fhcrc;
        } else {
            self.phase = GzipPhase::Body;
        }
    }

    fn step(&mut self, input: &[u8], finish: bool, total_out: &mut u64) -> StepOutcome {
        let mut out = Vec::new();
        let mut pos = 0usize;

        while pos < input.len() {
            match self.phase {
                GzipPhase::FixedHeader => {
                    let need = 10 - self.buf.len();
                    let take = need.min(input.len() - pos);
                    self.buf.extend_from_slice(&input[pos..pos + take]);
                    pos += take;
                    if self.buf.len() < 10 {
                        break;
                    }
                    if self.buf[0] != 0x1F || self.buf[1] != 0x8B || self.buf[2] != 8 {
                        return StepOutcome::Err;
                    }
                    let flg = self.buf[3];
                    // RFC 1952 §2.3.1: reserved bits 5..7 must be zero.
                    if (flg & 0xE0) != 0 {
                        return StepOutcome::Err;
                    }
                    self.flags = flg;
                    if (flg & 0x02) != 0 {
                        self.header_crc.update(&self.buf);
                    }
                    self.buf.clear();
                    self.advance_after_header_stage(0);
                }
                GzipPhase::ExtraLen => {
                    let need = 2 - self.buf.len();
                    let take = need.min(input.len() - pos);
                    self.buf.extend_from_slice(&input[pos..pos + take]);
                    pos += take;
                    if self.buf.len() < 2 {
                        break;
                    }
                    let xlen = u16::from_le_bytes([self.buf[0], self.buf[1]]) as usize;
                    if (self.flags & 0x02) != 0 {
                        self.header_crc.update(&self.buf);
                    }
                    self.buf.clear();
                    if xlen == 0 {
                        self.advance_after_header_stage(1);
                    } else {
                        self.phase = GzipPhase::ExtraData(xlen);
                    }
                }
                GzipPhase::ExtraData(rem) => {
                    let take = rem.min(input.len() - pos);
                    if (self.flags & 0x02) != 0 {
                        self.header_crc.update(&input[pos..pos + take]);
                    }
                    pos += take;
                    if take < rem {
                        self.phase = GzipPhase::ExtraData(rem - take);
                    } else {
                        self.advance_after_header_stage(1);
                    }
                }
                GzipPhase::Fname => {
                    let slice = &input[pos..];
                    if let Some(nul) = slice.iter().position(|&b| b == 0) {
                        if (self.flags & 0x02) != 0 {
                            self.header_crc.update(&slice[..=nul]);
                        }
                        pos += nul + 1;
                        self.advance_after_header_stage(2);
                    } else {
                        if (self.flags & 0x02) != 0 {
                            self.header_crc.update(slice);
                        }
                        pos = input.len();
                    }
                }
                GzipPhase::Fcomment => {
                    let slice = &input[pos..];
                    if let Some(nul) = slice.iter().position(|&b| b == 0) {
                        if (self.flags & 0x02) != 0 {
                            self.header_crc.update(&slice[..=nul]);
                        }
                        pos += nul + 1;
                        self.advance_after_header_stage(3);
                    } else {
                        if (self.flags & 0x02) != 0 {
                            self.header_crc.update(slice);
                        }
                        pos = input.len();
                    }
                }
                GzipPhase::Fhcrc => {
                    let need = 2 - self.buf.len();
                    let take = need.min(input.len() - pos);
                    self.buf.extend_from_slice(&input[pos..pos + take]);
                    pos += take;
                    if self.buf.len() < 2 {
                        break;
                    }
                    let expected = u16::from_le_bytes([self.buf[0], self.buf[1]]);
                    let actual = (self.header_crc.sum() & 0xFFFF) as u16;
                    self.buf.clear();
                    if expected != actual {
                        return StepOutcome::Err;
                    }
                    self.phase = GzipPhase::Body;
                }
                GzipPhase::Body => {
                    let mut tmp = [0u8; 16 * 1024];
                    loop {
                        let before_in = self.dec.total_in();
                        let before_out = self.dec.total_out();
                        let status = match self.dec.decompress(
                            &input[pos..],
                            &mut tmp,
                            FlushDecompress::Sync,
                        ) {
                            Ok(s) => s,
                            Err(_) => return StepOutcome::Err,
                        };
                        let consumed = (self.dec.total_in() - before_in) as usize;
                        let produced = (self.dec.total_out() - before_out) as usize;
                        pos += consumed;
                        if produced > 0 {
                            *total_out = total_out.saturating_add(produced as u64);
                            if *total_out > MAX_CODEC_OUT {
                                return StepOutcome::Err;
                            }
                            self.body_crc.update(&tmp[..produced]);
                            out.extend_from_slice(&tmp[..produced]);
                        }
                        if status == Status::StreamEnd {
                            self.phase = GzipPhase::Trailer;
                            break;
                        }
                        if consumed == 0 && produced == 0 {
                            break;
                        }
                    }
                }
                GzipPhase::Trailer => {
                    let need = 8 - self.buf.len();
                    let take = need.min(input.len() - pos);
                    self.buf.extend_from_slice(&input[pos..pos + take]);
                    pos += take;
                    if self.buf.len() < 8 {
                        break;
                    }
                    let crc_val =
                        u32::from_le_bytes([self.buf[0], self.buf[1], self.buf[2], self.buf[3]]);
                    let isize_val =
                        u32::from_le_bytes([self.buf[4], self.buf[5], self.buf[6], self.buf[7]]);
                    self.buf.clear();
                    if crc_val != self.body_crc.sum() || isize_val != self.body_crc.amount() {
                        return StepOutcome::Err;
                    }
                    self.phase = GzipPhase::Done;
                }
                GzipPhase::Done => {
                    // Trailing garbage after end of gzip member.
                    return StepOutcome::ErrAfter(out);
                }
            }
        }

        if finish {
            if matches!(self.phase, GzipPhase::Body) {
                let mut tmp = [0u8; 16 * 1024];
                loop {
                    let before_out = self.dec.total_out();
                    let status = match self.dec.decompress(&[], &mut tmp, FlushDecompress::Finish) {
                        Ok(s) => s,
                        Err(_) => return StepOutcome::Err,
                    };
                    let produced = (self.dec.total_out() - before_out) as usize;
                    if produced > 0 {
                        *total_out = total_out.saturating_add(produced as u64);
                        if *total_out > MAX_CODEC_OUT {
                            return StepOutcome::Err;
                        }
                        self.body_crc.update(&tmp[..produced]);
                        out.extend_from_slice(&tmp[..produced]);
                    }
                    if status == Status::StreamEnd {
                        self.phase = GzipPhase::Trailer;
                        break;
                    }
                    if produced == 0 {
                        break;
                    }
                }
            }
            if !matches!(self.phase, GzipPhase::Done) {
                return StepOutcome::Err;
            }
        }

        StepOutcome::Ok(out)
    }
}

fn step_flate_decompress(
    dec: &mut Decompress,
    finished: &mut bool,
    input: &[u8],
    finish: bool,
    total_out: &mut u64,
) -> StepOutcome {
    if *finished {
        return if input.is_empty() {
            StepOutcome::Ok(Vec::new())
        } else {
            StepOutcome::ErrAfter(Vec::new())
        };
    }
    let mut out = Vec::new();
    let mut pos = 0usize;
    let mut tmp = [0u8; 16 * 1024];
    let flush = if finish {
        FlushDecompress::Finish
    } else {
        FlushDecompress::Sync
    };
    loop {
        let before_in = dec.total_in();
        let before_out = dec.total_out();
        let status = match dec.decompress(&input[pos..], &mut tmp, flush) {
            Ok(s) => s,
            Err(_) => return StepOutcome::Err,
        };
        let consumed = (dec.total_in() - before_in) as usize;
        let produced = (dec.total_out() - before_out) as usize;
        pos += consumed;
        if produced > 0 {
            *total_out = total_out.saturating_add(produced as u64);
            if *total_out > MAX_CODEC_OUT {
                return StepOutcome::Err;
            }
            out.extend_from_slice(&tmp[..produced]);
        }
        if status == Status::StreamEnd {
            *finished = true;
            if pos < input.len() {
                return StepOutcome::ErrAfter(out);
            }
            break;
        }
        if consumed == 0 && produced == 0 {
            break;
        }
    }
    if finish && !*finished {
        return StepOutcome::Err;
    }
    StepOutcome::Ok(out)
}

fn step_brotli_decompress(
    state: &mut brotli::BrotliState<
        brotli::HeapAlloc<u8>,
        brotli::HeapAlloc<u32>,
        brotli::HeapAlloc<brotli::HuffmanCode>,
    >,
    finished: &mut bool,
    input: &[u8],
    finish: bool,
    total_out: &mut u64,
) -> StepOutcome {
    if *finished {
        return if input.is_empty() {
            StepOutcome::Ok(Vec::new())
        } else {
            StepOutcome::ErrAfter(Vec::new())
        };
    }
    let mut out = Vec::new();
    let mut avail_in = input.len();
    let mut in_off = 0usize;
    let mut tmp = [0u8; 16 * 1024];
    let mut br_total = 0usize;
    loop {
        let mut avail_out = tmp.len();
        let mut out_off = 0usize;
        let res = brotli::BrotliDecompressStream(
            &mut avail_in,
            &mut in_off,
            input,
            &mut avail_out,
            &mut out_off,
            &mut tmp,
            &mut br_total,
            state,
        );
        if out_off > 0 {
            *total_out = total_out.saturating_add(out_off as u64);
            if *total_out > MAX_CODEC_OUT {
                return StepOutcome::Err;
            }
            out.extend_from_slice(&tmp[..out_off]);
        }
        match res {
            brotli::BrotliResult::ResultSuccess => {
                *finished = true;
                if avail_in > 0 {
                    return StepOutcome::ErrAfter(out);
                }
                break;
            }
            brotli::BrotliResult::NeedsMoreOutput => continue,
            brotli::BrotliResult::NeedsMoreInput => break,
            brotli::BrotliResult::ResultFailure => return StepOutcome::Err,
        }
    }
    if finish && !*finished {
        return StepOutcome::Err;
    }
    StepOutcome::Ok(out)
}

fn take_and_check_budget(buf: &mut Vec<u8>, total_out: &mut u64) -> Option<Vec<u8>> {
    let out = std::mem::take(buf);
    *total_out = total_out.saturating_add(out.len() as u64);
    if *total_out > MAX_CODEC_OUT {
        None
    } else {
        Some(out)
    }
}

/// Create a stateful compression (`is_compress == true`) or decompression
/// (`is_compress == false`) codec handle for `gzip` / `deflate` / `deflate-raw`
/// / `brotli`. Returns `0` on invalid format or active-codec cap overflow.
#[diting_op]
pub(super) fn op_codec_create(state: &OpState, is_compress: bool, #[string] format: String) -> i32 {
    let gs_rc = state.borrow::<SharedState>().clone();
    let gs = gs_rc.borrow();
    let mut reg = gs.codecs.borrow_mut();
    if reg.handles.len() >= MAX_ACTIVE_CODECS {
        return 0;
    }
    let kind = if is_compress {
        match format.as_str() {
            "gzip" => CodecKind::GzipEnc(GzEncoder::new(Vec::new(), Compression::default())),
            "deflate" => CodecKind::ZlibEnc(ZlibEncoder::new(Vec::new(), Compression::default())),
            "deflate-raw" => {
                CodecKind::RawEnc(DeflateEncoder::new(Vec::new(), Compression::default()))
            }
            "brotli" => CodecKind::BrotliEnc(Box::new(brotli::CompressorWriter::new(
                Vec::new(),
                4096,
                5,
                22,
            ))),
            _ => return 0,
        }
    } else {
        match format.as_str() {
            "gzip" => CodecKind::GzipDec(GzipStreamDecoder::new()),
            "deflate" => CodecKind::ZlibDec {
                dec: Decompress::new(true),
                finished: false,
            },
            "deflate-raw" => CodecKind::RawDec {
                dec: Decompress::new(false),
                finished: false,
            },
            "brotli" => CodecKind::BrotliDec {
                state: Box::new(brotli::BrotliState::new(
                    brotli::HeapAlloc::<u8>::default(),
                    brotli::HeapAlloc::<u32>::default(),
                    brotli::HeapAlloc::<brotli::HuffmanCode>::default(),
                )),
                finished: false,
            },
            _ => return 0,
        }
    };
    loop {
        reg.next_id = if reg.next_id >= i32::MAX - 1 {
            1
        } else {
            reg.next_id + 1
        };
        if !reg.handles.contains_key(&reg.next_id) {
            break;
        }
    }
    let id = reg.next_id;
    reg.handles.insert(id, CodecEntry { kind, total_out: 0 });
    id
}

/// Feed a base64 chunk into codec `id` (`finish == false` for `transform()`,
/// `finish == true` for `flush()`).
///
/// Return encoding:
/// - `"ok:<b64>"` — succeeded; enqueue decoded bytes when `<b64>` is non-empty.
/// - `"ea:<b64>"` — valid output produced, followed by trailing junk after
///   stream end; caller must enqueue `<b64>` (if non-empty) then throw TypeError.
/// - `""` — fatal codec error; caller must throw TypeError.
#[diting_op]
#[string]
pub(super) fn op_codec_step(
    state: &OpState,
    id: i32,
    #[string] data_b64: String,
    finish: bool,
) -> String {
    if data_b64.len() > MAX_INFLATE_IN_B64 {
        return String::new();
    }
    let gs_rc = state.borrow::<SharedState>().clone();
    let gs = gs_rc.borrow();
    let mut reg = gs.codecs.borrow_mut();

    let raw = if data_b64.is_empty() {
        Vec::new()
    } else {
        match base64::engine::general_purpose::STANDARD.decode(&data_b64) {
            Ok(v) => v,
            Err(_) => {
                reg.handles.remove(&id);
                return String::new();
            }
        }
    };

    let outcome = if finish {
        let Some(mut entry) = reg.handles.remove(&id) else {
            return String::new();
        };
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match entry.kind {
            CodecKind::GzipEnc(mut enc) => {
                if !raw.is_empty() && enc.write_all(&raw).is_err() {
                    return StepOutcome::Err;
                }
                match enc.finish() {
                    Ok(mut v) => take_and_check_budget(&mut v, &mut entry.total_out)
                        .map(StepOutcome::Ok)
                        .unwrap_or(StepOutcome::Err),
                    Err(_) => StepOutcome::Err,
                }
            }
            CodecKind::ZlibEnc(mut enc) => {
                if !raw.is_empty() && enc.write_all(&raw).is_err() {
                    return StepOutcome::Err;
                }
                match enc.finish() {
                    Ok(mut v) => take_and_check_budget(&mut v, &mut entry.total_out)
                        .map(StepOutcome::Ok)
                        .unwrap_or(StepOutcome::Err),
                    Err(_) => StepOutcome::Err,
                }
            }
            CodecKind::RawEnc(mut enc) => {
                if !raw.is_empty() && enc.write_all(&raw).is_err() {
                    return StepOutcome::Err;
                }
                match enc.finish() {
                    Ok(mut v) => take_and_check_budget(&mut v, &mut entry.total_out)
                        .map(StepOutcome::Ok)
                        .unwrap_or(StepOutcome::Err),
                    Err(_) => StepOutcome::Err,
                }
            }
            CodecKind::BrotliEnc(mut enc) => {
                if !raw.is_empty() && enc.write_all(&raw).is_err() {
                    return StepOutcome::Err;
                }
                let mut v = enc.into_inner();
                take_and_check_budget(&mut v, &mut entry.total_out)
                    .map(StepOutcome::Ok)
                    .unwrap_or(StepOutcome::Err)
            }
            CodecKind::GzipDec(mut dec) => dec.step(&raw, true, &mut entry.total_out),
            CodecKind::ZlibDec {
                mut dec,
                mut finished,
            } => step_flate_decompress(&mut dec, &mut finished, &raw, true, &mut entry.total_out),
            CodecKind::RawDec {
                mut dec,
                mut finished,
            } => step_flate_decompress(&mut dec, &mut finished, &raw, true, &mut entry.total_out),
            CodecKind::BrotliDec {
                mut state,
                mut finished,
            } => {
                step_brotli_decompress(&mut state, &mut finished, &raw, true, &mut entry.total_out)
            }
        }))
        .unwrap_or(StepOutcome::Err)
    } else {
        let Some(entry) = reg.handles.get_mut(&id) else {
            return String::new();
        };
        let res =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match &mut entry.kind {
                CodecKind::GzipEnc(enc) => {
                    if !raw.is_empty() && enc.write_all(&raw).is_err() {
                        return StepOutcome::Err;
                    }
                    take_and_check_budget(enc.get_mut(), &mut entry.total_out)
                        .map(StepOutcome::Ok)
                        .unwrap_or(StepOutcome::Err)
                }
                CodecKind::ZlibEnc(enc) => {
                    if !raw.is_empty() && enc.write_all(&raw).is_err() {
                        return StepOutcome::Err;
                    }
                    take_and_check_budget(enc.get_mut(), &mut entry.total_out)
                        .map(StepOutcome::Ok)
                        .unwrap_or(StepOutcome::Err)
                }
                CodecKind::RawEnc(enc) => {
                    if !raw.is_empty() && enc.write_all(&raw).is_err() {
                        return StepOutcome::Err;
                    }
                    take_and_check_budget(enc.get_mut(), &mut entry.total_out)
                        .map(StepOutcome::Ok)
                        .unwrap_or(StepOutcome::Err)
                }
                CodecKind::BrotliEnc(enc) => {
                    if !raw.is_empty() && enc.write_all(&raw).is_err() {
                        return StepOutcome::Err;
                    }
                    take_and_check_budget(enc.get_mut(), &mut entry.total_out)
                        .map(StepOutcome::Ok)
                        .unwrap_or(StepOutcome::Err)
                }
                CodecKind::GzipDec(dec) => dec.step(&raw, false, &mut entry.total_out),
                CodecKind::ZlibDec { dec, finished } => {
                    step_flate_decompress(dec, finished, &raw, false, &mut entry.total_out)
                }
                CodecKind::RawDec { dec, finished } => {
                    step_flate_decompress(dec, finished, &raw, false, &mut entry.total_out)
                }
                CodecKind::BrotliDec { state, finished } => {
                    step_brotli_decompress(state, finished, &raw, false, &mut entry.total_out)
                }
            }))
            .unwrap_or(StepOutcome::Err);
        if matches!(res, StepOutcome::Err | StepOutcome::ErrAfter(_)) {
            reg.handles.remove(&id);
        }
        res
    };

    match outcome {
        StepOutcome::Ok(bytes) => {
            if bytes.is_empty() {
                "ok:".to_string()
            } else {
                format!(
                    "ok:{}",
                    base64::engine::general_purpose::STANDARD.encode(&bytes)
                )
            }
        }
        StepOutcome::ErrAfter(bytes) => {
            if bytes.is_empty() {
                "ea:".to_string()
            } else {
                format!(
                    "ea:{}",
                    base64::engine::general_purpose::STANDARD.encode(&bytes)
                )
            }
        }
        StepOutcome::Err => String::new(),
    }
}

/// Legacy stateless inflate op kept for backwards compatibility.
#[diting_op]
#[string]
pub(super) fn op_inflate(
    state: &OpState,
    #[string] format: String,
    #[string] data_b64: String,
) -> String {
    let _ = state;
    if data_b64.len() > MAX_INFLATE_IN_B64 {
        return String::new();
    }
    std::panic::catch_unwind(|| {
        let raw = match base64::engine::general_purpose::STANDARD.decode(data_b64) {
            Ok(v) => v,
            Err(_) => return String::new(),
        };
        let mut out = Vec::new();
        let read = match format.as_str() {
            "gzip" => GzDecoder::new(&raw[..])
                .take(MAX_CODEC_OUT + 1)
                .read_to_end(&mut out),
            "deflate" => ZlibDecoder::new(&raw[..])
                .take(MAX_CODEC_OUT + 1)
                .read_to_end(&mut out),
            "deflate-raw" => DeflateDecoder::new(&raw[..])
                .take(MAX_CODEC_OUT + 1)
                .read_to_end(&mut out),
            _ => return String::new(),
        };
        match read {
            Ok(n) if (n as u64) <= MAX_CODEC_OUT => {
                base64::engine::general_purpose::STANDARD.encode(&out)
            }
            _ => String::new(),
        }
    })
    .unwrap_or_default()
}
