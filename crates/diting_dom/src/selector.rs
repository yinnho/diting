use diting_cssparser::ToCss;
use diting_html5ever::{ns, LocalName, Namespace};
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
    type Identifier = CssString;
    type LocalName = CssLocalName;
    type NamespaceUrl = CssNamespace;
    type NamespacePrefix = CssString;
    type BorrowedLocalName = CssLocalName;
    type BorrowedNamespaceUrl = CssNamespace;
    type NonTSPseudoClass = PseudoClass;
    type PseudoElement = PseudoElement;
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
        dest.write_str(&self.0)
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
    /// #333: `:dir(rtl)` / `:dir(ltr)` — resolved directionality, not the
    /// raw attribute (an `ltr` child inside an `rtl` ancestor is `:dir(rtl)`
    /// until its own `dir` overrides).
    Dir {
        rtl: bool,
    },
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
            PseudoClass::Dir { rtl: true } => dest.write_str(":dir(rtl)"),
            PseudoClass::Dir { rtl: false } => dest.write_str(":dir(ltr)"),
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
        match name {
            "hover" => Ok(PseudoClass::Hover),
            "active" => Ok(PseudoClass::Active),
            "focus" => Ok(PseudoClass::Focus),
            "focus-visible" => Ok(PseudoClass::FocusVisible),
            "focus-within" => Ok(PseudoClass::FocusWithin),
            "enabled" => Ok(PseudoClass::Enabled),
            "disabled" => Ok(PseudoClass::Disabled),
            "checked" => Ok(PseudoClass::Checked),
            "indeterminate" => Ok(PseudoClass::Indeterminate),
            "link" | "any-link" => Ok(PseudoClass::Link),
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
            "autofill" | "-webkit-autofill" => Ok(PseudoClass::Autofill),
            // 0.41: the error kind dropped its payload and the trait dropped
            // the SourceLocation param — ParseError::custom fills both.
            _ => Err(diting_cssparser::ParseError::custom(
                SelectorParseErrorKind::UnsupportedPseudoClassOrElement,
            )),
        }
    }

    // #333: `:dir(ltr)` / `:dir(rtl)` — the functional pseudo-class. The
    // argument is a fixed ident (case-insensitive per spec; Chrome takes
    // lowercase only, so anything else drops the selector, same as Chrome's
    // parse error).
    fn parse_non_ts_functional_pseudo_class(
        &self,
        name: &str,
        parser: &mut diting_cssparser::Parser<'_>,
        _after_part: bool,
    ) -> Result<PseudoClass, diting_cssparser::ParseError<Self::Error>> {
        if name.eq_ignore_ascii_case("dir") {
            let rtl = match parser.expect_ident().map(|i| i.as_ref()) {
                Ok("ltr") => false,
                Ok("rtl") => true,
                _ => {
                    return Err(diting_cssparser::ParseError::custom(
                        SelectorParseErrorKind::UnsupportedPseudoClassOrElement,
                    ));
                }
            };
            return Ok(PseudoClass::Dir { rtl });
        }
        if name.eq_ignore_ascii_case("state") {
            let ident = parser.expect_ident().map_err(|_| {
                diting_cssparser::ParseError::custom(
                    SelectorParseErrorKind::UnsupportedPseudoClassOrElement,
                )
            })?;
            return Ok(PseudoClass::State(ident.as_ref().to_string()));
        }
        if name.eq_ignore_ascii_case("host-context") {
            let list = SelectorList::parse_disallow_pseudo(self, parser, ParseRelative::No)?;
            return Ok(PseudoClass::HostContext(Box::new(list)));
        }
        Err(diting_cssparser::ParseError::custom(
            SelectorParseErrorKind::UnsupportedPseudoClassOrElement,
        ))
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
            cur = self.tree.with_node(id, |n| n.parent).flatten();
        }
        false
    }

    /// #333: resolved directionality for `:dir()`. The nearest `dir`
    /// attribute on the self-or-ancestor chain wins; `auto` resolves by the
    /// first strong-direction character of THAT element's text (no strong
    /// character = ltr, the HTML directionality rule); invalid values fall
    /// to ltr; an undirected chain is ltr.
    fn resolved_dir_rtl(&self) -> bool {
        let mut cur = Some(self.node_id);
        while let Some(id) = cur {
            let (parent, dir) = self
                .tree
                .with_node(id, |n| {
                    (
                        n.parent,
                        n.get_attribute("dir")
                            .map(|d| d.trim().to_ascii_lowercase()),
                    )
                })
                .unwrap_or((None, None));
            if let Some(d) = dir {
                return match d.as_str() {
                    "rtl" => true,
                    "auto" => first_strong_rtl(self.tree, id).unwrap_or(false),
                    _ => false,
                };
            }
            cur = parent;
        }
        false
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

    /// Chrome's :focus-visible text-entry family: textarea, select, a text
    /// flavor of input (absent/unknown type defaults to text), or anything
    /// contenteditable. Buttons, links, checkboxes stay mouse-ish.
    fn is_text_entry_control(&self) -> bool {
        self.tree
            .with_node(self.node_id, |n| {
                let e = n.as_element()?;
                let local = e.local.to_ascii_lowercase();
                if matches!(local.as_str(), "textarea" | "select") {
                    return Some(true);
                }
                if local.as_str() == "input" {
                    let t = n
                        .get_attribute("type")
                        .map(|s| s.to_ascii_lowercase())
                        .unwrap_or_else(|| "text".into());
                    return Some(!matches!(
                        t.as_str(),
                        "button"
                            | "submit"
                            | "reset"
                            | "image"
                            | "checkbox"
                            | "radio"
                            | "file"
                            | "hidden"
                    ));
                }
                Some(n.get_attribute("contenteditable").is_some())
            })
            .flatten()
            .unwrap_or(false)
    }

    /// The :read-write face (#219 / lightpanda #3718). Chrome: an editable
    /// text control (input of a text flavor / textarea, neither readonly
    /// nor disabled), or ANY element inside an editing host — the
    /// contenteditable chain walks ancestors, so an input inside a custom
    /// element whose host is editable resolves through the host. Everything
    /// else is :read-only (plain divs included).
    fn is_read_write(&self) -> bool {
        let control = self
            .tree
            .with_node(self.node_id, |n| {
                let e = n.as_element()?;
                let local = e.local.to_ascii_lowercase();
                let editable_control = if local.as_str() == "textarea" {
                    true
                } else if local.as_str() == "input" {
                    // Same text-family cut as is_text_entry_control minus
                    // select (a usable <select> is still :read-only).
                    let t = n
                        .get_attribute("type")
                        .map(|s| s.to_ascii_lowercase())
                        .unwrap_or_else(|| "text".into());
                    !matches!(
                        t.as_str(),
                        "button"
                            | "submit"
                            | "reset"
                            | "image"
                            | "checkbox"
                            | "radio"
                            | "file"
                            | "hidden"
                            | "range"
                            | "color"
                    )
                } else {
                    false
                };
                Some(
                    editable_control
                        && n.get_attribute("readonly").is_none()
                        && n.get_attribute("disabled").is_none(),
                )
            })
            .flatten()
            .unwrap_or(false);
        if control {
            return true;
        }
        // Editing-host chain: contenteditable on self or any ancestor
        // ("", "true", "plaintext-only" are truthy; "false" stops it).
        let truthy = |v: &str| !matches!(v.trim().to_ascii_lowercase().as_str(), "false");
        let mut cur = Some(self.node_id);
        while let Some(id) = cur {
            let hit = self
                .tree
                .with_node(id, |n| n.get_attribute("contenteditable").map(truthy))
                .flatten()
                .unwrap_or(false);
            if hit {
                return true;
            }
            cur = self.tree.with_node(id, |n| n.parent).flatten();
        }
        false
    }

    /// CSS Selectors Level 4 §14.3.7 / HTML §4.15.3 `:placeholder-shown`:
    /// `<input>` (of a text-entry/number type supporting `placeholder`) or
    /// `<textarea>` with a non-empty `placeholder` attribute and an empty value.
    fn is_placeholder_shown(&self) -> bool {
        enum Kind {
            None,
            Input { empty: bool },
            Textarea { live_empty: Option<bool> },
        }
        let kind = self
            .tree
            .with_node(self.node_id, |n| {
                let Some(e) = n.as_element() else {
                    return Kind::None;
                };
                let Some(ph) = n.get_attribute("placeholder") else {
                    return Kind::None;
                };
                if ph.is_empty() {
                    return Kind::None;
                }
                let local = e.local.to_ascii_lowercase();
                if local.as_str() == "textarea" {
                    return Kind::Textarea {
                        live_empty: n.live_value().map(str::is_empty),
                    };
                }
                if local.as_str() == "input" {
                    if ph.chars().all(|c| c == '\r' || c == '\n') {
                        return Kind::None;
                    }
                    let t = n
                        .get_attribute("type")
                        .map(|s| s.to_ascii_lowercase())
                        .unwrap_or_else(|| "text".into());
                    let supports_placeholder = !matches!(
                        t.as_str(),
                        "hidden"
                            | "checkbox"
                            | "radio"
                            | "file"
                            | "submit"
                            | "image"
                            | "reset"
                            | "button"
                            | "range"
                            | "color"
                            | "date"
                            | "month"
                            | "week"
                            | "time"
                            | "datetime-local"
                    );
                    if !supports_placeholder {
                        return Kind::None;
                    }
                    let val = n
                        .live_value()
                        .or_else(|| n.get_attribute("value"))
                        .unwrap_or("");
                    return Kind::Input {
                        empty: val.is_empty(),
                    };
                }
                Kind::None
            })
            .unwrap_or(Kind::None);
        match kind {
            Kind::None => false,
            Kind::Input { empty } => empty,
            Kind::Textarea {
                live_empty: Some(empty),
            } => empty,
            Kind::Textarea { live_empty: None } => self.tree.text_content(self.node_id).is_empty(),
        }
    }

    /// HTML §4.15.3 `:required` / `:optional` applicability: `<select>`,
    /// `<textarea>`, or `<input>` whose type supports the `required` attribute.
    fn supports_required_attr(&self) -> bool {
        self.tree
            .with_node(self.node_id, |n| {
                let Some(e) = n.as_element() else {
                    return false;
                };
                let local = e.local.to_ascii_lowercase();
                if matches!(local.as_str(), "select" | "textarea") {
                    return true;
                }
                if local.as_str() == "input" {
                    let t = n
                        .get_attribute("type")
                        .map(|s| s.to_ascii_lowercase())
                        .unwrap_or_else(|| "text".into());
                    return !matches!(
                        t.as_str(),
                        "hidden" | "range" | "color" | "button" | "submit" | "reset" | "image"
                    );
                }
                false
            })
            .unwrap_or(false)
    }

    /// HTML §4.15.3 `:default`: checkbox/radio with `checked` attribute,
    /// `<option selected>`, or the first submit button in its enclosing `<form>`.
    fn is_default_control(&self) -> bool {
        enum Kind {
            No,
            Yes,
            SubmitButton,
        }
        let kind = self
            .tree
            .with_node(self.node_id, |n| {
                let Some(e) = n.as_element() else {
                    return Kind::No;
                };
                let local = e.local.to_ascii_lowercase();
                match local.as_str() {
                    "option" => {
                        if n.get_attribute("selected").is_some() {
                            Kind::Yes
                        } else {
                            Kind::No
                        }
                    }
                    "input" => {
                        let t = n
                            .get_attribute("type")
                            .map(|s| s.to_ascii_lowercase())
                            .unwrap_or_default();
                        if matches!(t.as_str(), "checkbox" | "radio") {
                            if n.get_attribute("checked").is_some() {
                                Kind::Yes
                            } else {
                                Kind::No
                            }
                        } else if matches!(t.as_str(), "submit" | "image") {
                            Kind::SubmitButton
                        } else {
                            Kind::No
                        }
                    }
                    "button" => {
                        let t = n
                            .get_attribute("type")
                            .map(|s| s.to_ascii_lowercase())
                            .unwrap_or_default();
                        if t.is_empty() || t == "submit" {
                            Kind::SubmitButton
                        } else {
                            Kind::No
                        }
                    }
                    _ => Kind::No,
                }
            })
            .unwrap_or(Kind::No);
        match kind {
            Kind::No => false,
            Kind::Yes => true,
            Kind::SubmitButton => {
                let form_of = |id: NodeId| {
                    self.tree.ancestors(id).into_iter().find(|a| {
                        self.tree
                            .with_node(*a, |n| {
                                n.as_element()
                                    .is_some_and(|e| e.local.as_str().eq_ignore_ascii_case("form"))
                            })
                            .unwrap_or(false)
                    })
                };
                let Some(owner) = form_of(self.node_id) else {
                    return false;
                };
                let first_submit = self.tree.descendants(owner).into_iter().find(|&id| {
                    let is_sub = self
                        .tree
                        .with_node(id, |n| {
                            let Some(e) = n.as_element() else {
                                return false;
                            };
                            let local = e.local.to_ascii_lowercase();
                            if local.as_str() == "button" {
                                let t = n
                                    .get_attribute("type")
                                    .map(|s| s.to_ascii_lowercase())
                                    .unwrap_or_default();
                                return t.is_empty() || t == "submit";
                            }
                            if local.as_str() == "input" {
                                return n.get_attribute("type").is_some_and(|t| {
                                    t.eq_ignore_ascii_case("submit")
                                        || t.eq_ignore_ascii_case("image")
                                });
                            }
                            false
                        })
                        .unwrap_or(false);
                    is_sub && form_of(id) == Some(owner)
                });
                first_submit == Some(self.node_id)
            }
        }
    }
}

/// #333: the first strong-direction character of a subtree's text in tree
/// order — the HTML directionality algorithm's scan for `dir=auto`.
/// Some(true) = RTL (Hebrew/Arabic/Syriac/Thaana blocks), Some(false) =
/// LTR (alphabetic), None = no strong character (digits and punctuation are
/// directionally neutral, so they never resolve an `auto`).
fn first_strong_rtl(tree: &DomTree, root: NodeId) -> Option<bool> {
    tree.descendants(root).into_iter().find_map(|id| {
        tree.with_node(id, |n| match &n.data {
            NodeData::Text { contents } => contents.chars().find_map(strong_dir),
            _ => None,
        })
        .flatten()
    })
}

/// One character's strong bidi direction, if it has one.
fn strong_dir(c: char) -> Option<bool> {
    let cp = c as u32;
    if matches!(cp, 0x0590..=0x05FF | 0x0600..=0x06FF | 0x0700..=0x074F | 0x0780..=0x07BF) {
        return Some(true);
    }
    if c.is_ascii_alphabetic() || matches!(cp, 0x00C0..=0x024F | 0x0370..=0x03FF | 0x0400..=0x04FF)
    {
        return Some(false);
    }
    None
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
                self.is_form_control() && !self.tree.is_control_disabled(self.node_id)
            }
            PseudoClass::Disabled => {
                self.is_form_control() && self.tree.is_control_disabled(self.node_id)
            }
            PseudoClass::State(name) => self.tree.has_custom_state(self.node_id, name),
            PseudoClass::Valid => self.tree.is_element_valid(self.node_id),
            PseudoClass::Invalid => self.tree.is_element_invalid(self.node_id),
            PseudoClass::Checked => self
                .tree
                .with_node(self.node_id, |n| {
                    let checkable = n.as_element().is_some_and(|e| {
                        e.local.as_str() == "option"
                            || (e.local.as_str() == "input"
                                && matches!(
                                    n.get_attribute("type")
                                        .map(|t| t.to_ascii_lowercase())
                                        .as_deref(),
                                    Some("checkbox" | "radio")
                                ))
                    });
                    // A checkbox/radio's dirty checkedness (el.checked = x) or
                    // an <option>'s live selectedness (opt.selected = x) beats
                    // the parsed attribute, as in the IDL getters.
                    match n.live_checked() {
                        Some(c) if checkable => c,
                        _ => {
                            n.get_attribute("checked").is_some()
                                || n.get_attribute("selected").is_some()
                        }
                    }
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
            // Chrome's :focus-visible heuristic narrowed to what a
            // script-driven engine knows: text-entry controls show the ring
            // on programmatic focus, mouse-ish targets (button/link) don't.
            // Keyboard Tab would light those too, but Tab traversal isn't
            // implemented — this matches Chrome for every focus() probe an
            // agent actually runs.
            PseudoClass::FocusVisible => {
                self.tree.focused_node() == Some(self.node_id) && self.is_text_entry_control()
            }
            // Hover/active track the live pointer state the interaction
            // layer mirrors into the tree (#152): a mousemove that changes
            // the hit target re-stamps both chains, a press sets the active
            // target and the release clears it (before pointerup dispatch,
            // where Chrome's gCS already shows the un-active style).
            // Headless-Chrome quirk noted for the record: gCS reflects
            // :hover/:active there while el.matches() does not — we keep
            // one matching path, so both faces agree (headed semantics).
            PseudoClass::Hover => self.chain_contains(self.tree.hovered_node()),
            PseudoClass::Active => self.chain_contains(self.tree.active_node()),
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
            // #333: :dir() matches RESOLVED directionality — the nearest dir
            // attribute on the self-or-ancestor chain wins, everything under
            // it inherits (an undirected child inside dir=rtl is :dir(rtl)).
            PseudoClass::Dir { rtl } => self.resolved_dir_rtl() == *rtl,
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

    fn has_id(&self, id: &CssString, case_sensitivity: CaseSensitivity) -> bool {
        self.tree
            .with_node(self.node_id, |n| {
                n.get_attribute("id")
                    .map(|value| case_sensitivity.eq(value.as_bytes(), id.0.as_bytes()))
                    .unwrap_or(false)
            })
            .unwrap_or(false)
    }

    fn has_class(&self, name: &CssString, case_sensitivity: CaseSensitivity) -> bool {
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

    fn has_custom_state(&self, _name: &CssString) -> bool {
        false
    }

    fn imported_part(&self, name: &CssString) -> Option<CssString> {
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
                        return Some(CssString(inner.to_string()));
                    }
                }
                None
            })
            .flatten()
    }

    fn is_part(&self, name: &CssString) -> bool {
        self.tree
            .with_node(self.node_id, |n| {
                n.get_attribute("part")
                    .is_some_and(|p| p.split_ascii_whitespace().any(|tok| tok == name.0.as_str()))
            })
            .unwrap_or(false)
    }

    fn is_empty(&self) -> bool {
        self.tree
            .with_node(self.node_id, |node| {
                let mut child = node.first_child;
                while let Some(child_id) = child {
                    if let Some(child_node) = self.tree.get_node(child_id) {
                        match &child_node.data {
                            NodeData::Element { .. } => return false,
                            NodeData::Text { contents } if !contents.is_empty() => return false,
                            _ => {}
                        }
                        child = child_node.next_sibling;
                    } else {
                        break;
                    }
                }
                true
            })
            .unwrap_or(true)
    }

    fn is_root(&self) -> bool {
        self.tree
            .with_node(self.node_id, |n| {
                n.parent
                    .map(|parent_id| {
                        self.tree
                            .with_node(parent_id, |p| p.is_document())
                            .unwrap_or(false)
                    })
                    .unwrap_or(false)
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
// querySelector / querySelectorAll re-parses the selector string;
// for batch-heavy DOM access (agent scraping a table, framework
// repeatedly polling for elements) the parse cost adds up to tens
// of ms per page. Cap of 256 entries fits a typical page's distinct
// selectors without unbounded memory growth.
thread_local! {
    static SELECTOR_CACHE: std::cell::RefCell<
        std::collections::HashMap<String, std::sync::Arc<SelectorList<DitingSelector>>>,
    > = std::cell::RefCell::new(std::collections::HashMap::with_capacity(64));
}
const SELECTOR_CACHE_CAP: usize = 256;

fn parse_selector_uncached(selector: &str) -> Result<SelectorList<DitingSelector>, String> {
    // 0.38: ParserInput is gone — Parser::new borrows the &str directly.
    let mut parser = diting_cssparser::Parser::new(selector);
    SelectorList::parse(&DitingSelectorParser, &mut parser, ParseRelative::No)
        .map_err(|e| format!("Failed to parse selector '{}': {:?}", selector, e))
}

pub(crate) fn parse_selector_arc(
    selector: &str,
) -> Result<std::sync::Arc<SelectorList<DitingSelector>>, String> {
    // Hot path: Arc bump only, no deep clone of the parsed SelectorList.
    if let Some(cached) = SELECTOR_CACHE.with(|c| c.borrow().get(selector).cloned()) {
        return Ok(cached);
    }
    let cached = std::sync::Arc::new(parse_selector_uncached(selector)?);
    SELECTOR_CACHE.with(|c| {
        let mut cache = c.borrow_mut();
        // Crude eviction: if at cap, dump the whole table. A real LRU
        // would be more memory-friendly but selectors are small and 256
        // is comfortably above a single page's distinct-selector count.
        if cache.len() >= SELECTOR_CACHE_CAP {
            cache.clear();
        }
        cache.insert(selector.to_string(), cached.clone());
    });
    Ok(cached)
}

pub fn parse_selector(selector: &str) -> Result<SelectorList<DitingSelector>, String> {
    Ok((*parse_selector_arc(selector)?).clone())
}

impl DomTree {
    /// Parse a single selector once and precompute its specificity — the
    /// only fact the cascade asks of a compiled rule today. Returns `None`
    /// if the selector fails to parse.
    pub fn compile_rule_selector(&self, selector: &str) -> Option<CompiledSelector> {
        let list = parse_selector(selector).ok()?;
        Some(CompiledSelector {
            specificity: list.slice().first()?.specificity(),
        })
    }
}

/// A parsed rule selector reduced to its specificity — the only fact the
/// cascade asks of a compiled rule today.
pub struct CompiledSelector {
    specificity: u32,
}

impl CompiledSelector {
    pub fn specificity(&self) -> u32 {
        self.specificity
    }
}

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
mod shadow_match;

pub(crate) use dirty::MatchDirty;
pub(crate) use match_index::MatchCacheBox;
pub use match_index::RuleMatchSets;
#[cfg(test)]
mod invalidation_tests;
#[cfg(test)]
mod remap_tests;
