//! The vector types (float and integer, 2 to 4 components) and the compound math types.

use lumen_bind::{Either, NativeError, NativeResult};
use lumen_common::geometry;

/// The shape of a vector type, for hosts that rebuild the type from its description.
pub trait VectorShape {
    const NAME: &'static str;
    const FIELDS: &'static [&'static str];
    const INTEGER: bool;
}

/// Godot's `String::num_real`: integral values keep a `.0`.
fn real(x: f64) -> String {
    crate::ops::fmt_float(x)
}

/// Godot's `rtos` / `String::num`: no `.0` on integral values.
fn num(x: f64) -> String {
    let s = real(x);
    s.strip_suffix(".0").map(str::to_string).unwrap_or(s)
}

fn div_zero(op: &str) -> NativeError {
    let what = if op == "%" { "Modulo" } else { "Division" };
    NativeError::value_error(format!("{what} by zero error in operator '{op}'."))
}

fn hash_parts(parts: &[u64]) -> i64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for p in parts {
        h ^= *p;
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    (h & 0x7fff_ffff) as i64
}

macro_rules! float_vector {
    ($m:ident, $name:ident, $lit:tt, $int:ident, $intmod:ident, [$($c:ident $set:ident $i:tt),+], $n:tt, [$($dname:ident [$($dv:expr),+]),*]) => {
        #[lumen_bind::module(name = $lit)]
        pub mod $m {
            use super::*;
            use super::$intmod::$int;

            #[class(name = $lit)]
            #[derive(Clone, Copy, PartialEq, Debug, Default)]
            pub struct $name {
                $(pub $c: f64,)+
            }

            impl $name {
                pub const fn new($($c: f64),+) -> Self {
                    $name { $($c),+ }
                }
                fn arr(&self) -> [f64; $n] {
                    [$(self.$c),+]
                }
                const fn from_arr(a: [f64; $n]) -> Self {
                    $name { $($c: a[$i]),+ }
                }
                fn of(v: Vec<f64>) -> Self {
                    let mut a = [0.0; $n];
                    for (slot, x) in a.iter_mut().zip(v) {
                        *slot = x;
                    }
                    Self::from_arr(a)
                }
                fn map(&self, f: impl Fn(f64) -> f64) -> Self {
                    $name { $($c: f(self.$c)),+ }
                }
                fn zip(&self, o: &Self, f: impl Fn(f64, f64) -> f64) -> Self {
                    $name { $($c: f(self.$c, o.$c)),+ }
                }
                fn operand(&self, o: Either<&$name, f64>, f: impl Fn(f64, f64) -> f64) -> Self {
                    match o {
                        Either::Left(v) => self.zip(v, f),
                        Either::Right(s) => self.map(|c| f(c, s)),
                    }
                }
                fn cmp_lex(&self, o: &Self) -> std::cmp::Ordering {
                    let (a, b) = (self.arr(), o.arr());
                    for k in 0..$n {
                        if a[k] != b[k] {
                            return a[k].partial_cmp(&b[k]).unwrap_or(std::cmp::Ordering::Equal);
                        }
                    }
                    std::cmp::Ordering::Equal
                }
            }

            #[methods]
            impl $name {
                #[constant(name = "ZERO")]
                const ZERO: $name = $name { $($c: 0.0),+ };
                $(#[constant] const $dname: $name = $name::from_arr([$($dv),+]);)*
                #[constant(name = "ONE")]
                const ONE: $name = $name { $($c: 1.0),+ };
                #[constant(name = "INF")]
                const INF: $name = $name { $($c: f64::INFINITY),+ };

                #[constructor]
                fn construct(#[varargs] args: Vec<Either<&$name, Either<&$int, f64>>>) -> NativeResult<$name> {
                    match args.as_slice() {
                        [] => Ok($name::default()),
                        [Either::Left(v)] => Ok(**v),
                        [Either::Right(Either::Left(v))] => Ok($name { $($c: v.$c as f64),+ }),
                        a if a.len() == $n => {
                            let mut out = [0.0; $n];
                            for (k, x) in a.iter().enumerate() {
                                match x {
                                    Either::Right(Either::Right(f)) => out[k] = *f,
                                    _ => return Err(NativeError::type_error("invalid constructor arguments")),
                                }
                            }
                            Ok($name::from_arr(out))
                        }
                        _ => Err(NativeError::type_error("invalid constructor arguments")),
                    }
                }
                $(
                    #[getter]
                    fn $c(&self) -> f64 {
                        self.$c
                    }
                    #[setter]
                    fn $set(&mut self, v: f64) {
                        self.$c = v;
                    }
                )+
                #[proto(str)]
                fn to_str(&self) -> String {
                    let parts: Vec<String> = self.arr().iter().map(|x| real(*x)).collect();
                    format!("({})", parts.join(", "))
                }
                #[proto(eq)]
                fn eq_(&self, o: Either<&$name, f64>) -> bool {
                    matches!(o, Either::Left(v) if v == self)
                }
                #[proto(lt)]
                fn lt_(&self, o: &$name) -> bool {
                    self.cmp_lex(o).is_lt()
                }
                #[proto(le)]
                fn le_(&self, o: &$name) -> bool {
                    self.cmp_lex(o).is_le()
                }
                #[proto(gt)]
                fn gt_(&self, o: &$name) -> bool {
                    self.cmp_lex(o).is_gt()
                }
                #[proto(ge)]
                fn ge_(&self, o: &$name) -> bool {
                    self.cmp_lex(o).is_ge()
                }
                #[proto(hash)]
                fn hash_(&self) -> i64 {
                    hash_parts(&[$(self.$c.to_bits()),+])
                }
                #[proto(bool)]
                fn bool_(&self) -> bool {
                    $(self.$c != 0.0)||+
                }
                #[proto(copy)]
                fn copy_(&self) -> $name {
                    *self
                }
                #[proto(add)]
                fn add_(&self, o: &$name) -> $name {
                    self.zip(o, |a, b| a + b)
                }
                #[proto(sub)]
                fn sub_(&self, o: &$name) -> $name {
                    self.zip(o, |a, b| a - b)
                }
                #[proto(mul)]
                fn mul_(&self, o: Either<&$name, f64>) -> $name {
                    self.operand(o, |a, b| a * b)
                }
                #[proto(rmul)]
                fn rmul_(&self, o: f64) -> $name {
                    self.map(|a| a * o)
                }
                #[proto(truediv)]
                fn div_(&self, o: Either<&$name, f64>) -> $name {
                    self.operand(o, |a, b| a / b)
                }
                #[proto(rtruediv)]
                fn rdiv_(&self, o: f64) -> $name {
                    self.map(|a| o / a)
                }
                #[proto(neg)]
                fn neg_(&self) -> $name {
                    self.map(|a| -a)
                }
                #[proto(pos)]
                fn pos_(&self) -> $name {
                    *self
                }
                #[proto(getitem)]
                fn index_(&self, i: i64) -> NativeResult<f64> {
                    self.arr().get(i as usize).copied().filter(|_| i >= 0).ok_or_else(|| NativeError::index_error(format!("Index {i} out of bounds.")))
                }
                #[proto(setitem)]
                fn set_index_(&mut self, i: i64, v: f64) -> NativeResult<()> {
                    let mut a = self.arr();
                    let slot = a.get_mut(i as usize).filter(|_| i >= 0).ok_or_else(|| NativeError::index_error(format!("Index {i} out of bounds.")))?;
                    *slot = v;
                    *self = $name::from_arr(a);
                    Ok(())
                }
                fn length(&self) -> f64 {
                    geometry::length(&self.arr())
                }
                fn length_squared(&self) -> f64 {
                    geometry::length_squared(&self.arr())
                }
                fn normalized(&self) -> $name {
                    Self::of(geometry::normalized(&self.arr()))
                }
                fn is_normalized(&self) -> bool {
                    geometry::is_normalized(&self.arr())
                }
                fn dot(&self, with: &$name) -> f64 {
                    geometry::dot(&self.arr(), &with.arr())
                }
                fn abs(&self) -> $name {
                    Self::of(geometry::abs(&self.arr()))
                }
                fn sign(&self) -> $name {
                    Self::of(geometry::sign(&self.arr()))
                }
                fn floor(&self) -> $name {
                    Self::of(geometry::floor(&self.arr()))
                }
                fn ceil(&self) -> $name {
                    Self::of(geometry::ceil(&self.arr()))
                }
                fn round(&self) -> $name {
                    Self::of(geometry::round(&self.arr()))
                }
                fn distance_to(&self, to: &$name) -> f64 {
                    geometry::distance_to(&self.arr(), &to.arr())
                }
                fn distance_squared_to(&self, to: &$name) -> f64 {
                    geometry::distance_squared_to(&self.arr(), &to.arr())
                }
                fn direction_to(&self, to: &$name) -> $name {
                    Self::of(geometry::direction_to(&self.arr(), &to.arr()))
                }
                fn lerp(&self, to: &$name, weight: f64) -> $name {
                    Self::of(geometry::lerp(&self.arr(), &to.arr(), weight))
                }
                fn min(&self, with: &$name) -> $name {
                    Self::of(geometry::min(&self.arr(), &with.arr()))
                }
                fn max(&self, with: &$name) -> $name {
                    Self::of(geometry::max(&self.arr(), &with.arr()))
                }
                fn minf(&self, with: f64) -> $name {
                    Self::of(geometry::min_scalar(&self.arr(), with))
                }
                fn maxf(&self, with: f64) -> $name {
                    Self::of(geometry::max_scalar(&self.arr(), with))
                }
                fn clamp(&self, min: &$name, max: &$name) -> $name {
                    Self::of(geometry::clamp(&self.arr(), &min.arr(), &max.arr()))
                }
                fn clampf(&self, min: f64, max: f64) -> $name {
                    Self::of(geometry::clamp_scalar(&self.arr(), min, max))
                }
                fn snapped(&self, step: &$name) -> $name {
                    Self::of(geometry::snapped(&self.arr(), &step.arr()))
                }
                fn snappedf(&self, step: f64) -> $name {
                    Self::of(geometry::snapped_scalar(&self.arr(), step))
                }
                fn is_equal_approx(&self, to: &$name) -> bool {
                    geometry::is_equal_approx(&self.arr(), &to.arr())
                }
                fn is_zero_approx(&self) -> bool {
                    geometry::is_zero_approx(&self.arr())
                }
                fn is_finite(&self) -> bool {
                    geometry::is_finite(&self.arr())
                }
                fn inverse(&self) -> $name {
                    Self::of(geometry::inverse(&self.arr()))
                }
                fn posmod(&self, m: f64) -> $name {
                    Self::of(geometry::posmod(&self.arr(), m))
                }
                fn max_axis_index(&self) -> i64 {
                    geometry::max_axis_index(&self.arr()) as i64
                }
                fn min_axis_index(&self) -> i64 {
                    geometry::min_axis_index(&self.arr()) as i64
                }
                fn limit_length(&self, #[default(1.0)] length: f64) -> $name {
                    Self::of(geometry::limit_length(&self.arr(), length))
                }
                fn move_toward(&self, to: &$name, delta: f64) -> $name {
                    Self::of(geometry::move_toward(&self.arr(), &to.arr(), delta))
                }
                fn project(&self, b: &$name) -> $name {
                    Self::of(geometry::project(&self.arr(), &b.arr()))
                }
                fn reflect(&self, n: &$name) -> $name {
                    Self::of(geometry::reflect(&self.arr(), &n.arr()))
                }
                fn bounce(&self, n: &$name) -> $name {
                    Self::of(geometry::bounce(&self.arr(), &n.arr()))
                }
                fn slide(&self, n: &$name) -> $name {
                    Self::of(geometry::slide(&self.arr(), &n.arr()))
                }
            }
        }

        impl VectorShape for $m::$name {
        const NAME: &'static str = $lit;
        const FIELDS: &'static [&'static str] = &[$(stringify!($c)),+];
        const INTEGER: bool = false;
        }
    };
}

macro_rules! int_vector {
    ($m:ident, $name:ident, $lit:tt, $float:ident, $floatmod:ident, [$($c:ident $set:ident $i:tt),+], $n:tt, [$($dname:ident [$($dv:expr),+]),*]) => {
        #[lumen_bind::module(name = $lit)]
        pub mod $m {
            use super::*;
            use super::$floatmod::$float;

            #[class(name = $lit)]
            #[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
            pub struct $name {
                $(pub $c: i64,)+
            }

            impl $name {
                #[allow(dead_code)]
                pub const fn new($($c: i64),+) -> Self {
                    $name { $($c),+ }
                }
                fn arr(&self) -> [i64; $n] {
                    [$(self.$c),+]
                }
                const fn from_arr(a: [i64; $n]) -> Self {
                    $name { $($c: a[$i]),+ }
                }
                fn floats(&self) -> [f64; $n] {
                    [$(self.$c as f64),+]
                }
                fn of(v: Vec<f64>) -> Self {
                    let mut a = [0; $n];
                    for (slot, x) in a.iter_mut().zip(v) {
                        *slot = x as i64;
                    }
                    Self::from_arr(a)
                }
                fn map(&self, f: impl Fn(i64) -> i64) -> Self {
                    $name { $($c: f(self.$c)),+ }
                }
                fn zip(&self, o: &Self, f: impl Fn(i64, i64) -> i64) -> Self {
                    $name { $($c: f(self.$c, o.$c)),+ }
                }
                fn operand(&self, o: Either<&$name, i64>, f: impl Fn(i64, i64) -> i64) -> Self {
                    match o {
                        Either::Left(v) => self.zip(v, f),
                        Either::Right(s) => self.map(|c| f(c, s)),
                    }
                }
                fn has_zero(o: &Either<&$name, i64>) -> bool {
                    match o {
                        Either::Left(v) => $(v.$c == 0)||+,
                        Either::Right(s) => *s == 0,
                    }
                }
            }

            #[methods]
            impl $name {
                #[constant(name = "ZERO")]
                const ZERO: $name = $name { $($c: 0),+ };
                $(#[constant] const $dname: $name = $name::from_arr([$($dv),+]);)*
                #[constant(name = "ONE")]
                const ONE: $name = $name { $($c: 1),+ };
                #[constant(name = "MIN")]
                const MIN: $name = $name { $($c: i32::MIN as i64),+ };
                #[constant(name = "MAX")]
                const MAX: $name = $name { $($c: i32::MAX as i64),+ };

                #[constructor]
                fn construct(#[varargs] args: Vec<Either<&$name, Either<&$float, i64>>>) -> NativeResult<$name> {
                    match args.as_slice() {
                        [] => Ok($name::default()),
                        [Either::Left(v)] => Ok(**v),
                        [Either::Right(Either::Left(v))] => Ok($name { $($c: v.$c as i64),+ }),
                        a if a.len() == $n => {
                            let mut out = [0; $n];
                            for (k, x) in a.iter().enumerate() {
                                match x {
                                    Either::Right(Either::Right(f)) => out[k] = *f,
                                    _ => return Err(NativeError::type_error("invalid constructor arguments")),
                                }
                            }
                            Ok($name::from_arr(out))
                        }
                        _ => Err(NativeError::type_error("invalid constructor arguments")),
                    }
                }
                $(
                    #[getter]
                    fn $c(&self) -> i64 {
                        self.$c
                    }
                    #[setter]
                    fn $set(&mut self, v: i64) {
                        self.$c = v as i32 as i64;
                    }
                )+
                #[proto(str)]
                fn to_str(&self) -> String {
                    let parts: Vec<String> = self.arr().iter().map(|x| x.to_string()).collect();
                    format!("({})", parts.join(", "))
                }
                #[proto(eq)]
                fn eq_(&self, o: Either<&$name, f64>) -> bool {
                    matches!(o, Either::Left(v) if v == self)
                }
                #[proto(lt)]
                fn lt_(&self, o: &$name) -> bool {
                    self.arr() < o.arr()
                }
                #[proto(le)]
                fn le_(&self, o: &$name) -> bool {
                    self.arr() <= o.arr()
                }
                #[proto(gt)]
                fn gt_(&self, o: &$name) -> bool {
                    self.arr() > o.arr()
                }
                #[proto(ge)]
                fn ge_(&self, o: &$name) -> bool {
                    self.arr() >= o.arr()
                }
                #[proto(hash)]
                fn hash_(&self) -> i64 {
                    hash_parts(&[$(self.$c as u64),+])
                }
                #[proto(bool)]
                fn bool_(&self) -> bool {
                    $(self.$c != 0)||+
                }
                #[proto(copy)]
                fn copy_(&self) -> $name {
                    *self
                }
                #[proto(add)]
                fn add_(&self, o: &$name) -> $name {
                    self.zip(o, |a, b| (a as i32).wrapping_add(b as i32) as i64)
                }
                #[proto(sub)]
                fn sub_(&self, o: &$name) -> $name {
                    self.zip(o, |a, b| (a as i32).wrapping_sub(b as i32) as i64)
                }
                #[proto(mul)]
                fn mul_(&self, o: Either<&$name, i64>) -> $name {
                    self.operand(o, |a, b| (a as i32).wrapping_mul(b as i32) as i64)
                }
                #[proto(rmul)]
                fn rmul_(&self, o: i64) -> $name {
                    self.map(|a| (a as i32).wrapping_mul(o as i32) as i64)
                }
                #[proto(truediv)]
                fn div_(&self, o: Either<&$name, i64>) -> NativeResult<$name> {
                    if Self::has_zero(&o) {
                        return Err(div_zero("/"));
                    }
                    Ok(self.operand(o, |a, b| (a as i32).wrapping_div(b as i32) as i64))
                }
                #[proto(mod)]
                fn mod_(&self, o: Either<&$name, i64>) -> NativeResult<$name> {
                    if Self::has_zero(&o) {
                        return Err(div_zero("%"));
                    }
                    Ok(self.operand(o, |a, b| (a as i32).wrapping_rem(b as i32) as i64))
                }
                #[proto(neg)]
                fn neg_(&self) -> $name {
                    self.map(|a| -a)
                }
                #[proto(pos)]
                fn pos_(&self) -> $name {
                    *self
                }
                #[proto(getitem)]
                fn index_(&self, i: i64) -> NativeResult<i64> {
                    self.arr().get(i as usize).copied().filter(|_| i >= 0).ok_or_else(|| NativeError::index_error(format!("Index {i} out of bounds.")))
                }
                #[proto(setitem)]
                fn set_index_(&mut self, i: i64, v: i64) -> NativeResult<()> {
                    let mut a = self.arr();
                    let slot = a.get_mut(i as usize).filter(|_| i >= 0).ok_or_else(|| NativeError::index_error(format!("Index {i} out of bounds.")))?;
                    *slot = v;
                    *self = $name::from_arr(a);
                    Ok(())
                }
                fn length(&self) -> f64 {
                    geometry::length(&self.floats())
                }
                fn length_squared(&self) -> i64 {
                    geometry::length_squared(&self.floats()) as i64
                }
                fn abs(&self) -> $name {
                    Self::of(geometry::abs(&self.floats()))
                }
                fn sign(&self) -> $name {
                    Self::of(geometry::sign(&self.floats()))
                }
                fn min(&self, with: &$name) -> $name {
                    Self::of(geometry::min(&self.floats(), &with.floats()))
                }
                fn max(&self, with: &$name) -> $name {
                    Self::of(geometry::max(&self.floats(), &with.floats()))
                }
                fn mini(&self, with: i64) -> $name {
                    Self::of(geometry::min_scalar(&self.floats(), with as f64))
                }
                fn maxi(&self, with: i64) -> $name {
                    Self::of(geometry::max_scalar(&self.floats(), with as f64))
                }
                fn clamp(&self, min: &$name, max: &$name) -> $name {
                    Self::of(geometry::clamp(&self.floats(), &min.floats(), &max.floats()))
                }
                fn clampi(&self, min: i64, max: i64) -> $name {
                    Self::of(geometry::clamp_scalar(&self.floats(), min as f64, max as f64))
                }
                fn snapped(&self, step: &$name) -> $name {
                    Self::of(geometry::snapped(&self.floats(), &step.floats()))
                }
                fn snappedi(&self, step: i64) -> $name {
                    Self::of(geometry::snapped_scalar(&self.floats(), step as f64))
                }
                fn distance_to(&self, to: &$name) -> f64 {
                    geometry::distance_to(&self.floats(), &to.floats())
                }
                fn distance_squared_to(&self, to: &$name) -> i64 {
                    geometry::distance_squared_to(&self.floats(), &to.floats()) as i64
                }
            }
        }

        impl VectorShape for $m::$name {
        const NAME: &'static str = $lit;
        const FIELDS: &'static [&'static str] = &[$(stringify!($c)),+];
        const INTEGER: bool = true;
        }
    };
}

float_vector!(vector2, Vector2, "Vector2", Vector2i, vector2i, [x set_x 0, y set_y 1], 2, [LEFT [-1 as _, 0 as _], RIGHT [1 as _, 0 as _], UP [0 as _, -1 as _], DOWN [0 as _, 1 as _]]);
float_vector!(vector3, Vector3, "Vector3", Vector3i, vector3i, [x set_x 0, y set_y 1, z set_z 2], 3, [LEFT [-1 as _, 0 as _, 0 as _], RIGHT [1 as _, 0 as _, 0 as _], UP [0 as _, 1 as _, 0 as _], DOWN [0 as _, -1 as _, 0 as _], FORWARD [0 as _, 0 as _, -1 as _], BACK [0 as _, 0 as _, 1 as _]]);
float_vector!(vector4, Vector4, "Vector4", Vector4i, vector4i, [x set_x 0, y set_y 1, z set_z 2, w set_w 3], 4, []);
int_vector!(vector2i, Vector2i, "Vector2i", Vector2, vector2, [x set_x 0, y set_y 1], 2, [LEFT [-1 as _, 0 as _], RIGHT [1 as _, 0 as _], UP [0 as _, -1 as _], DOWN [0 as _, 1 as _]]);
int_vector!(vector3i, Vector3i, "Vector3i", Vector3, vector3, [x set_x 0, y set_y 1, z set_z 2], 3, [LEFT [-1 as _, 0 as _, 0 as _], RIGHT [1 as _, 0 as _, 0 as _], UP [0 as _, 1 as _, 0 as _], DOWN [0 as _, -1 as _, 0 as _], FORWARD [0 as _, 0 as _, -1 as _], BACK [0 as _, 0 as _, 1 as _]]);
int_vector!(vector4i, Vector4i, "Vector4i", Vector4, vector4, [x set_x 0, y set_y 1, z set_z 2, w set_w 3], 4, []);

/// Rectangles, colors, planes, quaternions, boxes, bases and transforms.
#[lumen_bind::module(name = "shapes")]
pub mod shapes {
    use crate::host::shape_table::{self, Part};
    use super::vector2::Vector2;
    use super::vector2i::Vector2i;
    use super::vector3::Vector3;
    use super::vector4::Vector4;
    use super::*;

    fn v2(x: f64, y: f64) -> Vector2 {
        Vector2::new(x, y)
    }
    fn v3(x: f64, y: f64, z: f64) -> Vector3 {
        Vector3::new(x, y, z)
    }
    fn s2(v: &Vector2) -> String {
        format!("({}, {})", real(v.x), real(v.y))
    }
    fn s3(v: &Vector3) -> String {
        format!("({}, {}, {})", real(v.x), real(v.y), real(v.z))
    }
    fn s4(v: &Vector4) -> String {
        format!("({}, {}, {}, {})", real(v.x), real(v.y), real(v.z), real(v.w))
    }
    const fn dflt(f: &shape_table::Field, i: usize) -> f64 {
        if i < f.default.len() { f.default[i] } else { 0.0 }
    }
    const fn dv2(f: &shape_table::Field) -> Vector2 {
        Vector2::new(dflt(f, 0), dflt(f, 1))
    }
    const fn dv3(f: &shape_table::Field) -> Vector3 {
        Vector3::new(dflt(f, 0), dflt(f, 1), dflt(f, 2))
    }
    const fn dv4(f: &shape_table::Field) -> Vector4 {
        Vector4::new(dflt(f, 0), dflt(f, 1), dflt(f, 2), dflt(f, 3))
    }
    const fn basis_default() -> Basis {
        let f = shape_table::basis::SHAPE.fields;
        Basis { x: dv3(&f[0]), y: dv3(&f[1]), z: dv3(&f[2]) }
    }
    const fn transform2d_default() -> Transform2D {
        let f = shape_table::transform2d::SHAPE.fields;
        Transform2D { x: dv2(&f[0]), y: dv2(&f[1]), origin: dv2(&f[2]) }
    }
    const fn transform3d_default() -> Transform3D {
        let f = shape_table::transform3d::SHAPE.fields;
        Transform3D { basis: basis_default(), origin: dv3(&f[1]) }
    }
    const fn projection_default() -> Projection {
        let f = shape_table::projection::SHAPE.fields;
        Projection { x: dv4(&f[0]), y: dv4(&f[1]), z: dv4(&f[2]), w: dv4(&f[3]) }
    }

    const fn color_default() -> Color {
        let f = shape_table::color::SHAPE.fields;
        Color { r: dflt(&f[0], 0), g: dflt(&f[1], 0), b: dflt(&f[2], 0), a: dflt(&f[3], 0) }
    }
    const fn color_of(c: [f64; 4]) -> Color {
        Color { r: c[0], g: c[1], b: c[2], a: c[3] }
    }
    const fn quaternion_default() -> Quaternion {
        let f = shape_table::quaternion::SHAPE.fields;
        Quaternion { x: dflt(&f[0], 0), y: dflt(&f[1], 0), z: dflt(&f[2], 0), w: dflt(&f[3], 0) }
    }

    fn a2(v: &Vector2) -> [f64; 2] {
        [v.x, v.y]
    }
    fn a3(v: &Vector3) -> [f64; 3] {
        [v.x, v.y, v.z]
    }
    fn rect_arr(r: &Rect2) -> [f64; 4] {
        [r.position.x, r.position.y, r.size.x, r.size.y]
    }
    fn rect_of(a: &[f64]) -> Rect2 {
        Rect2 { position: v2(a[0], a[1]), size: v2(a[2], a[3]) }
    }
    fn recti_arr(r: &Rect2i) -> [f64; 4] {
        [r.position.x as f64, r.position.y as f64, r.size.x as f64, r.size.y as f64]
    }
    fn recti_of(a: &[f64]) -> Rect2i {
        Rect2i { position: Vector2i::new(a[0] as i64, a[1] as i64), size: Vector2i::new(a[2] as i64, a[3] as i64) }
    }
    fn aabb_arr(r: &Aabb) -> [f64; 6] {
        [r.position.x, r.position.y, r.position.z, r.size.x, r.size.y, r.size.z]
    }
    fn aabb_of(a: &[f64]) -> Aabb {
        Aabb { position: v3(a[0], a[1], a[2]), size: v3(a[3], a[4], a[5]) }
    }
    fn plane_arr(p: &Plane) -> [f64; 4] {
        [p.normal.x, p.normal.y, p.normal.z, p.d]
    }
    fn plane_of(a: &[f64]) -> Plane {
        Plane { normal: v3(a[0], a[1], a[2]), d: a[3] }
    }
    fn quaternion_arr(q: &Quaternion) -> [f64; 4] {
        [q.x, q.y, q.z, q.w]
    }
    fn quaternion_of(a: &[f64]) -> Quaternion {
        Quaternion { x: a[0], y: a[1], z: a[2], w: a[3] }
    }
    fn basis_arr(b: &Basis) -> [f64; 9] {
        [b.x.x, b.x.y, b.x.z, b.y.x, b.y.y, b.y.z, b.z.x, b.z.y, b.z.z]
    }
    fn basis_of(a: &[f64]) -> Basis {
        Basis { x: v3(a[0], a[1], a[2]), y: v3(a[3], a[4], a[5]), z: v3(a[6], a[7], a[8]) }
    }
    fn transform2d_arr(t: &Transform2D) -> [f64; 6] {
        [t.x.x, t.x.y, t.y.x, t.y.y, t.origin.x, t.origin.y]
    }
    fn transform2d_of(a: &[f64]) -> Transform2D {
        Transform2D { x: v2(a[0], a[1]), y: v2(a[2], a[3]), origin: v2(a[4], a[5]) }
    }
    fn transform3d_arr(t: &Transform3D) -> [f64; 12] {
        let b = basis_arr(&t.basis);
        [b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], t.origin.x, t.origin.y, t.origin.z]
    }
    fn transform3d_of(a: &[f64]) -> Transform3D {
        Transform3D { basis: basis_of(&a[..9]), origin: v3(a[9], a[10], a[11]) }
    }
    fn color_arr(c: &Color) -> [f64; 4] {
        [c.r, c.g, c.b, c.a]
    }
    fn color_from(a: &[f64]) -> Color {
        Color { r: a[0], g: a[1], b: a[2], a: a[3] }
    }

    fn bad_args() -> NativeError {
        NativeError::type_error("invalid constructor arguments")
    }

    #[class(name = "Rect2")]
    #[derive(Clone, Copy, PartialEq, Debug, Default)]
    pub struct Rect2 {
        pub position: Vector2,
        pub size: Vector2,
    }

    #[methods]
    impl Rect2 {
        #[constructor]
        fn construct(#[varargs] args: Vec<Either<&Rect2, Either<&Vector2, f64>>>) -> NativeResult<Rect2> {
            use Either::*;
            match args.as_slice() {
                [] => Ok(Rect2::default()),
                [Left(r)] => Ok(**r),
                [Right(Left(p)), Right(Left(s))] => Ok(Rect2 { position: **p, size: **s }),
                [Right(Right(x)), Right(Right(y)), Right(Right(w)), Right(Right(h))] => Ok(Rect2 { position: v2(*x, *y), size: v2(*w, *h) }),
                _ => Err(bad_args()),
            }
        }
        #[getter]
        fn position(&self) -> Vector2 {
            self.position
        }
        #[setter]
        fn set_position(&mut self, v: &Vector2) {
            self.position = *v;
        }
        #[getter]
        fn size(&self) -> Vector2 {
            self.size
        }
        #[setter]
        fn set_size(&mut self, v: &Vector2) {
            self.size = *v;
        }
        #[getter]
        fn end(&self) -> Vector2 {
            v2(self.position.x + self.size.x, self.position.y + self.size.y)
        }
        #[setter]
        fn set_end(&mut self, v: &Vector2) {
            self.size = v2(v.x - self.position.x, v.y - self.position.y);
        }
        #[proto(str)]
        fn to_str(&self) -> String {
            shape_table::rect2::SHAPE.render(&|p| Part::Text(match p[0] { "position" => s2(&self.position), _ => s2(&self.size) }))
        }
        #[proto(eq)]
        fn eq_(&self, o: Either<&Rect2, f64>) -> bool {
            matches!(o, Either::Left(v) if v == self)
        }
        #[proto(copy)]
        fn copy_(&self) -> Rect2 {
            *self
        }
        #[proto(hash)]
        fn hash_(&self) -> i64 {
            hash_parts(&[self.position.x.to_bits(), self.position.y.to_bits(), self.size.x.to_bits(), self.size.y.to_bits()])
        }
        fn get_area(&self) -> f64 {
            geometry::box_volume(&rect_arr(self))
        }
        fn has_point(&self, point: &Vector2) -> bool {
            geometry::box_has_point(&rect_arr(self), &a2(point))
        }
        fn get_center(&self) -> Vector2 {
            let c = geometry::box_center(&rect_arr(self));
            v2(c[0], c[1])
        }
        fn abs(&self) -> Rect2 {
            rect_of(&geometry::box_abs(&rect_arr(self)))
        }
        fn grow(&self, amount: f64) -> Rect2 {
            rect_of(&geometry::box_grow(&rect_arr(self), amount))
        }
        fn merge(&self, b: &Rect2) -> Rect2 {
            rect_of(&geometry::box_merge(&rect_arr(self), &rect_arr(b)))
        }
        fn intersects(&self, b: &Rect2) -> bool {
            geometry::box_intersects(&rect_arr(self), &rect_arr(b))
        }
        fn intersection(&self, b: &Rect2) -> Rect2 {
            rect_of(&geometry::box_intersection(&rect_arr(self), &rect_arr(b)))
        }
        fn encloses(&self, b: &Rect2) -> bool {
            geometry::box_encloses(&rect_arr(self), &rect_arr(b))
        }
        fn expand(&self, to: &Vector2) -> Rect2 {
            rect_of(&geometry::box_expand(&rect_arr(self), &a2(to)))
        }
        fn has_area(&self) -> bool {
            geometry::box_has_area(&rect_arr(self))
        }
        fn is_equal_approx(&self, rect: &Rect2) -> bool {
            geometry::is_equal_approx(&rect_arr(self), &rect_arr(rect))
        }
    }

    #[class(name = "Rect2i")]
    #[derive(Clone, Copy, PartialEq, Debug, Default)]
    pub struct Rect2i {
        pub position: Vector2i,
        pub size: Vector2i,
    }

    #[methods]
    impl Rect2i {
        #[constructor]
        fn construct(#[varargs] args: Vec<Either<&Rect2i, Either<&Vector2i, i64>>>) -> NativeResult<Rect2i> {
            use Either::*;
            match args.as_slice() {
                [] => Ok(Rect2i::default()),
                [Left(r)] => Ok(**r),
                [Right(Left(p)), Right(Left(s))] => Ok(Rect2i { position: **p, size: **s }),
                [Right(Right(x)), Right(Right(y)), Right(Right(w)), Right(Right(h))] => {
                    Ok(Rect2i { position: Vector2i::new(*x, *y), size: Vector2i::new(*w, *h) })
                }
                _ => Err(bad_args()),
            }
        }
        #[getter]
        fn position(&self) -> Vector2i {
            self.position
        }
        #[setter]
        fn set_position(&mut self, v: &Vector2i) {
            self.position = *v;
        }
        #[getter]
        fn size(&self) -> Vector2i {
            self.size
        }
        #[setter]
        fn set_size(&mut self, v: &Vector2i) {
            self.size = *v;
        }
        #[getter]
        fn end(&self) -> Vector2i {
            Vector2i::new(self.position.x + self.size.x, self.position.y + self.size.y)
        }
        #[proto(str)]
        fn to_str(&self) -> String {
            shape_table::rect2i::SHAPE.render(&|p| Part::Text(match p[0] { "position" => format!("({}, {})", self.position.x, self.position.y), _ => format!("({}, {})", self.size.x, self.size.y) }))
        }
        #[proto(eq)]
        fn eq_(&self, o: Either<&Rect2i, f64>) -> bool {
            matches!(o, Either::Left(v) if v == self)
        }
        #[proto(copy)]
        fn copy_(&self) -> Rect2i {
            *self
        }
        #[proto(hash)]
        fn hash_(&self) -> i64 {
            hash_parts(&[self.position.x as u64, self.position.y as u64, self.size.x as u64, self.size.y as u64])
        }
        fn get_area(&self) -> i64 {
            geometry::box_volume(&recti_arr(self)) as i64
        }
        fn has_point(&self, point: &Vector2i) -> bool {
            geometry::box_has_point(&recti_arr(self), &[point.x as f64, point.y as f64])
        }
        fn abs(&self) -> Rect2i {
            recti_of(&geometry::box_abs(&recti_arr(self)))
        }
        fn grow(&self, amount: i64) -> Rect2i {
            recti_of(&geometry::box_grow(&recti_arr(self), amount as f64))
        }
        fn merge(&self, b: &Rect2i) -> Rect2i {
            recti_of(&geometry::box_merge(&recti_arr(self), &recti_arr(b)))
        }
        fn intersects(&self, b: &Rect2i) -> bool {
            geometry::box_intersects(&recti_arr(self), &recti_arr(b))
        }
        fn intersection(&self, b: &Rect2i) -> Rect2i {
            recti_of(&geometry::box_intersection(&recti_arr(self), &recti_arr(b)))
        }
        fn encloses(&self, b: &Rect2i) -> bool {
            geometry::box_encloses(&recti_arr(self), &recti_arr(b))
        }
        fn expand(&self, to: &Vector2i) -> Rect2i {
            recti_of(&geometry::box_expand(&recti_arr(self), &[to.x as f64, to.y as f64]))
        }
        fn has_area(&self) -> bool {
            geometry::box_has_area(&recti_arr(self))
        }
    }

    #[class(name = "Color")]
    #[derive(Clone, Copy, PartialEq, Debug)]
    pub struct Color {
        pub r: f64,
        pub g: f64,
        pub b: f64,
        pub a: f64,
    }

    impl Default for Color {
        fn default() -> Self {
            color_default()
        }
    }

    const fn rgb(r: f64, g: f64, b: f64) -> Color {
        Color { r, g, b, a: 1.0 }
    }

    fn named_color(name: &str) -> Option<Color> {
        let n: String = name.chars().filter(|c| !matches!(c, ' ' | '_' | '-')).collect::<String>().to_lowercase();
        crate::host::shape_table::named_color(&n).map(|[r, g, b, a]| Color { r, g, b, a })
    }

    /// `#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa` (the `#` optional).
    fn html_color(s: &str) -> Option<Color> {
        let [r, g, b, a] = lumen_common::hexcolor::parse_hex_rgba(s)?;
        Some(Color { r: f64::from(r) / 255.0, g: f64::from(g) / 255.0, b: f64::from(b) / 255.0, a: f64::from(a) / 255.0 })
    }

    #[methods]
    impl Color {
        #[constant(name = "RED")]
        const RED: Color = color_of(shape_table::RED);
        #[constant(name = "GREEN")]
        const GREEN: Color = color_of(shape_table::GREEN);
        #[constant(name = "BLUE")]
        const BLUE: Color = color_of(shape_table::BLUE);
        #[constant(name = "WHITE")]
        const WHITE: Color = color_of(shape_table::WHITE);
        #[constant(name = "BLACK")]
        const BLACK: Color = color_of(shape_table::BLACK);
        #[constant(name = "YELLOW")]
        const YELLOW: Color = color_of(shape_table::YELLOW);
        #[constant(name = "TRANSPARENT")]
        const TRANSPARENT: Color = color_of(shape_table::TRANSPARENT);

        #[constructor]
        fn construct(#[varargs] args: Vec<Either<&Color, Either<f64, String>>>) -> NativeResult<Color> {
            use Either::*;
            let parse = |s: &str| html_color(s).or_else(|| named_color(s)).ok_or_else(|| NativeError::value_error(format!("Invalid color code \"{s}\".")));
            match args.as_slice() {
                [] => Ok(Color::default()),
                [Left(c)] => Ok(**c),
                [Left(c), Right(Left(a))] => Ok(Color { a: *a, ..**c }),
                [Right(Right(s))] => parse(s),
                [Right(Right(s)), Right(Left(a))] => Ok(Color { a: *a, ..parse(s)? }),
                [Right(Left(r)), Right(Left(g)), Right(Left(b))] => Ok(rgb(*r, *g, *b)),
                [Right(Left(r)), Right(Left(g)), Right(Left(b)), Right(Left(a))] => Ok(Color { r: *r, g: *g, b: *b, a: *a }),
                _ => Err(bad_args()),
            }
        }
        #[getter]
        fn r(&self) -> f64 {
            self.r
        }
        #[setter]
        fn set_r(&mut self, v: f64) {
            self.r = v;
        }
        #[getter]
        fn g(&self) -> f64 {
            self.g
        }
        #[setter]
        fn set_g(&mut self, v: f64) {
            self.g = v;
        }
        #[getter]
        fn b(&self) -> f64 {
            self.b
        }
        #[setter]
        fn set_b(&mut self, v: f64) {
            self.b = v;
        }
        #[getter]
        fn a(&self) -> f64 {
            self.a
        }
        #[setter]
        fn set_a(&mut self, v: f64) {
            self.a = v;
        }
        #[getter]
        fn r8(&self) -> i64 {
            (self.r * 255.0).round() as i64
        }
        #[getter]
        fn g8(&self) -> i64 {
            (self.g * 255.0).round() as i64
        }
        #[getter]
        fn b8(&self) -> i64 {
            (self.b * 255.0).round() as i64
        }
        #[getter]
        fn a8(&self) -> i64 {
            (self.a * 255.0).round() as i64
        }
        #[proto(str)]
        fn to_str(&self) -> String {
            shape_table::color::SHAPE.render(&|p| Part::Real(match p[0] { "r" => self.r, "g" => self.g, "b" => self.b, _ => self.a }))
        }
        #[proto(eq)]
        fn eq_(&self, o: Either<&Color, f64>) -> bool {
            matches!(o, Either::Left(v) if v == self)
        }
        #[proto(copy)]
        fn copy_(&self) -> Color {
            *self
        }
        #[proto(hash)]
        fn hash_(&self) -> i64 {
            hash_parts(&[self.r.to_bits(), self.g.to_bits(), self.b.to_bits(), self.a.to_bits()])
        }
        #[proto(add)]
        fn add_(&self, o: &Color) -> Color {
            Color { r: self.r + o.r, g: self.g + o.g, b: self.b + o.b, a: self.a + o.a }
        }
        #[proto(sub)]
        fn sub_(&self, o: &Color) -> Color {
            Color { r: self.r - o.r, g: self.g - o.g, b: self.b - o.b, a: self.a - o.a }
        }
        #[proto(mul)]
        fn mul_(&self, o: Either<&Color, f64>) -> Color {
            match o {
                Either::Left(c) => Color { r: self.r * c.r, g: self.g * c.g, b: self.b * c.b, a: self.a * c.a },
                Either::Right(s) => Color { r: self.r * s, g: self.g * s, b: self.b * s, a: self.a * s },
            }
        }
        #[proto(neg)]
        fn neg_(&self) -> Color {
            Color { r: 1.0 - self.r, g: 1.0 - self.g, b: 1.0 - self.b, a: 1.0 - self.a }
        }
        fn to_html(&self, #[default(true)] with_alpha: bool) -> String {
            geometry::color_to_html(&color_arr(self), with_alpha)
        }
        fn inverted(&self) -> Color {
            color_from(&geometry::color_inverted(&color_arr(self)))
        }
        fn lerp(&self, to: &Color, weight: f64) -> Color {
            color_from(&geometry::lerp(&color_arr(self), &color_arr(to), weight))
        }
        fn is_equal_approx(&self, to: &Color) -> bool {
            geometry::is_equal_approx(&color_arr(self), &color_arr(to))
        }
        fn to_rgba32(&self) -> i64 {
            geometry::color_packed(&color_arr(self), [0, 1, 2, 3]) as i64
        }
        fn to_argb32(&self) -> i64 {
            geometry::color_packed(&color_arr(self), [3, 0, 1, 2]) as i64
        }
        fn to_abgr32(&self) -> i64 {
            geometry::color_packed(&color_arr(self), [3, 2, 1, 0]) as i64
        }
        fn get_luminance(&self) -> f64 {
            geometry::color_luminance(&color_arr(self))
        }
        fn lightened(&self, amount: f64) -> Color {
            color_from(&geometry::color_lightened(&color_arr(self), amount))
        }
        fn darkened(&self, amount: f64) -> Color {
            color_from(&geometry::color_darkened(&color_arr(self), amount))
        }
        fn blend(&self, over: &Color) -> Color {
            color_from(&geometry::color_blend(&color_arr(self), &color_arr(over)))
        }
        fn srgb_to_linear(&self) -> Color {
            color_from(&geometry::color_srgb_to_linear(&color_arr(self)))
        }
        fn linear_to_srgb(&self) -> Color {
            color_from(&geometry::color_linear_to_srgb(&color_arr(self)))
        }
        fn html_is_valid(color: &str) -> bool {
            html_color(color).is_some()
        }
        fn html(rgba: &str) -> NativeResult<Color> {
            html_color(rgba).ok_or_else(|| NativeError::value_error(format!("Invalid color code \"{rgba}\".")))
        }
        fn from_string(s: &str, default: &Color) -> Color {
            html_color(s).or_else(|| named_color(s)).unwrap_or(*default)
        }
        fn hex(hex: i64) -> Color {
            let b = |s: u32| ((hex >> s) & 0xff) as f64 / 255.0;
            Color { r: b(24), g: b(16), b: b(8), a: b(0) }
        }
    }

    #[class(name = "Plane")]
    #[derive(Clone, Copy, PartialEq, Debug, Default)]
    pub struct Plane {
        pub normal: Vector3,
        pub d: f64,
    }

    #[methods]
    impl Plane {
        #[constructor]
        fn construct(#[varargs] args: Vec<Either<&Plane, Either<&Vector3, f64>>>) -> NativeResult<Plane> {
            use Either::*;
            match args.as_slice() {
                [] => Ok(Plane::default()),
                [Left(p)] => Ok(**p),
                [Right(Left(n))] => Ok(Plane { normal: **n, d: 0.0 }),
                [Right(Left(n)), Right(Right(d))] => Ok(Plane { normal: **n, d: *d }),
                [Right(Left(n)), Right(Left(p))] => Ok(Plane { normal: **n, d: n.x * p.x + n.y * p.y + n.z * p.z }),
                [Right(Right(a)), Right(Right(b)), Right(Right(c)), Right(Right(d))] => Ok(Plane { normal: v3(*a, *b, *c), d: *d }),
                _ => Err(bad_args()),
            }
        }
        #[getter]
        fn normal(&self) -> Vector3 {
            self.normal
        }
        #[setter]
        fn set_normal(&mut self, v: &Vector3) {
            self.normal = *v;
        }
        #[getter]
        fn d(&self) -> f64 {
            self.d
        }
        #[setter]
        fn set_d(&mut self, v: f64) {
            self.d = v;
        }
        #[getter]
        fn x(&self) -> f64 {
            self.normal.x
        }
        #[getter]
        fn y(&self) -> f64 {
            self.normal.y
        }
        #[getter]
        fn z(&self) -> f64 {
            self.normal.z
        }
        #[proto(str)]
        fn to_str(&self) -> String {
            shape_table::plane::SHAPE.render(&|p| match p[0] { "normal" => Part::Text(s3(&self.normal)), _ => Part::Real(self.d) })
        }
        #[proto(eq)]
        fn eq_(&self, o: Either<&Plane, f64>) -> bool {
            matches!(o, Either::Left(v) if v == self)
        }
        #[proto(copy)]
        fn copy_(&self) -> Plane {
            *self
        }
        fn normalized(&self) -> Plane {
            plane_of(&geometry::plane_normalized(&plane_arr(self)))
        }
        fn distance_to(&self, point: &Vector3) -> f64 {
            geometry::plane_distance_to(&plane_arr(self), &a3(point))
        }
        fn is_point_over(&self, point: &Vector3) -> bool {
            geometry::plane_is_point_over(&plane_arr(self), &a3(point))
        }
        fn get_center(&self) -> Vector3 {
            let c = geometry::plane_center(&plane_arr(self));
            v3(c[0], c[1], c[2])
        }
        fn project(&self, point: &Vector3) -> Vector3 {
            let p = geometry::plane_project(&plane_arr(self), &a3(point));
            v3(p[0], p[1], p[2])
        }
        fn is_equal_approx(&self, to: &Plane) -> bool {
            geometry::is_equal_approx(&plane_arr(self), &plane_arr(to))
        }
    }

    #[class(name = "Quaternion")]
    #[derive(Clone, Copy, PartialEq, Debug)]
    pub struct Quaternion {
        pub x: f64,
        pub y: f64,
        pub z: f64,
        pub w: f64,
    }

    impl Default for Quaternion {
        fn default() -> Self {
            quaternion_default()
        }
    }

    #[methods]
    impl Quaternion {
        #[constant(name = "IDENTITY")]
        const IDENTITY: Quaternion = quaternion_default();

        #[constructor]
        fn construct(#[varargs] args: Vec<Either<&Quaternion, f64>>) -> NativeResult<Quaternion> {
            use Either::*;
            match args.as_slice() {
                [] => Ok(Quaternion::default()),
                [Left(q)] => Ok(**q),
                [Right(x), Right(y), Right(z), Right(w)] => Ok(Quaternion { x: *x, y: *y, z: *z, w: *w }),
                _ => Err(bad_args()),
            }
        }
        #[getter]
        fn x(&self) -> f64 {
            self.x
        }
        #[setter]
        fn set_x(&mut self, v: f64) {
            self.x = v;
        }
        #[getter]
        fn y(&self) -> f64 {
            self.y
        }
        #[setter]
        fn set_y(&mut self, v: f64) {
            self.y = v;
        }
        #[getter]
        fn z(&self) -> f64 {
            self.z
        }
        #[setter]
        fn set_z(&mut self, v: f64) {
            self.z = v;
        }
        #[getter]
        fn w(&self) -> f64 {
            self.w
        }
        #[setter]
        fn set_w(&mut self, v: f64) {
            self.w = v;
        }
        #[proto(str)]
        fn to_str(&self) -> String {
            shape_table::quaternion::SHAPE.render(&|p| Part::Real(match p[0] { "x" => self.x, "y" => self.y, "z" => self.z, _ => self.w }))
        }
        #[proto(eq)]
        fn eq_(&self, o: Either<&Quaternion, f64>) -> bool {
            matches!(o, Either::Left(v) if v == self)
        }
        #[proto(copy)]
        fn copy_(&self) -> Quaternion {
            *self
        }
        fn length(&self) -> f64 {
            geometry::length(&quaternion_arr(self))
        }
        fn length_squared(&self) -> f64 {
            geometry::length_squared(&quaternion_arr(self))
        }
        fn normalized(&self) -> Quaternion {
            quaternion_of(&geometry::normalized(&quaternion_arr(self)))
        }
        fn is_normalized(&self) -> bool {
            geometry::is_normalized(&quaternion_arr(self))
        }
        fn dot(&self, with: &Quaternion) -> f64 {
            geometry::dot(&quaternion_arr(self), &quaternion_arr(with))
        }
        fn inverse(&self) -> Quaternion {
            quaternion_of(&geometry::quaternion_inverse(&quaternion_arr(self)))
        }
        fn slerp(&self, to: &Quaternion, weight: f64) -> Quaternion {
            quaternion_of(&geometry::quaternion_slerp(&quaternion_arr(self), &quaternion_arr(to), weight))
        }
        fn get_angle(&self) -> f64 {
            geometry::quaternion_angle(&quaternion_arr(self))
        }
        fn get_axis(&self) -> Vector3 {
            let a = geometry::quaternion_axis(&quaternion_arr(self));
            v3(a[0], a[1], a[2])
        }
        fn get_euler(&self) -> Vector3 {
            let e = geometry::basis_euler(&geometry::quaternion_basis(&quaternion_arr(self)));
            v3(e[0], e[1], e[2])
        }
        fn is_equal_approx(&self, to: &Quaternion) -> bool {
            geometry::is_equal_approx(&quaternion_arr(self), &quaternion_arr(to))
        }
    }

    #[class(name = "AABB")]
    #[derive(Clone, Copy, PartialEq, Debug, Default)]
    pub struct Aabb {
        pub position: Vector3,
        pub size: Vector3,
    }

    #[methods]
    impl Aabb {
        #[constructor]
        fn construct(#[varargs] args: Vec<Either<&Aabb, &Vector3>>) -> NativeResult<Aabb> {
            use Either::*;
            match args.as_slice() {
                [] => Ok(Aabb::default()),
                [Left(b)] => Ok(**b),
                [Right(p), Right(s)] => Ok(Aabb { position: **p, size: **s }),
                _ => Err(bad_args()),
            }
        }
        #[getter]
        fn position(&self) -> Vector3 {
            self.position
        }
        #[setter]
        fn set_position(&mut self, v: &Vector3) {
            self.position = *v;
        }
        #[getter]
        fn size(&self) -> Vector3 {
            self.size
        }
        #[setter]
        fn set_size(&mut self, v: &Vector3) {
            self.size = *v;
        }
        #[proto(str)]
        fn to_str(&self) -> String {
            shape_table::aabb::SHAPE.render(&|p| Part::Text(match p[0] { "position" => s3(&self.position), _ => s3(&self.size) }))
        }
        #[proto(eq)]
        fn eq_(&self, o: Either<&Aabb, f64>) -> bool {
            matches!(o, Either::Left(v) if v == self)
        }
        #[proto(copy)]
        fn copy_(&self) -> Aabb {
            *self
        }
        fn get_volume(&self) -> f64 {
            geometry::box_volume(&aabb_arr(self))
        }
        fn has_point(&self, point: &Vector3) -> bool {
            geometry::box_has_point(&aabb_arr(self), &a3(point))
        }
        fn get_center(&self) -> Vector3 {
            let c = geometry::box_center(&aabb_arr(self));
            v3(c[0], c[1], c[2])
        }
        fn abs(&self) -> Aabb {
            aabb_of(&geometry::box_abs(&aabb_arr(self)))
        }
        fn grow(&self, amount: f64) -> Aabb {
            aabb_of(&geometry::box_grow(&aabb_arr(self), amount))
        }
        fn merge(&self, b: &Aabb) -> Aabb {
            aabb_of(&geometry::box_merge(&aabb_arr(self), &aabb_arr(b)))
        }
        fn intersects(&self, b: &Aabb) -> bool {
            geometry::box_intersects(&aabb_arr(self), &aabb_arr(b))
        }
        fn intersection(&self, b: &Aabb) -> Aabb {
            aabb_of(&geometry::box_intersection(&aabb_arr(self), &aabb_arr(b)))
        }
        fn encloses(&self, b: &Aabb) -> bool {
            geometry::box_encloses(&aabb_arr(self), &aabb_arr(b))
        }
        fn expand(&self, to: &Vector3) -> Aabb {
            aabb_of(&geometry::box_expand(&aabb_arr(self), &a3(to)))
        }
        fn has_volume(&self) -> bool {
            geometry::box_has_area(&aabb_arr(self))
        }
        fn get_longest_axis_size(&self) -> f64 {
            geometry::box_longest_axis_size(&aabb_arr(self))
        }
        fn is_equal_approx(&self, to: &Aabb) -> bool {
            geometry::is_equal_approx(&aabb_arr(self), &aabb_arr(to))
        }
    }

    #[class(name = "Basis")]
    #[derive(Clone, Copy, PartialEq, Debug)]
    pub struct Basis {
        pub x: Vector3,
        pub y: Vector3,
        pub z: Vector3,
    }

    impl Default for Basis {
        fn default() -> Self {
            basis_default()
        }
    }

    impl Basis {
        fn text(&self) -> String {
            shape_table::basis::SHAPE.render(&|p| Part::Text(match p[0] { "x" => s3(&self.x), "y" => s3(&self.y), _ => s3(&self.z) }))
        }
    }

    #[methods]
    impl Basis {
        #[constant(name = "IDENTITY")]
        const IDENTITY: Basis = basis_default();

        #[constructor]
        fn construct(#[varargs] args: Vec<Either<&Basis, &Vector3>>) -> NativeResult<Basis> {
            use Either::*;
            match args.as_slice() {
                [] => Ok(Basis::default()),
                [Left(b)] => Ok(**b),
                [Right(x), Right(y), Right(z)] => Ok(Basis { x: **x, y: **y, z: **z }),
                _ => Err(bad_args()),
            }
        }
        #[getter]
        fn x(&self) -> Vector3 {
            self.x
        }
        #[setter]
        fn set_x(&mut self, v: &Vector3) {
            self.x = *v;
        }
        #[getter]
        fn y(&self) -> Vector3 {
            self.y
        }
        #[setter]
        fn set_y(&mut self, v: &Vector3) {
            self.y = *v;
        }
        #[getter]
        fn z(&self) -> Vector3 {
            self.z
        }
        #[setter]
        fn set_z(&mut self, v: &Vector3) {
            self.z = *v;
        }
        #[proto(str)]
        fn to_str(&self) -> String {
            self.text()
        }
        #[proto(eq)]
        fn eq_(&self, o: Either<&Basis, f64>) -> bool {
            matches!(o, Either::Left(v) if v == self)
        }
        #[proto(copy)]
        fn copy_(&self) -> Basis {
            *self
        }
        fn determinant(&self) -> f64 {
            geometry::basis_determinant(&basis_arr(self))
        }
        fn transposed(&self) -> Basis {
            basis_of(&geometry::basis_transposed(&basis_arr(self)))
        }
        fn inverse(&self) -> Basis {
            basis_of(&geometry::basis_inverse(&basis_arr(self)))
        }
        fn scaled(&self, scale: &Vector3) -> Basis {
            basis_of(&geometry::basis_scaled(&basis_arr(self), &a3(scale)))
        }
        fn get_scale(&self) -> Vector3 {
            let s = geometry::basis_scale(&basis_arr(self));
            v3(s[0], s[1], s[2])
        }
        fn rotated(&self, axis: &Vector3, angle: f64) -> Basis {
            basis_of(&geometry::basis_rotated(&basis_arr(self), &a3(axis), angle))
        }
        fn get_euler(&self) -> Vector3 {
            let e = geometry::basis_euler(&basis_arr(self));
            v3(e[0], e[1], e[2])
        }
        fn is_equal_approx(&self, to: &Basis) -> bool {
            geometry::is_equal_approx(&basis_arr(self), &basis_arr(to))
        }
        /// Euler angles in YXZ order (Godot's default).
        fn from_euler(euler: &Vector3) -> Basis {
            let (sx, cx) = euler.x.sin_cos();
            let (sy, cy) = euler.y.sin_cos();
            let (sz, cz) = euler.z.sin_cos();
            // Rows of Ry * Rx * Rz; Godot stores columns as x, y, z.
            let m = [
                [cy * cz + sy * sx * sz, cz * sy * sx - cy * sz, cx * sy],
                [cx * sz, cx * cz, -sx],
                [cy * sx * sz - cz * sy, sy * sz + cy * cz * sx, cy * cx],
            ];
            Basis { x: v3(m[0][0], m[1][0], m[2][0]), y: v3(m[0][1], m[1][1], m[2][1]), z: v3(m[0][2], m[1][2], m[2][2]) }
        }
    }

    #[class(name = "Transform2D")]
    #[derive(Clone, Copy, PartialEq, Debug)]
    pub struct Transform2D {
        pub x: Vector2,
        pub y: Vector2,
        pub origin: Vector2,
    }

    impl Default for Transform2D {
        fn default() -> Self {
            transform2d_default()
        }
    }

    #[methods]
    impl Transform2D {
        #[constant(name = "IDENTITY")]
        const IDENTITY: Transform2D = transform2d_default();

        #[constructor]
        fn construct(#[varargs] args: Vec<Either<&Transform2D, &Vector2>>) -> NativeResult<Transform2D> {
            use Either::*;
            match args.as_slice() {
                [] => Ok(Transform2D::default()),
                [Left(t)] => Ok(**t),
                [Right(x), Right(y), Right(o)] => Ok(Transform2D { x: **x, y: **y, origin: **o }),
                _ => Err(bad_args()),
            }
        }
        #[getter]
        fn x(&self) -> Vector2 {
            self.x
        }
        #[setter]
        fn set_x(&mut self, v: &Vector2) {
            self.x = *v;
        }
        #[getter]
        fn y(&self) -> Vector2 {
            self.y
        }
        #[setter]
        fn set_y(&mut self, v: &Vector2) {
            self.y = *v;
        }
        #[getter]
        fn origin(&self) -> Vector2 {
            self.origin
        }
        #[setter]
        fn set_origin(&mut self, v: &Vector2) {
            self.origin = *v;
        }
        #[proto(str)]
        fn to_str(&self) -> String {
            shape_table::transform2d::SHAPE.render(&|p| Part::Text(match p[0] { "x" => s2(&self.x), "y" => s2(&self.y), _ => s2(&self.origin) }))
        }
        #[proto(eq)]
        fn eq_(&self, o: Either<&Transform2D, f64>) -> bool {
            matches!(o, Either::Left(v) if v == self)
        }
        #[proto(copy)]
        fn copy_(&self) -> Transform2D {
            *self
        }
        fn get_rotation(&self) -> f64 {
            geometry::transform2d_rotation(&transform2d_arr(self))
        }
        fn get_scale(&self) -> Vector2 {
            let s = geometry::transform2d_scale(&transform2d_arr(self));
            v2(s[0], s[1])
        }
        fn basis_xform(&self, v: &Vector2) -> Vector2 {
            let r = geometry::transform2d_basis_xform(&transform2d_arr(self), &a2(v));
            v2(r[0], r[1])
        }
        fn xform(&self, v: &Vector2) -> Vector2 {
            let r = geometry::transform2d_xform(&transform2d_arr(self), &a2(v));
            v2(r[0], r[1])
        }
        fn xform_inv(&self, v: &Vector2) -> Vector2 {
            let r = geometry::transform2d_xform_inv(&transform2d_arr(self), &a2(v));
            v2(r[0], r[1])
        }
        fn translated(&self, offset: &Vector2) -> Transform2D {
            transform2d_of(&geometry::transform2d_translated(&transform2d_arr(self), &a2(offset)))
        }
        fn scaled(&self, scale: &Vector2) -> Transform2D {
            transform2d_of(&geometry::transform2d_scaled(&transform2d_arr(self), &a2(scale)))
        }
        fn rotated(&self, angle: f64) -> Transform2D {
            transform2d_of(&geometry::transform2d_rotated(&transform2d_arr(self), angle))
        }
        fn affine_inverse(&self) -> Transform2D {
            transform2d_of(&geometry::transform2d_affine_inverse(&transform2d_arr(self)))
        }
        fn inverse(&self) -> Transform2D {
            transform2d_of(&geometry::transform2d_inverse(&transform2d_arr(self)))
        }
        fn is_equal_approx(&self, to: &Transform2D) -> bool {
            geometry::is_equal_approx(&transform2d_arr(self), &transform2d_arr(to))
        }
    }

    #[class(name = "Transform3D")]
    #[derive(Clone, Copy, PartialEq, Debug, Default)]
    pub struct Transform3D {
        pub basis: Basis,
        pub origin: Vector3,
    }

    #[methods]
    impl Transform3D {
        #[constant(name = "IDENTITY")]
        const IDENTITY: Transform3D = transform3d_default();

        #[constructor]
        fn construct(#[varargs] args: Vec<Either<&Transform3D, Either<&Basis, &Vector3>>>) -> NativeResult<Transform3D> {
            use Either::*;
            match args.as_slice() {
                [] => Ok(Transform3D::default()),
                [Left(t)] => Ok(**t),
                [Right(Left(b)), Right(Right(o))] => Ok(Transform3D { basis: **b, origin: **o }),
                [Right(Right(x)), Right(Right(y)), Right(Right(z)), Right(Right(o))] => Ok(Transform3D { basis: Basis { x: **x, y: **y, z: **z }, origin: **o }),
                _ => Err(bad_args()),
            }
        }
        #[getter]
        fn basis(&self) -> Basis {
            self.basis
        }
        #[setter]
        fn set_basis(&mut self, v: &Basis) {
            self.basis = *v;
        }
        #[getter]
        fn origin(&self) -> Vector3 {
            self.origin
        }
        #[setter]
        fn set_origin(&mut self, v: &Vector3) {
            self.origin = *v;
        }
        #[proto(str)]
        fn to_str(&self) -> String {
            shape_table::transform3d::SHAPE.render(&|p| Part::Text(match (p[0], p.get(1).copied()) { ("basis", Some("x")) => s3(&self.basis.x), ("basis", Some("y")) => s3(&self.basis.y), ("basis", _) => s3(&self.basis.z), _ => s3(&self.origin) }))
        }
        #[proto(eq)]
        fn eq_(&self, o: Either<&Transform3D, f64>) -> bool {
            matches!(o, Either::Left(v) if v == self)
        }
        #[proto(copy)]
        fn copy_(&self) -> Transform3D {
            *self
        }
        fn xform(&self, v: &Vector3) -> Vector3 {
            let r = geometry::transform3d_xform(&transform3d_arr(self), &a3(v));
            v3(r[0], r[1], r[2])
        }
        fn xform_inv(&self, v: &Vector3) -> Vector3 {
            let r = geometry::transform3d_xform_inv(&transform3d_arr(self), &a3(v));
            v3(r[0], r[1], r[2])
        }
        fn translated(&self, offset: &Vector3) -> Transform3D {
            transform3d_of(&geometry::transform3d_translated(&transform3d_arr(self), &a3(offset)))
        }
        fn scaled(&self, scale: &Vector3) -> Transform3D {
            transform3d_of(&geometry::transform3d_scaled(&transform3d_arr(self), &a3(scale)))
        }
        fn rotated(&self, axis: &Vector3, angle: f64) -> Transform3D {
            transform3d_of(&geometry::transform3d_rotated(&transform3d_arr(self), &a3(axis), angle))
        }
        fn inverse(&self) -> Transform3D {
            transform3d_of(&geometry::transform3d_inverse(&transform3d_arr(self)))
        }
        fn affine_inverse(&self) -> Transform3D {
            transform3d_of(&geometry::transform3d_affine_inverse(&transform3d_arr(self)))
        }
        fn is_equal_approx(&self, to: &Transform3D) -> bool {
            geometry::is_equal_approx(&transform3d_arr(self), &transform3d_arr(to))
        }
    }

    #[class(name = "Projection")]
    #[derive(Clone, Copy, PartialEq, Debug)]
    pub struct Projection {
        pub x: Vector4,
        pub y: Vector4,
        pub z: Vector4,
        pub w: Vector4,
    }

    impl Default for Projection {
        fn default() -> Self {
            projection_default()
        }
    }

    #[methods]
    impl Projection {
        #[constant(name = "IDENTITY")]
        const IDENTITY: Projection = projection_default();
        #[constant(name = "ZERO")]
        const ZERO: Projection = Projection {
            x: Vector4::new(0.0, 0.0, 0.0, 0.0),
            y: Vector4::new(0.0, 0.0, 0.0, 0.0),
            z: Vector4::new(0.0, 0.0, 0.0, 0.0),
            w: Vector4::new(0.0, 0.0, 0.0, 0.0),
        };

        #[constructor]
        fn construct(#[varargs] args: Vec<Either<&Projection, &Vector4>>) -> NativeResult<Projection> {
            use Either::*;
            match args.as_slice() {
                [] => Ok(Projection::default()),
                [Left(p)] => Ok(**p),
                [Right(x), Right(y), Right(z), Right(w)] => Ok(Projection { x: **x, y: **y, z: **z, w: **w }),
                _ => Err(bad_args()),
            }
        }
        #[getter]
        fn x(&self) -> Vector4 {
            self.x
        }
        #[setter]
        fn set_x(&mut self, v: &Vector4) {
            self.x = *v;
        }
        #[getter]
        fn y(&self) -> Vector4 {
            self.y
        }
        #[setter]
        fn set_y(&mut self, v: &Vector4) {
            self.y = *v;
        }
        #[getter]
        fn z(&self) -> Vector4 {
            self.z
        }
        #[setter]
        fn set_z(&mut self, v: &Vector4) {
            self.z = *v;
        }
        #[getter]
        fn w(&self) -> Vector4 {
            self.w
        }
        #[setter]
        fn set_w(&mut self, v: &Vector4) {
            self.w = *v;
        }
        #[proto(str)]
        fn to_str(&self) -> String {
            shape_table::projection::SHAPE.render(&|p| Part::Text(match p[0] { "x" => s4(&self.x), "y" => s4(&self.y), "z" => s4(&self.z), _ => s4(&self.w) }))
        }
        #[proto(eq)]
        fn eq_(&self, o: Either<&Projection, f64>) -> bool {
            matches!(o, Either::Left(v) if v == self)
        }
        #[proto(copy)]
        fn copy_(&self) -> Projection {
            *self
        }
    }
}
