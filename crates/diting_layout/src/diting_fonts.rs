//! Bundled CJK font supply (render claim batch 3c).
//!
//! `/screenshot` used to depend on the server having `fonts-noto-cjk`
//! installed — same environment dependency that leaves upstream
//! obscura-render unable to draw Chinese at all. This module embeds a
//! Noto Sans SC subset (OFL — see diting_fonts/OFL.txt) at wght 400/700
//! covering full GB2312 (6763 Han) + ASCII + the common non-GB2312 symbol
//! blocks (Latin-1, General Punctuation, Arrows, Geometric/Misc Symbols,
//! Dingbats — the ·/—/✓ tail GB2312's codec omits), and feeds the diting
//! layout/paint stack via [`font_book`]. (The retired blitz reference
//! pipeline used to consume these bytes through a parley FontContext —
//! deleted 2026-11-06 with the pipeline itself.)
//!
//! The mono batch adds a third bundled face: Noto Sans Mono (OFL), instanced
//! at wght 400 and subset to ASCII/Latin-1/punctuation/arrows/box-drawing —
//! the face behind `font-family: monospace` runs (UA: code/kbd/samp/tt/pre).
//! Its every advance is a fixed 600/1000 = 0.6em, exactly Chrome's default
//! monospace, where the proportional CJK pair measured ~0.5em. Regenerate
//! with `scripts/make_font_bundle.py` (CJK pair) and `scripts/make_mono_bundle.py`
//! (mono face).

use std::sync::Arc;

use crate::FaceBytes;
use crate::text::FontBook;

static REGULAR: &[u8] = include_bytes!("diting_fonts/diting-cjk-regular.ttf");
static BOLD: &[u8] = include_bytes!("diting_fonts/diting-cjk-bold.ttf");

/// Directory font supply (obscura#992 absorption): `--font-dir <PATH>` or
/// `DITING_FONT_DIR` appends every .ttf/.otf/.ttc in a directory as
/// tail fallback faces. Chars outside the bundled pair — Korean, Thai,
/// Arabic, vendor Han variants — resolve through them via the normal
/// per-char cascade; chars the bundle already covers keep bundle rendering,
/// because appended faces are coverage tails, not named-family overrides
/// (the diting stack doesn't route families). Dir faces precede the
/// host's script faces (#51) and the platform emoji: user intent beats
/// auto-detection, and the emoji strike carries no text-script glyphs.
/// Absent dir, unreadable files and unparseable faces all drop silently —
/// the exact pre-knob posture.
static FONT_DIR: std::sync::RwLock<Option<std::ffi::OsString>> = std::sync::RwLock::new(None);

/// Wire the `--font-dir` CLI flag (main.rs, parsed before server boot; the
/// book is built lazily on first render, after this). Accepts a single
/// directory or a platform path list (`:` on Unix, `;` on Windows).
pub fn set_font_dir(dir: Option<&str>) {
    if let Ok(mut slot) = FONT_DIR.write() {
        *slot = dir.map(std::ffi::OsString::from);
    }
}

fn font_dir() -> Option<std::ffi::OsString> {
    FONT_DIR
        .read()
        .ok()
        .and_then(|slot| slot.clone())
        .or_else(|| std::env::var_os("DITING_FONT_DIR"))
}

fn cjk_font_face() -> Option<FaceBytes> {
    let raw = std::env::var_os("DITING_CJK_FONT")?;
    if raw.is_empty() {
        return None;
    }
    let path = std::path::PathBuf::from(raw);
    FaceBytes::map_file(&path).or_else(|| std::fs::read(&path).ok().map(FaceBytes::Owned))
}

/// Every loadable font file across one or more directories specified by
/// `DITING_FONT_DIR` / `--font-dir` (split via [`std::env::split_paths`]),
/// preserving listed directory priority order and sorting paths within each
/// directory.
fn faces_in_dirs(spec: &std::ffi::OsStr) -> Vec<FaceBytes> {
    let mut out = Vec::new();
    for dir in std::env::split_paths(spec) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        out.extend(faces_in_dir(&dir));
    }
    out
}

/// Every loadable font file in `dir`, sorted by path so the same directory
/// always yields the same face order — and therefore the same book
/// fingerprint, which is the raster cache's identity.
fn faces_in_dir(dir: &std::path::Path) -> Vec<FaceBytes> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<std::path::PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            matches!(
                p.extension()
                    .and_then(|e| e.to_str())
                    .map(|s| s.to_ascii_lowercase())
                    .as_deref(),
                Some("ttf" | "otf" | "ttc")
            )
        })
        .collect();
    paths.sort();
    paths
        .into_iter()
        .filter_map(|p| {
            // Prefer read-only mmap so untouched pages stay off anonymous heap;
            // fall back to heap read when mapping is unsupported.
            FaceBytes::map_file(&p).or_else(|| std::fs::read(&p).ok().map(FaceBytes::Owned))
        })
        .collect()
}

/// The monospace face (mono batch) — see the module docs. Single-weight:
/// bold mono runs shape the same face, and CJK in a mono run falls through
/// to the pair above per-character.
static MONO: &[u8] = include_bytes!("diting_fonts/diting-mono-regular.ttf");

pub(crate) fn bundled_regular_bytes() -> &'static [u8] {
    REGULAR
}

pub(crate) fn bundled_mono_bytes() -> &'static [u8] {
    MONO
}

/// The same bundle as a [`FontBook`] for the diting layout/paint stack,
/// with the monospace face installed (mono batch) and the platform's
/// color-emoji face (when present) appended as a single-weight fallback —
/// the same posture browsers take: the emoji font has no bold variant, and
/// chars the primary pair lacks resolve through it.
///
/// Cached in a `OnceLock`: the book used to be re-parsed per call (the
/// video pump carried its own copy for exactly that reason), and since the
/// raster cache (#399) keys on the book's face fingerprint, constructing
/// the book once per process also computes that hash once.
pub fn font_book() -> Arc<FontBook> {
    static BOOK: std::sync::OnceLock<Arc<FontBook>> = std::sync::OnceLock::new();
    BOOK.get_or_init(|| {
        let mut dir_faces = font_dir().map(|d| faces_in_dirs(&d)).unwrap_or_default();
        if let Some(cjk) = cjk_font_face() {
            dir_faces.push(cjk);
        }
        build_book(dir_faces)
    })
    .clone()
}

/// The production construction, parameterized over the dir faces so the
/// font-dir tests can drive it without touching process-global state.
fn build_book(dir_faces: Vec<FaceBytes>) -> Arc<FontBook> {
    let book = FontBook::from_pairs(
        FaceBytes::from_static(REGULAR),
        FaceBytes::from_static(BOLD),
    )
    .expect("bundled CJK fonts parse (regenerate via scripts/make_font_bundle.py)")
    .with_mono(FaceBytes::from_static(MONO));
    // Tail order is the cascade order: dir faces (user intent), then the
    // host's script faces (#51), then emoji — the emoji strike carries no
    // text glyphs, so it must lose every race it shouldn't win.
    let mut fallbacks = dir_faces;
    fallbacks.extend(platform_script_fonts());
    if let Some(emoji) = platform_emoji_font() {
        fallbacks.push(emoji);
    }
    if fallbacks.is_empty() {
        Arc::new(book)
    } else {
        Arc::new(book.with_fallback_faces(fallbacks))
    }
}

/// Best-effort read of the host's color-emoji font (emoji batch): the
/// bundled pair carries no emoji glyphs, and shipping Apple/Noto emoji
/// bytes in-binary is both a size and a licensing question we don't need
/// to answer — every platform a screenshot server runs on already ships
/// one. `None` (file absent / unreadable) is the graceful pre-emoji
/// behavior: runs stay .notdef exactly as before, no feature regression.
///
/// `pub(crate)` for the gated raster tests, which skip when it returns
/// `None` (a font-less CI container must stay green).
pub(crate) fn platform_emoji_font() -> Option<FaceBytes> {
    #[cfg(target_os = "macos")]
    const CANDIDATES: &[&str] = &["/System/Library/Fonts/Apple Color Emoji.ttc"];
    #[cfg(all(unix, not(target_os = "macos")))]
    const CANDIDATES: &[&str] = &[
        "/usr/share/fonts/truetype/noto/NotoColorEmoji.ttf",
        "/usr/share/fonts/noto-color-emoji/NotoColorEmoji.ttf",
        "/usr/share/fonts/truetype/google-noto-color-emoji/NotoColorEmoji.ttf",
        "/usr/share/fonts/google-noto-color-emoji/NotoColorEmoji.ttf",
        "/usr/local/share/fonts/NotoColorEmoji.ttf",
        "/usr/share/fonts/TwemojiMozilla.ttf",
        "/system/fonts/NotoColorEmoji.ttf",
    ];
    #[cfg(target_os = "windows")]
    const CANDIDATES: &[&str] = &[r"C:\Windows\Fonts\seguiemj.ttf"];

    // Mapped, not read: Apple's file is 183 MB and a page touches a sliver.
    CANDIDATES
        .iter()
        .find_map(|path| FaceBytes::map_file(std::path::Path::new(path)))
}

/// Host script faces (#51): one row per script the bundled GB2312 pair
/// carries no glyphs for, with ordered candidate paths — first readable
/// file wins, a row whose files are all absent drops silently (the
/// `platform_emoji_font` posture). macOS names the faces per script
/// (Kailasa Tibetan, Thonburi Thai, …) and Helvetica carries the
/// Cyrillic/Greek tail the subset omits; Linux rows are Debian's noto
/// packaging, where the unified NotoSansCJK ttc's face 0 is the JP cut
/// (it claims the Japanese slot by name token, as the KR/TC ttcs claim
/// theirs). Windows keeps the emoji-only posture.
///
/// macOS has no dedicated Japanese face in the system set: kana ride the
/// bundled pair and a ja page renders SC-shaped ideographs until a ja
/// face arrives via `--font-dir` — the one script left to the knob.
#[cfg(target_os = "macos")]
const SCRIPT_FONT_TABLE: &[(&str, &[&str])] = &[
    ("ko", &["/System/Library/Fonts/AppleSDGothicNeo.ttc"]),
    ("th", &["/System/Library/Fonts/Supplemental/Thonburi.ttc"]),
    ("bo", &["/System/Library/Fonts/Kailasa.ttc"]),
    (
        "hi",
        &[
            "/System/Library/Fonts/Kohinoor.ttc",
            "/System/Library/Fonts/Supplemental/Devanagari Sangam MN.ttc",
        ],
    ),
    ("ar", &["/System/Library/Fonts/GeezaPro.ttc"]),
    ("he", &["/System/Library/Fonts/ArialHB.ttc"]),
    ("km", &["/System/Library/Fonts/Supplemental/Khmer MN.ttc"]),
    ("lo", &["/System/Library/Fonts/Supplemental/Lao MN.ttc"]),
    ("my", &["/System/Library/Fonts/NotoSansMyanmar.ttc"]),
    (
        "tale",
        &["/System/Library/Fonts/Supplemental/NotoSansTaiLe-Regular.ttf"],
    ),
    ("cyrl", &["/System/Library/Fonts/Helvetica.ttc"]),
];
#[cfg(all(unix, not(target_os = "macos")))]
const SCRIPT_FONT_TABLE: &[(&str, &[&str])] = &[
    (
        "ja",
        &[
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
            "/usr/local/share/fonts/NotoSansCJK-Regular.ttc",
            "/system/fonts/NotoSansCJK-Regular.ttc",
        ],
    ),
    (
        "ko",
        &["/usr/share/fonts/opentype/noto/NotoSansKR-Regular.ttc"],
    ),
    (
        "tc",
        &["/usr/share/fonts/opentype/noto/NotoSansTC-Regular.ttc"],
    ),
    (
        "th",
        &["/usr/share/fonts/truetype/noto/NotoSansThai-Regular.ttf"],
    ),
    (
        "bo",
        &[
            "/usr/share/fonts/truetype/noto/NotoSerifTibetan-Regular.ttf",
            "/usr/share/fonts/truetype/noto/NotoSansTibetan-Regular.ttf",
        ],
    ),
    (
        "hi",
        &["/usr/share/fonts/truetype/noto/NotoSansDevanagari-Regular.ttf"],
    ),
    (
        "ar",
        &["/usr/share/fonts/truetype/noto/NotoSansArabic-Regular.ttf"],
    ),
    (
        "km",
        &["/usr/share/fonts/truetype/noto/NotoSansKhmer-Regular.ttf"],
    ),
    (
        "lo",
        &["/usr/share/fonts/truetype/noto/NotoSansLao-Regular.ttf"],
    ),
    (
        "my",
        &["/usr/share/fonts/truetype/noto/NotoSansMyanmar-Regular.ttf"],
    ),
];

/// The [`SCRIPT_FONT_TABLE`] rows as mapped fallback faces. Faces are
/// mapped, not read, and the fingerprint hashes the (path, len, mtime)
/// ident — no face faults its pages until a page actually shapes from it,
/// so a full table costs table-dir parses at book build and nothing after.
pub(crate) fn platform_script_fonts() -> Vec<FaceBytes> {
    #[cfg(not(any(target_os = "macos", unix)))]
    {
        Vec::new()
    }
    #[cfg(any(target_os = "macos", unix))]
    {
        SCRIPT_FONT_TABLE
            .iter()
            .filter_map(|(_, cands)| {
                cands
                    .iter()
                    .find_map(|path| FaceBytes::map_file(std::path::Path::new(path)))
            })
            .collect()
    }
}

/// First existing candidate path of `script`'s row — the test-side
/// presence gate over the exact table the supply reads (the emoji-test
/// posture: skip when the platform supplies no face, bite when it does
/// and the book won't paint).
#[cfg(test)]
fn script_face_present(script: &str) -> Option<&'static str> {
    #[cfg(not(any(target_os = "macos", unix)))]
    {
        let _ = script;
        None
    }
    #[cfg(any(target_os = "macos", unix))]
    {
        SCRIPT_FONT_TABLE
            .iter()
            .find(|(s, _)| *s == script)?
            .1
            .iter()
            .find(|p| std::path::Path::new(p).exists())
            .copied()
    }
}

/// The bundled pair as owned bytes — the raster-cache tests in
/// `diting_layout::text` build sibling `FontBook`s from them (fingerprint
/// isolation: same bytes = another instance, swapped = a different set).
#[cfg(test)]
pub(crate) fn bundled_pair_for_tests() -> (Vec<u8>, Vec<u8>) {
    (REGULAR.to_vec(), BOLD.to_vec())
}

/// The bundled mono face as owned bytes — the raster-cache tests in
/// `diting_layout::text` build a mono-carrying sibling `FontBook` from it
/// (key separation + the fixed-advance contract).
#[cfg(test)]
pub(crate) fn bundled_mono_for_tests() -> Vec<u8> {
    MONO.to_vec()
}

/// Test fixture for the font-dir supply: the mono face subset to one glyph
/// with its cmap remapped to U+E000 (private use — outside every bundled
/// subset's coverage), so a dir face demonstrably carrying a char the
/// bundled pair lacks is deterministic on every host. Regenerate with
/// fontTools: subset diting-mono-regular.ttf to U+0041, then replace the
/// cmap entry with {U+E000: "A"}.
#[cfg(test)]
const TEST_FALLBACK_FACE: &[u8] = include_bytes!("diting_fonts/test-fallback-face.ttf");

#[cfg(test)]
mod tests {
    use super::*;

    /// GB2312 coverage spot check through the REAL consumption path
    /// (advance + raster, not a cmap table dump): every full-width Han
    /// glyph must advance exactly one em and actually paint ink. A char
    /// missing from the subset would .notdef — whose 1em advance passes
    /// width asserts while the raster stays empty (the batch-3b lesson),
    /// so the ink check is the one that bites.
    #[test]
    fn bundle_cjk_coverage_paints() {
        let book = font_book();
        let sample = "国庆节快乐浏览器引擎字体渲染简体汉字上海北京深圳杭州";
        for ch in sample.chars() {
            let w = book.advance_width(&ch.to_string(), 20.0, false, false, None);
            assert!((w - 20.0).abs() < 0.05, "{ch}: advance {w} (want one em)");
        }
        let raster = book.rasterize(
            "汉字渲染",
            24.0,
            false,
            [0, 0, 0, 255],
            24.0 * 1.2,
            false,
            None,
        );
        assert!(raster.ink_bbox().is_some(), "bundle raster must have ink");
    }

    /// Symbol-coverage counterpart of [`bundle_cjk_coverage_paints`]: the
    /// non-GB2312 punctuation/symbol tail (·/—/✓/→/●/★/…) that GB2312's codec
    /// omits — the diting-font-fallback-gap. Each must paint real ink, not
    /// .notdef (whose empty raster is what a coverage miss would produce; the
    /// 1em-advance check is blind to it, so ink is the test that bites).
    #[test]
    fn bundle_symbol_coverage_paints() {
        let book = font_book();
        let sample = "·—–…✓→←↑↓●○◆◇■□▲△▼▽★☆";
        for ch in sample.chars() {
            let raster = book.rasterize(
                &ch.to_string(),
                24.0,
                false,
                [0, 0, 0, 255],
                24.0 * 1.2,
                false,
                None,
            );
            assert!(
                raster.ink_bbox().is_some(),
                "{ch} (U+{:04X}) must have ink",
                ch as u32
            );
        }
    }

    /// Emoji fallback (emoji batch): with a platform emoji font present, a
    /// char the primary pair lacks must resolve through the fallback face —
    /// colored RGBA ink from the embedded bitmap strike, not a mono .notdef
    /// box — and measure/paint must agree on the mixed run's advance (the
    /// segmentation is shared by construction). Skipped when the host ships
    /// no emoji font: a font-less CI container keeps the graceful posture.
    #[test]
    fn emoji_fallback_paints_color_ink() {
        if platform_emoji_font().is_none() {
            eprintln!("skipping: no platform emoji font on this host");
            return;
        }
        let book = font_book();
        assert!(
            book.has_fallbacks(),
            "the emoji face must load as a fallback"
        );

        let adv_cjk = book.advance_width("字字", 24.0, false, false, None);
        let adv_mixed = book.advance_width("字🚀字", 24.0, false, false, None);
        assert!(
            adv_mixed > adv_cjk + 4.0,
            "the emoji must contribute its own advance: {adv_mixed} vs {adv_cjk}"
        );

        let raster = book.rasterize("🚀", 24.0, false, [0, 0, 0, 255], 24.0 * 1.2, false, None);
        assert!(raster.ink_bbox().is_some(), "the emoji must have ink");
        let colored = raster
            .data
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| {
                p[3] > 128
                    && (p[0] as i32 - p[1] as i32)
                        .abs()
                        .max((p[1] as i32 - p[2] as i32).abs())
                        > 32
            })
            .count();
        assert!(
            colored > 20,
            "emoji ink must come from the colored bitmap strike, not a mono glyph ({colored} px)"
        );

        // The wrapped painter shares the segmentation: a mixed line wraps and
        // both the CJK and the emoji halves paint.
        let wrapped = book.rasterize_wrapped(
            "文字🚀文字",
            24.0,
            false,
            [0, 0, 0, 255],
            60.0,
            24.0 * 1.2,
            false,
            0.0,
            None,
            diting_css::WhiteSpace::Normal,
            false,
            None,
            None,
        );
        assert!(
            wrapped.ink_bbox().is_some(),
            "wrapped mixed run must have ink"
        );
    }

    /// The production wiring (mono batch): the real book carries the mono
    /// face, so ASCII in a mono run shapes at Noto Sans Mono's fixed 0.6em
    /// advance — Chrome's Courier parity, the gap the vertical-align batch
    /// measured at ~0.5em on the proportional pair — while the same run with
    /// mono=false keeps the proportional pair.
    #[test]
    fn bundled_mono_face_routes_ascii() {
        let book = font_book();
        let mono = book.advance_width("0000000000", 20.0, false, true, None);
        assert!(
            (mono - 120.0).abs() < 0.01,
            "10 × 0.6em = 120px, got {mono}"
        );
        let sans = book.advance_width("0000000000", 20.0, false, false, None);
        assert!(
            (sans - mono).abs() > 1.0,
            "proportional digits differ from mono ({sans} vs {mono})"
        );
        let mono_raster = book.rasterize("code()", 20.0, false, [0, 0, 0, 255], 24.0, true, None);
        assert!(mono_raster.ink_bbox().is_some(), "a mono run must paint");
    }

    /// The font-dir supply (obscura#992 absorption): .ttf entries load in
    /// sorted path order, non-font extensions and unreadable entries (the
    /// "c.ttf" directory) drop, and a loaded face demonstrably carries a
    /// char the bundled pair lacks — the fixture face maps U+E000 (private
    /// use, outside every bundled subset) to a 0.6em glyph, so the advance
    /// flips from the primary .notdef to the fallback's fixed 0.6em once
    /// the dir face is in the book.
    #[test]
    fn font_dir_faces_load_sorted_and_route() {
        let dir = tempfile::tempdir().expect("tempdir");
        let fixture = TEST_FALLBACK_FACE.to_vec();
        std::fs::write(dir.path().join("a.ttf"), &fixture).unwrap();
        std::fs::write(dir.path().join("b.ttf"), bundled_mono_for_tests()).unwrap();
        std::fs::write(dir.path().join("notes.txt"), b"not a font").unwrap();
        std::fs::create_dir(dir.path().join("c.ttf")).unwrap();

        let faces = faces_in_dir(dir.path());
        assert_eq!(faces.len(), 2, "only loadable font files join");
        assert_eq!(
            &*faces[0],
            fixture.as_slice(),
            "sorted by path: a.ttf first"
        );

        let with_dir = build_book(faces);
        assert!(with_dir.has_fallbacks(), "dir faces joined as fallbacks");
        let routed = with_dir.advance_width("\u{E000}", 20.0, false, false, None);
        assert!(
            (routed - 12.0).abs() < 0.05,
            "U+E000 routes to the dir face (0.6em of 20px = 12, got {routed})"
        );

        // Without the dir face the same char rides the primary .notdef —
        // the routing above is the dir face's doing, not a coverage change.
        let base = build_book(Vec::new());
        let notdef = base.advance_width("\u{E000}", 20.0, false, false, None);
        assert!(
            (notdef - routed).abs() > 0.5,
            "base book must not cover U+E000 ({notdef} vs {routed})"
        );
    }

    #[test]
    fn font_dir_multi_directory_loads_in_priority_order() {
        let dir_a = tempfile::tempdir().expect("tempdir a");
        let dir_b = tempfile::tempdir().expect("tempdir b");
        let fixture = TEST_FALLBACK_FACE.to_vec();
        let mono = bundled_mono_for_tests();
        // Deliberately name dir_a's file alphabetically AFTER dir_b's file so
        // directory order (dir_a before dir_b) is proven independent of filename.
        std::fs::write(dir_a.path().join("z.ttf"), &fixture).unwrap();
        std::fs::write(dir_b.path().join("a.ttf"), &mono).unwrap();

        let joined = std::env::join_paths([dir_a.path(), dir_b.path()]).expect("join_paths");
        let faces = faces_in_dirs(&joined);
        assert_eq!(faces.len(), 2, "both directories contribute their fonts");
        assert_eq!(
            &*faces[0],
            fixture.as_slice(),
            "first directory takes priority over second directory"
        );
        assert_eq!(
            &*faces[1],
            mono.as_slice(),
            "second directory follows first directory"
        );

        let book = build_book(faces);
        let routed = book.advance_width("\u{E000}", 20.0, false, false, None);
        assert!(
            (routed - 12.0).abs() < 0.05,
            "U+E000 routes through first dir's fallback face, got {routed}"
        );
    }

    /// The script table (#51): every row whose face this host supplies
    /// must paint its named script through the production book — real ink,
    /// not the empty raster a .notdef coverage miss would leave (the same
    /// bite the emoji and dir-face tests use). Rows without a host face
    /// skip (a font-less CI container stays green); the gate reads the
    /// exact table the supply reads, so a path typo flips this to fail,
    /// not to skip.
    #[test]
    fn script_faces_cover_their_named_scripts() {
        let book = font_book();
        let probes: &[(&str, char)] = &[
            ("ja", 'あ'),
            ("ko", '가'),
            ("tc", '中'),
            ("th", 'ก'),
            ("bo", 'ཀ'),
            ("hi", 'क'),
            ("ar", 'م'),
            ("he", 'א'),
            ("km", 'ក'),
            ("lo", 'ກ'),
            ("my", 'က'),
            ("tale", 'ᥐ'),
            ("cyrl", 'Ж'),
        ];
        for (script, probe) in probes {
            match script_face_present(script) {
                Some(path) => {
                    let raster = book.rasterize(
                        &probe.to_string(),
                        24.0,
                        false,
                        [0, 0, 0, 255],
                        24.0 * 1.2,
                        false,
                        None,
                    );
                    assert!(
                        raster.ink_bbox().is_some(),
                        "{script} face {path} loaded but {probe} (U+{:04X}) paints no ink",
                        *probe as u32
                    );
                }
                None => eprintln!("skipping {script}: no host face"),
            }
        }
    }

    /// The slot-claiming rows (#51): a CJK face only upgrades ja/ko/tc
    /// pages if `face_han_slot` classifies it into that slot — macOS's
    /// Korean row carries no name token ("Apple SD Gothic Neo"), so this
    /// also pins the hang-writing-system fallback on real host bytes; the
    /// Linux noto ttcs claim by name token ("CJK JP" / "KR" / "TC").
    #[test]
    fn script_cjk_rows_claim_their_han_slots() {
        use crate::text::{HanSlot, face_han_slot};
        for (script, want) in [
            ("ja", HanSlot::Japanese),
            ("ko", HanSlot::Korean),
            ("tc", HanSlot::Traditional),
        ] {
            match script_face_present(script) {
                Some(path) => {
                    let face =
                        FaceBytes::map_file(std::path::Path::new(path)).expect("present path maps");
                    let got = face_han_slot(&face);
                    assert_eq!(
                        got,
                        Some(want),
                        "{script} face {path} claims {got:?}, want {want:?}"
                    );
                }
                None => eprintln!("skipping {script}: no host face"),
            }
        }
    }

    #[test]
    fn bundled_font_book_is_zero_copy_static() {
        use crate::text::PdfFace;
        let book = font_book();
        assert!(
            std::ptr::eq(
                book.pdf_face_bytes(PdfFace::Regular).as_ptr(),
                REGULAR.as_ptr()
            ),
            "REGULAR must point directly to static bytes without heap copy"
        );
        assert!(
            std::ptr::eq(book.pdf_face_bytes(PdfFace::Bold).as_ptr(), BOLD.as_ptr()),
            "BOLD must point directly to static bytes without heap copy"
        );
        assert!(
            std::ptr::eq(book.pdf_face_bytes(PdfFace::Mono).as_ptr(), MONO.as_ptr()),
            "MONO must point directly to static bytes without heap copy"
        );
    }
}
