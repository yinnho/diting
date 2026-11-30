// Named-access batch resolution (Phase 5 刀12): the insertion scan's
// touched-name delta used to cost TWO string crossings per name — one
// window-registry lookup for the getter install decision, one
// document-registry lookup for the prop stamp — so a 300-id innerHTML
// burst paid 600 round trips for work the Rust registry already owns.
// This op resolves the whole batch in one crossing: names cross as one
// JSON array (exact for every byte — NUL-join would corrupt NUL-bearing
// names), resolutions cross back as a direct v8 array parallel to the
// input order, each entry [mW, viaW, mD, viaD] with empty arrays for a
// non-bearing registry. The per-access getter path (_namedLookup) keeps
// the legacy string op — it fires per page READ, not per insertion.

use diting_ops::diting_op;
use diting_runtime::op_glue::{EncodeError, ToV8Object};
use diting_runtime::state::OpState;

use super::SharedState;

/// One registry's resolution of a single name: (nid, via) pairs in tree
/// order — empty when the name bears nothing there.
type RegistryMatches = Vec<(i32, &'static str)>;

pub(crate) struct NamedBatchResolution {
    /// Per input name, in order: (window matches, document matches).
    entries: Vec<(RegistryMatches, RegistryMatches)>,
}

impl ToV8Object for NamedBatchResolution {
    fn to_v8_object<'a, 'i>(
        self,
        scope: &mut v8::PinScope<'a, 'i>,
    ) -> Result<v8::Local<'a, v8::Value>, EncodeError> {
        fn pair_arrays<'a, 'i>(
            scope: &mut v8::PinScope<'a, 'i>,
            matches: &[(i32, &'static str)],
        ) -> Result<(v8::Local<'a, v8::Value>, v8::Local<'a, v8::Value>), EncodeError> {
            let m_arr = v8::Array::new(scope, matches.len() as i32);
            let v_arr = v8::Array::new(scope, matches.len() as i32);
            for (i, (nid, via)) in matches.iter().enumerate() {
                let nv: v8::Local<v8::Value> = v8::Integer::new(scope, *nid).into();
                m_arr
                    .set_index(scope, i as u32, nv)
                    .ok_or(EncodeError("array set"))?;
                let vs = v8::String::new(scope, via).ok_or(EncodeError("str alloc"))?;
                v_arr
                    .set_index(scope, i as u32, vs.into())
                    .ok_or(EncodeError("array set"))?;
            }
            Ok((m_arr.into(), v_arr.into()))
        }
        let outer = v8::Array::new(scope, self.entries.len() as i32);
        for (i, (w, d)) in self.entries.iter().enumerate() {
            let entry = v8::Array::new(scope, 4);
            let (mw, vw) = pair_arrays(scope, w)?;
            let (md, vd) = pair_arrays(scope, d)?;
            for (idx, v) in [(0u32, mw), (1, vw), (2, md), (3, vd)] {
                entry
                    .set_index(scope, idx, v)
                    .ok_or(EncodeError("array set"))?;
            }
            outer
                .set_index(scope, i as u32, entry.into())
                .ok_or(EncodeError("array set"))?;
        }
        Ok(outer.into())
    }
}

#[diting_op]
#[object]
pub(super) fn op_named_resolve_batch(
    state: &OpState,
    #[string] names_json: String,
) -> Result<NamedBatchResolution, deno_error::JsErrorBox> {
    let gs = state.borrow::<SharedState>().clone();
    let gs = gs.borrow();
    let empty = |entries| Ok(NamedBatchResolution { entries });
    let dom = match &gs.dom {
        Some(d) => d,
        None => return empty(Vec::new()),
    };
    let names: Vec<String> = serde_json::from_str(&names_json).unwrap_or_default();
    let mut reg = gs.named_reg.borrow_mut();
    reg.ensure_primed(dom);
    let entries = names
        .iter()
        .map(|name| {
            let w = reg
                .lookup(dom, name, false)
                .iter()
                .map(|(nid, via)| (nid.index() as i32, *via))
                .collect();
            let d = reg
                .lookup(dom, name, true)
                .iter()
                .map(|(nid, via)| (nid.index() as i32, *via))
                .collect();
            (w, d)
        })
        .collect();
    empty(entries)
}
