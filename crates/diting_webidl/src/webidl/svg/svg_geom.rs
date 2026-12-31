//! Native SVG geometric value interfaces (`SVGPoint`, `SVGMatrix`,
//! `SVGTransform`, `SVGPreserveAspectRatio`).

use crate::webidl::core::v8_util::{
    as_obj, istr, priv_get_fn, priv_install_fn0, priv_set, prop_bool, prop_obj, prop_to_str,
    webidl_cb,
};
use v8::{FunctionCallbackArguments, Local, Name, PropertyDescriptor};

use super::svg_lists::pl_item_flush;
use super::svg_values::{
    el_get_attr, el_set_attr, fmt_num, get_num, new_with_proto, set_num, svg_bag_ensure,
    svg_bag_get, svg_dacc, svg_dmth, svg_proto, svg_throw_dom, svg_throw_type,
};
use crate::webidl::crypto::crypto_keys::{set_bool, set_str};
use crate::webidl::fetch::blob_form::{get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::make_native_fn;

crate::webidl::core::v8_util::ext_refs!(=>
    cb_svg_rect_get, cb_svg_rect_set, cb_svg_pt_x_get, cb_svg_pt_x_set, cb_svg_pt_y_get,
    cb_svg_pt_y_set, cb_svg_pt_matrix_transform, cb_mk_svg_point, cb_svg_mat_comp_get,
    cb_svg_mat_comp_set, cb_svg_mat_multiply, cb_svg_mat_translate, cb_svg_mat_scale,
    cb_svg_mat_scale_non_uniform, cb_svg_mat_rotate, cb_svg_mat_rotate_from_vector,
    cb_svg_mat_flip_x, cb_svg_mat_flip_y, cb_svg_mat_skew_x, cb_svg_mat_skew_y,
    cb_svg_mat_inverse, cb_svg_xf_type_get, cb_svg_xf_matrix_get, cb_svg_xf_angle_get,
    cb_svg_xf_set_matrix, cb_svg_xf_set_translate, cb_svg_xf_set_scale, cb_svg_xf_set_rotate,
    cb_svg_xf_set_skew_x, cb_svg_xf_set_skew_y, cb_svg_par_dispatch,
);

// ---------- SVGPoint (4-internal-field fast standalone storage) --------------

const SVG_PT_FIELD_COUNT: usize = 4; // == safe_non_packed_field_count(4)
const SVG_PT_MAGIC_RW: i32 = 0x1556_4750;
const SVG_PT_MAGIC_RO: i32 = 0x1556_4751;
const PRIV_SVG_PT_ALLOC: &[u8] = b"diting#g:svgPtAlloc";

const SVG_MAT_FIELD_COUNT: usize = 9; // == safe_non_packed_field_count(7)
const SVG_MAT_MAGIC: i32 = 0x1556_474D;
const PRIV_SVG_MAT_ALLOC: &[u8] = b"diting#g:svgMatAlloc";

fn get_or_build_svg_alloc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    priv_key: &[u8],
    iface: &'static str,
    requested_fields: usize,
) -> Option<Local<'s, v8::Function>> {
    if let Some(f) = priv_get_fn(scope, global, priv_key) {
        return Some(f);
    }
    let (_, proto) = svg_proto(scope, global, iface)?;
    let safe_fields = crate::webidl::core::install::safe_non_packed_field_count(requested_fields);
    let tmpl =
        v8::FunctionTemplate::builder_raw(crate::webidl::core::v8_util::cb_noop).build(scope);
    let cn = istr(scope, iface.as_bytes());
    tmpl.set_class_name(cn);
    tmpl.instance_template(scope)
        .set_internal_field_count(safe_fields);
    let f = tmpl.get_function(scope)?;
    let pk = istr(scope, b"prototype");
    let _ = f.set(scope, pk.into(), proto.into());
    priv_set(scope, global, priv_key, f.into());
    Some(f)
}

#[inline]
fn mk_svg_point_xy<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    x: f64,
    y: f64,
    ro: bool,
) -> Local<'s, v8::Object> {
    if let Some(alloc_fn) = get_or_build_svg_alloc(scope, global, PRIV_SVG_PT_ALLOC, "SVGPoint", 4)
        && let Some(o) = alloc_fn.new_instance(scope, &[])
    {
        let o_ref: &v8::Object = &o;
        let tag = v8::Integer::new(scope, if ro { SVG_PT_MAGIC_RO } else { SVG_PT_MAGIC_RW });
        let xv = v8::Number::new(scope, x);
        let yv = v8::Number::new(scope, y);
        o_ref.set_internal_field(0, tag.into());
        o_ref.set_internal_field(1, xv.into());
        o_ref.set_internal_field(2, yv.into());
        return o;
    }
    let o = new_with_proto(scope, global, "SVGPoint");
    let bag = svg_bag_ensure(scope, global, o.into());
    let d = v8::Object::new(scope);
    set_num(scope, d, "x", x);
    set_num(scope, d, "y", y);
    set_prop(scope, bag, "ps", d.into());
    if ro {
        set_bool(scope, bag, "ro", true);
    }
    o
}

#[inline(always)]
fn fast_pt_tag(scope: &mut v8::PinScope<'_, '_>, o_ref: &v8::Object) -> i32 {
    if o_ref.internal_field_count() != SVG_PT_FIELD_COUNT {
        return 0;
    }
    o_ref
        .get_internal_field(scope, 0)
        .and_then(|d| Local::<v8::Value>::try_from(d).ok())
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0)
}

pub(crate) fn mk_svg_point<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    store: Option<Local<'_, v8::Object>>,
    ro: bool,
) -> Local<'s, v8::Object> {
    let Some(ps) = store else {
        return mk_svg_point_xy(scope, global, 0.0, 0.0, ro);
    };
    let o = new_with_proto(scope, global, "SVGPoint");
    let bag = svg_bag_ensure(scope, global, o.into());
    set_prop(scope, bag, "ps", ps.into());
    if ro {
        set_bool(scope, bag, "ro", true);
    }
    o
}

pub(crate) fn svg_point_store<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    pt: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    if let Some(o) = as_obj(pt) {
        let o_ref: &v8::Object = &o;
        let tag = fast_pt_tag(scope, o_ref);
        if tag == SVG_PT_MAGIC_RW || tag == SVG_PT_MAGIC_RO {
            let x = o_ref
                .get_internal_field(scope, 1)
                .and_then(|d| Local::<v8::Value>::try_from(d).ok())
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0);
            let y = o_ref
                .get_internal_field(scope, 2)
                .and_then(|d| Local::<v8::Value>::try_from(d).ok())
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0);
            let d = v8::Object::new(scope);
            set_num(scope, d, "x", x);
            set_num(scope, d, "y", y);
            let bag = svg_bag_ensure(scope, global, pt);
            set_prop(scope, bag, "ps", d.into());
            if tag == SVG_PT_MAGIC_RO {
                set_bool(scope, bag, "ro", true);
            }
            let zero = v8::Integer::new(scope, 0);
            o_ref.set_internal_field(0, zero.into());
            return Some(d);
        }
    }
    if let Some(bag) = svg_bag_get(scope, global, pt)
        && let Some(ps) = prop_obj(scope, bag, "ps")
    {
        return Some(ps);
    }
    as_obj(pt)
        .and_then(|o| get_prop(scope, o, "_ps"))
        .and_then(as_obj)
}

#[inline]
fn pt_set_coord(
    scope: &mut v8::PinScope<'_, '_>,
    args: &FunctionCallbackArguments<'_>,
    field_idx: usize,
    key: &str,
) {
    let this_obj = args.this();
    let this_ref: &v8::Object = &this_obj;
    let tag = fast_pt_tag(scope, this_ref);
    if tag == SVG_PT_MAGIC_RW {
        let arg0 = args.get(0);
        let num = match Local::<v8::Number>::try_from(arg0) {
            Ok(n) => n,
            Err(_) => {
                let Some(n) = arg0.to_number(scope) else {
                    return;
                };
                n
            }
        };
        this_ref.set_internal_field(field_idx, num.into());
        return;
    }
    if tag == SVG_PT_MAGIC_RO {
        svg_throw_dom(
            scope,
            &format!("Failed to set the '{key}' property on 'SVGPoint': This object is read-only."),
            "NoModificationAllowedError",
        );
        return;
    }
    pt_set_coord_slow(scope, this_obj, args.get(0), key);
}

#[cold]
#[inline(never)]
fn pt_set_coord_slow(
    scope: &mut v8::PinScope<'_, '_>,
    this_obj: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
    key: &str,
) {
    let global = scope.get_current_context().global(scope);
    let this_v: Local<v8::Value> = this_obj.into();
    let ro = svg_bag_get(scope, global, this_v)
        .and_then(|b| get_prop(scope, b, "ro"))
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    if ro {
        svg_throw_dom(
            scope,
            &format!("Failed to set the '{key}' property on 'SVGPoint': This object is read-only."),
            "NoModificationAllowedError",
        );
        return;
    }
    let Some(ps) = svg_point_store(scope, global, this_v) else {
        return;
    };
    let Some(nv) = val.number_value(scope) else {
        return;
    };
    set_num(scope, ps, key, nv);
    pl_item_flush(scope, global, ps);
}

#[inline]
fn pt_get_coord<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this_obj: Local<'_, v8::Object>,
    field_idx: usize,
    key: &str,
    rv: &mut v8::ReturnValue<'_, v8::Value>,
) {
    let this_ref: &v8::Object = &this_obj;
    let tag = fast_pt_tag(scope, this_ref);
    if tag == SVG_PT_MAGIC_RW || tag == SVG_PT_MAGIC_RO {
        if let Some(d) = this_ref.get_internal_field(scope, field_idx)
            && let Ok(v) = Local::<v8::Value>::try_from(d)
        {
            rv.set(v);
            return;
        }
        rv.set_double(0.0);
        return;
    }
    let global = scope.get_current_context().global(scope);
    let c = svg_point_store(scope, global, this_obj.into())
        .and_then(|ps| get_num(scope, ps, key))
        .unwrap_or(0.0);
    rv.set_double(c);
}

webidl_cb!(fn cb_svg_pt_x_get(scope, args, mut rv) {
    pt_get_coord(scope, args.this(), 1, "x", &mut rv);
});

webidl_cb!(fn cb_svg_pt_x_set(scope, args) {
    pt_set_coord(scope, &args, 1, "x");
});

webidl_cb!(fn cb_svg_pt_y_get(scope, args, mut rv) {
    pt_get_coord(scope, args.this(), 2, "y", &mut rv);
});

webidl_cb!(fn cb_svg_pt_y_set(scope, args) {
    pt_set_coord(scope, &args, 2, "y");
});

#[inline]
fn read_fast_svg_matrix(scope: &mut v8::PinScope<'_, '_>, o_ref: &v8::Object) -> Option<[f64; 6]> {
    if o_ref.internal_field_count() != SVG_MAT_FIELD_COUNT {
        return None;
    }
    let tag = o_ref
        .get_internal_field(scope, 0)
        .and_then(|d| Local::<v8::Value>::try_from(d).ok())
        .and_then(|v| v.int32_value(scope))?;
    if tag != SVG_MAT_MAGIC {
        return None;
    }
    let mut out = IDENT_M;
    for (i, slot) in out.iter_mut().enumerate() {
        if let Some(v) = o_ref
            .get_internal_field(scope, 1 + i)
            .and_then(|d| Local::<v8::Value>::try_from(d).ok())
            .and_then(|v| v.number_value(scope))
        {
            *slot = if v == 0.0 { 0.0 } else { v };
        }
    }
    Some(out)
}

webidl_cb!(fn cb_svg_pt_matrix_transform(scope, global, args, mut rv) {
    let this_obj = args.this();
    let this_ref: &v8::Object = &this_obj;
    let tag = fast_pt_tag(scope, this_ref);
    let (x, y) = if tag == SVG_PT_MAGIC_RW || tag == SVG_PT_MAGIC_RO {
        (
            this_ref
                .get_internal_field(scope, 1)
                .and_then(|d| Local::<v8::Value>::try_from(d).ok())
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0),
            this_ref
                .get_internal_field(scope, 2)
                .and_then(|d| Local::<v8::Value>::try_from(d).ok())
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0),
        )
    } else {
        svg_point_store(scope, global, this_obj.into())
            .map(|ps| {
                (
                    get_num(scope, ps, "x").unwrap_or(0.0),
                    get_num(scope, ps, "y").unwrap_or(0.0),
                )
            })
            .unwrap_or((0.0, 0.0))
    };
    let arg0 = args.get(0);
    let m_obj = if arg0.is_null_or_undefined() {
        None
    } else if let Some(o) = as_obj(arg0) {
        Some(o)
    } else {
        svg_throw_type(
            scope,
            "Failed to execute 'matrixTransform' on 'SVGPoint': parameter 1 is not of type 'DOMMatrix2DInit'.",
        );
        return;
    };
    let [ma, mb, mc, md, me, mf] = if let Some(mo) = m_obj
        && let Some(m6) = read_fast_svg_matrix(scope, &mo)
    {
        m6
    } else {
        let read_comp = |sc: &mut v8::PinScope<'_, '_>, k: &str, default: f64| -> Option<f64> {
            let Some(mo) = m_obj else {
                return Some(default);
            };
            let key = v8_str(sc, k);
            let pv = mo.get(sc, key.into())?;
            if pv.is_undefined() {
                return Some(default);
            }
            let v = pv.number_value(sc)?;
            Some(if v == 0.0 { 0.0 } else { v })
        };
        let Some(ma) = read_comp(scope, "a", 1.0) else {
            return;
        };
        let Some(mb) = read_comp(scope, "b", 0.0) else {
            return;
        };
        let Some(mc) = read_comp(scope, "c", 0.0) else {
            return;
        };
        let Some(md) = read_comp(scope, "d", 1.0) else {
            return;
        };
        let Some(me) = read_comp(scope, "e", 0.0) else {
            return;
        };
        let Some(mf) = read_comp(scope, "f", 0.0) else {
            return;
        };
        [ma, mb, mc, md, me, mf]
    };
    let nx = ma * x + mc * y + me;
    let ny = mb * x + md * y + mf;
    rv.set(mk_svg_point_xy(scope, global, nx, ny, false).into());
});

webidl_cb!(fn cb_mk_svg_point(scope, global, args, mut rv) {
    let st = as_obj(args.get(0));
    let ro = args.get(1).boolean_value(scope);
    rv.set(mk_svg_point(scope, global, st, ro).into());
});

// ---------- SVGMatrix (9-internal-field fast storage) -----------------------

const MAT_KEYS: [&str; 6] = ["a", "b", "c", "d", "e", "f"];
const IDENT_M: [f64; 6] = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

pub(crate) fn mk_svg_matrix<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    m: [f64; 6],
) -> Local<'s, v8::Object> {
    if let Some(alloc_fn) =
        get_or_build_svg_alloc(scope, global, PRIV_SVG_MAT_ALLOC, "SVGMatrix", 7)
        && let Some(o) = alloc_fn.new_instance(scope, &[])
    {
        let o_ref: &v8::Object = &o;
        let tag = v8::Integer::new(scope, SVG_MAT_MAGIC);
        o_ref.set_internal_field(0, tag.into());
        for (i, &v) in m.iter().enumerate() {
            let nv = v8::Number::new(scope, v);
            o_ref.set_internal_field(1 + i, nv.into());
        }
        return o;
    }
    let o = new_with_proto(scope, global, "SVGMatrix");
    let bag = svg_bag_ensure(scope, global, o.into());
    for (i, k) in MAT_KEYS.iter().enumerate() {
        set_num(scope, bag, k, m[i]);
    }
    o
}

pub(crate) fn read_svg_matrix(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
) -> [f64; 6] {
    if let Some(o) = as_obj(val)
        && let Some(m6) = read_fast_svg_matrix(scope, &o)
    {
        return m6;
    }
    if let Some(bag) = svg_bag_get(scope, global, val)
        && get_prop(scope, bag, "a").is_some_and(|v| !v.is_undefined())
    {
        let mut out = IDENT_M;
        for (i, k) in MAT_KEYS.iter().enumerate() {
            out[i] = get_num(scope, bag, k).unwrap_or(IDENT_M[i]);
        }
        return out;
    }
    IDENT_M
}

fn mat_mul(x: [f64; 6], y: [f64; 6]) -> [f64; 6] {
    [
        x[0] * y[0] + x[2] * y[1],
        x[1] * y[0] + x[3] * y[1],
        x[0] * y[2] + x[2] * y[3],
        x[1] * y[2] + x[3] * y[3],
        x[0] * y[4] + x[2] * y[5] + x[4],
        x[1] * y[4] + x[3] * y[5] + x[5],
    ]
}

fn num_or_zero(scope: &mut v8::PinScope<'_, '_>, v: Local<'_, v8::Value>) -> Option<f64> {
    let n = v.number_value(scope)?;
    Some(if n.is_nan() || n == 0.0 { 0.0 } else { n })
}

webidl_cb!(fn cb_svg_mat_comp_get(scope, args, mut rv) {
    let idx = args.data().int32_value(scope).unwrap_or(0) as usize;
    let this_obj = args.this();
    let this_ref: &v8::Object = &this_obj;
    if this_ref.internal_field_count() == SVG_MAT_FIELD_COUNT
        && this_ref
            .get_internal_field(scope, 0)
            .and_then(|d| Local::<v8::Value>::try_from(d).ok())
            .and_then(|v| v.int32_value(scope))
            == Some(SVG_MAT_MAGIC)
        && let Some(d) = this_ref.get_internal_field(scope, 1 + idx)
        && let Ok(v) = Local::<v8::Value>::try_from(d)
    {
        rv.set(v);
        return;
    }
    let global = scope.get_current_context().global(scope);
    let m = read_svg_matrix(scope, global, this_obj.into());
    rv.set_double(m[idx]);
});

webidl_cb!(fn cb_svg_mat_comp_set(scope, args) -> Option<()> {
    let idx = args.data().int32_value(scope).unwrap_or(0) as usize;
    let this_obj = args.this();
    let this_ref: &v8::Object = &this_obj;
    if this_ref.internal_field_count() == SVG_MAT_FIELD_COUNT
        && this_ref
            .get_internal_field(scope, 0)
            .and_then(|d| Local::<v8::Value>::try_from(d).ok())
            .and_then(|v| v.int32_value(scope))
            == Some(SVG_MAT_MAGIC)
    {
        let arg0 = args.get(0);
        let num = match Local::<v8::Number>::try_from(arg0) {
            Ok(n) => n,
            Err(_) => arg0.to_number(scope)?,
        };
        this_ref.set_internal_field(1 + idx, num.into());
        return None;
    }
    let nv = args.get(0).number_value(scope)?;
    let global = scope.get_current_context().global(scope);
    let cur = read_svg_matrix(scope, global, this_obj.into());
    let bag = svg_bag_ensure(scope, global, this_obj.into());
    for (i, k) in MAT_KEYS.iter().enumerate() {
        set_num(scope, bag, k, if i == idx { nv } else { cur[i] });
    }
});

webidl_cb!(fn cb_svg_mat_multiply(scope, global, args, mut rv) {
    let m1 = read_svg_matrix(scope, global, args.this().into());
    let m2 = read_svg_matrix(scope, global, args.get(0));
    rv.set(mk_svg_matrix(scope, global, mat_mul(m1, m2)).into());
});

webidl_cb!(fn cb_svg_mat_translate(scope, args, mut rv) -> Option<()> {
    let x = num_or_zero(scope, args.get(0))?;
    let y = num_or_zero(scope, args.get(1))?;
    let global = scope.get_current_context().global(scope);
    let m = read_svg_matrix(scope, global, args.this().into());
    rv.set(mk_svg_matrix(scope, global, mat_mul(m, [1.0, 0.0, 0.0, 1.0, x, y])).into());
});

webidl_cb!(fn cb_svg_mat_scale(scope, args, mut rv) -> Option<()> {
    let f = num_or_zero(scope, args.get(0))?;
    let global = scope.get_current_context().global(scope);
    let m = read_svg_matrix(scope, global, args.this().into());
    rv.set(mk_svg_matrix(scope, global, mat_mul(m, [f, 0.0, 0.0, f, 0.0, 0.0])).into());
});

webidl_cb!(fn cb_svg_mat_scale_non_uniform(scope, args, mut rv) -> Option<()> {
    let sx = num_or_zero(scope, args.get(0))?;
    let sy = num_or_zero(scope, args.get(1))?;
    let global = scope.get_current_context().global(scope);
    let m = read_svg_matrix(scope, global, args.this().into());
    rv.set(mk_svg_matrix(scope, global, mat_mul(m, [sx, 0.0, 0.0, sy, 0.0, 0.0])).into());
});

webidl_cb!(fn cb_svg_mat_rotate(scope, args, mut rv) -> Option<()> {
    let a = num_or_zero(scope, args.get(0))?;
    let r = a * std::f64::consts::PI / 180.0;
    let (s, c) = r.sin_cos();
    let global = scope.get_current_context().global(scope);
    let m = read_svg_matrix(scope, global, args.this().into());
    rv.set(mk_svg_matrix(scope, global, mat_mul(m, [c, s, -s, c, 0.0, 0.0])).into());
});

webidl_cb!(fn cb_svg_mat_rotate_from_vector(scope, args, mut rv) -> Option<()> {
    let x = num_or_zero(scope, args.get(0))?;
    let y = num_or_zero(scope, args.get(1))?;
    let global = scope.get_current_context().global(scope);
    let m0 = read_svg_matrix(scope, global, args.this().into());
    if x == 0.0 && y == 0.0 {
        rv.set(mk_svg_matrix(scope, global, m0).into());
        return None;
    }
    let l = x.hypot(y);
    let r = (y / l).atan2(x / l);
    let (s, c) = r.sin_cos();
    rv.set(mk_svg_matrix(scope, global, mat_mul(m0, [c, s, -s, c, 0.0, 0.0])).into());
});

webidl_cb!(fn cb_svg_mat_flip_x(scope, global, args, mut rv) {
    let m = read_svg_matrix(scope, global, args.this().into());
    rv.set(mk_svg_matrix(scope, global, mat_mul(m, [-1.0, 0.0, 0.0, 1.0, 0.0, 0.0])).into());
});

webidl_cb!(fn cb_svg_mat_flip_y(scope, global, args, mut rv) {
    let m = read_svg_matrix(scope, global, args.this().into());
    rv.set(mk_svg_matrix(scope, global, mat_mul(m, [1.0, 0.0, 0.0, -1.0, 0.0, 0.0])).into());
});

webidl_cb!(fn cb_svg_mat_skew_x(scope, args, mut rv) -> Option<()> {
    let a = num_or_zero(scope, args.get(0))?;
    let t = (a * std::f64::consts::PI / 180.0).tan();
    let global = scope.get_current_context().global(scope);
    let m = read_svg_matrix(scope, global, args.this().into());
    rv.set(mk_svg_matrix(scope, global, mat_mul(m, [1.0, 0.0, t, 1.0, 0.0, 0.0])).into());
});

webidl_cb!(fn cb_svg_mat_skew_y(scope, args, mut rv) -> Option<()> {
    let a = num_or_zero(scope, args.get(0))?;
    let t = (a * std::f64::consts::PI / 180.0).tan();
    let global = scope.get_current_context().global(scope);
    let m = read_svg_matrix(scope, global, args.this().into());
    rv.set(mk_svg_matrix(scope, global, mat_mul(m, [1.0, t, 0.0, 1.0, 0.0, 0.0])).into());
});

webidl_cb!(fn cb_svg_mat_inverse(scope, global, args, mut rv) {
    let m = read_svg_matrix(scope, global, args.this().into());
    let det = m[0] * m[3] - m[1] * m[2];
    if det == 0.0 {
        svg_throw_dom(
            scope,
            "Failed to execute 'inverse' on 'SVGMatrix': The matrix is not invertible.",
            "InvalidStateError",
        );
        return;
    }
    let inv = [
        m[3] / det,
        -m[1] / det,
        -m[2] / det,
        m[0] / det,
        (m[2] * m[5] - m[3] * m[4]) / det,
        (m[1] * m[4] - m[0] * m[5]) / det,
    ];
    rv.set(mk_svg_matrix(scope, global, inv).into());
});

// ---------- SVGTransform ----------------------------------------------------

pub(crate) fn mk_svg_transform<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    new_with_proto(scope, global, "SVGTransform")
}

pub(crate) fn xf_set_state(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this_val: Local<'_, v8::Value>,
    m6: [f64; 6],
    tt: i32,
    ta: f64,
) {
    let bag = svg_bag_ensure(scope, global, this_val);
    let mo = mk_svg_matrix(scope, global, m6);
    set_prop(scope, bag, "tm", mo.into());
    set_num(scope, bag, "tt", f64::from(tt));
    set_num(
        scope,
        bag,
        "ta",
        if ta.is_nan() || ta == 0.0 { 0.0 } else { ta },
    );
}

pub(crate) fn xf_read_state(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    xf: Local<'_, v8::Value>,
) -> (i32, [f64; 6], f64) {
    let Some(bag) = svg_bag_get(scope, global, xf) else {
        return (1, IDENT_M, 0.0);
    };
    let tt = get_num(scope, bag, "tt").map(|n| n as i32).unwrap_or(1);
    let ta = get_num(scope, bag, "ta").unwrap_or(0.0);
    let m6 = get_prop(scope, bag, "tm")
        .filter(|v| !v.is_null_or_undefined())
        .map(|tm| read_svg_matrix(scope, global, tm))
        .unwrap_or(IDENT_M);
    (tt, m6, ta)
}

webidl_cb!(fn cb_svg_xf_type_get(scope, global, args, mut rv) {
    let tt = svg_bag_get(scope, global, args.this().into())
        .and_then(|b| get_num(scope, b, "tt"))
        .map(|n| n as i32)
        .unwrap_or(1);
    rv.set_int32(tt);
});

webidl_cb!(fn cb_svg_xf_matrix_get(scope, global, args, mut rv) {
    let bag = svg_bag_ensure(scope, global, args.this().into());
    if let Some(tm) = get_prop(scope, bag, "tm").filter(|v| !v.is_null_or_undefined()) {
        rv.set(tm);
        return;
    }
    let tm = mk_svg_matrix(scope, global, IDENT_M);
    set_prop(scope, bag, "tm", tm.into());
    rv.set(tm.into());
});

webidl_cb!(fn cb_svg_xf_angle_get(scope, global, args, mut rv) {
    let ta = svg_bag_get(scope, global, args.this().into())
        .and_then(|b| get_num(scope, b, "ta"))
        .unwrap_or(0.0);
    rv.set_double(ta);
});

pub(crate) fn xf_apply_matrix_val(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    xf: Local<'_, v8::Value>,
    m_arg: Local<'_, v8::Value>,
) {
    let s = read_svg_matrix(scope, global, m_arg);
    let mut clean = [0.0; 6];
    for i in 0..6 {
        clean[i] = if s[i].is_nan() || s[i] == 0.0 {
            0.0
        } else {
            s[i]
        };
    }
    xf_set_state(scope, global, xf, clean, 1, 0.0);
}

webidl_cb!(fn cb_svg_xf_set_matrix(scope, global, args) {
    xf_apply_matrix_val(scope, global, args.this().into(), args.get(0));
});

webidl_cb!(fn cb_svg_xf_set_translate(scope, args) -> Option<()> {
    let x = num_or_zero(scope, args.get(0))?;
    let y = num_or_zero(scope, args.get(1))?;
    let global = scope.get_current_context().global(scope);
    xf_set_state(
        scope,
        global,
        args.this().into(),
        [1.0, 0.0, 0.0, 1.0, x, y],
        2,
        0.0,
    );
});

webidl_cb!(fn cb_svg_xf_set_scale(scope, args) -> Option<()> {
    let sx = num_or_zero(scope, args.get(0))?;
    let sy = num_or_zero(scope, args.get(1))?;
    let global = scope.get_current_context().global(scope);
    xf_set_state(
        scope,
        global,
        args.this().into(),
        [sx, 0.0, 0.0, sy, 0.0, 0.0],
        3,
        0.0,
    );
});

webidl_cb!(fn cb_svg_xf_set_rotate(scope, args) -> Option<()> {
    let a = num_or_zero(scope, args.get(0))?;
    let cx = num_or_zero(scope, args.get(1))?;
    let cy = num_or_zero(scope, args.get(2))?;
    let r = a * std::f64::consts::PI / 180.0;
    let (s, c) = r.sin_cos();
    let global = scope.get_current_context().global(scope);
    let m6 = [c, s, -s, c, cx - c * cx + s * cy, cy - s * cx - c * cy];
    xf_set_state(scope, global, args.this().into(), m6, 4, a);
});

webidl_cb!(fn cb_svg_xf_set_skew_x(scope, args) -> Option<()> {
    let a = num_or_zero(scope, args.get(0))?;
    let t = (a * std::f64::consts::PI / 180.0).tan();
    let global = scope.get_current_context().global(scope);
    xf_set_state(
        scope,
        global,
        args.this().into(),
        [1.0, 0.0, t, 1.0, 0.0, 0.0],
        5,
        a,
    );
});

webidl_cb!(fn cb_svg_xf_set_skew_y(scope, args) -> Option<()> {
    let a = num_or_zero(scope, args.get(0))?;
    let t = (a * std::f64::consts::PI / 180.0).tan();
    let global = scope.get_current_context().global(scope);
    xf_set_state(
        scope,
        global,
        args.this().into(),
        [1.0, t, 0.0, 1.0, 0.0, 0.0],
        6,
        a,
    );
});

// ---------- SVGPreserveAspectRatio ------------------------------------------

fn aln_from_kw(s: &str) -> i32 {
    match s {
        "none" => 1,
        "xminymin" => 2,
        "xmidymin" => 3,
        "xmaxymin" => 4,
        "xminymid" => 5,
        "xmidymid" => 6,
        "xmaxymid" => 7,
        "xminymax" => 8,
        "xmidymax" => 9,
        "xmaxymax" => 10,
        _ => 6,
    }
}

fn aln_to_kw(a: i32) -> &'static str {
    match a {
        1 => "none",
        2 => "xMinYMin",
        3 => "xMidYMin",
        4 => "xMaxYMin",
        5 => "xMinYMid",
        6 => "xMidYMid",
        7 => "xMaxYMid",
        8 => "xMinYMax",
        9 => "xMidYMax",
        10 => "xMaxYMax",
        _ => "xMidYMid",
    }
}

pub(crate) fn mk_svg_par<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Option<Local<'_, v8::Object>>,
    ro: bool,
) -> Local<'s, v8::Object> {
    let o = new_with_proto(scope, global, "SVGPreserveAspectRatio");
    let bag = svg_bag_ensure(scope, global, o.into());
    if let Some(e) = el {
        set_prop(scope, bag, "el", e.into());
    }
    set_bool(scope, bag, "ro", ro);
    o
}

fn par_raw(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this_val: Local<'_, v8::Value>,
) -> (i32, i32) {
    let Some(bag) = svg_bag_get(scope, global, this_val) else {
        return (6, 1);
    };
    if let Some(el) = get_prop(scope, bag, "el")
        .filter(|x| !x.is_null_or_undefined())
        .and_then(as_obj)
    {
        let raw = el_get_attr(scope, el, "preserveAspectRatio")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        let mut it = raw.split_whitespace();
        let t0 = it.next().unwrap_or("");
        let t1 = it.next().unwrap_or("");
        return (aln_from_kw(t0), if t1 == "slice" { 2 } else { 1 });
    }
    (
        get_num(scope, bag, "align").map(|n| n as i32).unwrap_or(6),
        get_num(scope, bag, "mos").map(|n| n as i32).unwrap_or(1),
    )
}

fn par_write(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this_val: Local<'_, v8::Value>,
    a: i32,
    m: i32,
) {
    let bag = svg_bag_ensure(scope, global, this_val);
    let ro = prop_bool(scope, bag, "ro");
    if ro {
        svg_throw_dom(
            scope,
            "Failed to set the value: the object is read-only.",
            "NoModificationAllowedError",
        );
        return;
    }
    if let Some(el) = get_prop(scope, bag, "el")
        .filter(|x| !x.is_null_or_undefined())
        .and_then(as_obj)
    {
        let ser = format!("{} {}", aln_to_kw(a), if m == 2 { "slice" } else { "meet" });
        el_set_attr(scope, el, "preserveAspectRatio", &ser);
    } else {
        set_num(scope, bag, "align", f64::from(a));
        set_num(scope, bag, "mos", f64::from(m));
    }
}

// Mode encoded in `data`: 0=get align, 1=set align, 2=get mos, 3=set mos, 4=__diting_svgPAR
webidl_cb!(fn cb_svg_par_dispatch(scope, args, mut rv) -> Option<()> {
    let mode = args.data().int32_value(scope).unwrap_or(0);
    let global = scope.get_current_context().global(scope);
    match mode {
        0 => {
            let (a, _) = par_raw(scope, global, args.this().into());
            rv.set_int32(a);
        }
        1 => {
            let nv = args.get(0).number_value(scope)?;
            let (_, m) = par_raw(scope, global, args.this().into());
            par_write(scope, global, args.this().into(), nv as i32, m);
        }
        2 => {
            let (_, m) = par_raw(scope, global, args.this().into());
            rv.set_int32(m);
        }
        3 => {
            let nv = args.get(0).number_value(scope)?;
            let (a, _) = par_raw(scope, global, args.this().into());
            par_write(scope, global, args.this().into(), a, nv as i32);
        }
        _ => {
            let el = as_obj(args.get(0));
            let ro = args.get(1).boolean_value(scope);
            rv.set(mk_svg_par(scope, global, el, ro).into());
        }
    }
});

const RECT_KEYS: [&str; 4] = ["x", "y", "width", "height"];

pub(crate) fn mk_svg_rect<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    store: Option<Local<'_, v8::Object>>,
    el: Option<Local<'_, v8::Object>>,
    attr: Option<&str>,
) -> Local<'s, v8::Object> {
    let o = new_with_proto(scope, global, "SVGRect");
    let bag = svg_bag_ensure(scope, global, o.into());
    if let Some(e) = el {
        set_prop(scope, bag, "el", e.into());
    }
    if let Some(a) = attr {
        set_str(scope, bag, "attr", a);
    } else {
        let r = store.unwrap_or_else(|| {
            let d = v8::Object::new(scope);
            for k in RECT_KEYS {
                set_num(scope, d, k, 0.0);
            }
            d
        });
        set_prop(scope, bag, "r", r.into());
    }
    o
}

fn rect_parse_attr(s: &str) -> [f64; 4] {
    let t = s.trim();
    if t.is_empty() {
        return [0.0; 4];
    }
    let mut out = [0.0; 4];
    for (i, tok) in t
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|p| !p.is_empty())
        .take(4)
        .enumerate()
    {
        if let Ok(v) = tok.parse::<f64>()
            && !v.is_nan()
        {
            out[i] = v;
        }
    }
    out
}

fn svg_rect_bag<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    let bag = svg_bag_get(scope, global, this)?;
    let has_el = get_prop(scope, bag, "el").is_some_and(|x| !x.is_null_or_undefined());
    let has_r = get_prop(scope, bag, "r").is_some_and(|x| !x.is_null_or_undefined());
    (has_el || has_r).then_some(bag)
}

webidl_cb!(fn cb_svg_rect_get(scope, args, mut rv) {
    let idx = args.data().int32_value(scope).unwrap_or(0) as usize;
    let global = scope.get_current_context().global(scope);
    let Some(bag) = svg_rect_bag(scope, global, args.this().into()) else {
        let msg = istr(scope, b"Illegal invocation");
        let exc = v8::Exception::type_error(scope, msg);
        scope.throw_exception(exc);
        return;
    };
    let val = if let Some(el) = get_prop(scope, bag, "el")
        .filter(|x| !x.is_null_or_undefined())
        .and_then(as_obj)
    {
        let attr = prop_to_str(scope, bag, "attr").unwrap_or_default();
        let s = el_get_attr(scope, el, &attr).unwrap_or_default();
        rect_parse_attr(&s)[idx]
    } else if let Some(ro) = get_prop(scope, bag, "r")
        .filter(|x| !x.is_null_or_undefined())
        .and_then(as_obj)
    {
        get_num(scope, ro, RECT_KEYS[idx]).unwrap_or(0.0)
    } else {
        0.0
    };
    rv.set_double(val);
});

webidl_cb!(fn cb_svg_rect_set(scope, args) {
    let idx = args.data().int32_value(scope).unwrap_or(0) as usize;
    let global = scope.get_current_context().global(scope);
    let Some(bag) = svg_rect_bag(scope, global, args.this().into()) else {
        let msg = istr(scope, b"Illegal invocation");
        let exc = v8::Exception::type_error(scope, msg);
        scope.throw_exception(exc);
        return;
    };
    let Some(num) = args.get(0).to_number(scope) else {
        return;
    };
    let raw = num.value();
    let f32_val = raw as f32;
    if !raw.is_finite() || !f32_val.is_finite() {
        let msg = v8::String::new(
            scope,
            &format!(
                "Failed to set the '{}' property on 'SVGRect': The provided float value is non-finite.",
                RECT_KEYS[idx]
            ),
        )
        .unwrap();
        let exc = v8::Exception::type_error(scope, msg);
        scope.throw_exception(exc);
        return;
    }
    let nv = f64::from(f32_val);
    if let Some(el) = get_prop(scope, bag, "el")
        .filter(|x| !x.is_null_or_undefined())
        .and_then(as_obj)
    {
        let attr = prop_to_str(scope, bag, "attr").unwrap_or_default();
        let mut cur = rect_parse_attr(&el_get_attr(scope, el, &attr).unwrap_or_default());
        cur[idx] = nv;
        let ser = format!(
            "{} {} {} {}",
            fmt_num(scope, cur[0]),
            fmt_num(scope, cur[1]),
            fmt_num(scope, cur[2]),
            fmt_num(scope, cur[3])
        );
        el_set_attr(scope, el, &attr, &ser);
    } else {
        let ro = get_prop(scope, bag, "r")
            .filter(|x| !x.is_null_or_undefined())
            .and_then(as_obj)
            .unwrap_or_else(|| {
                let d = v8::Object::new(scope);
                for k in RECT_KEYS {
                    set_num(scope, d, k, 0.0);
                }
                set_prop(scope, bag, "r", d.into());
                d
            });
        set_num(scope, ro, RECT_KEYS[idx], nv);
    }
});

pub(crate) fn install_svg_geom(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    if let Some((_, p)) = svg_proto(scope, global, "SVGRect") {
        for (i, k) in RECT_KEYS.iter().enumerate() {
            let idx = v8::Integer::new(scope, i as i32);
            svg_dacc(
                scope,
                p,
                k,
                cb_svg_rect_get,
                Some(cb_svg_rect_set),
                Some(idx.into()),
            );
        }
    }
    if let Some((_, p)) = svg_proto(scope, global, "SVGPoint") {
        svg_dacc(scope, p, "x", cb_svg_pt_x_get, Some(cb_svg_pt_x_set), None);
        svg_dacc(scope, p, "y", cb_svg_pt_y_get, Some(cb_svg_pt_y_set), None);
        svg_dmth(
            scope,
            p,
            "matrixTransform",
            1,
            cb_svg_pt_matrix_transform,
            None,
        );
        priv_install_fn0(scope, global, b"diting#g:svgPoint", cb_mk_svg_point, None);
    }

    if let Some((_, p)) = svg_proto(scope, global, "SVGMatrix") {
        for (i, k) in MAT_KEYS.iter().enumerate() {
            let idx = v8::Integer::new(scope, i as i32);
            svg_dacc(
                scope,
                p,
                k,
                cb_svg_mat_comp_get,
                Some(cb_svg_mat_comp_set),
                Some(idx.into()),
            );
        }
        svg_dmth(scope, p, "multiply", 1, cb_svg_mat_multiply, None);
        svg_dmth(scope, p, "translate", 2, cb_svg_mat_translate, None);
        svg_dmth(scope, p, "scale", 1, cb_svg_mat_scale, None);
        svg_dmth(
            scope,
            p,
            "scaleNonUniform",
            2,
            cb_svg_mat_scale_non_uniform,
            None,
        );
        svg_dmth(scope, p, "rotate", 1, cb_svg_mat_rotate, None);
        svg_dmth(
            scope,
            p,
            "rotateFromVector",
            2,
            cb_svg_mat_rotate_from_vector,
            None,
        );
        svg_dmth(scope, p, "flipX", 0, cb_svg_mat_flip_x, None);
        svg_dmth(scope, p, "flipY", 0, cb_svg_mat_flip_y, None);
        svg_dmth(scope, p, "skewX", 1, cb_svg_mat_skew_x, None);
        svg_dmth(scope, p, "skewY", 1, cb_svg_mat_skew_y, None);
        svg_dmth(scope, p, "inverse", 0, cb_svg_mat_inverse, None);
    }

    if let Some((_, p)) = svg_proto(scope, global, "SVGTransform") {
        svg_dacc(scope, p, "type", cb_svg_xf_type_get, None, None);
        svg_dacc(scope, p, "matrix", cb_svg_xf_matrix_get, None, None);
        svg_dacc(scope, p, "angle", cb_svg_xf_angle_get, None, None);
        svg_dmth(scope, p, "setMatrix", 1, cb_svg_xf_set_matrix, None);
        svg_dmth(scope, p, "setTranslate", 2, cb_svg_xf_set_translate, None);
        svg_dmth(scope, p, "setScale", 2, cb_svg_xf_set_scale, None);
        svg_dmth(scope, p, "setRotate", 3, cb_svg_xf_set_rotate, None);
        svg_dmth(scope, p, "setSkewX", 1, cb_svg_xf_set_skew_x, None);
        svg_dmth(scope, p, "setSkewY", 1, cb_svg_xf_set_skew_y, None);
    }

    if let Some((_, p)) = svg_proto(scope, global, "SVGPreserveAspectRatio") {
        let m0 = v8::Integer::new(scope, 0);
        let m1 = v8::Integer::new(scope, 1);
        let m2 = v8::Integer::new(scope, 2);
        let m3 = v8::Integer::new(scope, 3);
        svg_dacc(
            scope,
            p,
            "align",
            cb_svg_par_dispatch,
            None,
            Some(m0.into()),
        );
        // Re-define align and meetOrSlice with getter+setter sharing distinct mode ints:
        if let (Some(ga), Some(sa)) = (
            make_native_fn(scope, cb_svg_par_dispatch, "get align", 0, Some(m0.into())),
            make_native_fn(scope, cb_svg_par_dispatch, "set align", 1, Some(m1.into())),
        ) {
            let mut d = PropertyDescriptor::new_from_get_set(ga.into(), sa.into());
            d.set_enumerable(true);
            d.set_configurable(true);
            let k: Local<Name> = v8_str(scope, "align").into();
            let _ = p.define_property(scope, k, &d);
        }
        if let (Some(gm), Some(sm)) = (
            make_native_fn(
                scope,
                cb_svg_par_dispatch,
                "get meetOrSlice",
                0,
                Some(m2.into()),
            ),
            make_native_fn(
                scope,
                cb_svg_par_dispatch,
                "set meetOrSlice",
                1,
                Some(m3.into()),
            ),
        ) {
            let mut d = PropertyDescriptor::new_from_get_set(gm.into(), sm.into());
            d.set_enumerable(true);
            d.set_configurable(true);
            let k: Local<Name> = v8_str(scope, "meetOrSlice").into();
            let _ = p.define_property(scope, k, &d);
        }
    }
}

pub(crate) fn install_svg_point_illegal_ctor(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let Some((orig_ctor, proto)) = svg_proto(scope, global, "SVGPoint") else {
        return;
    };
    let orig_obj: Local<v8::Object> = orig_ctor.into();
    let Some(w_fn) = v8::Function::builder_raw(crate::webidl::core::v8_util::cb_illegal_ctor_named)
        .data(crate::webidl::core::v8_util::istr(scope, b"SVGPoint").into())
        .length(0)
        .build(scope)
    else {
        return;
    };
    let s_name = v8_str(scope, "SVGPoint");
    w_fn.set_name(s_name);
    crate::webidl::finalize::finalize_window::mark_native(scope, global, w_fn);
    let w_obj: Local<v8::Object> = w_fn.into();

    let mut pdesc = PropertyDescriptor::new_from_value_writable(proto.into(), false);
    pdesc.set_enumerable(false);
    pdesc.set_configurable(false);
    let pk: Local<Name> = v8_str(scope, "prototype").into();
    let _ = w_obj.define_property(scope, pk, &pdesc);

    if let Some(p_of_orig) = orig_obj.get_prototype(scope) {
        let _ = w_obj.set_prototype(scope, p_of_orig);
    }
    let mut cdesc = PropertyDescriptor::new_from_value_writable(w_fn.into(), true);
    cdesc.set_enumerable(false);
    cdesc.set_configurable(true);
    let ck: Local<Name> = v8_str(scope, "constructor").into();
    let _ = proto.define_property(scope, ck, &cdesc);

    let gk: Local<Name> = v8_str(scope, "SVGPoint").into();
    let mut gdesc = PropertyDescriptor::new_from_value_writable(w_fn.into(), true);
    gdesc.set_enumerable(false);
    gdesc.set_configurable(true);
    let _ = global.define_property(scope, gk, &gdesc);
}

#[cfg(test)]
mod tests {
    use super::*;
    use diting_runtime::vm::Vm;

    #[test]
    fn wave20b_svg_point_and_matrix_fast_fields_and_store_migration() {
        let mut vm = Vm::new();
        vm.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            crate::webidl::install_core_bootstrap(scope, global);
            let setup = v8_str(
                scope,
                "if (typeof DOMException === 'undefined') { globalThis.DOMException = function DOMException(m, n) { this.message = m; this.name = n; }; } function SVGPoint() {} function SVGMatrix() {} function SVGRect() {} function SVGTransform() {} function SVGPreserveAspectRatio() {}",
            );
            v8::Script::compile(scope, setup, None)
                .unwrap()
                .run(scope)
                .unwrap();
            install_svg_geom(scope, global);
            // 1. Standalone SVGPoint uses 4-internal-field fast path.
            let pt = mk_svg_point(scope, global, None, false);
            assert_eq!(pt.internal_field_count(), SVG_PT_FIELD_COUNT);
            assert_eq!(fast_pt_tag(scope, &pt), SVG_PT_MAGIC_RW);
            let k_pt = v8_str(scope, "__pt");
            let _ = global.set(scope, k_pt.into(), pt.into());

            // 2. Standalone SVGMatrix uses 9-internal-field fast path.
            let mat = mk_svg_matrix(scope, global, [2.0, 0.0, 0.0, 3.0, 10.0, 20.0]);
            assert_eq!(mat.internal_field_count(), SVG_MAT_FIELD_COUNT);
            assert_eq!(
                read_svg_matrix(scope, global, mat.into()),
                [2.0, 0.0, 0.0, 3.0, 10.0, 20.0]
            );
            let k_mat = v8_str(scope, "__mat");
            let _ = global.set(scope, k_mat.into(), mat.into());

            // 3. Read-only SVGPoint throws NoModificationAllowedError on set.
            let ro_pt = mk_svg_point_xy(scope, global, 7.0, 9.0, true);
            assert_eq!(fast_pt_tag(scope, &ro_pt), SVG_PT_MAGIC_RO);
            let k_ro = v8_str(scope, "__roPt");
            let _ = global.set(scope, k_ro.into(), ro_pt.into());

            let code = v8_str(
                scope,
                r#"(function() {
                    __pt.x = 5;
                    __pt.y = "6";
                    const tp = __pt.matrixTransform(__mat);
                    const tpPlain = __pt.matrixTransform({ a: 1, b: 0, c: 0, d: 1, e: 3, f: -2 });
                    __mat.e = 100;
                    const inv = __mat.inverse();
                    let roErr = "";
                    try { __roPt.x = 1; } catch (e) { roErr = e.name; }
                    return [
                        __pt instanceof SVGPoint,
                        __mat instanceof SVGMatrix,
                        __pt.x, __pt.y,
                        tp.x, tp.y,
                        tpPlain.x, tpPlain.y,
                        __mat.e, inv.a, inv.e,
                        __roPt.x, __roPt.y, roErr
                    ].join("|");
                })()"#,
            );
            let script = v8::Script::compile(scope, code, None).unwrap();
            let res = script.run(scope).unwrap().to_rust_string_lossy(scope);
            assert_eq!(
                res,
                "true|true|5|6|20|38|8|4|100|0.5|-50|7|9|NoModificationAllowedError"
            );

            // 4. Transparent migration when passed into `svg_point_store` (SVGPointList).
            let store = svg_point_store(scope, global, pt.into()).expect("migrated store");
            assert_eq!(fast_pt_tag(scope, &pt), 0, "magic tag cleared on migration");
            assert_eq!(get_num(scope, store, "x"), Some(5.0));
            assert_eq!(get_num(scope, store, "y"), Some(6.0));
            let code2 = v8_str(scope, "(__pt.x = 42, __pt.x + ':' + __pt.y)");
            let script2 = v8::Script::compile(scope, code2, None).unwrap();
            let res2 = script2.run(scope).unwrap().to_rust_string_lossy(scope);
            assert_eq!(res2, "42:6");
            assert_eq!(get_num(scope, store, "x"), Some(42.0));
        });
    }
}
