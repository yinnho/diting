// CSS.registerProperty bridge to the cascade's @property registry.
use diting_ops::diting_op;
use diting_runtime::state::OpState;

use super::SharedState;

fn resolve_initial_urls(initial: &str, base: &url::Url) -> String {
    let mut out = String::with_capacity(initial.len());
    let mut rest = initial;
    loop {
        let lower = rest.to_ascii_lowercase();
        let Some(start) = lower.find("url(") else {
            out.push_str(rest);
            break;
        };
        let Some(end_rel) = rest[start + 4..].find(')') else {
            out.push_str(rest);
            break;
        };
        let end = start + 4 + end_rel;
        out.push_str(&rest[..start]);
        let raw_inner = rest[start + 4..end].trim();
        let unquoted = if (raw_inner.starts_with('"')
            && raw_inner.ends_with('"')
            && raw_inner.len() >= 2)
            || (raw_inner.starts_with('\'') && raw_inner.ends_with('\'') && raw_inner.len() >= 2)
        {
            &raw_inner[1..raw_inner.len() - 1]
        } else {
            raw_inner
        };
        if let Ok(abs) = base.join(unquoted) {
            out.push_str("url(\"");
            out.push_str(abs.as_str());
            out.push_str("\")");
        } else {
            out.push_str(&rest[start..=end]);
        }
        rest = &rest[end + 1..];
    }
    out
}

/// The JS-side registerProperty already validated its arguments; this mirrors
/// the registration into the per-realm `JsState` list and the Rust cascade
/// registry so the cascade sees `initialValue` and `inherits` without leaking
/// registrations across navigations or sibling realms. `initial` is "" when
/// the call had none.
#[diting_op]
pub(crate) fn op_register_property(
    state: &OpState,
    #[string] name: &str,
    #[string] syntax: &str,
    inherits: bool,
    #[string] initial: &str,
) {
    let shared = state.try_borrow::<SharedState>().cloned();
    let resolved_init = if !initial.is_empty()
        && (syntax.contains("<url>") || syntax.contains("<image>"))
        && initial.to_ascii_lowercase().contains("url(")
    {
        shared
            .as_ref()
            .and_then(|sh| {
                let gs = sh.borrow();
                let doc_url = gs.document.url();
                let base = url::Url::parse(&doc_url).ok()?;
                if let Some(dom) = gs.dom.as_ref() {
                    if let Ok(Some(base_el)) = dom.query_selector("base[href]") {
                        if let Some(href) = dom
                            .with_node(base_el, |n| n.get_attribute("href").map(str::to_string))
                            .flatten()
                        {
                            if let Ok(joined) = base.join(href.trim()) {
                                return Some(joined);
                            }
                        }
                    }
                }
                Some(base)
            })
            .map(|base| resolve_initial_urls(initial, &base))
            .unwrap_or_else(|| initial.to_string())
    } else {
        initial.to_string()
    };
    let init_opt = (!resolved_init.is_empty()).then_some(resolved_init);
    if let Some(shared) = shared {
        let gs = shared.borrow();
        {
            const MAX_REGISTERED_PROPS: usize = 4096;
            let mut list = gs.registered_props.borrow_mut();
            if let Some(entry) = list.iter_mut().find(|e| e.0 == name) {
                entry.1 = syntax.to_string();
                entry.2 = inherits;
                entry.3 = init_opt;
            } else if list.len() < MAX_REGISTERED_PROPS {
                list.push((name.to_string(), syntax.to_string(), inherits, init_opt));
            }
        }
        #[cfg(feature = "screenshot")]
        {
            // Keep `sheet_parse_cache` intact: `sync_js_entries` /
            // `PropsScopeGuard` always overlays `registered_props` on top of
            // parsed `@property` snapshots, so stylesheet parsing need not
            // re-run on every `CSS.registerProperty` call.
            *gs.var_rules_cache.borrow_mut() = None;
            gs.drop_layout();
        }
    } else {
        diting_css::props::register_js(name, syntax, inherits, init_opt.as_deref());
    }
}
