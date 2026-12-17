//! Vector, rectangle, box, plane, quaternion, basis, transform and color math over component
//! arrays. Compound values are flat: a `Rect2` is `[x, y, width, height]`, a basis is its three
//! columns in turn, a 2D transform is two columns and the origin, a 3D transform is a basis and
//! the origin. Integer types use the same functions on integral components.
use alloc::{format, string::String, vec, vec::Vec};

fn approx(a: f64, b: f64) -> bool {
    a == b || libm::fabs(a - b) < (0.00001 * libm::fabs(a)).max(0.00001)
}

fn zip(a: &[f64], b: &[f64], f: impl Fn(f64, f64) -> f64) -> Vec<f64> {
    a.iter().zip(b).map(|(x, y)| f(*x, *y)).collect()
}

fn map(a: &[f64], f: impl Fn(f64) -> f64) -> Vec<f64> {
    a.iter().map(|x| f(*x)).collect()
}

pub fn length_squared(a: &[f64]) -> f64 {
    a.iter().fold(0.0, |s, x| s + x * x)
}

pub fn length(a: &[f64]) -> f64 {
    libm::sqrt(length_squared(a))
}

pub fn dot(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b).fold(0.0, |s, (x, y)| s + x * y)
}

pub fn normalized(a: &[f64]) -> Vec<f64> {
    let l = length(a);
    if l == 0.0 { a.to_vec() } else { map(a, |x| x / l) }
}

pub fn is_normalized(a: &[f64]) -> bool {
    approx(length_squared(a), 1.0)
}

pub fn sign(a: &[f64]) -> Vec<f64> {
    map(a, |x| if x > 0.0 { 1.0 } else if x < 0.0 { -1.0 } else { 0.0 })
}

pub fn abs(a: &[f64]) -> Vec<f64> {
    map(a, libm::fabs)
}

pub fn floor(a: &[f64]) -> Vec<f64> {
    map(a, libm::floor)
}

pub fn ceil(a: &[f64]) -> Vec<f64> {
    map(a, libm::ceil)
}

pub fn round(a: &[f64]) -> Vec<f64> {
    map(a, libm::round)
}

pub fn distance_to(a: &[f64], b: &[f64]) -> f64 {
    length(&zip(a, b, |x, y| x - y))
}

pub fn distance_squared_to(a: &[f64], b: &[f64]) -> f64 {
    length_squared(&zip(a, b, |x, y| x - y))
}

pub fn direction_to(a: &[f64], to: &[f64]) -> Vec<f64> {
    normalized(&zip(to, a, |x, y| x - y))
}

pub fn lerp(a: &[f64], b: &[f64], weight: f64) -> Vec<f64> {
    zip(a, b, |x, y| x + (y - x) * weight)
}

pub fn min(a: &[f64], b: &[f64]) -> Vec<f64> {
    zip(a, b, f64::min)
}

pub fn max(a: &[f64], b: &[f64]) -> Vec<f64> {
    zip(a, b, f64::max)
}

pub fn min_scalar(a: &[f64], with: f64) -> Vec<f64> {
    map(a, |x| x.min(with))
}

pub fn max_scalar(a: &[f64], with: f64) -> Vec<f64> {
    map(a, |x| x.max(with))
}

pub fn clamp(a: &[f64], lo: &[f64], hi: &[f64]) -> Vec<f64> {
    a.iter().enumerate().map(|(i, x)| x.max(lo.get(i).copied().unwrap_or(f64::NEG_INFINITY)).min(hi.get(i).copied().unwrap_or(f64::INFINITY))).collect()
}

pub fn clamp_scalar(a: &[f64], lo: f64, hi: f64) -> Vec<f64> {
    map(a, |x| x.max(lo).min(hi))
}

fn snap(x: f64, step: f64) -> f64 {
    if step != 0.0 { libm::floor(x / step + 0.5) * step } else { x }
}

pub fn snapped(a: &[f64], step: &[f64]) -> Vec<f64> {
    zip(a, step, snap)
}

pub fn snapped_scalar(a: &[f64], step: f64) -> Vec<f64> {
    map(a, |x| snap(x, step))
}

pub fn is_equal_approx(a: &[f64], b: &[f64]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| approx(*x, *y))
}

pub fn is_zero_approx(a: &[f64]) -> bool {
    a.iter().all(|x| libm::fabs(*x) < 0.00001)
}

pub fn is_finite(a: &[f64]) -> bool {
    a.iter().all(|x| x.is_finite())
}

pub fn inverse(a: &[f64]) -> Vec<f64> {
    map(a, |x| 1.0 / x)
}

pub fn posmod(a: &[f64], m: f64) -> Vec<f64> {
    map(a, |x| {
        let r = libm::fmod(x, m);
        if r < 0.0 { r + libm::fabs(m) } else { r }
    })
}

pub fn max_axis_index(a: &[f64]) -> usize {
    (0..a.len()).fold(0, |b, k| if a[k] > a[b] { k } else { b })
}

pub fn min_axis_index(a: &[f64]) -> usize {
    (0..a.len()).fold(0, |b, k| if a[k] < a[b] { k } else { b })
}

pub fn limit_length(a: &[f64], limit: f64) -> Vec<f64> {
    let l = length(a);
    if l > 0.0 && limit < l { map(a, |x| x / l * limit) } else { a.to_vec() }
}

pub fn move_toward(a: &[f64], to: &[f64], delta: f64) -> Vec<f64> {
    let step = zip(to, a, |x, y| x - y);
    let l = length(&step);
    if l <= delta || l < 0.00001 { to.to_vec() } else { zip(a, &step, |x, s| x + s / l * delta) }
}

pub fn project(a: &[f64], onto: &[f64]) -> Vec<f64> {
    let k = dot(a, onto) / length_squared(onto);
    map(onto, |x| x * k)
}

pub fn reflect(a: &[f64], normal: &[f64]) -> Vec<f64> {
    let d = 2.0 * dot(normal, a);
    zip(normal, a, |n, x| n * d - x)
}

pub fn bounce(a: &[f64], normal: &[f64]) -> Vec<f64> {
    map(&reflect(a, normal), |x| -x)
}

pub fn slide(a: &[f64], normal: &[f64]) -> Vec<f64> {
    let d = dot(normal, a);
    zip(a, normal, |x, n| x - n * d)
}

pub fn cross2(a: &[f64], b: &[f64]) -> f64 {
    a[0] * b[1] - a[1] * b[0]
}

pub fn cross3(a: &[f64], b: &[f64]) -> Vec<f64> {
    vec![a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

/// The angle from `a` to `b`: signed in two dimensions, unsigned in three.
pub fn angle_to(a: &[f64], b: &[f64]) -> f64 {
    if a.len() == 2 { libm::atan2(cross2(a, b), dot(a, b)) } else { libm::atan2(length(&cross3(a, b)), dot(a, b)) }
}

pub fn angle(a: &[f64]) -> f64 {
    libm::atan2(a[1], a[0])
}

pub fn rotated(a: &[f64], radians: f64) -> Vec<f64> {
    let (s, c) = (libm::sin(radians), libm::cos(radians));
    vec![a[0] * c - a[1] * s, a[0] * s + a[1] * c]
}

pub fn orthogonal(a: &[f64]) -> Vec<f64> {
    vec![a[1], -a[0]]
}

pub fn aspect(a: &[f64]) -> f64 {
    a[0] / a[1]
}

pub fn from_angle(radians: f64) -> Vec<f64> {
    vec![libm::cos(radians), libm::sin(radians)]
}

// Rectangles and boxes: `[position.., size..]`.

fn halves(a: &[f64]) -> (&[f64], &[f64]) {
    a.split_at(a.len() / 2)
}

pub fn box_volume(a: &[f64]) -> f64 {
    halves(a).1.iter().fold(1.0, |s, x| s * x)
}

pub fn box_has_point(a: &[f64], p: &[f64]) -> bool {
    let (pos, size) = halves(a);
    (0..pos.len()).all(|i| p[i] >= pos[i] && p[i] < pos[i] + size[i])
}

pub fn box_center(a: &[f64]) -> Vec<f64> {
    let (pos, size) = halves(a);
    zip(pos, size, |p, s| p + s / 2.0)
}

pub fn box_abs(a: &[f64]) -> Vec<f64> {
    let (pos, size) = halves(a);
    let mut out = zip(pos, size, |p, s| if s < 0.0 { p + s } else { p });
    out.extend(size.iter().map(|s| libm::fabs(*s)));
    out
}

pub fn box_grow(a: &[f64], by: f64) -> Vec<f64> {
    let (pos, size) = halves(a);
    let mut out = map(pos, |p| p - by);
    out.extend(size.iter().map(|s| s + by * 2.0));
    out
}

fn ends(a: &[f64]) -> Vec<f64> {
    let (pos, size) = halves(a);
    zip(pos, size, |p, s| p + s)
}

pub fn box_merge(a: &[f64], b: &[f64]) -> Vec<f64> {
    let pos = min(halves(a).0, halves(b).0);
    let end = max(&ends(a), &ends(b));
    let mut out = pos.clone();
    out.extend(zip(&end, &pos, |e, p| e - p));
    out
}

pub fn box_intersects(a: &[f64], b: &[f64]) -> bool {
    let (pa, ea, pb, eb) = (halves(a).0, ends(a), halves(b).0, ends(b));
    (0..pa.len()).all(|i| pa[i] < eb[i] && ea[i] > pb[i])
}

pub fn box_intersection(a: &[f64], b: &[f64]) -> Vec<f64> {
    if !box_intersects(a, b) {
        return vec![0.0; a.len()];
    }
    let pos = max(halves(a).0, halves(b).0);
    let end = min(&ends(a), &ends(b));
    let mut out = pos.clone();
    out.extend(zip(&end, &pos, |e, p| e - p));
    out
}

pub fn box_encloses(a: &[f64], b: &[f64]) -> bool {
    let (pa, ea, pb, eb) = (halves(a).0, ends(a), halves(b).0, ends(b));
    (0..pa.len()).all(|i| pb[i] >= pa[i] && eb[i] <= ea[i])
}

pub fn box_expand(a: &[f64], p: &[f64]) -> Vec<f64> {
    let (pos, end) = (halves(a).0, ends(a));
    let low = min(pos, p);
    let high = max(&end, p);
    let mut out = low.clone();
    out.extend(zip(&high, &low, |e, l| e - l));
    out
}

pub fn box_has_area(a: &[f64]) -> bool {
    halves(a).1.iter().all(|s| *s > 0.0)
}

pub fn box_longest_axis_size(a: &[f64]) -> f64 {
    halves(a).1.iter().fold(f64::NEG_INFINITY, |m, s| m.max(*s))
}

// Planes: `[nx, ny, nz, d]`.

pub fn plane_normalized(a: &[f64]) -> Vec<f64> {
    let l = length(&a[..3]);
    if l == 0.0 { vec![0.0; 4] } else { map(a, |x| x / l) }
}

pub fn plane_distance_to(a: &[f64], p: &[f64]) -> f64 {
    dot(&a[..3], p) - a[3]
}

pub fn plane_is_point_over(a: &[f64], p: &[f64]) -> bool {
    dot(&a[..3], p) > a[3]
}

pub fn plane_center(a: &[f64]) -> Vec<f64> {
    map(&a[..3], |x| x * a[3])
}

pub fn plane_project(a: &[f64], p: &[f64]) -> Vec<f64> {
    let d = plane_distance_to(a, p);
    zip(p, &a[..3], |x, n| x - n * d)
}

// Quaternions: `[x, y, z, w]`.

pub fn quaternion_inverse(q: &[f64]) -> Vec<f64> {
    vec![-q[0], -q[1], -q[2], q[3]]
}

pub fn quaternion_slerp(a: &[f64], b: &[f64], t: f64) -> Vec<f64> {
    let mut cosom = dot(a, b);
    let to = if cosom < 0.0 {
        cosom = -cosom;
        map(b, |x| -x)
    } else {
        b.to_vec()
    };
    let (s0, s1) = if 1.0 - cosom > 0.00001 {
        let omega = libm::acos(cosom);
        let sinom = libm::sin(omega);
        (libm::sin((1.0 - t) * omega) / sinom, libm::sin(t * omega) / sinom)
    } else {
        (1.0 - t, t)
    };
    zip(a, &to, |x, y| s0 * x + s1 * y)
}

pub fn quaternion_angle(q: &[f64]) -> f64 {
    2.0 * libm::acos(q[3])
}

pub fn quaternion_axis(q: &[f64]) -> Vec<f64> {
    let r = 1.0 / libm::sqrt(1.0 - q[3] * q[3]);
    vec![q[0] * r, q[1] * r, q[2] * r]
}

/// The basis of a quaternion, as columns.
pub fn quaternion_basis(q: &[f64]) -> Vec<f64> {
    let (x, y, z, w) = (q[0], q[1], q[2], q[3]);
    let d = length_squared(q);
    let s = 2.0 / d;
    let (xs, ys, zs) = (x * s, y * s, z * s);
    let (wx, wy, wz) = (w * xs, w * ys, w * zs);
    let (xx, xy, xz) = (x * xs, x * ys, x * zs);
    let (yy, yz, zz) = (y * ys, y * zs, z * zs);
    from_rows([[1.0 - (yy + zz), xy - wz, xz + wy], [xy + wz, 1.0 - (xx + zz), yz - wx], [xz - wy, yz + wx, 1.0 - (xx + yy)]])
}

// Bases: three columns.

fn m(a: &[f64], r: usize, c: usize) -> f64 {
    a[c * 3 + r]
}

fn from_rows(r: [[f64; 3]; 3]) -> Vec<f64> {
    let mut out = Vec::with_capacity(9);
    for c in 0..3 {
        for row in &r {
            out.push(row[c]);
        }
    }
    out
}

fn rows(a: &[f64]) -> [[f64; 3]; 3] {
    let mut r = [[0.0; 3]; 3];
    for (i, row) in r.iter_mut().enumerate() {
        for (j, cell) in row.iter_mut().enumerate() {
            *cell = m(a, i, j);
        }
    }
    r
}

pub fn basis_determinant(a: &[f64]) -> f64 {
    m(a, 0, 0) * (m(a, 1, 1) * m(a, 2, 2) - m(a, 2, 1) * m(a, 1, 2))
        - m(a, 1, 0) * (m(a, 0, 1) * m(a, 2, 2) - m(a, 2, 1) * m(a, 0, 2))
        + m(a, 2, 0) * (m(a, 0, 1) * m(a, 1, 2) - m(a, 1, 1) * m(a, 0, 2))
}

pub fn basis_transposed(a: &[f64]) -> Vec<f64> {
    let r = rows(a);
    let mut out = Vec::with_capacity(9);
    for row in &r {
        out.extend_from_slice(row);
    }
    out
}

pub fn basis_inverse(a: &[f64]) -> Vec<f64> {
    let r = rows(a);
    let c00 = r[1][1] * r[2][2] - r[1][2] * r[2][1];
    let c10 = r[1][2] * r[2][0] - r[1][0] * r[2][2];
    let c20 = r[1][0] * r[2][1] - r[1][1] * r[2][0];
    let s = 1.0 / (r[0][0] * c00 + r[0][1] * c10 + r[0][2] * c20);
    from_rows([
        [c00 * s, (r[0][2] * r[2][1] - r[0][1] * r[2][2]) * s, (r[0][1] * r[1][2] - r[0][2] * r[1][1]) * s],
        [c10 * s, (r[0][0] * r[2][2] - r[0][2] * r[2][0]) * s, (r[0][2] * r[1][0] - r[0][0] * r[1][2]) * s],
        [c20 * s, (r[0][1] * r[2][0] - r[0][0] * r[2][1]) * s, (r[0][0] * r[1][1] - r[0][1] * r[1][0]) * s],
    ])
}

pub fn basis_scaled(a: &[f64], scale: &[f64]) -> Vec<f64> {
    let mut r = rows(a);
    for (i, row) in r.iter_mut().enumerate() {
        for cell in row.iter_mut() {
            *cell *= scale[i];
        }
    }
    from_rows(r)
}

pub fn basis_scale(a: &[f64]) -> Vec<f64> {
    let s = if basis_determinant(a) < 0.0 { -1.0 } else { 1.0 };
    (0..3).map(|c| s * length(&a[c * 3..c * 3 + 3])).collect()
}

pub fn basis_xform(a: &[f64], v: &[f64]) -> Vec<f64> {
    (0..3).map(|r| m(a, r, 0) * v[0] + m(a, r, 1) * v[1] + m(a, r, 2) * v[2]).collect()
}

pub fn basis_xform_inv(a: &[f64], v: &[f64]) -> Vec<f64> {
    (0..3).map(|c| a[c * 3] * v[0] + a[c * 3 + 1] * v[1] + a[c * 3 + 2] * v[2]).collect()
}

pub fn basis_multiply(a: &[f64], b: &[f64]) -> Vec<f64> {
    let mut out = Vec::with_capacity(9);
    for c in 0..3 {
        out.extend(basis_xform(a, &b[c * 3..c * 3 + 3]));
    }
    out
}

pub fn basis_from_axis_angle(axis: &[f64], radians: f64) -> Vec<f64> {
    let (x, y, z) = (axis[0], axis[1], axis[2]);
    let (c, s) = (libm::cos(radians), libm::sin(radians));
    let t = 1.0 - c;
    from_rows([
        [x * x + c * (1.0 - x * x), x * y * t - z * s, x * z * t + y * s],
        [x * y * t + z * s, y * y + c * (1.0 - y * y), y * z * t - x * s],
        [x * z * t - y * s, y * z * t + x * s, z * z + c * (1.0 - z * z)],
    ])
}

pub fn basis_rotated(a: &[f64], axis: &[f64], radians: f64) -> Vec<f64> {
    basis_multiply(&basis_from_axis_angle(axis, radians), a)
}

pub fn basis_euler(a: &[f64]) -> Vec<f64> {
    let r = rows(a);
    let eps = 0.00001;
    let m12 = r[1][2];
    if m12 < 1.0 - eps {
        if m12 > -(1.0 - eps) {
            if r[1][0] == 0.0 && r[0][1] == 0.0 && r[0][2] == 0.0 && r[2][0] == 0.0 && r[0][0] == 1.0 {
                vec![libm::atan2(-m12, r[1][1]), 0.0, 0.0]
            } else {
                vec![libm::asin(-m12), libm::atan2(r[0][2], r[2][2]), libm::atan2(r[1][0], r[1][1])]
            }
        } else {
            vec![core::f64::consts::FRAC_PI_2, libm::atan2(r[0][1], r[0][0]), 0.0]
        }
    } else {
        vec![-core::f64::consts::FRAC_PI_2, -libm::atan2(r[0][1], r[0][0]), 0.0]
    }
}

// 2D transforms: x column, y column, origin.

pub fn transform2d_determinant(a: &[f64]) -> f64 {
    a[0] * a[3] - a[1] * a[2]
}

pub fn transform2d_rotation(a: &[f64]) -> f64 {
    libm::atan2(a[1], a[0])
}

pub fn transform2d_scale(a: &[f64]) -> Vec<f64> {
    let s = if transform2d_determinant(a) < 0.0 { -1.0 } else { 1.0 };
    vec![length(&a[0..2]), s * length(&a[2..4])]
}

pub fn transform2d_basis_xform(a: &[f64], v: &[f64]) -> Vec<f64> {
    vec![a[0] * v[0] + a[2] * v[1], a[1] * v[0] + a[3] * v[1]]
}

pub fn transform2d_xform(a: &[f64], v: &[f64]) -> Vec<f64> {
    zip(&transform2d_basis_xform(a, v), &a[4..6], |x, o| x + o)
}

pub fn transform2d_xform_inv(a: &[f64], v: &[f64]) -> Vec<f64> {
    let d = zip(v, &a[4..6], |x, o| x - o);
    vec![dot(&a[0..2], &d), dot(&a[2..4], &d)]
}

pub fn transform2d_translated(a: &[f64], offset: &[f64]) -> Vec<f64> {
    let mut out = a.to_vec();
    out[4] += offset[0];
    out[5] += offset[1];
    out
}

pub fn transform2d_scaled(a: &[f64], s: &[f64]) -> Vec<f64> {
    vec![a[0] * s[0], a[1] * s[1], a[2] * s[0], a[3] * s[1], a[4] * s[0], a[5] * s[1]]
}

pub fn transform2d_multiply(a: &[f64], b: &[f64]) -> Vec<f64> {
    let mut out = transform2d_basis_xform(a, &b[0..2]);
    out.extend(transform2d_basis_xform(a, &b[2..4]));
    out.extend(transform2d_xform(a, &b[4..6]));
    out
}

pub fn transform2d_from_rotation(radians: f64) -> Vec<f64> {
    let (s, c) = (libm::sin(radians), libm::cos(radians));
    vec![c, s, -s, c, 0.0, 0.0]
}

pub fn transform2d_rotated(a: &[f64], radians: f64) -> Vec<f64> {
    transform2d_multiply(&transform2d_from_rotation(radians), a)
}

pub fn transform2d_affine_inverse(a: &[f64]) -> Vec<f64> {
    let idet = 1.0 / transform2d_determinant(a);
    let basis = [a[3] * idet, -a[1] * idet, -a[2] * idet, a[0] * idet];
    let origin = transform2d_basis_xform(&[basis[0], basis[1], basis[2], basis[3], 0.0, 0.0], &[-a[4], -a[5]]);
    vec![basis[0], basis[1], basis[2], basis[3], origin[0], origin[1]]
}

pub fn transform2d_inverse(a: &[f64]) -> Vec<f64> {
    let basis = [a[0], a[2], a[1], a[3]];
    let origin = transform2d_basis_xform(&[basis[0], basis[1], basis[2], basis[3], 0.0, 0.0], &[-a[4], -a[5]]);
    vec![basis[0], basis[1], basis[2], basis[3], origin[0], origin[1]]
}

// 3D transforms: basis columns, then the origin.

pub fn transform3d_xform(a: &[f64], v: &[f64]) -> Vec<f64> {
    zip(&basis_xform(&a[..9], v), &a[9..12], |x, o| x + o)
}

pub fn transform3d_xform_inv(a: &[f64], v: &[f64]) -> Vec<f64> {
    basis_xform_inv(&a[..9], &zip(v, &a[9..12], |x, o| x - o))
}

pub fn transform3d_translated(a: &[f64], offset: &[f64]) -> Vec<f64> {
    let mut out = a.to_vec();
    for i in 0..3 {
        out[9 + i] += offset[i];
    }
    out
}

pub fn transform3d_scaled(a: &[f64], s: &[f64]) -> Vec<f64> {
    let mut out = basis_scaled(&a[..9], s);
    out.extend(zip(&a[9..12], s, |o, k| o * k));
    out
}

pub fn transform3d_rotated(a: &[f64], axis: &[f64], radians: f64) -> Vec<f64> {
    let r = basis_from_axis_angle(axis, radians);
    let mut out = basis_multiply(&r, &a[..9]);
    out.extend(basis_xform(&r, &a[9..12]));
    out
}

pub fn transform3d_inverse(a: &[f64]) -> Vec<f64> {
    let t = basis_transposed(&a[..9]);
    let origin = basis_xform(&t, &map(&a[9..12], |x| -x));
    let mut out = t;
    out.extend(origin);
    out
}

pub fn transform3d_affine_inverse(a: &[f64]) -> Vec<f64> {
    let inv = basis_inverse(&a[..9]);
    let origin = basis_xform(&inv, &map(&a[9..12], |x| -x));
    let mut out = inv;
    out.extend(origin);
    out
}

// Colors: `[r, g, b, a]`.

fn byte(x: f64) -> u32 {
    libm::round(x.clamp(0.0, 1.0) * 255.0) as u32
}

pub fn color_to_html(c: &[f64], with_alpha: bool) -> String {
    let mut s = format!("{:02x}{:02x}{:02x}", byte(c[0]), byte(c[1]), byte(c[2]));
    if with_alpha {
        s.push_str(&format!("{:02x}", byte(c[3])));
    }
    s
}

pub fn color_inverted(c: &[f64]) -> Vec<f64> {
    vec![1.0 - c[0], 1.0 - c[1], 1.0 - c[2], c[3]]
}

fn channel8(x: f64) -> u32 {
    libm::round(x * 255.0) as u32
}

/// The channels packed into 32 bits, the first listed in the highest byte.
pub fn color_packed(c: &[f64], order: [usize; 4]) -> f64 {
    order.iter().fold(0u64, |acc, &i| acc << 8 | u64::from(channel8(c[i]) & 0xff)) as f64
}

pub fn color_luminance(c: &[f64]) -> f64 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

pub fn color_lightened(c: &[f64], amount: f64) -> Vec<f64> {
    vec![c[0] + (1.0 - c[0]) * amount, c[1] + (1.0 - c[1]) * amount, c[2] + (1.0 - c[2]) * amount, c[3]]
}

pub fn color_darkened(c: &[f64], amount: f64) -> Vec<f64> {
    vec![c[0] * (1.0 - amount), c[1] * (1.0 - amount), c[2] * (1.0 - amount), c[3]]
}

pub fn color_blend(c: &[f64], over: &[f64]) -> Vec<f64> {
    let sa = 1.0 - over[3];
    let a = c[3] * sa + over[3];
    if a == 0.0 {
        return vec![0.0; 4];
    }
    vec![(c[0] * c[3] * sa + over[0] * over[3]) / a, (c[1] * c[3] * sa + over[1] * over[3]) / a, (c[2] * c[3] * sa + over[2] * over[3]) / a, a]
}

pub fn color_srgb_to_linear(c: &[f64]) -> Vec<f64> {
    let f = |x: f64| if x < 0.04045 { x * (1.0 / 12.92) } else { libm::pow((x + 0.055) * (1.0 / 1.055), 2.4) };
    vec![f(c[0]), f(c[1]), f(c[2]), c[3]]
}

pub fn color_linear_to_srgb(c: &[f64]) -> Vec<f64> {
    let f = |x: f64| if x < 0.0031308 { 12.92 * x } else { 1.055 * libm::pow(x, 1.0 / 2.4) - 0.055 };
    vec![f(c[0]), f(c[1]), f(c[2]), c[3]]
}

macro_rules! operations {
    ($($name:ident),+ $(,)?) => {
        /// The operations a runtime can apply to flat component arrays.
        #[derive(Clone, Copy, PartialEq, Eq, Debug)]
        #[repr(u16)]
        pub enum Op { $($name),+ }

        impl Op {
            pub fn from_u16(n: u16) -> Option<Op> {
                $(if n == Op::$name as u16 { return Some(Op::$name); })+
                None
            }
        }
    };
}

operations!(
    Length, LengthSquared, Normalized, IsNormalized, Dot, Abs, Sign, Floor, Ceil, Round, DistanceTo, DistanceSquaredTo,
    DirectionTo, Lerp, Min, Max, MinScalar, MaxScalar, Clamp, ClampScalar, Snapped, SnappedScalar, IsEqualApprox,
    IsZeroApprox, IsFinite, Inverse, Posmod, MaxAxisIndex, MinAxisIndex, LimitLength, MoveToward, Project, Reflect,
    Bounce, Slide, AngleTo, Angle, Rotated, Orthogonal, Cross, Aspect, FromAngle,
    BoxVolume, BoxHasPoint, BoxCenter, BoxAbs, BoxGrow, BoxMerge, BoxIntersects, BoxIntersection, BoxEncloses, BoxExpand,
    BoxHasArea, BoxLongestAxisSize,
    PlaneNormalized, PlaneDistanceTo, PlaneIsPointOver, PlaneCenter, PlaneProject,
    QuatInverse, QuatSlerp, QuatAngle, QuatAxis, QuatEuler,
    BasisDeterminant, BasisTransposed, BasisInverse, BasisScaled, BasisScale, BasisXform, BasisXformInv, BasisRotated, BasisEuler,
    T2dRotation, T2dScale, T2dBasisXform, T2dXform, T2dXformInv, T2dTranslated, T2dScaled, T2dRotated, T2dAffineInverse, T2dInverse,
    T3dXform, T3dXformInv, T3dTranslated, T3dScaled, T3dRotated, T3dInverse, T3dAffineInverse,
    ColorToHtml, ColorInverted, ColorRgba32, ColorArgb32, ColorAbgr32, ColorLuminance, ColorLightened, ColorDarkened,
    ColorBlend, ColorSrgbToLinear, ColorLinearToSrgb,
);

/// What an operation yields.
pub enum Out {
    Float(f64),
    Bool(bool),
    Floats(Vec<f64>),
    Text(String),
}

fn seg(a: &[Vec<f64>], i: usize) -> &[f64] {
    a.get(i).map_or(&[], |v| v.as_slice())
}

fn num(a: &[Vec<f64>], i: usize, default: f64) -> f64 {
    a.get(i).and_then(|v| v.first()).copied().unwrap_or(default)
}

/// Apply an operation to the flattened receiver and arguments. None for a call the operation
/// cannot take (too few components).
pub fn apply(op: Op, a: &[Vec<f64>]) -> Option<Out> {
    use Out::{Bool, Float, Floats, Text};
    let (x, y) = (seg(a, 0), seg(a, 1));
    let sized = |n: usize| x.len() >= n;
    Some(match op {
        Op::Length => Float(length(x)),
        Op::LengthSquared => Float(length_squared(x)),
        Op::Normalized => Floats(normalized(x)),
        Op::IsNormalized => Bool(is_normalized(x)),
        Op::Dot => Float(dot(x, y)),
        Op::Abs => Floats(abs(x)),
        Op::Sign => Floats(sign(x)),
        Op::Floor => Floats(floor(x)),
        Op::Ceil => Floats(ceil(x)),
        Op::Round => Floats(round(x)),
        Op::DistanceTo => Float(distance_to(x, y)),
        Op::DistanceSquaredTo => Float(distance_squared_to(x, y)),
        Op::DirectionTo => Floats(direction_to(x, y)),
        Op::Lerp => Floats(lerp(x, y, num(a, 2, 0.0))),
        Op::Min => Floats(min(x, y)),
        Op::Max => Floats(max(x, y)),
        Op::MinScalar => Floats(min_scalar(x, num(a, 1, 0.0))),
        Op::MaxScalar => Floats(max_scalar(x, num(a, 1, 0.0))),
        Op::Clamp => Floats(clamp(x, y, seg(a, 2))),
        Op::ClampScalar => Floats(clamp_scalar(x, num(a, 1, 0.0), num(a, 2, 0.0))),
        Op::Snapped => Floats(snapped(x, y)),
        Op::SnappedScalar => Floats(snapped_scalar(x, num(a, 1, 0.0))),
        Op::IsEqualApprox => Bool(is_equal_approx(x, y)),
        Op::IsZeroApprox => Bool(is_zero_approx(x)),
        Op::IsFinite => Bool(is_finite(x)),
        Op::Inverse => Floats(inverse(x)),
        Op::Posmod => Floats(posmod(x, num(a, 1, 1.0))),
        Op::MaxAxisIndex => Float(max_axis_index(x) as f64),
        Op::MinAxisIndex => Float(min_axis_index(x) as f64),
        Op::LimitLength => Floats(limit_length(x, num(a, 1, 1.0))),
        Op::MoveToward => Floats(move_toward(x, y, num(a, 2, 0.0))),
        Op::Project => Floats(project(x, y)),
        Op::Reflect => Floats(reflect(x, y)),
        Op::Bounce => Floats(bounce(x, y)),
        Op::Slide => Floats(slide(x, y)),
        Op::AngleTo if sized(2) && y.len() == x.len() => Float(angle_to(x, y)),
        Op::Angle if sized(2) => Float(angle(x)),
        Op::Rotated if sized(2) => Floats(rotated(x, num(a, 1, 0.0))),
        Op::Orthogonal if sized(2) => Floats(orthogonal(x)),
        Op::Cross if x.len() == 2 && y.len() == 2 => Float(cross2(x, y)),
        Op::Cross if x.len() == 3 && y.len() == 3 => Floats(cross3(x, y)),
        Op::Aspect if sized(2) => Float(aspect(x)),
        Op::FromAngle => Floats(from_angle(num(a, 0, 0.0))),
        Op::BoxVolume => Float(box_volume(x)),
        Op::BoxHasPoint if sized(4) && y.len() >= x.len() / 2 => Bool(box_has_point(x, y)),
        Op::BoxCenter => Floats(box_center(x)),
        Op::BoxAbs => Floats(box_abs(x)),
        Op::BoxGrow => Floats(box_grow(x, num(a, 1, 0.0))),
        Op::BoxMerge if y.len() == x.len() => Floats(box_merge(x, y)),
        Op::BoxIntersects if y.len() == x.len() => Bool(box_intersects(x, y)),
        Op::BoxIntersection if y.len() == x.len() => Floats(box_intersection(x, y)),
        Op::BoxEncloses if y.len() == x.len() => Bool(box_encloses(x, y)),
        Op::BoxExpand if y.len() >= x.len() / 2 => Floats(box_expand(x, y)),
        Op::BoxHasArea => Bool(box_has_area(x)),
        Op::BoxLongestAxisSize => Float(box_longest_axis_size(x)),
        Op::PlaneNormalized if sized(4) => Floats(plane_normalized(x)),
        Op::PlaneDistanceTo if sized(4) && y.len() == 3 => Float(plane_distance_to(x, y)),
        Op::PlaneIsPointOver if sized(4) && y.len() == 3 => Bool(plane_is_point_over(x, y)),
        Op::PlaneCenter if sized(4) => Floats(plane_center(x)),
        Op::PlaneProject if sized(4) && y.len() == 3 => Floats(plane_project(x, y)),
        Op::QuatInverse if sized(4) => Floats(quaternion_inverse(x)),
        Op::QuatSlerp if sized(4) && y.len() == 4 => Floats(quaternion_slerp(x, y, num(a, 2, 0.0))),
        Op::QuatAngle if sized(4) => Float(quaternion_angle(x)),
        Op::QuatAxis if sized(4) => Floats(quaternion_axis(x)),
        Op::QuatEuler if sized(4) => Floats(basis_euler(&quaternion_basis(x))),
        Op::BasisDeterminant if sized(9) => Float(basis_determinant(x)),
        Op::BasisTransposed if sized(9) => Floats(basis_transposed(x)),
        Op::BasisInverse if sized(9) => Floats(basis_inverse(x)),
        Op::BasisScaled if sized(9) && y.len() == 3 => Floats(basis_scaled(x, y)),
        Op::BasisScale if sized(9) => Floats(basis_scale(x)),
        Op::BasisXform if sized(9) && y.len() == 3 => Floats(basis_xform(x, y)),
        Op::BasisXformInv if sized(9) && y.len() == 3 => Floats(basis_xform_inv(x, y)),
        Op::BasisRotated if sized(9) && y.len() == 3 => Floats(basis_rotated(x, y, num(a, 2, 0.0))),
        Op::BasisEuler if sized(9) => Floats(basis_euler(x)),
        Op::T2dRotation if sized(6) => Float(transform2d_rotation(x)),
        Op::T2dScale if sized(6) => Floats(transform2d_scale(x)),
        Op::T2dBasisXform if sized(6) && y.len() == 2 => Floats(transform2d_basis_xform(x, y)),
        Op::T2dXform if sized(6) && y.len() == 2 => Floats(transform2d_xform(x, y)),
        Op::T2dXformInv if sized(6) && y.len() == 2 => Floats(transform2d_xform_inv(x, y)),
        Op::T2dTranslated if sized(6) && y.len() == 2 => Floats(transform2d_translated(x, y)),
        Op::T2dScaled if sized(6) && y.len() == 2 => Floats(transform2d_scaled(x, y)),
        Op::T2dRotated if sized(6) => Floats(transform2d_rotated(x, num(a, 1, 0.0))),
        Op::T2dAffineInverse if sized(6) => Floats(transform2d_affine_inverse(x)),
        Op::T2dInverse if sized(6) => Floats(transform2d_inverse(x)),
        Op::T3dXform if sized(12) && y.len() == 3 => Floats(transform3d_xform(x, y)),
        Op::T3dXformInv if sized(12) && y.len() == 3 => Floats(transform3d_xform_inv(x, y)),
        Op::T3dTranslated if sized(12) && y.len() == 3 => Floats(transform3d_translated(x, y)),
        Op::T3dScaled if sized(12) && y.len() == 3 => Floats(transform3d_scaled(x, y)),
        Op::T3dRotated if sized(12) && y.len() == 3 => Floats(transform3d_rotated(x, y, num(a, 2, 0.0))),
        Op::T3dInverse if sized(12) => Floats(transform3d_inverse(x)),
        Op::T3dAffineInverse if sized(12) => Floats(transform3d_affine_inverse(x)),
        Op::ColorToHtml if sized(4) => Text(color_to_html(x, num(a, 1, 1.0) != 0.0)),
        Op::ColorInverted if sized(4) => Floats(color_inverted(x)),
        Op::ColorRgba32 if sized(4) => Float(color_packed(x, [0, 1, 2, 3])),
        Op::ColorArgb32 if sized(4) => Float(color_packed(x, [3, 0, 1, 2])),
        Op::ColorAbgr32 if sized(4) => Float(color_packed(x, [3, 2, 1, 0])),
        Op::ColorLuminance if sized(4) => Float(color_luminance(x)),
        Op::ColorLightened if sized(4) => Floats(color_lightened(x, num(a, 1, 0.0))),
        Op::ColorDarkened if sized(4) => Floats(color_darkened(x, num(a, 1, 0.0))),
        Op::ColorBlend if sized(4) && y.len() == 4 => Floats(color_blend(x, y)),
        Op::ColorSrgbToLinear if sized(4) => Floats(color_srgb_to_linear(x)),
        Op::ColorLinearToSrgb if sized(4) => Floats(color_linear_to_srgb(x)),
        _ => return None,
    })
}

/// The kind of value a method returns.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Ret {
    Float,
    Int,
    Bool,
    Text,
    /// A value type, by name.
    Shape(&'static str),
}

/// One method or static function of a value type.
#[derive(Clone, Copy, Debug)]
pub struct Method {
    pub on: &'static str,
    pub name: &'static str,
    pub op: Op,
    /// The arguments after the receiver (all of them for a static function), optional ones
    /// included: `f` a number or boolean, `s` the type of the receiver, `2`, `3`, `j` a `Vector2`,
    /// `Vector3`, `Vector2i`.
    pub args: &'static str,
    pub ret: Ret,
    pub is_static: bool,
}

pub const FLOAT_VECTORS: [&str; 3] = ["Vector2", "Vector3", "Vector4"];
pub const INT_VECTORS: [&str; 3] = ["Vector2i", "Vector3i", "Vector4i"];

/// Every method the operations implement, by type and name.
pub fn methods() -> Vec<Method> {
    let mut out = Vec::new();
    let mut add = |on: &'static str, name: &'static str, op: Op, args: &'static str, ret: Ret| {
        out.push(Method { on, name, op, args, ret, is_static: false });
    };
    for on in FLOAT_VECTORS {
        let same = Ret::Shape(on);
        for (name, op, args, ret) in [
            ("length", Op::Length, "", Ret::Float), ("length_squared", Op::LengthSquared, "", Ret::Float), ("normalized", Op::Normalized, "", same),
            ("is_normalized", Op::IsNormalized, "", Ret::Bool), ("dot", Op::Dot, "s", Ret::Float), ("abs", Op::Abs, "", same), ("sign", Op::Sign, "", same),
            ("floor", Op::Floor, "", same), ("ceil", Op::Ceil, "", same), ("round", Op::Round, "", same), ("distance_to", Op::DistanceTo, "s", Ret::Float),
            ("distance_squared_to", Op::DistanceSquaredTo, "s", Ret::Float), ("direction_to", Op::DirectionTo, "s", same), ("lerp", Op::Lerp, "sf", same),
            ("min", Op::Min, "s", same), ("max", Op::Max, "s", same), ("minf", Op::MinScalar, "f", same), ("maxf", Op::MaxScalar, "f", same),
            ("clamp", Op::Clamp, "ss", same), ("clampf", Op::ClampScalar, "ff", same), ("snapped", Op::Snapped, "s", same), ("snappedf", Op::SnappedScalar, "f", same),
            ("is_equal_approx", Op::IsEqualApprox, "s", Ret::Bool), ("is_zero_approx", Op::IsZeroApprox, "", Ret::Bool), ("is_finite", Op::IsFinite, "", Ret::Bool),
            ("inverse", Op::Inverse, "", same), ("posmod", Op::Posmod, "f", same), ("max_axis_index", Op::MaxAxisIndex, "", Ret::Int),
            ("min_axis_index", Op::MinAxisIndex, "", Ret::Int), ("limit_length", Op::LimitLength, "f", same), ("move_toward", Op::MoveToward, "sf", same),
            ("project", Op::Project, "s", same), ("reflect", Op::Reflect, "s", same), ("bounce", Op::Bounce, "s", same), ("slide", Op::Slide, "s", same),
        ] {
            add(on, name, op, args, ret);
        }
    }
    for on in ["Vector2", "Vector3"] {
        add(on, "angle_to", Op::AngleTo, "s", Ret::Float);
    }
    add("Vector2", "cross", Op::Cross, "s", Ret::Float);
    add("Vector3", "cross", Op::Cross, "s", Ret::Shape("Vector3"));
    add("Vector2", "angle", Op::Angle, "", Ret::Float);
    add("Vector2", "rotated", Op::Rotated, "f", Ret::Shape("Vector2"));
    add("Vector2", "orthogonal", Op::Orthogonal, "", Ret::Shape("Vector2"));
    add("Vector2", "aspect", Op::Aspect, "", Ret::Float);
    for on in INT_VECTORS {
        let same = Ret::Shape(on);
        for (name, op, args, ret) in [
            ("length", Op::Length, "", Ret::Float), ("length_squared", Op::LengthSquared, "", Ret::Int), ("abs", Op::Abs, "", same), ("sign", Op::Sign, "", same),
            ("min", Op::Min, "s", same), ("max", Op::Max, "s", same), ("mini", Op::MinScalar, "f", same), ("maxi", Op::MaxScalar, "f", same),
            ("clamp", Op::Clamp, "ss", same), ("clampi", Op::ClampScalar, "ff", same), ("snapped", Op::Snapped, "s", same), ("snappedi", Op::SnappedScalar, "f", same),
            ("distance_to", Op::DistanceTo, "s", Ret::Float), ("distance_squared_to", Op::DistanceSquaredTo, "s", Ret::Int),
        ] {
            add(on, name, op, args, ret);
        }
    }
    add("Vector2i", "aspect", Op::Aspect, "", Ret::Float);
    for (on, point, area, int) in [("Rect2", "2", "get_area", false), ("Rect2i", "j", "get_area", true), ("AABB", "3", "get_volume", false)] {
        let (size, same) = (if int { Ret::Int } else { Ret::Float }, Ret::Shape(on));
        let (point, same_arg): (&'static str, &'static str) = (point, "s");
        add(on, area, Op::BoxVolume, "", size);
        add(on, "has_point", Op::BoxHasPoint, point, Ret::Bool);
        add(on, "abs", Op::BoxAbs, "", same);
        add(on, "grow", Op::BoxGrow, "f", same);
        add(on, "merge", Op::BoxMerge, same_arg, same);
        add(on, "intersects", Op::BoxIntersects, same_arg, Ret::Bool);
        add(on, "intersection", Op::BoxIntersection, same_arg, same);
        add(on, "encloses", Op::BoxEncloses, same_arg, Ret::Bool);
        add(on, "expand", Op::BoxExpand, point, same);
        add(on, if on == "AABB" { "has_volume" } else { "has_area" }, Op::BoxHasArea, "", Ret::Bool);
        if !int {
            add(on, "get_center", Op::BoxCenter, "", Ret::Shape(if on == "AABB" { "Vector3" } else { "Vector2" }));
        }
        if on == "AABB" {
            add(on, "get_longest_axis_size", Op::BoxLongestAxisSize, "", Ret::Float);
        }
    }
    for on in ["Rect2", "AABB", "Plane", "Quaternion", "Basis", "Transform2D", "Transform3D", "Color"] {
        add(on, "is_equal_approx", Op::IsEqualApprox, "s", Ret::Bool);
    }
    add("Plane", "normalized", Op::PlaneNormalized, "", Ret::Shape("Plane"));
    add("Plane", "distance_to", Op::PlaneDistanceTo, "3", Ret::Float);
    add("Plane", "is_point_over", Op::PlaneIsPointOver, "3", Ret::Bool);
    add("Plane", "get_center", Op::PlaneCenter, "", Ret::Shape("Vector3"));
    add("Plane", "project", Op::PlaneProject, "3", Ret::Shape("Vector3"));
    let quaternion = Ret::Shape("Quaternion");
    for (name, op, args, ret) in [
        ("length", Op::Length, "", Ret::Float), ("length_squared", Op::LengthSquared, "", Ret::Float), ("normalized", Op::Normalized, "", quaternion),
        ("is_normalized", Op::IsNormalized, "", Ret::Bool), ("dot", Op::Dot, "s", Ret::Float), ("inverse", Op::QuatInverse, "", quaternion),
        ("slerp", Op::QuatSlerp, "sf", quaternion), ("get_angle", Op::QuatAngle, "", Ret::Float), ("get_axis", Op::QuatAxis, "", Ret::Shape("Vector3")),
        ("get_euler", Op::QuatEuler, "", Ret::Shape("Vector3")),
    ] {
        add("Quaternion", name, op, args, ret);
    }
    let basis = Ret::Shape("Basis");
    for (name, op, args, ret) in [
        ("determinant", Op::BasisDeterminant, "", Ret::Float), ("transposed", Op::BasisTransposed, "", basis), ("inverse", Op::BasisInverse, "", basis),
        ("scaled", Op::BasisScaled, "3", basis), ("get_scale", Op::BasisScale, "", Ret::Shape("Vector3")), ("rotated", Op::BasisRotated, "3f", basis),
        ("get_euler", Op::BasisEuler, "", Ret::Shape("Vector3")),
    ] {
        add("Basis", name, op, args, ret);
    }
    let (t2, v2) = (Ret::Shape("Transform2D"), Ret::Shape("Vector2"));
    for (name, op, args, ret) in [
        ("get_rotation", Op::T2dRotation, "", Ret::Float), ("get_scale", Op::T2dScale, "", v2), ("basis_xform", Op::T2dBasisXform, "2", v2),
        ("xform", Op::T2dXform, "2", v2), ("xform_inv", Op::T2dXformInv, "2", v2), ("translated", Op::T2dTranslated, "2", t2),
        ("scaled", Op::T2dScaled, "2", t2), ("rotated", Op::T2dRotated, "f", t2), ("affine_inverse", Op::T2dAffineInverse, "", t2),
        ("inverse", Op::T2dInverse, "", t2),
    ] {
        add("Transform2D", name, op, args, ret);
    }
    let (t3, v3) = (Ret::Shape("Transform3D"), Ret::Shape("Vector3"));
    for (name, op, args, ret) in [
        ("xform", Op::T3dXform, "3", v3), ("xform_inv", Op::T3dXformInv, "3", v3), ("translated", Op::T3dTranslated, "3", t3),
        ("scaled", Op::T3dScaled, "3", t3), ("rotated", Op::T3dRotated, "3f", t3), ("inverse", Op::T3dInverse, "", t3),
        ("affine_inverse", Op::T3dAffineInverse, "", t3),
    ] {
        add("Transform3D", name, op, args, ret);
    }
    let color = Ret::Shape("Color");
    for (name, op, args, ret) in [
        ("to_html", Op::ColorToHtml, "f", Ret::Text), ("inverted", Op::ColorInverted, "", color), ("lerp", Op::Lerp, "sf", color),
        ("to_rgba32", Op::ColorRgba32, "", Ret::Int), ("to_argb32", Op::ColorArgb32, "", Ret::Int), ("to_abgr32", Op::ColorAbgr32, "", Ret::Int),
        ("get_luminance", Op::ColorLuminance, "", Ret::Float), ("lightened", Op::ColorLightened, "f", color), ("darkened", Op::ColorDarkened, "f", color),
        ("blend", Op::ColorBlend, "s", color), ("srgb_to_linear", Op::ColorSrgbToLinear, "", color), ("linear_to_srgb", Op::ColorLinearToSrgb, "", color),
    ] {
        add("Color", name, op, args, ret);
    }
    out.push(Method { on: "Vector2", name: "from_angle", op: Op::FromAngle, args: "f", ret: Ret::Shape("Vector2"), is_static: true });
    out
}
