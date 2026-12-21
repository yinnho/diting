//! Single-source-of-truth file extension → MIME type table shared across
//! `file://` fetches, `<input type="file">`, drag-and-drop, and authoring.

use std::path::Path;

/// Resolve a file extension (case-insensitive, with or without a leading `.`)
/// to its canonical MIME type, or `None` when unknown.
pub fn from_extension_opt(ext: &str) -> Option<&'static str> {
    let clean = ext.trim().trim_start_matches('.').to_ascii_lowercase();
    match clean.as_str() {
        "html" | "htm" => Some("text/html"),
        "css" => Some("text/css"),
        "js" | "mjs" => Some("text/javascript"),
        "json" => Some("application/json"),
        "wasm" => Some("application/wasm"),
        "txt" => Some("text/plain"),
        "md" | "markdown" => Some("text/markdown"),
        "csv" => Some("text/csv"),
        "xml" => Some("application/xml"),
        "pdf" => Some("application/pdf"),
        "zip" => Some("application/zip"),
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "bmp" => Some("image/bmp"),
        "svg" => Some("image/svg+xml"),
        "ico" => Some("image/x-icon"),
        "avif" => Some("image/avif"),
        "heic" => Some("image/heic"),
        "mp4" => Some("video/mp4"),
        "webm" => Some("video/webm"),
        "mov" => Some("video/quicktime"),
        "mp3" => Some("audio/mpeg"),
        "wav" => Some("audio/wav"),
        "m4a" => Some("audio/mp4"),
        _ => None,
    }
}

/// Resolve a file extension to its MIME type, falling back to
/// `"application/octet-stream"`.
#[inline]
pub fn from_extension(ext: &str) -> &'static str {
    from_extension_opt(ext).unwrap_or("application/octet-stream")
}

/// Resolve a filename (e.g. `"photo.jpg"`) to its MIME type, or `None` when
/// there is no known extension.
pub fn from_filename_opt(name: &str) -> Option<&'static str> {
    let (_, ext) = name.rsplit_once('.')?;
    from_extension_opt(ext)
}

/// Resolve a filename to its MIME type, falling back to
/// `"application/octet-stream"`.
#[inline]
pub fn from_filename(name: &str) -> &'static str {
    from_filename_opt(name).unwrap_or("application/octet-stream")
}

/// Resolve a filesystem [`Path`]'s extension to its MIME type, or `None` when
/// there is no known extension.
pub fn from_path_opt(path: &Path) -> Option<&'static str> {
    path.extension()
        .and_then(|e| e.to_str())
        .and_then(from_extension_opt)
}

/// Resolve a filesystem [`Path`]'s extension to its MIME type, falling back to
/// `"application/octet-stream"`.
#[inline]
pub fn from_path(path: &Path) -> &'static str {
    from_path_opt(path).unwrap_or("application/octet-stream")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mime_lookup_covers_common_web_and_media_types() {
        assert_eq!(from_extension("PNG"), "image/png");
        assert_eq!(from_extension(".jpeg"), "image/jpeg");
        assert_eq!(from_extension("mjs"), "text/javascript");
        assert_eq!(from_filename("archive.tar.gz"), "application/octet-stream");
        assert_eq!(from_filename_opt("README.md"), Some("text/markdown"));
        assert_eq!(from_filename_opt("noext"), None);
        assert_eq!(from_path(Path::new("/tmp/a/b.wasm")), "application/wasm");
    }
}
