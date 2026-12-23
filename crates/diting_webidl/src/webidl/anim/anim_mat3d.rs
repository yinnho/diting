//! CSS Transforms Level 2 §2.3 4x4 matrix conversion, decomposition,
//! quaternion slerp, and recomposition for `<transform-function>` /
//! `<transform-list>` interpolation when 3D transforms are present.

use std::f64::consts::PI;

use super::anim_val::{TfArg, TfFunc};

/// Column-major 4x4 matrix `m[col * 4 + row]`, matching CSS `matrix3d(...)`.
pub(super) type Mat4 = [f64; 16];

const IDENTITY4: Mat4 = [
    1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
];

pub(super) fn mat4_mul(a: Mat4, b: Mat4) -> Mat4 {
    let mut out = [0.0; 16];
    for col in 0..4 {
        for row in 0..4 {
            let mut sum = 0.0;
            for k in 0..4 {
                sum += a[k * 4 + row] * b[col * 4 + k];
            }
            out[col * 4 + row] = sum;
        }
    }
    out
}

pub(super) fn is_mat4_2d(m: &Mat4) -> bool {
    const EPS: f64 = 1e-9;
    m[2].abs() < EPS
        && m[3].abs() < EPS
        && m[6].abs() < EPS
        && m[7].abs() < EPS
        && m[8].abs() < EPS
        && m[9].abs() < EPS
        && (m[10] - 1.0).abs() < EPS
        && m[11].abs() < EPS
        && m[14].abs() < EPS
        && (m[15] - 1.0).abs() < EPS
}

pub(super) fn tf_fn_to_mat4(f: &TfFunc) -> Option<Mat4> {
    let low = f.name.to_ascii_lowercase();
    let px = |i: usize| -> Option<f64> {
        match f.args.get(i)? {
            TfArg::Px(v) => Some(*v),
            TfArg::Num(v) if *v == 0.0 => Some(0.0),
            _ => None,
        }
    };
    let num = |i: usize| -> Option<f64> {
        match f.args.get(i)? {
            TfArg::Num(v) => Some(*v),
            _ => None,
        }
    };
    let deg = |i: usize| -> Option<f64> {
        match f.args.get(i)? {
            TfArg::Deg(v) => Some(*v),
            TfArg::Num(v) if *v == 0.0 => Some(0.0),
            _ => None,
        }
    };
    let mut m = IDENTITY4;
    match low.as_str() {
        "translatex" => {
            m[12] = px(0)?;
        }
        "translatey" => {
            m[13] = px(0)?;
        }
        "translatez" => {
            m[14] = px(0)?;
        }
        "translate" => {
            m[12] = px(0)?;
            m[13] = px(1).unwrap_or(0.0);
        }
        "translate3d" => {
            m[12] = px(0)?;
            m[13] = px(1)?;
            m[14] = px(2)?;
        }
        "scalex" => {
            m[0] = num(0)?;
        }
        "scaley" => {
            m[5] = num(0)?;
        }
        "scalez" => {
            m[10] = num(0)?;
        }
        "scale" => {
            let sx = num(0)?;
            let sy = num(1).unwrap_or(sx);
            m[0] = sx;
            m[5] = sy;
        }
        "scale3d" => {
            m[0] = num(0)?;
            m[5] = num(1)?;
            m[10] = num(2)?;
        }
        "rotate" | "rotatez" => {
            let (s, c) = (deg(0)? * PI / 180.0).sin_cos();
            m[0] = c;
            m[1] = s;
            m[4] = -s;
            m[5] = c;
        }
        "rotatex" => {
            let (s, c) = (deg(0)? * PI / 180.0).sin_cos();
            m[5] = c;
            m[6] = s;
            m[9] = -s;
            m[10] = c;
        }
        "rotatey" => {
            let (s, c) = (deg(0)? * PI / 180.0).sin_cos();
            m[0] = c;
            m[2] = -s;
            m[8] = s;
            m[10] = c;
        }
        "rotate3d" => {
            let (mut x, mut y, mut z) = (num(0)?, num(1)?, num(2)?);
            let len = (x * x + y * y + z * z).sqrt();
            if len > 1e-12 {
                x /= len;
                y /= len;
                z /= len;
                let half = deg(3)? * PI / 360.0;
                let sc = half.sin() * half.cos();
                let sq = half.sin() * half.sin();
                m[0] = 1.0 - 2.0 * (y * y + z * z) * sq;
                m[1] = 2.0 * (x * y * sq + z * sc);
                m[2] = 2.0 * (x * z * sq - y * sc);
                m[4] = 2.0 * (x * y * sq - z * sc);
                m[5] = 1.0 - 2.0 * (x * x + z * z) * sq;
                m[6] = 2.0 * (y * z * sq + x * sc);
                m[8] = 2.0 * (x * z * sq + y * sc);
                m[9] = 2.0 * (y * z * sq - x * sc);
                m[10] = 1.0 - 2.0 * (x * x + y * y) * sq;
            }
        }
        "skewx" => {
            m[4] = (deg(0)? * PI / 180.0).tan();
        }
        "skewy" => {
            m[1] = (deg(0)? * PI / 180.0).tan();
        }
        "skew" => {
            m[4] = (deg(0)? * PI / 180.0).tan();
            m[1] = (deg(1).unwrap_or(0.0) * PI / 180.0).tan();
        }
        "perspective" => {
            let d = px(0)?;
            if d > 0.0 {
                m[11] = -1.0 / d;
            }
        }
        "matrix" if f.args.len() == 6 => {
            m[0] = num(0)?;
            m[1] = num(1)?;
            m[4] = num(2)?;
            m[5] = num(3)?;
            m[12] = num(4)?;
            m[13] = num(5)?;
        }
        "matrix3d" if f.args.len() == 16 => {
            for (i, slot) in m.iter_mut().enumerate() {
                *slot = num(i)?;
            }
        }
        _ => return None,
    }
    Some(m)
}

pub(super) fn list_to_mat4(list: &[TfFunc]) -> Option<Mat4> {
    let mut acc = IDENTITY4;
    for f in list {
        acc = mat4_mul(acc, tf_fn_to_mat4(f)?);
    }
    Some(acc)
}

struct Decomp3D {
    translate: [f64; 3],
    scale: [f64; 3],
    skew: [f64; 3], // xy, xz, yz
    perspective: [f64; 4],
    quat: [f64; 4], // x, y, z, w
}

fn dot3(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn len3(v: [f64; 3]) -> f64 {
    dot3(v, v).sqrt()
}

fn invert4(m: &Mat4) -> Option<Mat4> {
    // Gauss-Jordan 4x4 inversion for perspective vector extraction.
    let mut a = [[0.0f64; 8]; 4];
    for r in 0..4 {
        for c in 0..4 {
            a[r][c] = m[c * 4 + r];
        }
        a[r][4 + r] = 1.0;
    }
    for col in 0..4 {
        let mut piv = col;
        for r in (col + 1)..4 {
            if a[r][col].abs() > a[piv][col].abs() {
                piv = r;
            }
        }
        if a[piv][col].abs() < 1e-12 {
            return None;
        }
        a.swap(col, piv);
        let div = a[col][col];
        for slot in &mut a[col] {
            *slot /= div;
        }
        for r in 0..4 {
            if r != col {
                let f = a[r][col];
                for c in 0..8 {
                    a[r][c] -= f * a[col][c];
                }
            }
        }
    }
    let mut inv = [0.0; 16];
    for r in 0..4 {
        for c in 0..4 {
            inv[c * 4 + r] = a[r][4 + c];
        }
    }
    Some(inv)
}

fn decompose_mat4(raw: Mat4) -> Option<Decomp3D> {
    if raw[15].abs() < 1e-12 {
        return None;
    }
    let mut m = raw;
    for v in &mut m {
        *v /= raw[15];
    }
    let mut pm = m;
    pm[3] = 0.0;
    pm[7] = 0.0;
    pm[11] = 0.0;
    pm[15] = 1.0;
    let perspective = if m[3].abs() > 1e-12 || m[7].abs() > 1e-12 || m[11].abs() > 1e-12 {
        let inv = invert4(&pm)?;
        // Multiply right-hand side [m[3], m[7], m[11], m[15]] by inv^T.
        let rhs = [m[3], m[7], m[11], m[15]];
        let mut p = [0.0; 4];
        for i in 0..4 {
            for j in 0..4 {
                p[i] += inv[i * 4 + j] * rhs[j];
            }
        }
        p
    } else {
        [0.0, 0.0, 0.0, 1.0]
    };

    let translate = [m[12], m[13], m[14]];
    let mut row = [[m[0], m[1], m[2]], [m[4], m[5], m[6]], [m[8], m[9], m[10]]];

    let sx = len3(row[0]);
    if sx > 1e-12 {
        for v in &mut row[0] {
            *v /= sx;
        }
    }
    let mut xy = dot3(row[0], row[1]);
    for i in 0..3 {
        row[1][i] -= row[0][i] * xy;
    }
    let sy = len3(row[1]);
    if sy > 1e-12 {
        for v in &mut row[1] {
            *v /= sy;
        }
        xy /= sy;
    }
    let mut xz = dot3(row[0], row[2]);
    for i in 0..3 {
        row[2][i] -= row[0][i] * xz;
    }
    let mut yz = dot3(row[1], row[2]);
    for i in 0..3 {
        row[2][i] -= row[1][i] * yz;
    }
    let sz = len3(row[2]);
    if sz > 1e-12 {
        for v in &mut row[2] {
            *v /= sz;
        }
        xz /= sz;
        yz /= sz;
    }
    let mut scale = [sx, sy, sz];
    if dot3(row[0], cross3(row[1], row[2])) < 0.0 {
        for s in &mut scale {
            *s = -*s;
        }
        for r in &mut row {
            for v in r {
                *v = -*v;
            }
        }
    }

    // Extract unit quaternion per CSS Transforms 2 §2.3.1.
    let trace = row[0][0] + row[1][1] + row[2][2];
    let quat = if trace > 0.0 {
        let s = (trace + 1.0).sqrt() * 2.0;
        [
            (row[1][2] - row[2][1]) / s,
            (row[2][0] - row[0][2]) / s,
            (row[0][1] - row[1][0]) / s,
            0.25 * s,
        ]
    } else if row[0][0] > row[1][1] && row[0][0] > row[2][2] {
        let s = (1.0 + row[0][0] - row[1][1] - row[2][2]).sqrt() * 2.0;
        [
            0.25 * s,
            (row[0][1] + row[1][0]) / s,
            (row[2][0] + row[0][2]) / s,
            (row[1][2] - row[2][1]) / s,
        ]
    } else if row[1][1] > row[2][2] {
        let s = (1.0 + row[1][1] - row[0][0] - row[2][2]).sqrt() * 2.0;
        [
            (row[0][1] + row[1][0]) / s,
            0.25 * s,
            (row[1][2] + row[2][1]) / s,
            (row[2][0] - row[0][2]) / s,
        ]
    } else {
        let s = (1.0 + row[2][2] - row[0][0] - row[1][1]).sqrt() * 2.0;
        [
            (row[2][0] + row[0][2]) / s,
            (row[1][2] + row[2][1]) / s,
            0.25 * s,
            (row[0][1] - row[1][0]) / s,
        ]
    };
    Some(Decomp3D {
        translate,
        scale,
        skew: [xy, xz, yz],
        perspective,
        quat,
    })
}

fn slerp_quat(a: [f64; 4], mut b: [f64; 4], p: f64) -> [f64; 4] {
    let mut dot = a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3];
    if dot < 0.0 {
        dot = -dot;
        for v in &mut b {
            *v = -*v;
        }
    }
    let dot = dot.clamp(-1.0, 1.0);
    if dot > 0.9995 {
        let mut q = [
            a[0] + (b[0] - a[0]) * p,
            a[1] + (b[1] - a[1]) * p,
            a[2] + (b[2] - a[2]) * p,
            a[3] + (b[3] - a[3]) * p,
        ];
        let n = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
        if n > 1e-12 {
            for v in &mut q {
                *v /= n;
            }
        }
        return q;
    }
    let theta = dot.acos();
    let s = theta.sin();
    let w0 = ((1.0 - p) * theta).sin() / s;
    let w1 = (p * theta).sin() / s;
    [
        a[0] * w0 + b[0] * w1,
        a[1] * w0 + b[1] * w1,
        a[2] * w0 + b[2] * w1,
        a[3] * w0 + b[3] * w1,
    ]
}

fn recompose_mat4(d: &Decomp3D) -> Mat4 {
    let mut m = IDENTITY4;
    m[3] = d.perspective[0];
    m[7] = d.perspective[1];
    m[11] = d.perspective[2];
    m[15] = d.perspective[3];

    let mut t = IDENTITY4;
    t[12] = d.translate[0];
    t[13] = d.translate[1];
    t[14] = d.translate[2];
    m = mat4_mul(m, t);

    let [x, y, z, w] = d.quat;
    let rot: Mat4 = [
        1.0 - 2.0 * (y * y + z * z),
        2.0 * (x * y + z * w),
        2.0 * (x * z - y * w),
        0.0,
        2.0 * (x * y - z * w),
        1.0 - 2.0 * (x * x + z * z),
        2.0 * (y * z + x * w),
        0.0,
        2.0 * (x * z + y * w),
        2.0 * (y * z - x * w),
        1.0 - 2.0 * (x * x + y * y),
        0.0,
        0.0,
        0.0,
        0.0,
        1.0,
    ];
    m = mat4_mul(m, rot);

    if d.skew[2].abs() > 1e-12 {
        let mut s = IDENTITY4;
        s[9] = d.skew[2];
        m = mat4_mul(m, s);
    }
    if d.skew[1].abs() > 1e-12 {
        let mut s = IDENTITY4;
        s[8] = d.skew[1];
        m = mat4_mul(m, s);
    }
    if d.skew[0].abs() > 1e-12 {
        let mut s = IDENTITY4;
        s[4] = d.skew[0];
        m = mat4_mul(m, s);
    }

    let mut sc = IDENTITY4;
    sc[0] = d.scale[0];
    sc[5] = d.scale[1];
    sc[10] = d.scale[2];
    mat4_mul(m, sc)
}

pub(super) fn lerp_mat4(a: Mat4, b: Mat4, p: f64) -> Option<TfFunc> {
    let da = decompose_mat4(a)?;
    let db = decompose_mat4(b)?;
    let lerp3 = |u: [f64; 3], v: [f64; 3]| {
        [
            u[0] + (v[0] - u[0]) * p,
            u[1] + (v[1] - u[1]) * p,
            u[2] + (v[2] - u[2]) * p,
        ]
    };
    let d = Decomp3D {
        translate: lerp3(da.translate, db.translate),
        scale: lerp3(da.scale, db.scale),
        skew: lerp3(da.skew, db.skew),
        perspective: [
            da.perspective[0] + (db.perspective[0] - da.perspective[0]) * p,
            da.perspective[1] + (db.perspective[1] - da.perspective[1]) * p,
            da.perspective[2] + (db.perspective[2] - da.perspective[2]) * p,
            da.perspective[3] + (db.perspective[3] - da.perspective[3]) * p,
        ],
        quat: slerp_quat(da.quat, db.quat, p),
    };
    let m = recompose_mat4(&d);
    if is_mat4_2d(&m) {
        Some(TfFunc {
            name: "matrix".to_string(),
            args: [m[0], m[1], m[4], m[5], m[12], m[13]]
                .into_iter()
                .map(TfArg::Num)
                .collect(),
        })
    } else {
        Some(TfFunc {
            name: "matrix3d".to_string(),
            args: m.into_iter().map(TfArg::Num).collect(),
        })
    }
}
