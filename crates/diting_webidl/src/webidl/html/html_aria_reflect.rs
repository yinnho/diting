//! WHATWG HTML §2.7.2 ARIA Element / Element-Array Reflection
//! (`ariaActiveDescendantElement`, `ariaControlsElements`,
//! `ariaDescribedByElements`, `ariaDetailsElements`,
//! `ariaErrorMessageElements`, `ariaFlowToElements`, `ariaLabelledByElements`).

use std::cell::Cell;
use v8::{self, Local};

use crate::webidl::core::v8_util::{as_arr, as_fn, as_obj, istr, webidl_cb};
use crate::webidl::fetch::blob_form::{call_method, get_prop, set_prop, v8_str};

thread_local! {
    static IN_ARIA_REFLECT_SETTER: Cell<bool> = const { Cell::new(false) };
}

const PRIV_ARIA_STATE: &[u8] = b"diting#ariaElemReflect";

/// Metadata table for the 7 Chrome-157 ARIA element-reflection properties.
/// Tuple: `(idl_name, content_attr, is_array)`.
pub(crate) const ARIA_ELEM_SPECS: &[(&str, &str, bool)] = &[
    (
        "ariaActiveDescendantElement",
        "aria-activedescendant",
        false,
    ),
    ("ariaControlsElements", "aria-controls", true),
    ("ariaDescribedByElements", "aria-describedby", true),
    ("ariaDetailsElements", "aria-details", true),
    ("ariaErrorMessageElements", "aria-errormessage", true),
    ("ariaFlowToElements", "aria-flowto", true),
    ("ariaLabelledByElements", "aria-labelledby", true),
];

fn aria_state_priv<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = istr(scope, PRIV_ARIA_STATE);
    v8::Private::for_api(scope, Some(k))
}

fn unwrap_el<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    el: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    crate::webidl::core::dispatch::unwrap_platform_proxy(scope, el)
        .unwrap_or_else(|| Local::new(scope, el))
}

fn get_or_init_aria_map<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    el: Local<'_, v8::Object>,
    create: bool,
) -> Option<Local<'s, v8::Object>> {
    let raw = unwrap_el(scope, el);
    let pk = aria_state_priv(scope);
    if let Some(m) = raw.get_private(scope, pk).and_then(as_obj) {
        return Some(m);
    }
    if !create {
        return None;
    }
    let m = v8::Object::new(scope);
    let _ = raw.set_private(scope, pk, m.into());
    Some(m)
}

/// Called from `domcore_elem_attr` when author script calls `setAttribute` /
/// `removeAttribute` on an `aria-*` attribute: invalidates any explicitly set
/// IDL element reference for that content attribute.
#[inline]
pub(crate) fn on_aria_content_attr_mutated(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    attr_lower: &str,
) {
    if IN_ARIA_REFLECT_SETTER.with(Cell::get) {
        return;
    }
    let Some(map) = get_or_init_aria_map(scope, el, false) else {
        return;
    };
    let k = v8_str(scope, attr_lower);
    let _ = map.delete(scope, k.into());
}

fn is_element_obj(scope: &mut v8::PinScope<'_, '_>, v: Local<'_, v8::Value>) -> bool {
    let Some(o) = as_obj(v) else {
        return false;
    };
    let ntk = istr(scope, b"nodeType");
    o.get(scope, ntk.into()).and_then(|x| x.int32_value(scope)) == Some(1)
}

fn root_of<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    node: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    if let Some(r) = call_method(scope, node, "getRootNode", &[]).and_then(as_obj) {
        return r;
    }
    let mut cur = Local::new(scope, node);
    let pnk = istr(scope, b"parentNode");
    for _ in 0..2048 {
        match cur.get(scope, pnk.into()).and_then(as_obj) {
            Some(p) => cur = p,
            None => break,
        }
    }
    cur
}

/// HTML §2.7.2: `target` is a valid explicitly-set attr-associated element for
/// `element` iff `target`'s root is a shadow-including ancestor of `element`.
fn is_valid_aria_target(
    scope: &mut v8::PinScope<'_, '_>,
    element: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
) -> bool {
    let target_root = root_of(scope, target);
    let mut cur = Local::new(scope, element);
    let hk = istr(scope, b"host");
    for _ in 0..256 {
        let cur_root = root_of(scope, cur);
        if cur_root.strict_equals(target_root.into()) {
            return true;
        }
        // ShadowRoot has `.host` pointing to the host Element in the parent tree.
        let Some(host) = cur_root.get(scope, hk.into()).and_then(as_obj) else {
            return false;
        };
        cur = host;
    }
    false
}

/// Find the first Element in `root`'s tree (including `root` itself) whose `id`
/// content attribute equals `id_want`. Works for Documents, ShadowRoots, AND
/// disconnected Element / DocumentFragment subtrees.
fn find_first_elem_by_id_in_root<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    root: Local<'s, v8::Object>,
    id_want: &str,
) -> Option<Local<'s, v8::Object>> {
    if id_want.is_empty() {
        return None;
    }
    // Fast path for Document / ShadowRoot that implements getElementById.
    let gbk = istr(scope, b"getElementById");
    if let Some(f) = root.get(scope, gbk.into()).and_then(as_fn) {
        let id_v = v8_str(scope, id_want);
        v8::tc_scope!(let tc, scope);
        if let Some(res) = f.call(tc, root.into(), &[id_v.into()])
            && !tc.has_caught()
        {
            return as_obj(res);
        }
    }
    // Disconnected subtree tree-order DFS (includes `root` itself).
    let ntk = istr(scope, b"nodeType");
    let fck = istr(scope, b"firstChild");
    let nsk = istr(scope, b"nextSibling");
    let idk = v8_str(scope, "id");
    let mut stack: Vec<Local<'s, v8::Object>> = vec![root];
    let mut visited = 0usize;
    while let Some(cur) = stack.pop() {
        visited += 1;
        if visited > 100_000 {
            break;
        }
        if cur
            .get(scope, ntk.into())
            .and_then(|v| v.int32_value(scope))
            == Some(1)
            && let Some(av) = call_method(scope, cur, "getAttribute", &[idk.into()])
            && av.is_string()
            && av.to_rust_string_lossy(scope) == id_want
        {
            return Some(cur);
        }
        let mut kids = Vec::new();
        let mut ch = cur.get(scope, fck.into()).and_then(as_obj);
        while let Some(c) = ch {
            kids.push(c);
            ch = c.get(scope, nsk.into()).and_then(as_obj);
        }
        for c in kids.into_iter().rev() {
            stack.push(c);
        }
    }
    None
}

fn freeze_array<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    elems: &[Local<'s, v8::Object>],
) -> Local<'s, v8::Value> {
    let arr = v8::Array::new(scope, elems.len() as i32);
    for (i, el) in elems.iter().enumerate() {
        arr.set_index(scope, i as u32, (*el).into());
    }
    let global = scope.get_current_context().global(scope);
    if let Some(oc) = get_prop(scope, global, "Object").and_then(as_obj)
        && let Some(fr) = call_method(scope, oc, "freeze", &[arr.into()])
    {
        return fr;
    }
    arr.into()
}

fn get_cached_or_freeze<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    el: Local<'_, v8::Object>,
    attr: &str,
    elems: &[Local<'s, v8::Object>],
) -> Local<'s, v8::Value> {
    let cache_key = format!("cache:{attr}");
    let map = get_or_init_aria_map(scope, el, true);
    if let Some(m) = map
        && let Some(prev) = get_prop(scope, m, &cache_key).and_then(as_arr)
        && prev.length() as usize == elems.len()
    {
        let mut same = true;
        for (i, want) in elems.iter().enumerate() {
            if !prev
                .get_index(scope, i as u32)
                .is_some_and(|v| v.strict_equals((*want).into()))
            {
                same = false;
                break;
            }
        }
        if same {
            return prev.into();
        }
    }
    let frozen = freeze_array(scope, elems);
    if let Some(m) = map {
        set_prop(scope, m, &cache_key, frozen);
    }
    frozen
}

fn get_attr_opt_str(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    attr: &str,
) -> Option<String> {
    let av = v8_str(scope, attr);
    let v = call_method(scope, el, "getAttribute", &[av.into()])?;
    if v.is_null_or_undefined() {
        return None;
    }
    Some(v.to_rust_string_lossy(scope))
}

fn set_attr_from_reflect(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    attr: &str,
    val: &str,
) {
    IN_ARIA_REFLECT_SETTER.with(|f| f.set(true));
    let ak = v8_str(scope, attr);
    let vv = v8_str(scope, val);
    let _ = call_method(scope, el, "setAttribute", &[ak.into(), vv.into()]);
    IN_ARIA_REFLECT_SETTER.with(|f| f.set(false));
}

fn remove_attr_from_reflect(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    attr: &str,
) {
    IN_ARIA_REFLECT_SETTER.with(|f| f.set(true));
    let ak = v8_str(scope, attr);
    let _ = call_method(scope, el, "removeAttribute", &[ak.into()]);
    IN_ARIA_REFLECT_SETTER.with(|f| f.set(false));
}

webidl_cb!(pub(crate) fn cb_aria_elem_get(scope, args, mut rv) -> Option<()> {
    let idx = args.data().int32_value(scope).unwrap_or(-1) as usize;
    let (_, attr, is_array) = *ARIA_ELEM_SPECS.get(idx)?;
    let el = args.this();
    let content_attr = get_attr_opt_str(scope, el, attr);

    if !is_array {
        // Single-element reflection (ariaActiveDescendantElement)
        if let Some(m) = get_or_init_aria_map(scope, el, false)
            && let Some(explicit) = get_prop(scope, m, attr)
            && !explicit.is_undefined()
        {
            if let Some(target) = as_obj(explicit)
                && is_valid_aria_target(scope, el, target)
            {
                rv.set(target.into());
                return None;
            }
            rv.set_null();
            return None;
        }
        let Some(id_str) = content_attr else {
            rv.set_null();
            return None;
        };
        if id_str.is_empty() {
            rv.set_null();
            return None;
        }
        let root = root_of(scope, el);
        if let Some(found) = find_first_elem_by_id_in_root(scope, root, &id_str) {
            rv.set(found.into());
        } else {
            rv.set_null();
        }
        return None;
    }

    // Element-array reflection (FrozenArray<Element>?)
    let mut resolved: Vec<Local<'_, v8::Object>> = Vec::new();
    let has_explicit = get_or_init_aria_map(scope, el, false)
        .and_then(|m| get_prop(scope, m, attr))
        .and_then(as_arr);
    if let Some(exp_arr) = has_explicit {
        for i in 0..exp_arr.length() {
            if let Some(cand) = exp_arr.get_index(scope, i).and_then(as_obj)
                && is_valid_aria_target(scope, el, cand)
            {
                resolved.push(cand);
            }
        }
        let out = get_cached_or_freeze(scope, el, attr, &resolved);
        rv.set(out);
        return None;
    }
    let Some(attr_val) = content_attr else {
        rv.set_null();
        return None;
    };
    let root = root_of(scope, el);
    for tok in attr_val.split_ascii_whitespace() {
        if let Some(found) = find_first_elem_by_id_in_root(scope, root, tok) {
            resolved.push(found);
        }
    }
    let out = get_cached_or_freeze(scope, el, attr, &resolved);
    rv.set(out);
});

webidl_cb!(pub(crate) fn cb_aria_elem_set(scope, args) -> Option<()> {
    let idx = args.data().int32_value(scope).unwrap_or(-1) as usize;
    let (idl_name, attr, is_array) = *ARIA_ELEM_SPECS.get(idx)?;
    let el = args.this();
    let val = args.get(0);

    if val.is_null_or_undefined() {
        if let Some(m) = get_or_init_aria_map(scope, el, false) {
            let k = v8_str(scope, attr);
            let _ = m.delete(scope, k.into());
            let ck = v8_str(scope, &format!("cache:{attr}"));
            let _ = m.delete(scope, ck.into());
        }
        remove_attr_from_reflect(scope, el, attr);
        return None;
    }

    if !is_array {
        if !is_element_obj(scope, val) {
            let msg = format!(
                "Failed to set the '{idl_name}' property on 'Element': Failed to convert value to 'Element'."
            );
            crate::webidl::core::convert::throw_type_error(scope, &msg);
            return None;
        }
        if let Some(m) = get_or_init_aria_map(scope, el, true) {
            set_prop(scope, m, attr, val);
        }
        set_attr_from_reflect(scope, el, attr, "");
        return None;
    }

    // Element-array setter: requires iterable of Element (not string/number/Element itself).
    let Some(obj) = as_obj(val) else {
        let msg = format!(
            "Failed to set the '{idl_name}' property on 'Element': The provided value cannot be converted to a sequence."
        );
        crate::webidl::core::convert::throw_type_error(scope, &msg);
        return None;
    };
    let iter_sym = v8::Symbol::get_iterator(scope);
    let Some(iter_fn) = obj.get(scope, iter_sym.into()).and_then(as_fn) else {
        let msg = format!(
            "Failed to set the '{idl_name}' property on 'Element': The object must have a callable @@iterator property."
        );
        crate::webidl::core::convert::throw_type_error(scope, &msg);
        return None;
    };
    let iter_obj = as_obj(iter_fn.call(scope, obj.into(), &[])?)?;
    let mut items: Vec<Local<'_, v8::Value>> = Vec::new();
    let nk = istr(scope, b"next");
    let dk = istr(scope, b"done");
    let vk = istr(scope, b"value");
    let next_fn = iter_obj.get(scope, nk.into()).and_then(as_fn)?;
    for _ in 0..10_000 {
        let step = as_obj(next_fn.call(scope, iter_obj.into(), &[])?)?;
        if step.get(scope, dk.into()).is_some_and(|d| d.boolean_value(scope)) {
            break;
        }
        let item = step.get(scope, vk.into())?;
        if !is_element_obj(scope, item) {
            let msg = format!(
                "Failed to set the '{idl_name}' property on 'Element': Failed to convert value to 'Element'."
            );
            crate::webidl::core::convert::throw_type_error(scope, &msg);
            return None;
        }
        items.push(item);
    }
    let store = v8::Array::new(scope, items.len() as i32);
    for (i, item) in items.iter().enumerate() {
        store.set_index(scope, i as u32, *item);
    }
    if let Some(m) = get_or_init_aria_map(scope, el, true) {
        set_prop(scope, m, attr, store.into());
        let ck = v8_str(scope, &format!("cache:{attr}"));
        let _ = m.delete(scope, ck.into());
    }
    set_attr_from_reflect(scope, el, attr, "");
});
