//! Native WebIDL `FontFace` & CSS Fonts validation (Phase C3b).

#[path = "fontface_match.rs"]
pub(super) mod match_css;

use super::blob_form_d1e::call_global;
use super::convert::{
    dom_string, fail, illegal_invocation, new_dom_exception, throw_dom_exception,
};
use super::finalize::obj_helpers;
use super::finalize_window::{
    alloc_patch_slot, define_accessor, make_native_fn, new_weak_map, read_patch_slot, wm_get,
    wm_set, RawCb,
};
use super::fontfaceset_api::{
    cb_doc_fonts_get, cb_ffs_add, cb_ffs_check, cb_ffs_clear, cb_ffs_delete, cb_ffs_entries,
    cb_ffs_foreach, cb_ffs_handler_get, cb_ffs_handler_set, cb_ffs_has, cb_ffs_illegal_ctor,
    cb_ffs_keys, cb_ffs_load, cb_ffs_load_return_hit, cb_ffs_ready_get, cb_ffs_size_get,
    cb_ffs_status_get, cb_ffs_values, install_fontfaceset,
};
use super::v8_util::{
    as_arr, as_fn, as_obj, idx_arr, idx_obj, idx_str_lossy, idx_u32, istr, webidl_cb,
};
use super::value_families::{
    build_iface, call_method, define_method_on, object_create, require_args, require_new,
    seal_iface,
};
use match_css::{encode_base64, parse_css_src_list, validate_ff_desc};
use v8::{Local, Name};

pub(crate) fn fontface_external_refs() -> [RawCb; 22] {
    [
        cb_ff_ctor,
        cb_ff_family_get,
        cb_ff_family_set,
        cb_ff_desc_get,
        cb_ff_desc_set,
        cb_ff_status_get,
        cb_ff_loaded_get,
        cb_ff_load,
        cb_ffs_illegal_ctor,
        cb_ffs_handler_get,
        cb_ffs_handler_set,
        cb_ffs_ready_get,
        cb_ffs_status_get,
        cb_ffs_size_get,
        cb_ffs_check,
        cb_ffs_load,
        cb_ffs_load_return_hit,
        cb_ffs_add,
        cb_ffs_clear,
        cb_ffs_delete,
        cb_ffs_entries,
        cb_ffs_foreach,
    ]
}

pub(crate) fn fontface_extra_external_refs() -> [RawCb; 4] {
    [cb_ffs_has, cb_ffs_keys, cb_ffs_values, cb_doc_fonts_get]
}

// ---------------------------------------------------------------------------
// FontFace defaults & helpers
// ---------------------------------------------------------------------------

pub(super) const FF_DEFAULTS: &[(&str, &str)] = &[
    ("style", "normal"),
    ("weight", "normal"),
    ("stretch", "normal"),
    ("unicodeRange", "U+0-10FFFF"),
    ("variant", "normal"),
    ("featureSettings", "normal"),
    ("display", "auto"),
    ("ascentOverride", "normal"),
    ("descentOverride", "normal"),
    ("lineGapOverride", "normal"),
    ("sizeAdjust", "100%"),
    ("variationSettings", "normal"),
];

// Accessor prop name -> descriptor storage key (width aliases stretch).
const FF_DESC_PROPS: &[(&str, &str)] = &[
    ("style", "style"),
    ("weight", "weight"),
    ("width", "stretch"),
    ("stretch", "stretch"),
    ("unicodeRange", "unicodeRange"),
    ("variant", "variant"),
    ("featureSettings", "featureSettings"),
    ("display", "display"),
    ("ascentOverride", "ascentOverride"),
    ("descentOverride", "descentOverride"),
    ("lineGapOverride", "lineGapOverride"),
    ("sizeAdjust", "sizeAdjust"),
    ("variationSettings", "variationSettings"),
];

const FONT_HELPERS_JS: &str = r#"(function(faceWm) {
  let seq = 1;
  function nextId() { return seq++; }
  function docNidOf(doc) {
    if (doc && doc._root && typeof doc._root._nid === 'number' && doc._root._nid > 0) {
      return doc._root._nid;
    }
    return 0;
  }
  function syncFfs(ffsSt) {
    if (!ffsSt) return;
    const out = [];
    const pushFace = (f, isManual) => {
      const fst = faceWm.get(f);
      if (!fst || fst.status !== 'loaded') return;
      const d = fst.desc;
      out.push({
        id: fst.id,
        cssKey: isManual ? '' : (fst.cssKey || ''),
        family: fst.family,
        weight: d.weight,
        stretch: d.stretch,
        style: d.style,
        unicodeRange: d.unicodeRange,
        isManual,
        status: 'loaded',
      });
    };
    if (ffsSt.cssList) {
      for (const f of ffsSt.cssList) pushFace(f, false);
    }
    if (ffsSt.faces) {
      for (const f of ffsSt.faces) pushFace(f, true);
    }
    _domRaw('font_sync', String(docNidOf(ffsSt.doc)), JSON.stringify(out));
  }
  function syncOwners(st) {
    if (st && st.owners) {
      for (const ffsSt of st.owners) syncFfs(ffsSt);
    }
  }
  function toBase64(buf) {
    const bytes = new Uint8Array(buf);
    let bin = '';
    const chunk = 0x8000;
    for (let i = 0; i < bytes.length; i += chunk) {
      bin += String.fromCharCode.apply(null, bytes.subarray(i, i + chunk));
    }
    return btoa(bin);
  }
  async function asyncLoad(face, st, sources, startIdx) {
    for (let i = startIdx; i < sources.length; i++) {
      const pair = sources[i];
      const kind = pair[0], raw = pair[1];
      try {
        if (kind === 'local') {
          if (_domRaw('font_validate', String(st.id), 'local:' + raw) === 'ok') {
            st.status = 'loaded';
            syncOwners(st);
            st.resolve(face);
            return face;
          }
        } else if (kind === 'url') {
          if (raw.startsWith('data:')) {
            if (_domRaw('font_validate', String(st.id), raw) === 'ok') {
              st.status = 'loaded';
              syncOwners(st);
              st.resolve(face);
              return face;
            }
          } else {
            const base = st.baseUrl || (typeof document !== 'undefined' && document.baseURI) || (typeof location !== 'undefined' && location.href) || 'about:blank';
            const resolved = new URL(raw, base).href;
            let b64 = null;
            let swHandled = false;
            if (typeof fetch === 'function') {
              try {
                const swResp = await fetch(resolved, { __diting_sw_only: true, mode: 'cors', credentials: 'same-origin' });
                if (swResp !== null && swResp !== undefined) {
                  swHandled = true;
                  const ab = await swResp.arrayBuffer();
                  const swB64 = toBase64(ab);
                  const swHdrs = {};
                  if (swResp.headers && typeof swResp.headers.forEach === 'function') {
                    swResp.headers.forEach((v, k) => { swHdrs[k] = v; });
                  }
                  if (typeof _OPS !== 'undefined' && _OPS && typeof _OPS.op_fetch_url === 'function') {
                    await _OPS.op_fetch_url(
                      resolved,
                      '__DITING_SW_RECORD',
                      JSON.stringify({ __diting_resource_type: 'Font', __diting_sw_status: swResp.status || 200, __diting_sw_headers: swHdrs }),
                      swB64,
                      '',
                      'cors',
                      'same-origin',
                      '\0about:client'
                    );
                  }
                  if (swResp.status >= 200 && swResp.status < 300) {
                    b64 = swB64;
                  }
                }
              } catch (_) {
                swHandled = true;
                if (typeof _OPS !== 'undefined' && _OPS && typeof _OPS.op_fetch_url === 'function') {
                  await _OPS.op_fetch_url(
                    resolved,
                    '__DITING_SW_FAIL',
                    '{"__diting_resource_type":"Font"}',
                    '',
                    '',
                    'cors',
                    'same-origin',
                    '\0about:client'
                  );
                }
              }
            }
            if (!swHandled) {
              if (typeof _OPS !== 'undefined' && _OPS && typeof _OPS.op_fetch_url === 'function') {
                const origin = (typeof location !== 'undefined' && location.origin && location.origin !== 'null') ? location.origin : '';
                const rawRes = await _OPS.op_fetch_url(
                  resolved, 'GET', '{"__diting_resource_type":"Font"}', '', origin, 'cors', 'same-origin', '\0about:client'
                );
                const parsed = typeof rawRes === 'string' ? JSON.parse(rawRes) : rawRes;
                if (parsed && parsed.status >= 200 && parsed.status < 300 && typeof parsed.bodyBase64 === 'string') {
                  b64 = parsed.bodyBase64;
                }
              } else {
                const resp = await fetch(resolved);
                if (resp && resp.ok) {
                  b64 = toBase64(await resp.arrayBuffer());
                }
              }
            }
            if (b64 !== null && _domRaw('font_validate', String(st.id), b64) === 'ok') {
              st.status = 'loaded';
              syncOwners(st);
              st.resolve(face);
              return face;
            }
          }
        }
      } catch (_) {}
    }
    st.status = 'error';
    st.reject(new DOMException('A network error occurred.', 'NetworkError'));
  }
  return { nextId, docNidOf, syncFfs, syncOwners, asyncLoad };
})"#;

pub(super) fn read_cfg<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    slot_val: Local<'_, v8::Value>,
) -> Option<(Local<'s, v8::Object>, Local<'s, v8::Object>)> {
    let cfg = read_patch_slot(scope, slot_val).and_then(as_arr)?;
    let wm = idx_obj(scope, cfg, 0)?;
    let helpers = idx_obj(scope, cfg, 1)?;
    Some((wm, helpers))
}

pub(super) fn alloc_face_id(
    scope: &mut v8::PinScope<'_, '_>,
    helpers: Local<'_, v8::Object>,
) -> u64 {
    call_method(scope, helpers, "nextId", &[])
        .and_then(|v| v.integer_value(scope))
        .unwrap_or(1) as u64
}

pub(super) fn call_sync_owners(
    scope: &mut v8::PinScope<'_, '_>,
    helpers: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
) {
    v8::tc_scope!(let tc, scope);
    let _ = call_method(tc, helpers, "syncOwners", &[st.into()]);
    if tc.has_caught() {
        tc.reset();
    }
}

pub(super) fn call_sync_ffs(
    scope: &mut v8::PinScope<'_, '_>,
    helpers: Local<'_, v8::Object>,
    ffs_st: Local<'_, v8::Object>,
) {
    v8::tc_scope!(let tc, scope);
    let _ = call_method(tc, helpers, "syncFfs", &[ffs_st.into()]);
    if tc.has_caught() {
        tc.reset();
    }
}

pub(super) fn call_font_validate(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    id: u64,
    payload: &str,
) -> bool {
    v8::tc_scope!(let tc, scope);
    let cmd = istr(tc, b"font_validate");
    let a1 = v8::String::new(tc, &id.to_string()).unwrap();
    let a2 = v8::String::new(tc, payload).unwrap();
    let res = call_global(tc, global, "_domRaw", &[cmd.into(), a1.into(), a2.into()])
        .map(|v| v.to_rust_string_lossy(tc))
        .unwrap_or_default();
    if tc.has_caught() {
        tc.reset();
    }
    res == "ok"
}

fn current_base_url(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> String {
    v8::tc_scope!(let tc, scope);
    let dk = istr(tc, b"document");
    if let Some(doc) = global.get(tc, dk.into()).and_then(as_obj) {
        let bk = istr(tc, b"baseURI");
        if let Some(v) = doc.get(tc, bk.into()) {
            let s = v.to_rust_string_lossy(tc);
            if !s.is_empty() && s != "undefined" {
                return s;
            }
        }
    }
    if tc.has_caught() {
        tc.reset();
    }
    "about:blank".to_string()
}

pub(super) fn create_promise_resolvers<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<(
    Local<'s, v8::Value>,
    Local<'s, v8::Value>,
    Local<'s, v8::Value>,
)> {
    let pk = istr(scope, b"Promise");
    let p_ctor = global.get(scope, pk.into()).and_then(as_obj)?;
    let wr_v = call_method(scope, p_ctor, "withResolvers", &[])?;
    let wr = as_obj(wr_v)?;
    let prk = istr(scope, b"promise");
    let rsk = istr(scope, b"resolve");
    let rjk = istr(scope, b"reject");
    let loaded_v = wr.get(scope, prk.into())?;
    let resolve_v = wr.get(scope, rsk.into())?;
    let reject_v = wr.get(scope, rjk.into())?;
    if let Ok(p) = Local::<v8::Promise>::try_from(loaded_v) {
        p.mark_as_handled();
    }
    Some((loaded_v, resolve_v, reject_v))
}

pub(super) fn make_sources_js_array<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    sources: &[(&str, String)],
) -> Local<'s, v8::Array> {
    let arr = v8::Array::new(scope, sources.len() as i32);
    for (i, (kind, val)) in sources.iter().enumerate() {
        let pair = v8::Array::new(scope, 2);
        pair.set_index(scope, 0, v8::String::new(scope, kind).unwrap().into());
        pair.set_index(scope, 1, v8::String::new(scope, val).unwrap().into());
        arr.set_index(scope, i as u32, pair.into());
    }
    arr
}

// ---------------------------------------------------------------------------
// FontFace callbacks
// ---------------------------------------------------------------------------

webidl_cb!(fn cb_ff_ctor(scope, args, mut rv) {
    const PRE: &str = "Failed to construct 'FontFace'";
    if !require_new(scope, &args, PRE) || !require_args(scope, args.length(), 2, PRE) {
        return;
    }
    let Some((wm, helpers)) = read_cfg(scope, args.data()) else {
        return;
    };
    let Some(fam) = dom_string(scope, args.get(0), PRE) else {
        return;
    };
    let src_v = args.get(1);
    let mut is_buffer = false;
    let mut buffer_bytes: Option<Vec<u8>> = None;
    let mut parsed_sources: Option<Vec<(&'static str, String)>> = None;
    let mut ok = if src_v.is_string() {
        parsed_sources = parse_css_src_list(&src_v.to_rust_string_lossy(scope));
        parsed_sources.is_some()
    } else if let Ok(ab) = Local::<v8::ArrayBuffer>::try_from(src_v) {
        is_buffer = true;
        let byte_len = ab.byte_length();
        let mut buf = vec![0u8; byte_len];
        if byte_len > 0 {
            let store = ab.get_backing_store();
            for (dst, cell) in buf.iter_mut().zip(store.iter().take(byte_len)) {
                *dst = cell.get();
            }
        }
        buffer_bytes = Some(buf);
        true
    } else if let Ok(view) = Local::<v8::ArrayBufferView>::try_from(src_v) {
        is_buffer = true;
        let byte_len = view.byte_length();
        let mut buf = vec![0u8; byte_len];
        if byte_len > 0 {
            view.copy_contents(&mut buf);
        }
        buffer_bytes = Some(buf);
        true
    } else {
        let Some(s) = src_v.to_string(scope) else {
            return;
        };
        parsed_sources = parse_css_src_list(&s.to_rust_string_lossy(scope));
        parsed_sources.is_some()
    };

    let desc_arg = args.get(2);
    if !desc_arg.is_undefined()
        && !desc_arg.is_null()
        && (!desc_arg.is_object() || desc_arg.is_function())
    {
        fail(
            scope,
            "The provided value is not of type 'FontFaceDescriptors'.",
            Some(PRE),
        );
        return;
    }
    let desc_in = as_obj(desc_arg);

    let desc_obj = v8::Object::new(scope);
    for &(k, def_v) in FF_DEFAULTS {
        let ks = v8::String::new(scope, k).unwrap();
        let _ = desc_obj.set(
            scope,
            ks.into(),
            v8::String::new(scope, def_v).unwrap().into(),
        );
    }
    if let Some(d) = desc_in {
        for &(k, _) in FF_DEFAULTS {
            let ks = v8::String::new(scope, k).unwrap();
            let Some(v) = d.get(scope, ks.into()) else {
                return;
            };
            if v.is_undefined() {
                continue;
            }
            let Some(s) = v.to_string(scope) else {
                return;
            };
            match validate_ff_desc(k, &s.to_rust_string_lossy(scope)) {
                Some(canon) => {
                    let _ = desc_obj.set(
                        scope,
                        ks.into(),
                        v8::String::new(scope, &canon).unwrap().into(),
                    );
                }
                None => ok = false,
            }
        }
        // `width` (CSS Fonts 4) lands after `stretch` in lexicographic order and wins.
        let wk = istr(scope, b"width");
        let Some(wv) = d.get(scope, wk.into()) else {
            return;
        };
        if !wv.is_undefined() {
            let Some(s) = wv.to_string(scope) else {
                return;
            };
            match validate_ff_desc("stretch", &s.to_rust_string_lossy(scope)) {
                Some(canon) => {
                    let sk = istr(scope, b"stretch");
                    let _ = desc_obj.set(
                        scope,
                        sk.into(),
                        v8::String::new(scope, &canon).unwrap().into(),
                    );
                }
                None => ok = false,
            }
        }
    }

    let global = scope.get_current_context().global(scope);
    let Some((loaded_v, resolve_v, reject_v)) = create_promise_resolvers(scope, global) else {
        return;
    };

    let proto = as_obj(args.new_target())
        .and_then(|nt| {
            let pk = istr(scope, b"prototype");
            nt.get(scope, pk.into())
        })
        .and_then(as_obj);
    let obj = match proto.and_then(|p| object_create(scope, p)) {
        Some(o) => o,
        None => args.this(),
    };

    let face_id = alloc_face_id(scope, helpers);
    let status = if !ok {
        let err = new_dom_exception(
            scope,
            "The source provided could not be parsed.",
            "SyntaxError",
        );
        if let Some(rej_fn) = as_fn(reject_v) {
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            let _ = rej_fn.call(scope, undef, &[err]);
        }
        "error"
    } else if is_buffer {
        let b64 = encode_base64(buffer_bytes.as_deref().unwrap_or(&[]));
        if call_font_validate(scope, global, face_id, &b64) {
            if let Some(res_fn) = as_fn(resolve_v) {
                let undef: Local<v8::Value> = v8::undefined(scope).into();
                let _ = res_fn.call(scope, undef, &[obj.into()]);
            }
            "loaded"
        } else {
            let err = new_dom_exception(
                scope,
                "The font buffer could not be decoded.",
                "SyntaxError",
            );
            if let Some(rej_fn) = as_fn(reject_v) {
                let undef: Local<v8::Value> = v8::undefined(scope).into();
                let _ = rej_fn.call(scope, undef, &[err]);
            }
            "error"
        }
    } else {
        "unloaded"
    };

    let sources_val: Local<v8::Value> = match parsed_sources {
        Some(list) => make_sources_js_array(scope, &list).into(),
        None => v8::null(scope).into(),
    };
    let base_url = current_base_url(scope, global);
    let owners = v8::Set::new(scope);

    let st = v8::Object::new(scope);
    let pairs: [(&str, Local<v8::Value>); 11] = [
        ("id", v8::Number::new(scope, face_id as f64).into()),
        ("family", v8::String::new(scope, &fam).unwrap().into()),
        ("desc", desc_obj.into()),
        ("status", v8::String::new(scope, status).unwrap().into()),
        ("loaded", loaded_v),
        ("resolve", resolve_v),
        ("reject", reject_v),
        ("sources", sources_val),
        ("baseUrl", v8::String::new(scope, &base_url).unwrap().into()),
        ("cssKey", v8::null(scope).into()),
        ("owners", owners.into()),
    ];
    for (k, v) in pairs {
        let ks = v8::String::new(scope, k).unwrap();
        let _ = st.set(scope, ks.into(), v);
    }

    wm_set(scope, wm, obj.into(), st.into());
    rv.set(obj.into());
});

webidl_cb!(fn cb_ff_family_get(scope, args, mut rv) {
    let Some((wm, _)) = read_cfg(scope, args.data()) else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = wm_get(scope, wm, args.this().into()).and_then(as_obj) else {
        illegal_invocation(scope);
        return;
    };
    let k = istr(scope, b"family");
    if let Some(v) = st.get(scope, k.into()) {
        rv.set(v);
    }
});

webidl_cb!(fn cb_ff_family_set(scope, args) {
    let Some((wm, helpers)) = read_cfg(scope, args.data()) else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = wm_get(scope, wm, args.this().into()).and_then(as_obj) else {
        illegal_invocation(scope);
        return;
    };
    let Some(s) = dom_string(
        scope,
        args.get(0),
        "Failed to set the 'family' property on 'FontFace'",
    ) else {
        return;
    };
    let k = istr(scope, b"family");
    let _ = st.set(scope, k.into(), v8::String::new(scope, &s).unwrap().into());
    call_sync_owners(scope, helpers, st);
});

webidl_cb!(fn cb_ff_desc_get(scope, args, mut rv) {
    let Some(data) = read_patch_slot(scope, args.data()).and_then(as_arr) else {
        illegal_invocation(scope);
        return;
    };
    let Some(wm) = idx_obj(scope, data, 0) else {
        illegal_invocation(scope);
        return;
    };
    let idx = idx_u32(scope, data, 1).unwrap_or(0) as usize;
    let Some(&(_, slot)) = FF_DESC_PROPS.get(idx) else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = wm_get(scope, wm, args.this().into()).and_then(as_obj) else {
        illegal_invocation(scope);
        return;
    };
    let dk = istr(scope, b"desc");
    let sk = v8::String::new(scope, slot).unwrap();
    if let Some(v) = st
        .get(scope, dk.into())
        .and_then(as_obj)
        .and_then(|d| d.get(scope, sk.into()))
    {
        rv.set(v);
    }
});

webidl_cb!(fn cb_ff_desc_set(scope, args) {
    let Some(data) = read_patch_slot(scope, args.data()).and_then(as_arr) else {
        illegal_invocation(scope);
        return;
    };
    let Some(wm) = idx_obj(scope, data, 0) else {
        illegal_invocation(scope);
        return;
    };
    let idx = idx_u32(scope, data, 1).unwrap_or(0) as usize;
    let helpers_opt = idx_obj(scope, data, 2);
    let Some(&(prop, slot)) = FF_DESC_PROPS.get(idx) else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = wm_get(scope, wm, args.this().into()).and_then(as_obj) else {
        illegal_invocation(scope);
        return;
    };
    let pre = format!("Failed to set the '{prop}' property on 'FontFace'");
    let Some(s) = dom_string(scope, args.get(0), &pre) else {
        return;
    };
    let Some(canon) = validate_ff_desc(slot, &s) else {
        throw_dom_exception(
            scope,
            &format!("{pre}: Failed to set '{s}' as a property value."),
            "SyntaxError",
        );
        return;
    };
    let dk = istr(scope, b"desc");
    let sk = v8::String::new(scope, slot).unwrap();
    if let Some(d) = st.get(scope, dk.into()).and_then(as_obj) {
        let _ = d.set(
            scope,
            sk.into(),
            v8::String::new(scope, &canon).unwrap().into(),
        );
    }
    if let Some(helpers) = helpers_opt {
        call_sync_owners(scope, helpers, st);
    }
});

webidl_cb!(fn cb_ff_status_get(scope, args, mut rv) {
    let Some((wm, _)) = read_cfg(scope, args.data()) else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = wm_get(scope, wm, args.this().into()).and_then(as_obj) else {
        illegal_invocation(scope);
        return;
    };
    let k = istr(scope, b"status");
    if let Some(v) = st.get(scope, k.into()) {
        rv.set(v);
    }
});

pub(super) use super::v8_util::rejected_promise;

pub(super) fn rejected_illegal<'s>(
    scope: &mut v8::PinScope<'s, '_>,
) -> Option<Local<'s, v8::Value>> {
    let m = istr(scope, b"Illegal invocation");
    let e = v8::Exception::type_error(scope, m);
    rejected_promise(scope, e)
}

webidl_cb!(fn cb_ff_loaded_get(scope, args, mut rv) {
    let Some((wm, _)) = read_cfg(scope, args.data()) else {
        if let Some(p) = rejected_illegal(scope) {
            rv.set(p);
        }
        return;
    };
    let Some(st) = wm_get(scope, wm, args.this().into()).and_then(as_obj) else {
        if let Some(p) = rejected_illegal(scope) {
            rv.set(p);
        }
        return;
    };
    let k = istr(scope, b"loaded");
    if let Some(v) = st.get(scope, k.into()) {
        rv.set(v);
    }
});

webidl_cb!(fn cb_ff_load(scope, args, mut rv) {
    let Some((wm, helpers)) = read_cfg(scope, args.data()) else {
        if let Some(p) = rejected_illegal(scope) {
            rv.set(p);
        }
        return;
    };
    let this = args.this();
    let Some(st) = wm_get(scope, wm, this.into()).and_then(as_obj) else {
        if let Some(p) = rejected_illegal(scope) {
            rv.set(p);
        }
        return;
    };

    let sk = istr(scope, b"status");
    let status = st
        .get(scope, sk.into())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();

    if status == "unloaded" {
        let id_k = istr(scope, b"id");
        let face_id = st
            .get(scope, id_k.into())
            .and_then(|v| v.integer_value(scope))
            .unwrap_or(0) as u64;
        let src_k = istr(scope, b"sources");
        let sources_arr = st.get(scope, src_k.into()).and_then(as_arr);
        let global = scope.get_current_context().global(scope);
        let mut settled = false;
        let mut started_async = false;

        if let Some(srcs) = sources_arr {
            for i in 0..srcs.length() {
                let Some(pair) = idx_arr(scope, srcs, i) else {
                    continue;
                };
                let kind = idx_str_lossy(scope, pair, 0).unwrap_or_default();
                let raw = idx_str_lossy(scope, pair, 1).unwrap_or_default();
                if kind == "local" {
                    if call_font_validate(scope, global, face_id, &format!("local:{raw}")) {
                        let _ = st.set(scope, sk.into(), istr(scope, b"loaded").into());
                        call_sync_owners(scope, helpers, st);
                        let rk = istr(scope, b"resolve");
                        if let Some(res_fn) = st.get(scope, rk.into()).and_then(as_fn) {
                            let undef: Local<v8::Value> = v8::undefined(scope).into();
                            let _ = res_fn.call(scope, undef, &[this.into()]);
                        }
                        settled = true;
                        break;
                    }
                } else if kind == "url" {
                    if raw.starts_with("data:") {
                        if call_font_validate(scope, global, face_id, &raw) {
                            let _ = st.set(scope, sk.into(), istr(scope, b"loaded").into());
                            call_sync_owners(scope, helpers, st);
                            let rk = istr(scope, b"resolve");
                            if let Some(res_fn) = st.get(scope, rk.into()).and_then(as_fn) {
                                let undef: Local<v8::Value> = v8::undefined(scope).into();
                                let _ = res_fn.call(scope, undef, &[this.into()]);
                            }
                            settled = true;
                            break;
                        }
                    } else {
                        let _ = st.set(scope, sk.into(), istr(scope, b"loading").into());
                        let start_idx = v8::Integer::new_from_unsigned(scope, i);
                        let _ = call_method(
                            scope,
                            helpers,
                            "asyncLoad",
                            &[this.into(), st.into(), srcs.into(), start_idx.into()],
                        );
                        started_async = true;
                        break;
                    }
                }
            }
        }

        if !settled && !started_async {
            let _ = st.set(scope, sk.into(), istr(scope, b"error").into());
            let err = new_dom_exception(scope, "A network error occurred.", "NetworkError");
            let rjk = istr(scope, b"reject");
            if let Some(rej_fn) = st.get(scope, rjk.into()).and_then(as_fn) {
                let undef: Local<v8::Value> = v8::undefined(scope).into();
                let _ = rej_fn.call(scope, undef, &[err]);
            }
        }
    }

    let lk = istr(scope, b"loaded");
    if let Some(loaded) = st.get(scope, lk.into()) {
        rv.set(loaded);
    }
});

fn build_font_helpers<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    face_wm: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let src = v8::String::new(scope, FONT_HELPERS_JS)?;
    let script = v8::Script::compile(scope, src, None)?;
    let factory_v = script.run(scope)?;
    let factory = as_fn(factory_v)?;
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let res = factory.call(scope, undef, &[face_wm.into()])?;
    as_obj(res)
}

pub fn install_fontface_api(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let (Some(face_wm), Some(state_wm), Some(insts_wm)) = (
        new_weak_map(scope, global),
        new_weak_map(scope, global),
        new_weak_map(scope, global),
    ) else {
        return;
    };
    let Some(helpers) = build_font_helpers(scope, face_wm) else {
        return;
    };

    let cfg = v8::Array::new(scope, 4);
    cfg.set_index(scope, 0, face_wm.into());
    cfg.set_index(scope, 1, helpers.into());
    cfg.set_index(scope, 3, state_wm.into());

    // --- FontFace ---
    let cfg_slot = alloc_patch_slot(scope, global, cfg.into());
    if let Some((ctor_obj, ffp)) =
        build_iface(scope, global, "FontFace", 2, cb_ff_ctor, Some(cfg_slot))
    {
        cfg.set_index(scope, 2, ffp.into());

        let fg = make_native_fn(scope, cb_ff_family_get, "get family", 0, Some(cfg_slot));
        let fs = make_native_fn(scope, cb_ff_family_set, "set family", 1, Some(cfg_slot));
        let fk: Local<Name> = istr(scope, b"family").into();
        define_accessor(scope, &h, ffp, fk, fg, fs, true, true);

        for (i, &(prop, _)) in FF_DESC_PROPS[..12].iter().enumerate() {
            let pair = v8::Array::new(scope, 3);
            pair.set_index(scope, 0, face_wm.into());
            pair.set_index(scope, 1, v8::Integer::new(scope, i as i32).into());
            pair.set_index(scope, 2, helpers.into());
            let slot = alloc_patch_slot(scope, global, pair.into());
            let g = make_native_fn(scope, cb_ff_desc_get, &format!("get {prop}"), 0, Some(slot));
            let s = make_native_fn(scope, cb_ff_desc_set, &format!("set {prop}"), 1, Some(slot));
            let pk: Local<Name> = v8::String::new(scope, prop).unwrap().into();
            define_accessor(scope, &h, ffp, pk, g, s, true, true);
        }
        if let Some(sg) = make_native_fn(scope, cb_ff_status_get, "get status", 0, Some(cfg_slot)) {
            let sk: Local<Name> = istr(scope, b"status").into();
            define_accessor(scope, &h, ffp, sk, Some(sg), None, true, true);
        }
        if let Some(lg) = make_native_fn(scope, cb_ff_loaded_get, "get loaded", 0, Some(cfg_slot)) {
            let lk: Local<Name> = istr(scope, b"loaded").into();
            define_accessor(scope, &h, ffp, lk, Some(lg), None, true, true);
        }
        define_method_on(scope, ffp, "load", 0, cb_ff_load, Some(cfg_slot));

        // variationSettings sits after load() in Chrome's own order
        let vpair = v8::Array::new(scope, 3);
        vpair.set_index(scope, 0, face_wm.into());
        vpair.set_index(scope, 1, v8::Integer::new(scope, 12).into());
        vpair.set_index(scope, 2, helpers.into());
        let vslot = alloc_patch_slot(scope, global, vpair.into());
        let vg = make_native_fn(
            scope,
            cb_ff_desc_get,
            "get variationSettings",
            0,
            Some(vslot),
        );
        let vs = make_native_fn(
            scope,
            cb_ff_desc_set,
            "set variationSettings",
            1,
            Some(vslot),
        );
        let vk: Local<Name> = istr(scope, b"variationSettings").into();
        define_accessor(scope, &h, ffp, vk, vg, vs, true, true);

        seal_iface(scope, ctor_obj, ffp);
    }

    install_fontfaceset(scope, global, &h, cfg, face_wm, state_wm, insts_wm);
}
