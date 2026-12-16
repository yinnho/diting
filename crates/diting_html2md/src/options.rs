/// Conversion limits and the fallback language for fenced code blocks.
#[derive(Clone, Debug)]
pub struct Options {
    /// Visit nodes at depths `0..max_depth`, with the supplied root at depth 0.
    /// Deeper subtrees are omitted. Set to `usize::MAX` to disable this limit.
    pub max_depth: usize,
    /// Used when neither `<pre>` nor its `<code>` child declares a language.
    pub default_code_language: Option<String>,
    /// Preserve whitespace inside inline code, replacing line endings with spaces.
    pub preformatted_code: bool,
    /// Emit `<span id="..."></span>` HTML anchors for referenced `#fragment` targets.
    pub emit_anchors: bool,
    /// Move fenced code blocks nested in lists/quotes to column 0 (drops the
    /// container prefix so line-start fence parsers can see them).
    pub hoist_fences: bool,
    /// Fold inline `[label](url)` links into numbered reference-style citations
    /// `[label][1]` with a deduplicated `[1]: url` table appended at the bottom.
    pub reference_links: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            max_depth: 1000,
            default_code_language: None,
            preformatted_code: false,
            emit_anchors: true,
            hoist_fences: false,
            reference_links: false,
        }
    }
}
