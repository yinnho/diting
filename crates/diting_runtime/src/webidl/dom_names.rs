//! WHATWG DOM Standard name & namespace validation helpers (`createElement`,
//! `createElementNS`, `createDocument`, `createAttribute`, `createAttributeNS`,
//! `setAttributeNS`, `toggleAttribute`).

use super::convert::throw_dom_exception;

pub(crate) const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";
pub(crate) const XMLNS_NS: &str = "http://www.w3.org/2000/xmlns/";

fn is_ascii_ws(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\x0C' | '\r' | ' ')
}

/// Modern WHATWG DOM valid element local name.
pub(crate) fn is_valid_element_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if first.is_ascii_alphabetic() {
        chars.all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(c, '-' | '.' | '_')
                || (c as u32) >= 0x80
        })
    } else if first == ':' || first == '_' || (first as u32) >= 0x80 {
        chars.all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(c, '-' | '.' | '_' | ':')
                || (c as u32) >= 0x80
        })
    } else {
        false
    }
}

/// Modern WHATWG DOM valid attribute local name: non-empty, no ASCII
/// whitespace, NUL, '/', '=', or '>'.
pub(crate) fn is_valid_attribute_name(name: &str) -> bool {
    !name.is_empty()
        && !name
            .chars()
            .any(|c| is_ascii_ws(c) || matches!(c, '\0' | '/' | '=' | '>'))
}

/// Validate a namespace + qualifiedName pair for elements (`createElementNS`,
/// `createDocument`), returning `(normalized_ns, prefix, local_name)`.
pub(crate) fn validate_and_extract_element(
    scope: &mut v8::PinScope<'_, '_>,
    ns: Option<String>,
    qn: &str,
) -> Option<(Option<String>, Option<String>, String)> {
    let ns = ns.filter(|s| !s.is_empty());
    let (prefix, local_name) = match qn.split_once(':') {
        Some((p, l)) => {
            if p.is_empty()
                || l.is_empty()
                || !is_valid_element_name(p)
                || !l.chars().all(|c| {
                    c.is_ascii_alphanumeric()
                        || matches!(c, '-' | '.' | '_' | ':')
                        || (c as u32) >= 0x80
                })
                || l.chars().next().is_some_and(|c| c.is_ascii_digit() || c == '-' || c == '.')
            {
                throw_dom_exception(
                    scope,
                    &format!("The qualified name provided ('{qn}') contains an invalid character."),
                    "InvalidCharacterError",
                );
                return None;
            }
            (Some(p.to_string()), l.to_string())
        }
        None => {
            if !is_valid_element_name(qn) {
                throw_dom_exception(
                    scope,
                    &format!("The qualified name provided ('{qn}') contains an invalid character."),
                    "InvalidCharacterError",
                );
                return None;
            }
            (None, qn.to_string())
        }
    };
    validate_namespace_combo(scope, ns.as_deref(), prefix.as_deref(), qn)?;
    Some((ns, prefix, local_name))
}

/// Validate a namespace + qualifiedName pair for attributes (`createAttributeNS`,
/// `setAttributeNS`), returning `(normalized_ns, prefix, local_name)`.
pub(crate) fn validate_and_extract_attr(
    scope: &mut v8::PinScope<'_, '_>,
    ns: Option<String>,
    qn: &str,
) -> Option<(Option<String>, Option<String>, String)> {
    let ns = ns.filter(|s| !s.is_empty());
    if !is_valid_attribute_name(qn) {
        throw_dom_exception(
            scope,
            &format!("The qualified name provided ('{qn}') contains an invalid character."),
            "InvalidCharacterError",
        );
        return None;
    }
    let (prefix, local_name) = match qn.split_once(':') {
        Some((p, l)) => {
            if p.is_empty() || l.is_empty() {
                throw_dom_exception(
                    scope,
                    &format!("The qualified name provided ('{qn}') contains an invalid character."),
                    "InvalidCharacterError",
                );
                return None;
            }
            (Some(p.to_string()), l.to_string())
        }
        None => (None, qn.to_string()),
    };
    validate_namespace_combo(scope, ns.as_deref(), prefix.as_deref(), qn)?;
    Some((ns, prefix, local_name))
}

fn validate_namespace_combo(
    scope: &mut v8::PinScope<'_, '_>,
    ns: Option<&str>,
    prefix: Option<&str>,
    qn: &str,
) -> Option<()> {
    if prefix.is_some() && ns.is_none() {
        throw_dom_exception(
            scope,
            &format!("The namespace URI provided ('') is not valid for the qualified name '{qn}'."),
            "NamespaceError",
        );
        return None;
    }
    if prefix == Some("xml") && ns != Some(XML_NS) {
        throw_dom_exception(
            scope,
            "The 'xml' prefix can only be used with the XML namespace.",
            "NamespaceError",
        );
        return None;
    }
    if (prefix == Some("xmlns") || qn == "xmlns") && ns != Some(XMLNS_NS) {
        throw_dom_exception(
            scope,
            "The 'xmlns' prefix or qualified name can only be used with the XMLNS namespace.",
            "NamespaceError",
        );
        return None;
    }
    if ns == Some(XMLNS_NS) && prefix != Some("xmlns") && qn != "xmlns" {
        throw_dom_exception(
            scope,
            "The XMLNS namespace can only be used with the 'xmlns' prefix or qualified name.",
            "NamespaceError",
        );
        return None;
    }
    Some(())
}
