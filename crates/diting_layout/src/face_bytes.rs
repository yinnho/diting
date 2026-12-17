//! Bytes of one font face: heap-owned, static, or a read-only memory map.
//!
//! A system color-emoji font is huge (Apple Color Emoji is 183 MB) and a page
//! touches a few dozen KB of it. Reading it into a `Vec` made every process
//! that ever saw one emoji hold the whole file; a map keeps only the touched
//! pages resident, as clean file pages the OS can drop under pressure.
//! Bundled `include_bytes!` faces use [`FaceBytes::Static`] so they stay in
//! `.rodata` with zero heap copy.

use std::hash::{Hash, Hasher};
use std::ops::Deref;

pub enum FaceBytes {
    Owned(Vec<u8>),
    /// Zero-copy static bytes (bundled `include_bytes!` fonts in `.rodata`),
    /// avoiding a multi-MiB heap copy per process.
    Static(&'static [u8]),
    /// `ident` stands in for the content in the book fingerprint (hashing a
    /// map would fault the whole file in): path, length and mtime.
    Mapped {
        map: memmap2::Mmap,
        ident: u64,
    },
}

impl FaceBytes {
    /// Wrap static font bytes without copying them onto the heap.
    pub const fn from_static(bytes: &'static [u8]) -> Self {
        FaceBytes::Static(bytes)
    }

    /// Map a font file read-only. `None` when it is absent, empty, non-regular,
    /// or unreadable.
    pub fn map_file(path: &std::path::Path) -> Option<Self> {
        let file = std::fs::File::open(path).ok()?;
        let meta = file.metadata().ok()?;
        if !meta.is_file() || meta.len() == 0 {
            return None;
        }
        // SAFETY: a read-only map of a font file; nothing in this process
        // writes it, and font files are not modified in place.
        let map = unsafe { memmap2::Mmap::map(&file) }.ok()?;
        let mut h = std::collections::hash_map::DefaultHasher::new();
        path.hash(&mut h);
        meta.len().hash(&mut h);
        meta.modified().ok().hash(&mut h);
        Some(FaceBytes::Mapped {
            map,
            ident: h.finish(),
        })
    }
}

impl Deref for FaceBytes {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            FaceBytes::Owned(v) => v,
            FaceBytes::Static(s) => s,
            FaceBytes::Mapped { map, .. } => map,
        }
    }
}

impl From<Vec<u8>> for FaceBytes {
    fn from(v: Vec<u8>) -> Self {
        FaceBytes::Owned(v)
    }
}

impl From<&'static [u8]> for FaceBytes {
    fn from(s: &'static [u8]) -> Self {
        FaceBytes::Static(s)
    }
}

impl Hash for FaceBytes {
    fn hash<H: Hasher>(&self, state: &mut H) {
        match self {
            FaceBytes::Owned(v) => v.hash(state),
            FaceBytes::Static(s) => s.hash(state),
            FaceBytes::Mapped { ident, map } => {
                ident.hash(state);
                map.len().hash(state);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hash_of(face: &FaceBytes) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        face.hash(&mut h);
        h.finish()
    }

    #[test]
    fn static_face_bytes_is_zero_copy_and_hashes_like_owned() {
        static SAMPLE: &[u8] = b"\x00\x01\x00\x00diting-static-font-probe";
        let static_face = FaceBytes::from_static(SAMPLE);
        let owned_face = FaceBytes::from(SAMPLE.to_vec());

        assert_eq!(&*static_face, SAMPLE);
        assert!(
            std::ptr::eq(static_face.as_ptr(), SAMPLE.as_ptr()),
            "Static variant must point directly into static storage without copying"
        );
        assert_eq!(
            hash_of(&static_face),
            hash_of(&owned_face),
            "Static and Owned bytes must produce identical cache fingerprints"
        );
    }

    #[test]
    fn map_file_rejects_directories_and_maps_regular_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert!(
            FaceBytes::map_file(dir.path()).is_none(),
            "directory must not map"
        );
        let empty = dir.path().join("empty.ttf");
        std::fs::write(&empty, b"").unwrap();
        assert!(
            FaceBytes::map_file(&empty).is_none(),
            "empty file must not map"
        );
        let regular = dir.path().join("sample.ttf");
        std::fs::write(&regular, b"OTTO-test-payload").unwrap();
        let mapped = FaceBytes::map_file(&regular).expect("regular file maps");
        assert!(matches!(mapped, FaceBytes::Mapped { .. }));
        assert_eq!(&*mapped, b"OTTO-test-payload");
    }
}
