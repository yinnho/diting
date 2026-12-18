//! Native Rust implementations of 4 DOM/event JS files (Phase D1d):
//! - `event_facade.js` (`_eventState`, `__diting_markTrusted`, `window.{add,remove}EventListener`/`dispatchEvent`)
//! - `nodelist.js` (`NodeList`, `_nodeList`, `__diting_mkNodeList`)
//! - `domattr.js` (`Attr`, `__diting_mkAttr`)
//! - `details_summary.js` (`HTMLDetailsElement.{open, name}`, `__detailsAttr`, `__summaryActivation`)

use super::convert::throw_type_error as fail;
use super::dom_shims_d1c::install_hidden_val;
use super::finalize_window::{make_native_fn, wm_get, wm_set, RawCb};
use super::tail_chrome157::make_ctor;
use super::tail_dom_canvas::{
    alloc_patch_slot, define_accessor, new_wm, proto_of, read_patch_slot,
};
use super::v8_util::{as_arr, as_fn, as_set, idx_obj, idx_u32, istr, read_slot_obj, webidl_cb};
use v8::{Local, Name, PropertyAttribute};

pub(crate) fn dom_shims_d1d_external_refs() -> [RawCb; 27] {
    [
        cb_mark_trusted,
        cb_nodelist_ctor,
        cb_nodelist_make,
        cb_nodelist_len,
        cb_nodelist_item,
        cb_nodelist_for_each,
        cb_nodelist_iter,
        cb_nodelist_tag,
        cb_attr_ctor,
        cb_mk_attr,
        cb_attr_value_get,
        cb_attr_value_set,
        cb_attr_node_name,
        cb_attr_node_type,
        cb_attr_null,
        cb_attr_child_nodes,
        cb_attr_false,
        cb_attr_owner_doc,
        cb_attr_text_content_set,
        cb_details_attr,
        cb_details_toggle_fire,
        cb_details_open_get,
        cb_details_open_set,
        cb_details_name_get,
        cb_details_name_set,
        cb_summary_activation,
        cb_d1d_unused,
    ]
}

unsafe extern "C" fn cb_d1d_unused(_info: *const v8::FunctionCallbackInfo) {}

// ---------------------------------------------------------------------------
// 1. event_facade.js
// ---------------------------------------------------------------------------

webidl_cb!(fn cb_mark_trusted(scope, args, mut rv) {
    let ev = args.get(0);
    let global = scope.get_current_context().global(scope);
    let slot_idx = args.data().int32_value(scope).unwrap_or(-1);
    if let Some(es_fn) = read_patch_slot(scope, global, slot_idx).and_then(as_fn) {
        let k = istr(scope, b"isTrusted");
        let t = v8::Boolean::new(scope, true);
        let _ = es_fn.call(scope, global.into(), &[ev, k.into(), t.into()]);
    }
    rv.set(ev);
});

pub fn install_event_facade(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let ek = istr(scope, b"__diting_event_state");
    let es_val = global
        .get(scope, ek.into())
        .unwrap_or_else(|| v8::undefined(scope).into());
    let _ = global.delete(scope, ek.into());
    install_hidden_val(scope, global, "_eventState", es_val);
    let slot = alloc_patch_slot(scope, global, es_val);
    let smi = v8::Integer::new(scope, slot);
    if let Some(mt) = make_native_fn(
        scope,
        cb_mark_trusted,
        "__diting_markTrusted",
        1,
        Some(smi.into()),
    ) {
        let mk = istr(scope, b"__diting_markTrusted");
        global.set(scope, mk.into(), mt.into());
    }
    if let Some(etp) = proto_of(scope, global, "EventTarget") {
        for m in ["addEventListener", "removeEventListener", "dispatchEvent"] {
            let k = v8::String::new(scope, m).unwrap();
            if let Some(v) = etp.get(scope, k.into()) {
                global.set(scope, k.into(), v);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 2. nodelist.js
// ---------------------------------------------------------------------------

/// Allocate a plain `NodeList` instance directly via its private native
/// allocator (zero JS constructor call, immune to global monkey-patching).
pub(crate) fn alloc_nodelist_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let proto = crate::dom_wrapper::get_priv_proto(scope, global, b"diting::nodeListProto")
        .or_else(|| proto_of(scope, global, "NodeList"))?;
    crate::dom_wrapper::alloc_plain_instance(scope, proto)
}

webidl_cb!(fn cb_nodelist_ctor(scope, args) {
    if !args.is_construct_call() {
        fail(
            scope,
            "Failed to construct 'NodeList': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    fail(scope, "Failed to construct 'NodeList': Illegal constructor");
});

webidl_cb!(fn cb_nodelist_make(scope, global, args, mut rv) {
    let Some(nl) = alloc_nodelist_obj(scope, global) else {
        return;
    };
    let mut len = 0u32;
    if let Ok(els) = Local::<v8::Object>::try_from(args.get(0)) {
        let lk = istr(scope, b"length");
        len = els
            .get(scope, lk.into())
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        for i in 0..len {
            if let Some(v) = els.get_index(scope, i) {
                nl.set_index(scope, i, v);
            }
        }
    }
    let lenk = istr(scope, b"_len");
    let lenv = v8::Integer::new_from_unsigned(scope, len);
    let _ = nl.define_own_property(
        scope,
        lenk.into(),
        lenv.into(),
        PropertyAttribute::DONT_ENUM,
    );
    rv.set(nl.into());
});

webidl_cb!(fn cb_nodelist_len(scope, args, mut rv) {
    if let Some(len) = super::live_collections::live_nodelist_len(scope, args.this()) {
        rv
            .set(v8::Integer::new_from_unsigned(scope, len).into());
        return;
    }
    let k = istr(scope, b"_len");
    if let Some(v) = args.this().get(scope, k.into()) {
        rv.set(v);
    }
});

webidl_cb!(fn cb_nodelist_item(scope, args, mut rv) {
    let pre = "Failed to execute 'item' on 'NodeList'";
    if !super::value_families::require_args(scope, args.length(), 1, pre) {
        return;
    }
    let Some(idx_f) = super::convert::unsigned_long(scope, args.get(0), pre) else {
        return;
    };
    let idx = idx_f as u32;
if let Some(v) = args.this().get_index(scope, idx) {
        if !v.is_null_or_undefined() {
            rv.set(v);
            return;
        }
    }
    rv.set(v8::null(scope).into());
});

webidl_cb!(fn cb_nodelist_for_each(scope, args) {
    let Some(cb) = as_fn(args.get(0)) else {
        fail(scope, "Callback is not a function");
        return;
    };
    let this_arg = args.get(1);
    let this = args.this();
    let lk = istr(scope, b"length");
    let len = this
        .get(scope, lk.into())
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    for i in 0..len {
        if (i & 1023) == 1023 && scope.is_execution_terminating() {
            return;
        }
        let Some(item) = this.get_index(scope, i) else {
            return;
        };
        let idx = v8::Integer::new_from_unsigned(scope, i);
        if cb
            .call(scope, this_arg, &[item, idx.into(), this.into()])
            .is_none()
        {
            return;
        }
    }
});

// kind: 0=entries, 1=keys, 2=values / Symbol.iterator
webidl_cb!(fn cb_nodelist_iter(scope, args, mut rv) {
    let kind = args.data().int32_value(scope).unwrap_or(2);
    let this = args.this();
    let lk = istr(scope, b"length");
    let Some(len_v) = this.get(scope, lk.into()) else {
        return;
    };
    let len = len_v.uint32_value(scope).unwrap_or(0);
    let arr = v8::Array::new(scope, 0);
    for i in 0..len {
        if (i & 1023) == 1023 && scope.is_execution_terminating() {
            return;
        }
        let Some(item) = this.get_index(scope, i) else {
            return;
        };
        if arr.set_index(scope, i, item).is_none() {
            return;
        }
    }
    let mname = match kind {
        0 => "entries",
        1 => "keys",
        _ => "values",
    };
    let mk = v8::String::new(scope, mname).unwrap();
    if let Some(mf) = arr.get(scope, mk.into()).and_then(as_fn) {
        if let Some(it) = mf.call(scope, arr.into(), &[]) {
            rv.set(it);
        }
    }
});

webidl_cb!(fn cb_nodelist_tag(scope, mut rv) {
    let s = istr(scope, b"NodeList");
    rv.set(s.into());
});

pub fn install_nodelist(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let apk = istr(scope, b"__diting_accPrivs");
    if let Some(set) = global.get(scope, apk.into()).and_then(as_set) {
        let lk = istr(scope, b"_len");
        let _ = set.add(scope, lk.into());
    }

    let Some(nl_ctor) = make_ctor(scope, cb_nodelist_ctor, "NodeList", 0, None) else {
        return;
    };
    let nlk = istr(scope, b"NodeList");
    global.set(scope, nlk.into(), nl_ctor.into());
    let pk = istr(scope, b"prototype");
    if let Some(proto) = nl_ctor
        .get(scope, pk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        crate::dom_wrapper::attach_plain_allocator(scope, proto);
        crate::dom_wrapper::store_priv_proto(scope, global, b"diting::nodeListProto", proto);
        if let Some(lg) = make_native_fn(scope, cb_nodelist_len, "get length", 0, None) {
            let lk: Local<Name> = istr(scope, b"length").into();
            define_accessor(scope, proto, lk, Some(lg), None);
        }
        if let Some(itf) = make_native_fn(scope, cb_nodelist_item, "item", 1, None) {
            let k = istr(scope, b"item");
            let _ = proto.define_own_property(
                scope,
                k.into(),
                itf.into(),
                PropertyAttribute::DONT_ENUM,
            );
        }
        let arr_proto = {
            let ak = istr(scope, b"Array");
            let ap = istr(scope, b"prototype");
            global
                .get(scope, ak.into())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|a| a.get(scope, ap.into()))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        };
        if let Some(ap) = arr_proto {
            for name in ["forEach", "entries", "keys", "values"] {
                let k = v8::String::new(scope, name).unwrap();
                if let Some(f) = ap.get(scope, k.into()) {
                    let _ =
                        proto.define_own_property(scope, k.into(), f, PropertyAttribute::DONT_ENUM);
                    if name == "values" {
                        let sym = v8::Symbol::get_iterator(scope);
                        let _ = proto.define_own_property(
                            scope,
                            sym.into(),
                            f,
                            PropertyAttribute::DONT_ENUM,
                        );
                    }
                }
            }
        }
        if let Some(tg) =
            make_native_fn(scope, cb_nodelist_tag, "get [Symbol.toStringTag]", 0, None)
        {
            let sym: Local<Name> = v8::Symbol::get_to_string_tag(scope).into();
            define_accessor(scope, proto, sym, Some(tg), None);
        }
    }
    super::live_collections::install_live_nodelist_handler(scope, global);
    if let Some(mk_fn) = make_native_fn(scope, cb_nodelist_make, "_nodeList", 1, None) {
        install_hidden_val(scope, global, "_nodeList", mk_fn.into());
        let gmk = istr(scope, b"__diting_mkNodeList");
        global.set(scope, gmk.into(), mk_fn.into());
    }
}

// ---------------------------------------------------------------------------
// 3. domattr.js (Attr)
// ---------------------------------------------------------------------------

webidl_cb!(fn cb_attr_ctor(scope, args) {
    if !args.is_construct_call() {
        fail(
            scope,
            "Failed to construct 'Attr': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    fail(scope, "Failed to construct 'Attr': Illegal constructor");
});

webidl_cb!(fn cb_mk_attr(scope, global, args, mut rv) {
    let Some(proto) = crate::dom_wrapper::get_priv_proto(scope, global, b"diting::attrProto")
        .or_else(|| proto_of(scope, global, "Attr"))
    else {
        return;
    };
    let Some(inst) =
        crate::dom_wrapper::alloc_dom_node_no_nid(scope, proto, crate::dom_wrapper::DOM_BRAND_ATTR)
    else {
        return;
    };
    let lsk = istr(scope, b"__diting_liftSlot");
    let as_obj = global
        .get(scope, lsk.into())
        .and_then(as_fn)
        .and_then(|f| f.call(scope, global.into(), &[inst.into()]))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let name = args.get(0);
    let val_arg = args.get(1);
    let val_s = if val_arg.is_undefined() {
        v8::String::empty(scope)
    } else {
        match val_arg.to_string(scope) {
            Some(s) => s,
            None => return,
        }
    };
    let ns_arg = args.get(2);
    let ns_v: Local<v8::Value> = if ns_arg.is_undefined() {
        v8::null(scope).into()
    } else {
        ns_arg
    };
    let pfx_arg = args.get(3);
    let pfx_v: Local<v8::Value> = if pfx_arg.is_undefined() {
        v8::null(scope).into()
    } else {
        pfx_arg
    };
    let vk = istr(scope, b"_v");
    inst.set(scope, vk.into(), val_s.into());
    if let Some(as_o) = as_obj {
        let k0 = istr(scope, b"name");
        let k1 = istr(scope, b"localName");
        let k2 = istr(scope, b"namespaceURI");
        let k3 = istr(scope, b"prefix");
        let k4 = istr(scope, b"ownerElement");
        let k5 = istr(scope, b"specified");
        let nv = v8::null(scope);
        let tv = v8::Boolean::new(scope, true);
        as_o.set(scope, k0.into(), name);
        as_o.set(scope, k1.into(), name);
        as_o.set(scope, k2.into(), ns_v);
        as_o.set(scope, k3.into(), pfx_v);
        as_o.set(scope, k4.into(), nv.into());
        as_o.set(scope, k5.into(), tv.into());
    }
    rv.set(inst.into());
});

webidl_cb!(fn cb_attr_value_get(scope, args, mut rv) {
    let this = args.this();
    let ok = istr(scope, b"ownerElement");
    let nk = istr(scope, b"name");
if let Some(owner) = this
        .get(scope, ok.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let nsk = istr(scope, b"namespaceURI");
        let lk = istr(scope, b"localName");
        let ns_v = this
            .get(scope, nsk.into())
            .unwrap_or_else(|| v8::null(scope).into());
        let ln_v = this
            .get(scope, lk.into())
            .unwrap_or_else(|| v8::undefined(scope).into());
        let gnsk = istr(scope, b"getAttributeNS");
        if let Some(gf) = owner.get(scope, gnsk.into()).and_then(as_fn) {
            if let Some(v) = gf.call(scope, owner.into(), &[ns_v, ln_v]) {
                if !v.is_null() {
                    rv.set(v);
                    return;
                }
            }
        } else {
            let gak = istr(scope, b"getAttribute");
            if let Some(gf) = owner.get(scope, gak.into()).and_then(as_fn) {
                let nm = this
                    .get(scope, nk.into())
                    .unwrap_or_else(|| v8::undefined(scope).into());
                if let Some(v) = gf.call(scope, owner.into(), &[nm]) {
                    if !v.is_null() {
                        rv.set(v);
                        return;
                    }
                }
            }
        }
    }
    let vk = istr(scope, b"_v");
    if let Some(v) = this.get(scope, vk.into()) {
        rv.set(v);
    }
});

webidl_cb!(fn cb_attr_value_set(scope, args) {
    let this = args.this();
    let Some(sv) = args.get(0).to_string(scope) else {
        return;
    };
    let vk = istr(scope, b"_v");
    this.set(scope, vk.into(), sv.into());
    let ok = istr(scope, b"ownerElement");
    if let Some(owner) = this
        .get(scope, ok.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let nsk = istr(scope, b"namespaceURI");
        let ns_v = this
            .get(scope, nsk.into())
            .unwrap_or_else(|| v8::null(scope).into());
        let nk = istr(scope, b"name");
        let nm = this
            .get(scope, nk.into())
            .unwrap_or_else(|| v8::undefined(scope).into());
        let sansk = istr(scope, b"setAttributeNS");
        if let Some(sf) = owner.get(scope, sansk.into()).and_then(as_fn) {
            let _ = sf.call(scope, owner.into(), &[ns_v, nm, sv.into()]);
        } else {
            let sak = istr(scope, b"setAttribute");
            if let Some(sf) = owner.get(scope, sak.into()).and_then(as_fn) {
                let _ = sf.call(scope, owner.into(), &[nm, sv.into()]);
            }
        }
    }
});

webidl_cb!(fn cb_attr_node_name(scope, args, mut rv) {
    let nk = istr(scope, b"name");
    if let Some(v) = args.this().get(scope, nk.into()) {
        rv.set(v);
    }
});

webidl_cb!(fn cb_attr_node_type(scope, mut rv) {
    rv.set(v8::Integer::new(scope, 2).into());
});

webidl_cb!(fn cb_attr_null(scope, mut rv) {
    rv.set(v8::null(scope).into());
});

webidl_cb!(fn cb_attr_false(scope, mut rv) {
    rv.set(v8::Boolean::new(scope, false).into());
});

webidl_cb!(fn cb_attr_child_nodes(scope, global, _, mut rv) {
    let nk = istr(scope, b"_nodeList");
    if let Some(nf) = global.get(scope, nk.into()).and_then(as_fn) {
        let empty = v8::Array::new(scope, 0);
        if let Some(res) = nf.call(scope, global.into(), &[empty.into()]) {
            rv.set(res);
        }
    }
});

webidl_cb!(fn cb_attr_owner_doc(scope, global, args, mut rv) {
    let this = args.this();
    let ok = istr(scope, b"ownerElement");
    if let Some(owner) = this
        .get(scope, ok.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let odk = istr(scope, b"ownerDocument");
        if let Some(doc) = owner.get(scope, odk.into()) {
            if !doc.is_null_or_undefined() {
                rv.set(doc);
                return;
            }
        }
    }
    let map_k = istr(scope, b"__diting_ownerDocs");
    if let Some(od) = global
        .get(scope, map_k.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let gk = istr(scope, b"get");
        if let Some(gf) = od.get(scope, gk.into()).and_then(as_fn) {
            if let Some(doc) = gf.call(scope, od.into(), &[this.into()]) {
                if !doc.is_null_or_undefined() {
                    rv.set(doc);
                    return;
                }
            }
        }
    }
    let dk = istr(scope, b"document");
    if let Some(v) = global.get(scope, dk.into()) {
        rv.set(v);
    }
});

webidl_cb!(fn cb_attr_text_content_set(scope, args) {
    let v = args.get(0);
    let sv = if v.is_null_or_undefined() {
        v8::String::empty(scope)
    } else {
        match v.to_string(scope) {
            Some(s) => s,
            None => return,
        }
    };
    let vk = istr(scope, b"value");
    args.this().set(scope, vk.into(), sv.into());
});

pub fn install_domattr(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let ak = istr(scope, b"Attr");
    if global
        .get(scope, ak.into())
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
    {
        return;
    }
    if let Some(mk) = make_native_fn(scope, cb_mk_attr, "__diting_mkAttr", 4, None) {
        let mk_k = istr(scope, b"__diting_mkAttr");
        global.set(scope, mk_k.into(), mk.into());
    }
    let tmpl = v8::FunctionTemplate::builder_raw(cb_attr_ctor)
        .length(1)
        .build(scope);
    tmpl.instance_template(scope).set_internal_field_count(2);
    tmpl.set_class_name(ak);
    let Some(ctor) = tmpl.get_function(scope) else {
        return;
    };
    ctor.set_name(ak);
    global.set(scope, ak.into(), ctor.into());
    let pk = istr(scope, b"prototype");
    let Some(proto) = ctor
        .get(scope, pk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    crate::dom_wrapper::attach_dom_allocator(scope, proto);
    crate::dom_wrapper::store_priv_proto(scope, global, b"diting::attrProto", proto);
    let def_acc = |sc: &mut v8::PinScope<'_, '_>, name: &str, g: RawCb, s: Option<RawCb>| {
        let nk: Local<Name> = v8::String::new(sc, name).unwrap().into();
        let gf = make_native_fn(sc, g, &format!("get {name}"), 0, None);
        let sf = s.and_then(|sb| make_native_fn(sc, sb, &format!("set {name}"), 1, None));
        define_accessor(sc, proto, nk, gf, sf);
    };
    def_acc(scope, "value", cb_attr_value_get, Some(cb_attr_value_set));
    def_acc(scope, "nodeName", cb_attr_node_name, None);
    def_acc(
        scope,
        "nodeValue",
        cb_attr_value_get,
        Some(cb_attr_text_content_set),
    );
    def_acc(scope, "nodeType", cb_attr_node_type, None);
    for n in [
        "parentNode",
        "parentElement",
        "firstChild",
        "lastChild",
        "previousSibling",
        "nextSibling",
    ] {
        def_acc(scope, n, cb_attr_null, None);
    }
    def_acc(scope, "childNodes", cb_attr_child_nodes, None);
    if let Some(hf) = make_native_fn(scope, cb_attr_false, "hasChildNodes", 0, None) {
        let hk = istr(scope, b"hasChildNodes");
        let _ =
            proto.define_own_property(scope, hk.into(), hf.into(), PropertyAttribute::DONT_ENUM);
    }
    def_acc(scope, "isConnected", cb_attr_false, None);
    def_acc(scope, "ownerDocument", cb_attr_owner_doc, None);
    def_acc(
        scope,
        "textContent",
        cb_attr_value_get,
        Some(cb_attr_text_content_set),
    );
    if let Some(np) = proto_of(scope, global, "Node") {
        let _ = proto.set_prototype(scope, np.into());
    }
}

// ---------------------------------------------------------------------------
// 4. details_summary.js
// ---------------------------------------------------------------------------

webidl_cb!(fn cb_details_toggle_fire(scope, args) {
    let Some(pair) = as_arr(args.data()) else {
        return;
    };
    let Some(wm) = idx_obj(scope, pair, 0) else {
        return;
    };
    let Some(el) = idx_obj(scope, pair, 1) else {
        return;
    };
    let expected_gen = idx_u32(scope, pair, 2).unwrap_or(0);
    let Some(entry) = wm_get(scope, wm, el.into()).and_then(as_arr) else {
        return;
    };
    let cur_gen = idx_u32(scope, entry, 1).unwrap_or(0);
    if expected_gen != 0 && cur_gen != expected_gen {
        return;
    }
    let old_state = entry
        .get_index(scope, 0)
        .unwrap_or_else(|| istr(scope, b"closed").into());
    let dk = istr(scope, b"delete");
    if let Some(df) = wm.get(scope, dk.into()).and_then(as_fn) {
        let _ = df.call(scope, wm.into(), &[el.into()]);
    }
    let hk = istr(scope, b"hasAttribute");
    let open_k = istr(scope, b"open");
    let is_open = el
        .get(scope, hk.into())
        .and_then(as_fn)
        .and_then(|f| f.call(scope, el.into(), &[open_k.into()]))
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    let new_state = v8::String::new(scope, if is_open { "open" } else { "closed" }).unwrap();
    let global = scope.get_current_context().global(scope);
    v8::tc_scope!(let tc, scope);
    let tek = istr(tc, b"ToggleEvent");
    let dp_k = istr(tc, b"dispatchEvent");
    if let (Some(te_ctor), Some(disp_fn)) = (
        global.get(tc, tek.into()).and_then(as_fn),
        el.get(tc, dp_k.into()).and_then(as_fn),
    ) {
        let init = v8::Object::new(tc);
        let osk = istr(tc, b"oldState");
        let nsk = istr(tc, b"newState");
        init.set(tc, osk.into(), old_state);
        init.set(tc, nsk.into(), new_state.into());
        let tk = istr(tc, b"toggle");
        if let Some(ev) = te_ctor.new_instance(tc, &[tk.into(), init.into()]) {
            if let Some(st) = crate::native::event::state_of(tc, ev) {
                let tr = v8::Boolean::new(tc, true);
                st.set_index(tc, crate::native::event::S_TRUSTED, tr.into());
            }
            let _ = disp_fn.call(tc, el.into(), &[ev.into()]);
        }
    }
    if tc.has_caught() {
        tc.reset();
    }
});

fn details_notify(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    wm: Local<v8::Object>,
    el: Local<v8::Object>,
    was_open: bool,
) {
    let (old_val, next_gen) = if let Some(prev) = wm_get(scope, wm, el.into()).and_then(as_arr) {
        let ov = prev.get_index(scope, 0).unwrap_or_else(|| {
            v8::String::new(scope, if was_open { "open" } else { "closed" })
                .unwrap()
                .into()
        });
        let g = idx_u32(scope, prev, 1).unwrap_or(0).wrapping_add(1);
        (ov, g)
    } else {
        let ov: Local<v8::Value> = v8::String::new(scope, if was_open { "open" } else { "closed" })
            .unwrap()
            .into();
        (ov, 1)
    };
    let entry = v8::Array::new(scope, 2);
    entry.set_index(scope, 0, old_val);
    let gv = v8::Integer::new_from_unsigned(scope, next_gen);
    entry.set_index(scope, 1, gv.into());
    wm_set(scope, wm, el.into(), entry.into());
    let pair = v8::Array::new(scope, 3);
    pair.set_index(scope, 0, wm.into());
    pair.set_index(scope, 1, el.into());
    pair.set_index(scope, 2, gv.into());
    let Some(fire_fn) = v8::Function::builder_raw(cb_details_toggle_fire)
        .data(pair.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    else {
        return;
    };
    let stk = istr(scope, b"setTimeout");
    if let Some(stf) = global.get(scope, stk.into()).and_then(as_fn) {
        let z = v8::Integer::new(scope, 0);
        let _ = stf.call(scope, global.into(), &[fire_fn.into(), z.into()]);
    }
}

fn details_is_html_details(scope: &mut v8::PinScope<'_, '_>, el: Local<v8::Object>) -> bool {
    let lnk = istr(scope, b"localName");
    if !el
        .get(scope, lnk.into())
        .is_some_and(|v| v.is_string() && v.to_rust_string_lossy(scope) == "details")
    {
        return false;
    }
    let nsk = istr(scope, b"namespaceURI");
    el.get(scope, nsk.into()).is_none_or(|v| {
        v.is_null_or_undefined() || v.to_rust_string_lossy(scope) == "http://www.w3.org/1999/xhtml"
    })
}

fn details_get_attr(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<v8::Object>,
    name: &str,
) -> Option<String> {
    let gak = istr(scope, b"getAttribute");
    let ak = v8::String::new(scope, name).unwrap();
    el.get(scope, gak.into())
        .and_then(as_fn)
        .and_then(|f| f.call(scope, el.into(), &[ak.into()]))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
}

fn details_has_open(scope: &mut v8::PinScope<'_, '_>, el: Local<v8::Object>) -> bool {
    let hk = istr(scope, b"hasAttribute");
    let ok = istr(scope, b"open");
    el.get(scope, hk.into())
        .and_then(as_fn)
        .and_then(|f| f.call(scope, el.into(), &[ok.into()]))
        .is_some_and(|v| v.boolean_value(scope))
}

fn details_remove_open(scope: &mut v8::PinScope<'_, '_>, el: Local<v8::Object>) {
    let rak = istr(scope, b"removeAttribute");
    let ok = istr(scope, b"open");
    if let Some(rf) = el.get(scope, rak.into()).and_then(as_fn) {
        let _ = rf.call(scope, el.into(), &[ok.into()]);
    }
}

fn details_collect_open_in_root<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    root: Local<'s, v8::Object>,
) -> Vec<Local<'s, v8::Object>> {
    let mut out = Vec::new();
    if details_is_html_details(scope, root) && details_has_open(scope, root) {
        out.push(root);
    }
    let qak = istr(scope, b"querySelectorAll");
    let sel = istr(scope, b"details[open]");
    if let Some(list) = root
        .get(scope, qak.into())
        .and_then(as_fn)
        .and_then(|f| f.call(scope, root.into(), &[sel.into()]))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let lk = istr(scope, b"length");
        let len = list
            .get(scope, lk.into())
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        for i in 0..len {
            if let Some(el) = idx_obj(scope, list, i) {
                if details_is_html_details(scope, el) {
                    out.push(el);
                }
            }
        }
    }
    out
}

fn details_root_of<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    el: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let grk = istr(scope, b"getRootNode");
    el.get(scope, grk.into())
        .and_then(as_fn)
        .and_then(|f| f.call(scope, el.into(), &[]))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

fn details_close_others_with_same_name(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) {
    let Some(nm) = details_get_attr(scope, el, "name").filter(|s| !s.is_empty()) else {
        return;
    };
    let Some(root) = details_root_of(scope, el) else {
        return;
    };
    for other in details_collect_open_in_root(scope, root) {
        if other.strict_equals(el.into()) {
            continue;
        }
        if details_get_attr(scope, other, "name").as_deref() == Some(nm.as_str())
            && details_has_open(scope, other)
        {
            details_remove_open(scope, other);
        }
    }
}

fn details_close_self_if_other_open(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) {
    if !details_has_open(scope, el) {
        return;
    }
    let Some(nm) = details_get_attr(scope, el, "name").filter(|s| !s.is_empty()) else {
        return;
    };
    let Some(root) = details_root_of(scope, el) else {
        return;
    };
    for other in details_collect_open_in_root(scope, root) {
        if other.strict_equals(el.into()) {
            continue;
        }
        if details_get_attr(scope, other, "name").as_deref() == Some(nm.as_str())
            && details_has_open(scope, other)
        {
            details_remove_open(scope, el);
            return;
        }
    }
}

pub(crate) fn on_details_attr_changed(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    el: Local<v8::Object>,
    attr_name: &str,
    had_open_before: bool,
    is_open_after: bool,
) {
    if !details_is_html_details(scope, el) {
        return;
    }
    if attr_name == "open" {
        if had_open_before == is_open_after {
            return;
        }
        let wm_priv_k = istr(scope, b"__diting_details_wm");
        let wm_priv_sym = v8::Private::for_api(scope, Some(wm_priv_k));
        if let Some(wm) = global
            .get_private(scope, wm_priv_sym)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let rs_loading = {
                let rsk = istr(scope, b"__documentReadyState__");
                global
                    .get(scope, rsk.into())
                    .is_some_and(|v| v.is_string() && v.to_rust_string_lossy(scope) == "loading")
            };
            details_notify(
                scope,
                global,
                wm,
                el,
                if rs_loading { false } else { had_open_before },
            );
        }
        if is_open_after {
            details_close_others_with_same_name(scope, el);
        }
    } else if attr_name == "name" {
        details_close_self_if_other_open(scope, el);
    }
}

pub(crate) fn on_details_inserted_subtree(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    node: Local<v8::Object>,
    from_inner_html: bool,
) {
    let ntk = istr(scope, b"nodeType");
    let nt = node
        .get(scope, ntk.into())
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if nt != 1 && nt != 11 {
        return;
    }
    let self_is_open_details = !from_inner_html
        && nt == 1
        && details_is_html_details(scope, node)
        && details_has_open(scope, node);
    let fek = istr(scope, b"firstElementChild");
    let has_elem_kids = node.get(scope, fek.into()).is_some_and(|v| v.is_object());
    if !self_is_open_details && !has_elem_kids {
        return;
    }
    let mut inserted_open: Vec<Local<v8::Object>> = Vec::new();
    if self_is_open_details {
        inserted_open.push(node);
    }
    if has_elem_kids {
        let qak = istr(scope, b"querySelectorAll");
        let sel = istr(scope, b"details[open]");
        if let Some(list) = node
            .get(scope, qak.into())
            .and_then(as_fn)
            .and_then(|f| f.call(scope, node.into(), &[sel.into()]))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let lk = istr(scope, b"length");
            let len = list
                .get(scope, lk.into())
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            for i in 0..len {
                if let Some(el) = idx_obj(scope, list, i) {
                    if details_is_html_details(scope, el) {
                        inserted_open.push(el);
                    }
                }
            }
        }
    }
    if inserted_open.is_empty() {
        return;
    }
    let Some(root) = details_root_of(scope, inserted_open[0]) else {
        return;
    };
    let wm_priv_k = istr(scope, b"__diting_details_wm");
    let wm_priv_sym = v8::Private::for_api(scope, Some(wm_priv_k));
    let wm = global
        .get_private(scope, wm_priv_sym)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());

    let mut kept_names: std::collections::HashSet<String> = std::collections::HashSet::new();
    for existing in details_collect_open_in_root(scope, root) {
        if inserted_open
            .iter()
            .any(|ins| existing.strict_equals((*ins).into()))
        {
            continue;
        }
        if let Some(nm) = details_get_attr(scope, existing, "name").filter(|s| !s.is_empty()) {
            kept_names.insert(nm);
        }
    }
    for el in inserted_open {
        if from_inner_html {
            if let Some(wm_obj) = wm {
                details_notify(scope, global, wm_obj, el, false);
            }
        }
        if let Some(nm) = details_get_attr(scope, el, "name").filter(|s| !s.is_empty()) {
            if kept_names.contains(&nm) {
                details_remove_open(scope, el);
            } else {
                kept_names.insert(nm);
            }
        }
    }
}

webidl_cb!(fn cb_details_attr(scope, args) {
    let Ok(el) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    if !details_is_html_details(scope, el) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(wm) = read_slot_obj(scope, global, wm_slot) else {
        return;
    };
    let was_open = details_has_open(scope, el);
    let rs_loading = {
        let rsk = istr(scope, b"__documentReadyState__");
        global
            .get(scope, rsk.into())
            .is_some_and(|v| v.is_string() && v.to_rust_string_lossy(scope) == "loading")
    };
    details_notify(
        scope,
        global,
        wm,
        el,
        if rs_loading { false } else { was_open },
    );
});

webidl_cb!(fn cb_details_open_get(scope, args, mut rv) {
    let this = args.this();
    let hk = istr(scope, b"hasAttribute");
    let ok = istr(scope, b"open");
    let v = this
        .get(scope, hk.into())
        .and_then(as_fn)
        .and_then(|f| f.call(scope, this.into(), &[ok.into()]))
        .unwrap_or_else(|| v8::Boolean::new(scope, false).into());
    rv.set(v);
});

webidl_cb!(fn cb_details_open_set(scope, args) {
    let this = args.this();
    let was = details_has_open(scope, this);
    let want = args.get(0).boolean_value(scope);
    if want == was {
        return;
    }
    let ok = istr(scope, b"open");
    if want {
        let sak = istr(scope, b"setAttribute");
        if let Some(sf) = this.get(scope, sak.into()).and_then(as_fn) {
            let empty = v8::String::empty(scope);
            let _ = sf.call(scope, this.into(), &[ok.into(), empty.into()]);
        }
    } else {
        details_remove_open(scope, this);
    }
});

webidl_cb!(fn cb_details_name_get(scope, args, mut rv) {
    let this = args.this();
    let gak = istr(scope, b"getAttribute");
    let nk = istr(scope, b"name");
    let v = this
        .get(scope, gak.into())
        .and_then(as_fn)
        .and_then(|f| f.call(scope, this.into(), &[nk.into()]))
        .filter(|v| !v.is_null_or_undefined())
        .unwrap_or_else(|| v8::String::empty(scope).into());
    rv.set(v);
});

webidl_cb!(fn cb_details_name_set(scope, args) {
    let this = args.this();
    let Some(sv) = args.get(0).to_string(scope) else {
        return;
    };
    let sak = istr(scope, b"setAttribute");
    let nk = istr(scope, b"name");
    if let Some(sf) = this.get(scope, sak.into()).and_then(as_fn) {
        let _ = sf.call(scope, this.into(), &[nk.into(), sv.into()]);
    }
});

webidl_cb!(fn cb_summary_activation(scope, args, mut rv) {
    let lnk = istr(scope, b"localName");
    let ntk = istr(scope, b"nodeType");
    let mk = istr(scope, b"matches");
    let pk = istr(scope, b"parentNode");
    let inter = istr(scope, b"a[href],button,input,select,textarea,label,summary");
    let mut cur = args.get(0);
    let mut summary: Option<Local<v8::Object>> = None;
    while let Ok(node) = Local::<v8::Object>::try_from(cur) {
        if node
            .get(scope, lnk.into())
            .map(|v| v.is_string() && v.to_rust_string_lossy(scope) == "summary")
            .unwrap_or(false)
        {
            summary = Some(node);
            break;
        }
        if node
            .get(scope, ntk.into())
            .and_then(|v| v.int32_value(scope))
            == Some(1)
        {
            if let Some(mf) = node.get(scope, mk.into()).and_then(as_fn) {
                if mf
                    .call(scope, node.into(), &[inter.into()])
                    .map(|v| v.boolean_value(scope))
                    .unwrap_or(false)
                {
                    rv.set(v8::Boolean::new(scope, false).into());
                    return;
                }
            }
        }
        let Some(next) = node.get(scope, pk.into()) else {
            break;
        };
        cur = next;
    }
    let Some(sum) = summary else {
        rv.set(v8::Boolean::new(scope, false).into());
        return;
    };
    let Some(details) = sum
        .get(scope, pk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        rv.set(v8::Boolean::new(scope, false).into());
        return;
    };
    if !details
        .get(scope, lnk.into())
        .map(|v| v.is_string() && v.to_rust_string_lossy(scope) == "details")
        .unwrap_or(false)
    {
        rv.set(v8::Boolean::new(scope, false).into());
        return;
    }
    let ck = istr(scope, b"children");
    if let Some(kids) = details
        .get(scope, ck.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let lk = istr(scope, b"length");
        let len = kids
            .get(scope, lk.into())
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        for i in 0..len {
            if let Some(c) = idx_obj(scope, kids, i) {
                if c.get(scope, lnk.into())
                    .map(|v| v.is_string() && v.to_rust_string_lossy(scope) == "summary")
                    .unwrap_or(false)
                {
                    if !c.strict_equals(sum.into()) {
                        rv.set(v8::Boolean::new(scope, false).into());
                        return;
                    }
                    break;
                }
            }
        }
    }
    let ok = istr(scope, b"open");
    let cur_open = details
        .get(scope, ok.into())
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    let flipped = v8::Boolean::new(scope, !cur_open);
    details.set(scope, ok.into(), flipped.into());
    rv.set(v8::Boolean::new(scope, true).into());
});

pub fn install_details_summary(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(dp) = proto_of(scope, global, "HTMLDetailsElement") else {
        return;
    };
    let Some(wm) = new_wm(scope, global) else {
        return;
    };
    let wm_slot = alloc_patch_slot(scope, global, wm.into());
    let wm_priv_k = istr(scope, b"__diting_details_wm");
    let wm_priv_sym = v8::Private::for_api(scope, Some(wm_priv_k));
    let _ = global.set_private(scope, wm_priv_sym, wm.into());
    let wsmi = v8::Integer::new(scope, wm_slot);
    if let Some(da) = make_native_fn(
        scope,
        cb_details_attr,
        "__detailsAttr",
        1,
        Some(wsmi.into()),
    ) {
        let k = istr(scope, b"__detailsAttr");
        global.set(scope, k.into(), da.into());
    }
    if let (Some(og), Some(os)) = (
        make_native_fn(scope, cb_details_open_get, "get open", 0, None),
        make_native_fn(scope, cb_details_open_set, "set open", 1, Some(wsmi.into())),
    ) {
        let ok: Local<Name> = istr(scope, b"open").into();
        define_accessor(scope, dp, ok, Some(og), Some(os));
    }
    if let (Some(ng), Some(ns)) = (
        make_native_fn(scope, cb_details_name_get, "get name", 0, None),
        make_native_fn(scope, cb_details_name_set, "set name", 1, None),
    ) {
        let nk: Local<Name> = istr(scope, b"name").into();
        define_accessor(scope, dp, nk, Some(ng), Some(ns));
    }
    if let Some(sa) = make_native_fn(scope, cb_summary_activation, "__summaryActivation", 1, None) {
        let k = istr(scope, b"__summaryActivation");
        global.set(scope, k.into(), sa.into());
    }
}

/// Called once when the parser reaches DCL (`__documentReadyState__ = 'interactive'`).
/// Enforces HTML `<details name="..." open>` mutual exclusivity for non-empty
/// names (including whitespace-only names like `" "`) and queues the initial
/// parser-insertion `ToggleEvent` (`closed -> open`) for open `<details>` elements.
pub(crate) fn run_details_parser_init(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    v8::tc_scope!(let tc, scope);
    let dk = istr(tc, b"document");
    let Some(doc) = global
        .get(tc, dk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let qak = istr(tc, b"querySelectorAll");
    let Some(qaf) = doc.get(tc, qak.into()).and_then(as_fn) else {
        return;
    };
    let sel = istr(tc, b"details[open]");
    let Some(list) = qaf
        .call(tc, doc.into(), &[sel.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let lk = istr(tc, b"length");
    let len = list
        .get(tc, lk.into())
        .and_then(|v| v.uint32_value(tc))
        .unwrap_or(0);
    if len == 0 {
        return;
    }
    let wm_priv_k = istr(tc, b"__diting_details_wm");
    let wm_priv_sym = v8::Private::for_api(tc, Some(wm_priv_k));
    let wm = global
        .get_private(tc, wm_priv_sym)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let gak = istr(tc, b"getAttribute");
    let rak = istr(tc, b"removeAttribute");
    let nk = istr(tc, b"name");
    let ok = istr(tc, b"open");
    let mut seen_names: std::collections::HashSet<String> = std::collections::HashSet::new();
    for i in 0..len {
        let Some(el) = idx_obj(tc, list, i) else {
            continue;
        };
        let nm = el
            .get(tc, gak.into())
            .and_then(as_fn)
            .and_then(|f| f.call(tc, el.into(), &[nk.into()]))
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(tc))
            .unwrap_or_default();
        if !nm.is_empty() && !seen_names.insert(nm) {
            if let Some(rf) = el.get(tc, rak.into()).and_then(as_fn) {
                let _ = rf.call(tc, el.into(), &[ok.into()]);
            }
            continue;
        }
        if let Some(wm_obj) = wm {
            details_notify(tc, global, wm_obj, el, false);
        }
    }
    if tc.has_caught() {
        tc.reset();
    }
}
