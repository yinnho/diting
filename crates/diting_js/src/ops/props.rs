// CSS.registerProperty bridge to the cascade's @property registry.
use diting_ops::diting_op;
use diting_runtime::state::OpState;

use super::SharedState;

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
    let init_opt = (!initial.is_empty()).then(|| initial.to_string());
    diting_css::props::register_js(name, syntax, inherits, init_opt.as_deref());
    let shared = state.try_borrow::<SharedState>().cloned();
    if let Some(shared) = shared {
        let gs = shared.borrow();
        {
            let mut list = gs.registered_props.borrow_mut();
            if let Some(entry) = list.iter_mut().find(|e| e.0 == name) {
                entry.1 = syntax.to_string();
                entry.2 = inherits;
                entry.3 = init_opt;
            } else {
                list.push((name.to_string(), syntax.to_string(), inherits, init_opt));
            }
        }
        #[cfg(feature = "screenshot")]
        {
            *gs.sheet_parse_cache.borrow_mut() = None;
            gs.drop_layout();
        }
    }
}
