//! Process-wide Public Suffix List (PSL) hooks shared by lower engine crates
//! (`diting_webidl`, `diting_webidl_yl`, `diting_runtime`, `diting_runtime_yl`)
//! without taking an upward dependency on `diting_net`.

use std::sync::OnceLock;

static PUBLIC_SUFFIX_CHECKER: OnceLock<fn(&str) -> bool> = OnceLock::new();
static REGISTRABLE_DOMAIN_RESOLVER: OnceLock<fn(&str) -> String> = OnceLock::new();

/// Register the PSL public-suffix predicate (supplied by `diting_js` from
/// `diting_net::site::is_known_public_suffix`) so lower layers (`diting_webidl`)
/// can reject public-suffix `document.domain` relaxations without depending on
/// `diting_net`.
pub fn register_public_suffix_checker(checker: fn(&str) -> bool) {
    let _ = PUBLIC_SUFFIX_CHECKER.set(checker);
}

/// Return whether `host` is a known public suffix according to the registered
/// PSL checker (falls back to `false` if no checker is registered).
#[inline]
pub fn is_known_public_suffix(host: &str) -> bool {
    PUBLIC_SUFFIX_CHECKER
        .get()
        .is_some_and(|checker| checker(host))
}

/// Register the PSL eTLD+1 registrable-domain resolver (supplied by `diting_js`
/// from `diting_net::site::registrable_domain`) so lower layers (`diting_webidl`)
/// compute schemeful sites identically to cookie/Fetch partitioning without
/// depending on `diting_net`.
pub fn register_registrable_domain_resolver(resolver: fn(&str) -> String) {
    let _ = REGISTRABLE_DOMAIN_RESOLVER.set(resolver);
}

/// Resolve `host`'s registrable domain (eTLD+1) using the registered PSL
/// resolver, returning `None` if no resolver has been registered yet.
#[inline]
pub fn registrable_domain(host: &str) -> Option<String> {
    REGISTRABLE_DOMAIN_RESOLVER
        .get()
        .map(|resolver| resolver(host))
}
