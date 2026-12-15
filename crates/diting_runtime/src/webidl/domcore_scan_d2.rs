//! Direct Rust post-scan reaction pipeline for native `Node` tree mutators.
//!
//! Consumes the bitmask (`k`) emitted by `ScanPayload::to_v8_object` so plain
//! leaf/subtree mutations short-circuit quiescent subsystems (Custom Elements,
//! iframes, named-access deltas, `<script>`/`<link>`/`<style>` prep, and
//! inactive CSS animation/transition tracking) without bouncing through V8
//! global function lookups.

use v8::Local;

use super::blob_form_d1e::{call_global, get_prop};
use super::domcore_node_d2::{nid_val, sr_slot_arr};

#[inline]
fn istr<'s>(scope: &mut v8::PinScope<'s, '_>, bytes: &[u8]) -> Local<'s, v8::String> {
    v8::String::new_from_one_byte(scope, bytes, v8::NewStringType::Internalized).unwrap()
}

#[inline]
fn ce_ever_fast(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> bool {
    let k = istr(scope, b"__diting_ceEver");
    global.get(scope, k.into()).is_some_and(|v| v.is_true())
}

#[inline]
fn has_iframe_docs_fast(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> bool {
    let k = istr(scope, b"__diting_iframeDocCount");
    global
        .get(scope, k.into())
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0)
        > 0
}

#[inline]
pub(crate) fn scan_bits_of(
    scope: &mut v8::PinScope<'_, '_>,
    sc: Local<'_, v8::Object>,
) -> Option<i32> {
    let kk = istr(scope, b"k");
    sc.get(scope, kk.into()).and_then(|v| v.int32_value(scope))
}

pub(crate) fn post_remove_scan_reactions_ex(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sr_arr: Option<Local<'_, v8::Array>>,
    node_w: Local<'_, v8::Value>,
    scan: Option<Local<'_, v8::Object>>,
    bits: i32,
    is_elem_known: bool,
) {
    if let Some(sc) = scan {
        let has_frames = sr_arr
            .and_then(|a| a.get_index(scope, 5))
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            .map(|ir| super::iframe_registry_d1l::has_registered_frames_in_state(scope, ir))
            .unwrap_or_else(|| {
                let lk = istr(scope, b"length");
                global
                    .get(scope, lk.into())
                    .and_then(|v| v.int32_value(scope))
                    .unwrap_or(0)
                    > 0
            })
            || has_iframe_docs_fast(scope, global);
        if has_frames {
            let _ = call_global(scope, global, "__diting_pruneRemovedFrames", &[sc.into()]);
        }
        if (bits & 0x080) != 0 {
            let _ = call_global(
                scope,
                global,
                "__disconnectCustomElementsIn",
                &[node_w, sc.into()],
            );
        } else if ce_ever_fast(scope, global) {
            let nv: Local<v8::Value> = v8::null(scope).into();
            let _ = call_global(scope, global, "__disconnectCustomElementsIn", &[node_w, nv]);
        }
        if (bits & 0x200) != 0 {
            let k_nd = istr(scope, b"nd");
            if let Some(nd) = sc.get(scope, k_nd.into()) {
                let _ = call_global(scope, global, "_namedDelta", &[nd]);
            }
        }
    } else {
        let nv: Local<v8::Value> = v8::null(scope).into();
        let _ = call_global(scope, global, "__disconnectCustomElementsIn", &[node_w, nv]);
    }
    let anim_st = sr_arr
        .and_then(|a| a.get_index(scope, 4))
        .and_then(|v| Local::<v8::Array>::try_from(v).ok());
    super::anim_lifecycle_d1n::cancel_anims_and_transitions_direct(
        scope,
        global,
        anim_st,
        node_w,
        scan,
        bits,
        is_elem_known,
    );
    super::face_d1q::sync_face_after_dom_mutation(scope, global, node_w);
    if let Ok(no) = Local::<v8::Object>::try_from(node_w) {
        super::dom_shims_d1d::on_details_inserted_subtree(scope, global, no, false);
    }
}

pub(crate) fn in_iframe_doc_root(
    scope: &mut v8::PinScope<'_, '_>,
    node_w: Local<'_, v8::Value>,
) -> bool {
    let mut cur = Local::<v8::Object>::try_from(node_w).ok();
    for _ in 0..512 {
        let Some(n) = cur else { return false };
        if get_prop(scope, n, "_isIframeDocRoot").is_some_and(|v| v.boolean_value(scope)) {
            return true;
        }
        cur = get_prop(scope, n, "parentNode")
            .filter(|v| !v.is_null_or_undefined())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    }
    false
}

fn prepare_iframe_inserted_scripts(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sub: Local<'_, v8::Object>,
) {
    let k_s = istr(scope, b"s");
    let Some(s_arr) = sub
        .get(scope, k_s.into())
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    for i in 0..s_arr.length() {
        let Some(nv) = s_arr.get_index(scope, i) else {
            continue;
        };
        let n = nv.number_value(scope).unwrap_or(0.0);
        let num_v = v8::Number::new(scope, n);
        if let Some(script) = call_global(scope, global, "_wrapEl", &[num_v.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            super::iframe_scripts_d1l::prepare_iframe_dynamic_script(scope, global, script);
        }
    }
}

pub(crate) fn post_insert_scan_reactions_ex(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sr_arr: Option<Local<'_, v8::Array>>,
    node_w: Local<'_, v8::Value>,
    scan_v: Local<'_, v8::Value>,
    is_elem_known: bool,
) {
    if scan_v.is_int32() && scan_v.int32_value(scope) == Some(0) {
        if has_iframe_docs_fast(scope, global) && in_iframe_doc_root(scope, node_w) {
            if let Ok(no) = Local::<v8::Object>::try_from(node_w) {
                let nid = nid_val(scope, no);
                let k_f = istr(scope, b"f");
                let undef: Local<v8::Value> = v8::undefined(scope).into();
                if let Some(sub) = super::dom_tokens_life_d1g::run_scan_op(
                    scope, global, 3, nid, undef, false, None,
                )
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    if sub
                        .get(scope, k_f.into())
                        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                        .is_some_and(|a| a.length() > 0)
                    {
                        let _ =
                            call_global(scope, global, "_registerIframesIn", &[node_w, sub.into()]);
                    }
                    let sub_bits = scan_bits_of(scope, sub).unwrap_or(0);
                    if (sub_bits & 0x008) != 0 {
                        prepare_iframe_inserted_scripts(scope, global, sub);
                    }
                    if (sub_bits & 0x030) != 0 {
                        super::domhit_prep_d1j::prepare_inserted_subtree_direct(
                            scope,
                            global,
                            node_w,
                            sub,
                            (sub_bits & 0x030) | 0x001,
                            None,
                            is_elem_known,
                        );
                    }
                }
            }
        }
        if ce_ever_fast(scope, global) {
            if let Ok(no) = Local::<v8::Object>::try_from(node_w) {
                if super::face_d1q::is_foreign_doc_connected(scope, global, no) {
                    super::face_d1q::connect_upgraded_ces_in_foreign_doc(scope, global, no);
                }
            }
        }
        super::face_d1q::sync_face_after_dom_mutation(scope, global, node_w);
        if let Ok(no) = Local::<v8::Object>::try_from(node_w) {
            super::dom_shims_d1d::on_details_inserted_subtree(scope, global, no, false);
        }
        return;
    }
    let Ok(sc) = Local::<v8::Object>::try_from(scan_v) else {
        let nv: Local<v8::Value> = v8::null(scope).into();
        let _ = call_global(scope, global, "__prepareInsertedSubtree", &[node_w, nv]);
        return;
    };
    let Some(bits) = scan_bits_of(scope, sc) else {
        let k_s = istr(scope, b"s");
        if !sc.get(scope, k_s.into()).is_some_and(|v| v.is_array()) {
            let nv: Local<v8::Value> = v8::null(scope).into();
            let _ = call_global(scope, global, "__prepareInsertedSubtree", &[node_w, nv]);
            return;
        }
        let _ = call_global(
            scope,
            global,
            "__prepareInsertedSubtree",
            &[node_w, sc.into()],
        );
        return;
    };
    if (bits & 0x004) != 0 {
        let _ = call_global(scope, global, "__moArm", &[]);
    }
    if (bits & 0x002) != 0 {
        let _ = call_global(scope, global, "__disconnectMovedElements", &[sc.into()]);
    }
    if (bits & 0x040) != 0 {
        let _ = call_global(scope, global, "_registerIframesIn", &[node_w, sc.into()]);
    } else if (bits & 0x001) == 0
        && has_iframe_docs_fast(scope, global)
        && in_iframe_doc_root(scope, node_w)
    {
        if let Ok(no) = Local::<v8::Object>::try_from(node_w) {
            let nid = nid_val(scope, no);
            let k_f = istr(scope, b"f");
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            if let Some(sub) =
                super::dom_tokens_life_d1g::run_scan_op(scope, global, 3, nid, undef, false, None)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if sub
                    .get(scope, k_f.into())
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                    .is_some_and(|a| a.length() > 0)
                {
                    let _ = call_global(scope, global, "_registerIframesIn", &[node_w, sub.into()]);
                }
                let sub_bits = scan_bits_of(scope, sub).unwrap_or(0);
                if (sub_bits & 0x008) != 0 {
                    prepare_iframe_inserted_scripts(scope, global, sub);
                }
                if (sub_bits & 0x030) != 0 {
                    super::domhit_prep_d1j::prepare_inserted_subtree_direct(
                        scope,
                        global,
                        node_w,
                        sub,
                        (sub_bits & 0x030) | 0x001,
                        None,
                        is_elem_known,
                    );
                }
            }
        }
    }
    if (bits & 0x200) != 0 {
        let k_nd = istr(scope, b"nd");
        if let Some(nd) = sc.get(scope, k_nd.into()) {
            let _ = call_global(scope, global, "_namedDelta", &[nd]);
        }
    }
    let anim_st = sr_arr
        .and_then(|a| a.get_index(scope, 4))
        .and_then(|v| Local::<v8::Array>::try_from(v).ok());
    super::domhit_prep_d1j::prepare_inserted_subtree_direct(
        scope,
        global,
        node_w,
        sc,
        bits,
        anim_st,
        is_elem_known,
    );
    if (bits & 0x001) == 0 && (bits & 0x020) == 0 && ce_ever_fast(scope, global) {
        if let Ok(no) = Local::<v8::Object>::try_from(node_w) {
            if super::face_d1q::is_foreign_doc_connected(scope, global, no) {
                super::face_d1q::connect_upgraded_ces_in_foreign_doc(scope, global, no);
            }
        }
    }
    super::face_d1q::sync_face_after_dom_mutation(scope, global, node_w);
    if let Ok(no) = Local::<v8::Object>::try_from(node_w) {
        super::dom_shims_d1d::on_details_inserted_subtree(scope, global, no, false);
    }
}

pub(crate) fn post_insert_scan_reactions(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    node_w: Local<'_, v8::Value>,
    scan_v: Local<'_, v8::Value>,
) {
    let sr_arr = sr_slot_arr(scope, global);
    post_insert_scan_reactions_ex(scope, global, sr_arr, node_w, scan_v, false);
}
