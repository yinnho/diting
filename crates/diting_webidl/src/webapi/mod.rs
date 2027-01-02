//! Re-exported Chrome 157 static WebIDL truth tables from `diting_webidl_tables`.
//!
//! The pure-data `.rodata` tables now live in the V8-free
//! `diting_webidl_tables` crate so both the V8 binding kernel (`diting_webidl`)
//! and the Yinglong binding kernel (`diting_webidl_yl`) consume the exact same
//! Chrome 157 ground truth without pulling in `v8`.

pub use diting_webidl_tables::{extras_gen, finalize_gen, reflect_gen, tables_gen};
