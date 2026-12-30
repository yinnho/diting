use diting_cssparser::ToCss;
use diting_html5ever::{LocalName, Namespace, ns};
use diting_selectors::attr::{AttrSelectorOperation, CaseSensitivity, NamespaceConstraint};
use diting_selectors::matching::{ElementSelectorFlags, MatchingContext};
use diting_selectors::parser::{self, ParseRelative, SelectorParseErrorKind};
use diting_selectors::{Element, OpaqueElement, SelectorList};
use precomputed_hash::PrecomputedHash;

use crate::tree::{DomTree, NodeData, NodeId};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DitingSelector;

impl parser::SelectorImpl for DitingSelector {
    type ExtraMatchingData<'a> = ();
    type AttrValue = CssString;
    type Identifier = CssIdent;
    type LocalName = CssLocalName;
    type NamespaceUrl = CssNamespace;
    type NamespacePrefix = CssIdent;
    type BorrowedLocalName = CssLocalName;
    type BorrowedNamespaceUrl = CssNamespace;
    type NonTSPseudoClass = PseudoClass;
    type PseudoElement = PseudoElement;
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct CssIdent(pub String);

impl<'a> From<&'a str> for CssIdent {
    fn from(s: &'a str) -> Self {
        CssIdent(s.to_string())
    }
}

impl AsRef<str> for CssIdent {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl ToCss for CssIdent {
    fn to_css<W: std::fmt::Write>(&self, dest: &mut W) -> std::fmt::Result {
        diting_cssparser::serialize_identifier(&self.0, dest)
    }
}

impl PrecomputedHash for CssIdent {
    fn precomputed_hash(&self) -> u32 {
        djb2_hash(self.0.as_bytes())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct CssString(pub String);

impl<'a> From<&'a str> for CssString {
    fn from(s: &'a str) -> Self {
        CssString(s.to_string())
    }
}

impl AsRef<str> for CssString {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl ToCss for CssString {
    fn to_css<W: std::fmt::Write>(&self, dest: &mut W) -> std::fmt::Result {
        diting_cssparser::serialize_string(&self.0, dest)
    }
}

pub(crate) fn djb2_hash(bytes: &[u8]) -> u32 {
    let mut h: u32 = 5381;
    for b in bytes {
        h = h.wrapping_mul(33).wrapping_add(*b as u32);
    }
    h
}

impl PrecomputedHash for CssString {
    fn precomputed_hash(&self) -> u32 {
        djb2_hash(self.0.as_bytes())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CssLocalName(pub LocalName);

impl<'a> From<&'a str> for CssLocalName {
    fn from(s: &'a str) -> Self {
        CssLocalName(LocalName::from(s))
    }
}

impl ToCss for CssLocalName {
    fn to_css<W: std::fmt::Write>(&self, dest: &mut W) -> std::fmt::Result {
        diting_cssparser::serialize_identifier(&self.0, dest)
    }
}

impl PrecomputedHash for CssLocalName {
    fn precomputed_hash(&self) -> u32 {
        self.0.precomputed_hash()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct CssNamespace(pub Namespace);

impl PrecomputedHash for CssNamespace {
    fn precomputed_hash(&self) -> u32 {
        self.0.precomputed_hash()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PseudoClass {
    Hover,
    Active,
    Focus,
    FocusVisible,
    FocusWithin,
    Enabled,
    Disabled,
    Checked,
    Indeterminate,
    Link,
    Visited,
    Root,
    ReadOnly,
    ReadWrite,
    /// #333: `details[open]` / `dialog[open]` — the static-DOM face of the
    /// Selectors-4 state pseudo-class (open pickers are not modelled, same
    /// posture as :hover before the interaction layer landed).
    Open,
    /// HTML Popover API `:popover-open` state pseudo-class.
    PopoverOpen,
    /// WebMCP declarative tool execution: the form being driven by an agent.
    ToolFormActive,
    /// WebMCP declarative tool execution: the submit button being driven.
    ToolSubmitActive,
    /// HTML Living Standard §4.13.6 `:defined` custom-element state pseudo-class.
    Defined,
    /// #333: `:dir(<ident>)` — resolved directionality (`ltr`/`rtl` ASCII CI;
    /// any other valid CSS `<ident>` parses validly and matches nothing).
    Dir(String),
    /// The element indicated by the document URL's fragment.
    Target,
    /// CSS Selectors Level 4 §14.3.7 / HTML §4.15.3 `:placeholder-shown`.
    PlaceholderShown,
    /// HTML §4.15.3 `:required`.
    Required,
    /// HTML §4.15.3 `:optional`.
    Optional,
    /// HTML §4.15.3 `:default`.
    Default,
    /// HTML §4.15.3 `:autofill` / `:-webkit-autofill`.
    Autofill,
    /// CSS Scoping `:host-context(<compound-selector>)`.
    HostContext(Box<SelectorList<DitingSelector>>),
    /// HTML §4.13.6 / CSS Selectors 4 `:state(<ident>)`.
    State(String),
    /// HTML §4.15.3 `:valid` / `:invalid`.
    Valid,
    Invalid,
    /// HTML §4.15.3 / CSS Selectors 4 `:user-valid` / `:user-invalid`.
    UserValid,
    UserInvalid,
    /// CSS Selectors 4 §7.2 `:lang(...)`.
    Lang(Vec<String>),
    /// CSS Selectors 4 §14.3.2 `:modal` (`<dialog>` opened via `showModal()`).
    Modal,
    /// Internal rewrite target for `:host:has(...)` shadow-tree relative selectors.
    HostHas(String),
    /// CSS Selectors 5 `:heading` (`None`) and `:heading(<integer>#)` (`Some(levels)`).
    Heading(Option<Vec<i32>>),
    /// CSS Selectors 4 §14.3.6 / HTML §4.15.3 `:in-range` / `:out-of-range`.
    InRange,
    OutOfRange,
    /// CSS Selectors 4 / Fullscreen API `:fullscreen` & `:picture-in-picture`.
    Fullscreen,
    PictureInPicture,
    /// CSS Selectors 4 media playback / loading / sound state pseudo-classes.
    Playing,
    Paused,
    Seeking,
    Buffering,
    Stalled,
    Muted,
    VolumeLocked,
}

impl parser::NonTSPseudoClass for PseudoClass {
    fn is_active_or_hover(&self) -> bool {
        matches!(self, PseudoClass::Hover | PseudoClass::Active)
    }

    fn is_user_action_state(&self) -> bool {
        matches!(
            self,
            PseudoClass::Hover
                | PseudoClass::Active
                | PseudoClass::Focus
                | PseudoClass::FocusVisible
                | PseudoClass::FocusWithin
        )
    }
}

impl ToCss for PseudoClass {
    fn to_css<W: std::fmt::Write>(&self, dest: &mut W) -> std::fmt::Result {
        match self {
            PseudoClass::Hover => dest.write_str(":hover"),
            PseudoClass::Active => dest.write_str(":active"),
            PseudoClass::Focus => dest.write_str(":focus"),
            PseudoClass::FocusVisible => dest.write_str(":focus-visible"),
            PseudoClass::FocusWithin => dest.write_str(":focus-within"),
            PseudoClass::Enabled => dest.write_str(":enabled"),
            PseudoClass::Disabled => dest.write_str(":disabled"),
            PseudoClass::Checked => dest.write_str(":checked"),
            PseudoClass::Indeterminate => dest.write_str(":indeterminate"),
            PseudoClass::Link => dest.write_str(":link"),
            PseudoClass::Visited => dest.write_str(":visited"),
            PseudoClass::Root => dest.write_str(":root"),
            PseudoClass::ReadOnly => dest.write_str(":read-only"),
            PseudoClass::ReadWrite => dest.write_str(":read-write"),
            PseudoClass::Open => dest.write_str(":open"),
            PseudoClass::PopoverOpen => dest.write_str(":popover-open"),
            PseudoClass::ToolFormActive => dest.write_str(":tool-form-active"),
            PseudoClass::ToolSubmitActive => dest.write_str(":tool-submit-active"),
            PseudoClass::Defined => dest.write_str(":defined"),
            PseudoClass::Dir(dir) => {
                dest.write_str(":dir(")?;
                diting_cssparser::serialize_identifier(dir, dest)?;
                dest.write_str(")")
            }
            PseudoClass::Target => dest.write_str(":target"),
            PseudoClass::PlaceholderShown => dest.write_str(":placeholder-shown"),
            PseudoClass::Required => dest.write_str(":required"),
            PseudoClass::Optional => dest.write_str(":optional"),
            PseudoClass::Default => dest.write_str(":default"),
            PseudoClass::Autofill => dest.write_str(":autofill"),
            PseudoClass::HostContext(list) => {
                dest.write_str(":host-context(")?;
                list.to_css(dest)?;
                dest.write_str(")")
            }
            PseudoClass::State(name) => {
                dest.write_str(":state(")?;
                dest.write_str(name)?;
                dest.write_str(")")
            }
            PseudoClass::Valid => dest.write_str(":valid"),
            PseudoClass::Invalid => dest.write_str(":invalid"),
            PseudoClass::UserValid => dest.write_str(":user-valid"),
            PseudoClass::UserInvalid => dest.write_str(":user-invalid"),
            PseudoClass::Lang(ranges) => crate::selector_lang::write_lang_css(ranges, dest),
            PseudoClass::Modal => dest.write_str(":modal"),
            PseudoClass::HostHas(raw) => {
                dest.write_str(":has(")?;
                dest.write_str(raw)?;
                dest.write_str(")")
            }
            PseudoClass::Heading(None) => dest.write_str(":heading"),
            PseudoClass::Heading(Some(levels)) => {
                dest.write_str(":heading(")?;
                for (i, lvl) in levels.iter().enumerate() {
                    if i > 0 {
                        dest.write_str(", ")?;
                    }
                    write!(dest, "{lvl}")?;
                }
                dest.write_str(")")
            }
            PseudoClass::InRange => dest.write_str(":in-range"),
            PseudoClass::OutOfRange => dest.write_str(":out-of-range"),
            PseudoClass::Fullscreen => dest.write_str(":fullscreen"),
            PseudoClass::PictureInPicture => dest.write_str(":picture-in-picture"),
            PseudoClass::Playing => dest.write_str(":playing"),
            PseudoClass::Paused => dest.write_str(":paused"),
            PseudoClass::Seeking => dest.write_str(":seeking"),
            PseudoClass::Buffering => dest.write_str(":buffering"),
            PseudoClass::Stalled => dest.write_str(":stalled"),
            PseudoClass::Muted => dest.write_str(":muted"),
            PseudoClass::VolumeLocked => dest.write_str(":volume-locked"),
        }
    }
}

/// Placeholder so `DitingSelector` can name a pseudo-element type for the
/// selectors crate; nothing generates pseudo-elements, so it is uninhabited.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PseudoElement {}

impl parser::PseudoElement for PseudoElement {}

impl ToCss for PseudoElement {
    fn to_css<W: std::fmt::Write>(&self, _dest: &mut W) -> std::fmt::Result {
        match *self {}
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NsTable {
    pub default_ns: Option<CssNamespace>,
    pub prefixes: Vec<(String, CssNamespace)>,
}

impl NsTable {
    pub fn is_empty(&self) -> bool {
        self.default_ns.is_none() && self.prefixes.is_empty()
    }

    pub fn from_strings(default_ns: Option<&str>, prefixes: &[(String, String)]) -> Self {
        Self {
            default_ns: default_ns.map(|u| CssNamespace(Namespace::from(u))),
            prefixes: prefixes
                .iter()
                .map(|(p, u)| (p.clone(), CssNamespace(Namespace::from(u.as_str()))))
                .collect(),
        }
    }
}

/// Encode a stylesheet `@namespace` context onto a rule selector string so
/// `rule_compile.rs` parses and matches namespaced selectors without altering
/// downstream cache/index key types.
pub fn encode_ns_selector(
    sel: &str,
    default_ns: Option<&str>,
    prefixes: &[(String, String)],
) -> String {
    if default_ns.is_none() && prefixes.is_empty() {
        return sel.to_string();
    }
    let mut out = String::with_capacity(sel.len() + 64);
    out.push('\x01');
    if let Some(d) = default_ns {
        out.push_str(d);
    }
    for (p, u) in prefixes {
        out.push('\x02');
        out.push_str(p);
        out.push('\x03');
        out.push_str(u);
    }
    out.push('\x01');
    out.push_str(sel);
    out
}

pub fn decode_ns_selector(raw: &str) -> (Option<NsTable>, &str) {
    let Some(rest) = raw.strip_prefix('\x01') else {
        return (None, raw);
    };
    let Some(end) = rest.find('\x01') else {
        return (None, raw);
    };
    let hdr = &rest[..end];
    let sel = &rest[end + 1..];
    let mut parts = hdr.split('\x02');
    let def_raw = parts.next().unwrap_or("");
    let default_ns = (!def_raw.is_empty()).then(|| CssNamespace(Namespace::from(def_raw)));
    let mut prefixes = Vec::new();
    for entry in parts {
        if let Some((p, u)) = entry.split_once('\x03') {
            prefixes.push((p.to_string(), CssNamespace(Namespace::from(u))));
        }
    }
    let tbl = NsTable {
        default_ns,
        prefixes,
    };
    (if tbl.is_empty() { None } else { Some(tbl) }, sel)
}

pub struct NsSelectorParser<'a>(pub &'a NsTable);

impl<'i, 'a> parser::Parser<'i> for NsSelectorParser<'a> {
    type Impl = DitingSelector;
    type Error = SelectorParseErrorKind;

    fn parse_has(&self) -> bool {
        true
    }
    fn parse_is_and_where(&self) -> bool {
        true
    }
    fn parse_nth_child_of(&self) -> bool {
        true
    }
    fn parse_host(&self) -> bool {
        true
    }
    fn parse_slotted(&self) -> bool {
        true
    }
    fn parse_part(&self) -> bool {
        true
    }
    fn default_namespace(&self) -> Option<CssNamespace> {
        self.0.default_ns.clone()
    }
    fn namespace_for_prefix(&self, prefix: &CssIdent) -> Option<CssNamespace> {
        self.0
            .prefixes
            .iter()
            .rev()
            .find(|(p, _)| p == &prefix.0)
            .map(|(_, u)| u.clone())
    }
    fn parse_non_ts_pseudo_class(
        &self,
        name: &str,
    ) -> Result<PseudoClass, diting_cssparser::ParseError<Self::Error>> {
        DitingSelectorParser.parse_non_ts_pseudo_class(name)
    }
    fn parse_non_ts_functional_pseudo_class(
        &self,
        name: &str,
        parser: &mut diting_cssparser::Parser<'_>,
        after_part: bool,
    ) -> Result<PseudoClass, diting_cssparser::ParseError<Self::Error>> {
        DitingSelectorParser.parse_non_ts_functional_pseudo_class(name, parser, after_part)
    }
}

pub fn parse_selector_with_ns(
    selector: &str,
    ns: &NsTable,
) -> Result<SelectorList<DitingSelector>, String> {
    if query::selector_exceeds_depth_limit(selector) {
        return Err("Failed to parse selector: nesting depth exceeded".to_string());
    }
    let mut parser = diting_cssparser::Parser::new(selector);
    SelectorList::parse(&NsSelectorParser(ns), &mut parser, ParseRelative::No)
        .map_err(|e| format!("Failed to parse selector '{}': {:?}", selector, e))
}

pub struct DitingSelectorParser;

impl<'i> parser::Parser<'i> for DitingSelectorParser {
    type Impl = DitingSelector;
    type Error = SelectorParseErrorKind;

    // Allow `:has()`. The selectors crate gates relative-selector parsing on
    // this (default false), so without it `a:has(p)` failed to parse and the
    // error was swallowed into an empty match set. Matching already passes a
    // SelectorCaches (which holds the relative-selector cache), so enabling
    // parsing is sufficient.
    fn parse_has(&self) -> bool {
        true
    }

    // Allow `:is()` and `:where()`. The selectors crate gates these on this hook
    // (default false), so without it every `:where(...)`/`:is(...)` selector
    // failed to parse and was dropped, discarding those rules. Tailwind's
    // preflight and most modern resets wrap their rules in `:where(...)` for
    // zero specificity, so this blanked large parts of many sites. Matching
    // (Component::Is/Where) is built into the crate, so enabling parsing is
    // sufficient.
    fn parse_is_and_where(&self) -> bool {
        true
    }

    // `:nth-child(An+B of S)` / `:nth-last-child(… of S)`: same default-false
    // gate, same swallowed-parse-error failure (the whole selector matched
    // nothing). Matching (Component::NthOf) is built into the crate.
    fn parse_nth_child_of(&self) -> bool {
        true
    }

    fn parse_host(&self) -> bool {
        true
    }

    fn parse_slotted(&self) -> bool {
        true
    }

    fn parse_part(&self) -> bool {
        true
    }

    fn parse_non_ts_pseudo_class(
        &self,
        name: &str,
    ) -> Result<PseudoClass, diting_cssparser::ParseError<Self::Error>> {
        match name.to_ascii_lowercase().as_str() {
            "hover" => Ok(PseudoClass::Hover),
            "active" => Ok(PseudoClass::Active),
            "focus" => Ok(PseudoClass::Focus),
            "focus-visible" => Ok(PseudoClass::FocusVisible),
            "focus-within" => Ok(PseudoClass::FocusWithin),
            "enabled" => Ok(PseudoClass::Enabled),
            "disabled" => Ok(PseudoClass::Disabled),
            "checked" => Ok(PseudoClass::Checked),
            "indeterminate" => Ok(PseudoClass::Indeterminate),
            "link" | "any-link" | "-webkit-any-link" => Ok(PseudoClass::Link),
            "visited" => Ok(PseudoClass::Visited),
            "root" => Ok(PseudoClass::Root),
            "read-only" => Ok(PseudoClass::ReadOnly),
            "read-write" => Ok(PseudoClass::ReadWrite),
            // #333: :open is a bare Selectors-4 state pseudo-class.
            "open" => Ok(PseudoClass::Open),
            "popover-open" => Ok(PseudoClass::PopoverOpen),
            "tool-form-active" => Ok(PseudoClass::ToolFormActive),
            "tool-submit-active" => Ok(PseudoClass::ToolSubmitActive),
            "defined" => Ok(PseudoClass::Defined),
            "target" => Ok(PseudoClass::Target),
            "placeholder-shown" => Ok(PseudoClass::PlaceholderShown),
            "required" => Ok(PseudoClass::Required),
            "optional" => Ok(PseudoClass::Optional),
            "default" => Ok(PseudoClass::Default),
            "valid" => Ok(PseudoClass::Valid),
            "invalid" => Ok(PseudoClass::Invalid),
            "user-valid" => Ok(PseudoClass::UserValid),
            "user-invalid" => Ok(PseudoClass::UserInvalid),
            "autofill" | "-webkit-autofill" => Ok(PseudoClass::Autofill),
            "modal" => Ok(PseudoClass::Modal),
            "heading" => Ok(PseudoClass::Heading(None)),
            "in-range" => Ok(PseudoClass::InRange),
            "out-of-range" => Ok(PseudoClass::OutOfRange),
            "fullscreen" => Ok(PseudoClass::Fullscreen),
            "picture-in-picture" => Ok(PseudoClass::PictureInPicture),
            "playing" => Ok(PseudoClass::Playing),
            "paused" => Ok(PseudoClass::Paused),
            "seeking" => Ok(PseudoClass::Seeking),
            "buffering" => Ok(PseudoClass::Buffering),
            "stalled" => Ok(PseudoClass::Stalled),
            "muted" => Ok(PseudoClass::Muted),
            "volume-locked" => Ok(PseudoClass::VolumeLocked),
            // 0.41: the error kind dropped its payload and the trait dropped
            // the SourceLocation param — ParseError::custom fills both.
            _ => Err(diting_cssparser::ParseError::custom(
                SelectorParseErrorKind::UnsupportedPseudoClassOrElement,
            )),
        }
    }

    // #333 / Selectors-4: `:dir(<ident>)` accepts any CSS `<ident>`. Only
    // ASCII case-insensitive `ltr` and `rtl` can match; unknown idents parse
    // validly and match nothing.
    fn parse_non_ts_functional_pseudo_class(
        &self,
        name: &str,
        parser: &mut diting_cssparser::Parser<'_>,
        _after_part: bool,
    ) -> Result<PseudoClass, diting_cssparser::ParseError<Self::Error>> {
        if name.eq_ignore_ascii_case("lang") {
            return Ok(PseudoClass::Lang(crate::selector_lang::parse_lang_ranges(
                parser,
            )?));
        }
        if name.eq_ignore_ascii_case("dir") {
            let ident = parser
                .expect_ident()
                .map_err(|_| {
                    diting_cssparser::ParseError::custom(
                        SelectorParseErrorKind::UnsupportedPseudoClassOrElement,
                    )
                })?
                .as_ref()
                .to_string();
            if parser.expect_exhausted().is_err() {
                return Err(diting_cssparser::ParseError::custom(
                    SelectorParseErrorKind::UnsupportedPseudoClassOrElement,
                ));
            }
            return Ok(PseudoClass::Dir(ident));
        }
        if name.eq_ignore_ascii_case("state") {
            let ident = parser
                .expect_ident()
                .map_err(|_| {
                    diting_cssparser::ParseError::custom(
                        SelectorParseErrorKind::UnsupportedPseudoClassOrElement,
                    )
                })?
                .as_ref()
                .to_string();
            if parser.expect_exhausted().is_err() {
                return Err(diting_cssparser::ParseError::custom(
                    SelectorParseErrorKind::UnsupportedPseudoClassOrElement,
                ));
            }
            return Ok(PseudoClass::State(ident));
        }
        if name.eq_ignore_ascii_case("heading") {
            let levels = parser
                .parse_comma_separated(|input| {
                    input.expect_integer().map_err(|_| {
                        diting_cssparser::ParseError::<Self::Error>::custom(
                            SelectorParseErrorKind::UnsupportedPseudoClassOrElement,
                        )
                    })
                })
                .map_err(|_| {
                    diting_cssparser::ParseError::custom(
                        SelectorParseErrorKind::UnsupportedPseudoClassOrElement,
                    )
                })?;
            if levels.is_empty() || parser.expect_exhausted().is_err() {
                return Err(diting_cssparser::ParseError::custom(
                    SelectorParseErrorKind::UnsupportedPseudoClassOrElement,
                ));
            }
            return Ok(PseudoClass::Heading(Some(levels)));
        }
        if name.eq_ignore_ascii_case("host-context") {
            let list = SelectorList::parse_disallow_pseudo(self, parser, ParseRelative::No)?;
            return Ok(PseudoClass::HostContext(Box::new(list)));
        }
        if name.eq_ignore_ascii_case("__diting-host-has") {
            let raw = parser.expect_string().map_err(|_| {
                diting_cssparser::ParseError::custom(
                    SelectorParseErrorKind::UnsupportedPseudoClassOrElement,
                )
            })?;
            return Ok(PseudoClass::HostHas(raw.as_ref().to_string()));
        }
        Err(diting_cssparser::ParseError::custom(
            SelectorParseErrorKind::UnsupportedPseudoClassOrElement,
        ))
    }
}

/// Non-forgiving selector parser used by `CSS.supports("selector(...)")` so
/// forgiving `:is()` / `:where()` invalid branches return `false` per CSS
/// Conditional Rules 4.
pub(crate) struct StrictSelectorParser;

impl<'i> parser::Parser<'i> for StrictSelectorParser {
    type Impl = DitingSelector;
    type Error = SelectorParseErrorKind;

    fn parse_has(&self) -> bool {
        true
    }
    fn parse_is_and_where(&self) -> bool {
        true
    }
    fn parse_nth_child_of(&self) -> bool {
        true
    }
    fn parse_host(&self) -> bool {
        true
    }
    fn parse_slotted(&self) -> bool {
        true
    }
    fn parse_part(&self) -> bool {
        true
    }
    fn allow_forgiving_selectors(&self) -> bool {
        false
    }

    fn parse_non_ts_pseudo_class(
        &self,
        name: &str,
    ) -> Result<PseudoClass, diting_cssparser::ParseError<Self::Error>> {
        DitingSelectorParser.parse_non_ts_pseudo_class(name)
    }

    fn parse_non_ts_functional_pseudo_class(
        &self,
        name: &str,
        parser: &mut diting_cssparser::Parser<'_>,
        after_part: bool,
    ) -> Result<PseudoClass, diting_cssparser::ParseError<Self::Error>> {
        DitingSelectorParser.parse_non_ts_functional_pseudo_class(name, parser, after_part)
    }
}

/// HTML Living Standard §4.13.3 valid custom element name check (`PCENChar`).
pub fn is_valid_custom_element_name(name: &str) -> bool {
    const RESERVED: &[&str] = &[
        "annotation-xml",
        "color-profile",
        "font-face",
        "font-face-src",
        "font-face-uri",
        "font-face-format",
        "font-face-name",
        "missing-glyph",
    ];
    if RESERVED.contains(&name) {
        return false;
    }
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_lowercase() {
        return false;
    }
    let mut saw_hyphen = false;
    for c in chars {
        if c == '-' {
            saw_hyphen = true;
            continue;
        }
        let ok = c.is_ascii_lowercase()
            || c.is_ascii_digit()
            || matches!(c, '.' | '_' | '\u{00B7}')
            || ('\u{00C0}'..='\u{00D6}').contains(&c)
            || ('\u{00D8}'..='\u{00F6}').contains(&c)
            || ('\u{00F8}'..='\u{037D}').contains(&c)
            || ('\u{037F}'..='\u{1FFF}').contains(&c)
            || ('\u{200C}'..='\u{200D}').contains(&c)
            || ('\u{203F}'..='\u{2040}').contains(&c)
            || ('\u{2070}'..='\u{218F}').contains(&c)
            || ('\u{2C00}'..='\u{2FEF}').contains(&c)
            || ('\u{3001}'..='\u{D7FF}').contains(&c)
            || ('\u{F900}'..='\u{FDCF}').contains(&c)
            || ('\u{FDF0}'..='\u{FFFD}').contains(&c)
            || ('\u{10000}'..='\u{EFFFF}').contains(&c);
        if !ok {
            return false;
        }
    }
    saw_hyphen
}

/// Resolved HTML directionality (`true` = RTL, `false` = LTR) for an element.
pub fn resolved_dir_rtl(tree: &DomTree, node_id: NodeId) -> bool {
    selector_pseudo::resolved_dir_rtl(tree, node_id)
}

#[derive(Clone, Copy)]
pub struct DomElement<'a> {
    pub tree: &'a DomTree,
    pub node_id: NodeId,
}

impl<'a> DomElement<'a> {
    pub fn new(tree: &'a DomTree, node_id: NodeId) -> Self {
        DomElement { tree, node_id }
    }

    /// True when the subject is `start` itself or an ancestor of it — the
    /// containment climb `:focus-within`, `:hover`, and `:active` all share
    /// (each matches a live pointer/focus target *or anything containing
    /// it*).
    fn chain_contains(&self, start: Option<NodeId>) -> bool {
        let mut cur = start;
        while let Some(id) = cur {
            if id == self.node_id {
                return true;
            }
            // HTML / Selectors 4: top-layer elements (modal `<dialog>` and
            // open popovers) isolate `:hover` / `:active` / `:focus-within`
            // from their DOM ancestors, while shadow-tree descendants climb
            // across the shadow boundary to their shadow host.
            if self.tree.is_modal_dialog(id) || self.tree.is_popover_open(id) {
                break;
            }
            cur = self
                .tree
                .with_node(id, |n| n.parent)
                .flatten()
                .or_else(|| self.tree.shadow_host(id));
        }
        false
    }

    /// Resolved directionality for `:dir()` (HTML §3.2.6.4, including `<bdi>`
    /// implicit `dir="auto"`, `<input type="tel">` implicit `ltr`, and
    /// `<input>`/`<textarea>` `dir="auto"` value scan).
    fn resolved_dir_rtl(&self) -> bool {
        selector_pseudo::resolved_dir_rtl(self.tree, self.node_id)
    }

    /// A radio is :indeterminate when nothing in its group is checked. The
    /// group is the same-named radios under the same form owner (nearest
    /// ancestor <form>, else the whole tree); a nameless radio is its own group.
    fn radio_group_unchecked(&self, me: &crate::tree::Node) -> bool {
        let checked = |n: &crate::tree::Node| {
            n.live_checked()
                .unwrap_or_else(|| n.get_attribute("checked").is_some())
        };
        if checked(me) {
            return false;
        }
        let name = me.get_attribute("name").unwrap_or("").to_string();
        if name.is_empty() {
            return true;
        }
        let form_of = |id: NodeId| {
            self.tree.ancestors(id).into_iter().find(|a| {
                self.tree
                    .with_node(*a, |n| {
                        n.as_element().is_some_and(|e| e.local.as_str() == "form")
                    })
                    .unwrap_or(false)
            })
        };
        let owner = form_of(self.node_id);
        let scope = owner
            .or_else(|| self.tree.tree_scope_root(self.node_id))
            .unwrap_or_else(|| self.tree.document());
        !self.tree.descendants(scope).into_iter().any(|id| {
            self.tree
                .with_node(id, |n| {
                    n.as_element().is_some_and(|e| e.local.as_str() == "input")
                        && n.get_attribute("type")
                            .is_some_and(|t| t.eq_ignore_ascii_case("radio"))
                        && n.get_attribute("name") == Some(name.as_str())
                        && checked(n)
                })
                .unwrap_or(false)
                && form_of(id) == owner
        })
    }

    /// Is this a form control element that `:enabled`/`:disabled` apply to?
    fn is_form_control(&self) -> bool {
        if self.tree.is_form_associated(self.node_id) {
            return true;
        }
        self.tree
            .with_node(self.node_id, |n| {
                n.as_element()
                    .map(|name| {
                        matches!(
                            name.local.as_str(),
                            "input"
                                | "button"
                                | "select"
                                | "textarea"
                                | "optgroup"
                                | "option"
                                | "fieldset"
                        )
                    })
                    .unwrap_or(false)
            })
            .unwrap_or(false)
    }

    /// A boolean HTML attribute's presence (its value does not matter: per
    /// HTML, `disabled=""`, `disabled="disabled"`, and bare `disabled` are
    /// all equally "set").
    fn has_boolean_attr(&self, name: &str) -> bool {
        self.tree
            .with_node(self.node_id, |n| n.get_attribute(name).is_some())
            .unwrap_or(false)
    }

    fn is_read_write(&self) -> bool {
        selector_pseudo::is_read_write(self)
    }

    fn is_placeholder_shown(&self) -> bool {
        selector_pseudo::is_placeholder_shown(self)
    }

    fn supports_required_attr(&self) -> bool {
        selector_pseudo::supports_required_attr(self)
    }

    fn is_default_control(&self) -> bool {
        selector_pseudo::is_default_control(self)
    }
}

impl<'a> std::fmt::Debug for DomElement<'a> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "DomElement({:?})", self.node_id)
    }
}

impl<'a> PartialEq for DomElement<'a> {
    fn eq(&self, other: &Self) -> bool {
        self.node_id == other.node_id
    }
}

impl<'a> Eq for DomElement<'a> {}

impl<'a> Element for DomElement<'a> {
    type Impl = DitingSelector;

    fn opaque(&self) -> OpaqueElement {
        // Must be stable per node. DomElement is Copy and gets a fresh stack
        // address on every traversal step, so OpaqueElement::new(self) returns a
        // different id for the same node each call. That breaks `:has` anchor
        // matching, which compares the anchor's opaque against the element
        // reached by walking up the tree. Key off the node's stable slot in the
        // tree's Vec instead (OpaqueElement only compares the address, never
        // dereferences it, and the Vec is not mutated during a query).
        let inner = self.tree.borrow_inner();
        match inner.nodes.get(self.node_id.index()) {
            Some(slot) => OpaqueElement::new(slot),
            None => OpaqueElement::new(self),
        }
    }

    fn parent_element(&self) -> Option<Self> {
        let parent_id = self.tree.with_node(self.node_id, |n| n.parent)??;
        let is_element = self.tree.with_node(parent_id, |p| p.is_element())?;
        is_element.then(|| DomElement::new(self.tree, parent_id))
    }

    fn parent_node_is_shadow_root(&self) -> bool {
        self.tree
            .with_node(self.node_id, |n| n.parent)
            .flatten()
            .is_some_and(|p| self.tree.is_shadow_root(p))
    }

    fn containing_shadow_host(&self) -> Option<Self> {
        self.tree
            .containing_shadow_root(self.node_id)
            .and_then(|sr| self.tree.shadow_host(sr))
            .map(|h| DomElement::new(self.tree, h))
    }

    fn pseudo_element_originating_element(&self) -> Option<Self> {
        None
    }

    fn is_pseudo_element(&self) -> bool {
        false
    }

    // Walk by borrowing: the matcher takes a step per combinator, and cloning
    // the whole node (attributes and all) at each one was ~70% of a restyle.
    fn prev_sibling_element(&self) -> Option<Self> {
        let mut current = self.tree.with_node(self.node_id, |n| n.prev_sibling)?;
        while let Some(sibling_id) = current {
            let (is_element, prev) = self
                .tree
                .with_node(sibling_id, |s| (s.is_element(), s.prev_sibling))?;
            if is_element {
                return Some(DomElement::new(self.tree, sibling_id));
            }
            current = prev;
        }
        None
    }

    fn next_sibling_element(&self) -> Option<Self> {
        let mut current = self.tree.with_node(self.node_id, |n| n.next_sibling)?;
        while let Some(sibling_id) = current {
            let (is_element, next) = self
                .tree
                .with_node(sibling_id, |s| (s.is_element(), s.next_sibling))?;
            if is_element {
                return Some(DomElement::new(self.tree, sibling_id));
            }
            current = next;
        }
        None
    }

    fn first_element_child(&self) -> Option<Self> {
        let mut current = self.tree.with_node(self.node_id, |n| n.first_child)?;
        while let Some(child_id) = current {
            let (is_element, next) = self
                .tree
                .with_node(child_id, |c| (c.is_element(), c.next_sibling))?;
            if is_element {
                return Some(DomElement::new(self.tree, child_id));
            }
            current = next;
        }
        None
    }

    fn is_html_element_in_html_document(&self) -> bool {
        if self.tree.is_xml_document() {
            return false;
        }
        self.tree
            .with_node(self.node_id, |n| {
                n.as_element()
                    .map(|name| name.ns == ns!(html))
                    .unwrap_or(false)
            })
            .unwrap_or(false)
    }

    fn has_local_name(&self, local_name: &CssLocalName) -> bool {
        self.tree
            .with_node(self.node_id, |n| {
                n.as_element()
                    .map(|name| name.local == local_name.0)
                    .unwrap_or(false)
            })
            .unwrap_or(false)
    }

    fn has_namespace(&self, ns: &CssNamespace) -> bool {
        self.tree
            .with_node(self.node_id, |n| {
                n.as_element().map(|name| name.ns == ns.0).unwrap_or(false)
            })
            .unwrap_or(false)
    }

    fn is_same_type(&self, other: &Self) -> bool {
        let self_name = self
            .tree
            .with_node(self.node_id, |n| {
                n.as_element()
                    .map(|name| (name.local.clone(), name.ns.clone()))
            })
            .flatten();
        let other_name = self
            .tree
            .with_node(other.node_id, |n| {
                n.as_element()
                    .map(|name| (name.local.clone(), name.ns.clone()))
            })
            .flatten();
        match (self_name, other_name) {
            (Some((al, ans)), Some((bl, bns))) => al == bl && ans == bns,
            _ => false,
        }
    }

    fn attr_matches(
        &self,
        ns: &NamespaceConstraint<&CssNamespace>,
        local_name: &CssLocalName,
        operation: &AttrSelectorOperation<&CssString>,
    ) -> bool {
        self.tree
            .with_node(self.node_id, |node| {
                let attrs = match node.attrs() {
                    Some(a) => a,
                    None => return false,
                };
                attrs.iter().any(|attr| {
                    let ns_match = match ns {
                        NamespaceConstraint::Any => true,
                        NamespaceConstraint::Specific(expected_ns) => attr.name.ns == expected_ns.0,
                    };
                    if !ns_match || attr.name.local != local_name.0 {
                        return false;
                    }
                    operation.eval_str(&attr.value)
                })
            })
            .unwrap_or(false)
    }

    fn has_attr_in_no_namespace(&self, local_name: &CssLocalName) -> bool {
        self.tree
            .with_node(self.node_id, |node| {
                node.attrs()
                    .map(|attrs| {
                        attrs.iter().any(|a| {
                            a.name.ns == diting_html5ever::ns!() && a.name.local == local_name.0
                        })
                    })
                    .unwrap_or(false)
            })
            .unwrap_or(false)
    }

    fn match_non_ts_pseudo_class(
        &self,
        pc: &PseudoClass,
        _context: &mut MatchingContext<'_, Self::Impl>,
    ) -> bool {
        match pc {
            PseudoClass::Link => self.is_link(),
            PseudoClass::Visited => false,
            // :enabled/:disabled/:checked reflect real, static DOM state (the
            // disabled/checked/selected attributes), not live user interaction,
            // so they resolve the same way against a static snapshot as they
            // would in a browser that never received an input event. Component
            // systems (Material, Bootstrap, ...) lean on :enabled for base
            // styling, so treating it as unconditionally false made every such
            // rule silently inert.
            PseudoClass::Enabled => {
                self.is_form_control() && !selector_pseudo::is_element_disabled(self)
            }
            PseudoClass::Disabled => {
                self.is_form_control() && selector_pseudo::is_element_disabled(self)
            }
            PseudoClass::State(name) => self.tree.has_custom_state(self.node_id, name),
            PseudoClass::Valid => self.tree.is_element_valid(self.node_id),
            PseudoClass::Invalid => self.tree.is_element_invalid(self.node_id),
            PseudoClass::UserValid => self.tree.is_element_user_valid(self.node_id),
            PseudoClass::UserInvalid => self.tree.is_element_user_invalid(self.node_id),
            PseudoClass::Checked => self
                .tree
                .with_node(self.node_id, |n| {
                    let Some(e) = n.as_element() else {
                        return false;
                    };
                    if e.ns != ns!(html) {
                        return false;
                    }
                    if e.local.as_str() == "option" {
                        return n
                            .live_checked()
                            .unwrap_or_else(|| n.get_attribute("selected").is_some());
                    }
                    if e.local.as_str() == "input"
                        && matches!(
                            n.get_attribute("type")
                                .map(|t| t.to_ascii_lowercase())
                                .as_deref(),
                            Some("checkbox" | "radio")
                        )
                    {
                        return n
                            .live_checked()
                            .unwrap_or_else(|| n.get_attribute("checked").is_some());
                    }
                    false
                })
                .unwrap_or(false),
            // Checkbox with indeterminate = true, or a <progress> with no
            // value (radio groups with nothing checked are not modelled).
            PseudoClass::Indeterminate => self
                .tree
                .with_node(self.node_id, |n| {
                    match n.as_element().map(|e| e.local.as_str()) {
                        Some("input") => match n
                            .get_attribute("type")
                            .map(|t| t.to_ascii_lowercase())
                            .as_deref()
                        {
                            Some("checkbox") => n.live_indeterminate(),
                            Some("radio") => self.radio_group_unchecked(n),
                            _ => false,
                        },
                        Some("progress") => n.get_attribute("value").is_none(),
                        _ => false,
                    }
                })
                .unwrap_or(false),
            // Focus tracks the tree's live focused node (blitz#839): agents
            // focus() a control and then read :focus styles, and the old
            // unconditional false froze every focus-dependent rule inert.
            PseudoClass::Focus => self.tree.focused_node() == Some(self.node_id),
            PseudoClass::FocusWithin => {
                // :focus-within = the subject itself is focused OR contains
                // the focused node — the shared containment climb.
                self.chain_contains(self.tree.focused_node())
            }
            PseudoClass::FocusVisible => self.tree.is_focus_visible(self.node_id),
            PseudoClass::Modal => {
                self.tree.is_modal_dialog(self.node_id) || self.tree.is_fullscreen(self.node_id)
            }
            PseudoClass::HostHas(rel) => {
                selector_pseudo::matches_host_has(self.tree, self.node_id, rel)
            }
            PseudoClass::Heading(levels) => {
                selector_pseudo::matches_heading(self, levels.as_deref())
            }
            PseudoClass::InRange => selector_pseudo::is_in_range(self),
            PseudoClass::OutOfRange => selector_pseudo::is_out_of_range(self),
            PseudoClass::Fullscreen => self.tree.is_fullscreen(self.node_id),
            PseudoClass::PictureInPicture | PseudoClass::VolumeLocked => false,
            PseudoClass::Playing => self.tree.matches_media_pseudo(self.node_id, 0),
            PseudoClass::Paused => self.tree.matches_media_pseudo(self.node_id, 1),
            PseudoClass::Seeking => self.tree.matches_media_pseudo(self.node_id, 2),
            PseudoClass::Buffering => self.tree.matches_media_pseudo(self.node_id, 3),
            PseudoClass::Stalled => self.tree.matches_media_pseudo(self.node_id, 4),
            PseudoClass::Muted => self.tree.matches_media_pseudo(self.node_id, 5),
            // Hover/active track the live pointer state the interaction
            // layer mirrors into the tree (#152): a mousemove that changes
            // the hit target re-stamps both chains, a press sets the active
            // target and the release clears it (before pointerup dispatch,
            // where Chrome's gCS already shows the un-active style).
            // Headless-Chrome quirk noted for the record: gCS reflects
            // :hover/:active there while el.matches() does not — we keep
            // one matching path, so both faces agree (headed semantics).
            PseudoClass::Hover => self.chain_contains(self.tree.hovered_node()),
            PseudoClass::Active => {
                if self.tree.active_self_only() {
                    self.tree.active_node() == Some(self.node_id)
                } else {
                    self.chain_contains(self.tree.active_node())
                        || self.tree.active_control() == Some(self.node_id)
                }
            }
            // :root = the document element — the one element with no element
            // parent. Automation frameworks probe `:root` as an
            // is-this-document-alive sentinel (Playwright's waitForSelector
            // in a frame), so parse-fail here reads as a dead document.
            PseudoClass::Root => self.is_root(),
            // #219 / lightpanda #3718: :read-write is the editable face
            // (text controls + the contenteditable host chain); :read-only
            // is its negation over every element, not "has readonly attr".
            PseudoClass::ReadWrite => self.is_read_write(),
            PseudoClass::ReadOnly => !self.is_read_write(),
            // #333: the static face of :open — details/dialog carrying the
            // open attribute. `el.open = x` reflects to the attribute, so JS
            // toggles match too; open pickers (select/input) are not modelled,
            // the same posture as :hover before the interaction layer (#152).
            PseudoClass::Open => self
                .tree
                .with_node(self.node_id, |n| {
                    n.as_element().is_some_and(|e| {
                        (matches!(e.local.as_str(), "details" | "dialog")
                            && n.get_attribute("open").is_some())
                            || (n.get_attribute("popover").is_some()
                                && self.tree.is_popover_open(self.node_id))
                            || self.tree.is_picker_open(self.node_id)
                    })
                })
                .unwrap_or(false),
            PseudoClass::ToolFormActive => self.tree.is_tool_active(self.node_id, false),
            PseudoClass::ToolSubmitActive => self.tree.is_tool_active(self.node_id, true),
            PseudoClass::PopoverOpen => self
                .tree
                .with_node(self.node_id, |n| {
                    n.as_element().is_some()
                        && n.get_attribute("popover").is_some()
                        && self.tree.is_popover_open(self.node_id)
                })
                .unwrap_or(false),
            PseudoClass::Defined => self
                .tree
                .with_node(self.node_id, |n| {
                    let Some(el) = n.as_element() else {
                        return false;
                    };
                    if el.ns.as_str() == "http://www.w3.org/1999/xhtml"
                        && is_valid_custom_element_name(el.local.as_str())
                    {
                        self.tree.is_custom_element_defined(self.node_id)
                    } else {
                        true
                    }
                })
                .unwrap_or(false),
            // #333 / Selectors-4: :dir(<ident>) matches RESOLVED directionality
            // for `ltr` / `rtl` (ASCII CI); any other ident matches nothing.
            PseudoClass::Dir(ident) => {
                if ident.eq_ignore_ascii_case("rtl") {
                    self.resolved_dir_rtl()
                } else if ident.eq_ignore_ascii_case("ltr") {
                    !self.resolved_dir_rtl()
                } else {
                    false
                }
            }
            PseudoClass::Lang(ranges) => {
                crate::selector_lang::matches_lang_pseudo(self.tree, self.node_id, ranges)
            }
            // The fragment's element, not its ancestors. The first id wins,
            // same element getElementById returns.
            PseudoClass::Target => {
                let frag = self.tree.css_target();
                !frag.is_empty() && self.tree.get_element_by_id(&frag) == Some(self.node_id)
            }
            PseudoClass::PlaceholderShown => self.is_placeholder_shown(),
            PseudoClass::Required => {
                self.supports_required_attr() && self.has_boolean_attr("required")
            }
            PseudoClass::Optional => {
                self.supports_required_attr() && !self.has_boolean_attr("required")
            }
            PseudoClass::Default => self.is_default_control(),
            PseudoClass::Autofill => false,
            PseudoClass::HostContext(list) => {
                let quirks = self.tree.selector_quirks_mode();
                let mut caches = diting_selectors::context::SelectorCaches::default();
                let mut ctx = MatchingContext::new(
                    diting_selectors::matching::MatchingMode::Normal,
                    None,
                    &mut caches,
                    quirks,
                    diting_selectors::matching::NeedsSelectorFlags::No,
                    diting_selectors::matching::MatchingForInvalidation::No,
                );
                let mut cur = Some(self.node_id);
                let mut steps = 0usize;
                while let Some(id) = cur {
                    steps += 1;
                    if steps > 512 {
                        break;
                    }
                    if self.tree.with_node(id, |n| n.is_element()).unwrap_or(false) {
                        let cand = DomElement::new(self.tree, id);
                        if list.slice().iter().any(|sel| {
                            diting_selectors::matching::matches_selector(
                                sel, 0, None, cand, &mut ctx,
                            )
                        }) {
                            return true;
                        }
                    }
                    if let Some(slot) = self.tree.assigned_slot(id) {
                        cur = Some(slot);
                    } else if let Some(host) = self.tree.shadow_host(id) {
                        cur = Some(host);
                    } else {
                        cur = self.tree.with_node(id, |n| n.parent).flatten();
                    }
                }
                false
            }
        }
    }

    fn match_pseudo_element(
        &self,
        _pe: &PseudoElement,
        _context: &mut MatchingContext<'_, Self::Impl>,
    ) -> bool {
        false
    }

    fn apply_selector_flags(&self, _flags: ElementSelectorFlags) {}

    fn is_link(&self) -> bool {
        self.tree
            .with_node(self.node_id, |n| {
                n.as_element()
                    .map(|name| {
                        matches!(name.local.as_str(), "a" | "area" | "link")
                            && n.get_attribute("href").is_some()
                    })
                    .unwrap_or(false)
            })
            .unwrap_or(false)
    }

    fn is_html_slot_element(&self) -> bool {
        self.tree.is_html_slot_element(self.node_id)
    }

    fn assigned_slot(&self) -> Option<Self> {
        self.tree
            .assigned_slot(self.node_id)
            .map(|s| DomElement::new(self.tree, s))
    }

    fn has_id(&self, id: &CssIdent, case_sensitivity: CaseSensitivity) -> bool {
        self.tree
            .with_node(self.node_id, |n| {
                n.get_attribute("id")
                    .map(|value| case_sensitivity.eq(value.as_bytes(), id.0.as_bytes()))
                    .unwrap_or(false)
            })
            .unwrap_or(false)
    }

    fn has_class(&self, name: &CssIdent, case_sensitivity: CaseSensitivity) -> bool {
        self.tree
            .with_node(self.node_id, |n| {
                n.get_attribute("class")
                    .map(|class_attr| {
                        // HTML class tokens split on ASCII whitespace only
                        // (takumi #2400): U+3000 and friends are ordinary
                        // name characters, so `a\u{3000}b` is ONE token and
                        // matches neither .a nor .b — str::split_whitespace
                        // (Unicode) chopped it into two.
                        class_attr
                            .split_ascii_whitespace()
                            .any(|c| case_sensitivity.eq(c.as_bytes(), name.0.as_bytes()))
                    })
                    .unwrap_or(false)
            })
            .unwrap_or(false)
    }

    fn has_custom_state(&self, name: &CssIdent) -> bool {
        self.tree.has_custom_state(self.node_id, &name.0)
    }

    fn imported_part(&self, name: &CssIdent) -> Option<CssIdent> {
        self.tree
            .with_node(self.node_id, |n| {
                let raw = n.get_attribute("exportparts")?;
                for entry in raw.split(',') {
                    let entry = entry.trim();
                    if entry.is_empty() {
                        continue;
                    }
                    let (inner, outer) = match entry.split_once(':') {
                        Some((l, r)) => (l.trim(), r.trim()),
                        None => (entry, entry),
                    };
                    if !inner.is_empty() && outer == name.0.as_str() {
                        return Some(CssIdent(inner.to_string()));
                    }
                }
                None
            })
            .flatten()
    }

    fn is_part(&self, name: &CssIdent) -> bool {
        self.tree
            .with_node(self.node_id, |n| {
                n.get_attribute("part")
                    .is_some_and(|p| p.split_ascii_whitespace().any(|tok| tok == name.0.as_str()))
            })
            .unwrap_or(false)
    }

    fn is_empty(&self) -> bool {
        let inner = self.tree.borrow_inner();
        let Some(node) = inner
            .nodes
            .get(self.node_id.index())
            .and_then(|s| s.as_ref())
        else {
            return true;
        };
        let mut child = node.first_child;
        while let Some(child_id) = child {
            let Some(child_node) = inner.nodes.get(child_id.index()).and_then(|s| s.as_ref())
            else {
                break;
            };
            match &child_node.data {
                NodeData::Element { .. } => return false,
                NodeData::Text { contents } if !contents.is_empty() => return false,
                _ => {}
            }
            child = child_node.next_sibling;
        }
        true
    }

    fn is_root(&self) -> bool {
        self.tree
            .with_node(self.node_id, |n| match n.parent {
                Some(parent_id) => self
                    .tree
                    .with_node(parent_id, |p| p.is_document())
                    .unwrap_or(false),
                None => self.tree.is_subdoc_root(self.node_id),
            })
            .unwrap_or(false)
    }

    fn ignores_nth_child_selectors(&self) -> bool {
        false
    }

    fn add_element_unique_hashes(&self, filter: &mut diting_selectors::bloom::BloomFilter) -> bool {
        bloom::for_each_element_hash(self.tree, self.node_id, |h| filter.insert_hash(h));
        true
    }
}

// Thread-local LRU cache of parsed selectors. Without this every
// The rule-hash match index and its incremental sync live in
// `selector/match_index.rs` — batch 202 split this family out to ride
// back under the layering audit's god-file cap. The re-exports keep every
// existing `selector::RuleMatchSets` / `selector::MatchCacheBox` path
// (tree.rs fields, compute_styles) working unchanged.
mod bloom;
mod dirty;
mod match_index;
mod query;
mod rule_compile;
// Rule-dependency collection for the incremental sync's zone routing,
// split from match_index.rs (god-file ratchet, ARCHITECTURE.md §6 P2).
mod rule_deps;
#[path = "selector_pseudo.rs"]
mod selector_pseudo;
mod shadow_match;

pub(crate) use dirty::MatchDirty;
pub(crate) use match_index::{MatchCacheBox, WithinWideCache};
pub use match_index::{RuleMatchSets, clear_thread_rule_index_cache};
pub use query::{CompiledSelector, clear_thread_selector_cache, parse_selector};
pub(crate) use selector_pseudo::is_text_entry_node;
pub use selector_pseudo::{
    parse_and_serialize_cssom_selector, parse_and_serialize_cssom_selector_with_ns,
    supports_selector,
};
#[cfg(test)]
mod invalidation_tests;
#[cfg(test)]
mod remap_tests;
