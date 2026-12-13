//! The vector types (float and integer, 2 to 4 components) and the compound math types.

use lumen_bind::{Either, NativeError, NativeResult};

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

fn approx(a: f64, b: f64) -> bool {
    a == b || (a - b).abs() < (0.00001 * a.abs()).max(0.00001)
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
                fn dot_with(&self, o: &Self) -> f64 {
                    0.0 $(+ self.$c * o.$c)+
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
                    self.dot_with(self).sqrt()
                }
                fn length_squared(&self) -> f64 {
                    self.dot_with(self)
                }
                fn normalized(&self) -> $name {
                    let l = self.dot_with(self).sqrt();
                    if l == 0.0 { *self } else { self.map(|a| a / l) }
                }
                fn is_normalized(&self) -> bool {
                    approx(self.dot_with(self), 1.0)
                }
                fn dot(&self, with: &$name) -> f64 {
                    self.dot_with(with)
                }
                fn abs(&self) -> $name {
                    self.map(f64::abs)
                }
                fn sign(&self) -> $name {
                    self.map(|a| if a > 0.0 { 1.0 } else if a < 0.0 { -1.0 } else { 0.0 })
                }
                fn floor(&self) -> $name {
                    self.map(f64::floor)
                }
                fn ceil(&self) -> $name {
                    self.map(f64::ceil)
                }
                fn round(&self) -> $name {
                    self.map(f64::round)
                }
                fn distance_to(&self, to: &$name) -> f64 {
                    self.zip(to, |a, b| a - b).length()
                }
                fn distance_squared_to(&self, to: &$name) -> f64 {
                    self.zip(to, |a, b| a - b).length_squared()
                }
                fn direction_to(&self, to: &$name) -> $name {
                    to.zip(self, |a, b| a - b).normalized()
                }
                fn lerp(&self, to: &$name, weight: f64) -> $name {
                    self.zip(to, |a, b| a + (b - a) * weight)
                }
                fn min(&self, with: &$name) -> $name {
                    self.zip(with, f64::min)
                }
                fn max(&self, with: &$name) -> $name {
                    self.zip(with, f64::max)
                }
                fn minf(&self, with: f64) -> $name {
                    self.map(|a| a.min(with))
                }
                fn maxf(&self, with: f64) -> $name {
                    self.map(|a| a.max(with))
                }
                fn clamp(&self, min: &$name, max: &$name) -> $name {
                    $name { $($c: self.$c.max(min.$c).min(max.$c)),+ }
                }
                fn clampf(&self, min: f64, max: f64) -> $name {
                    self.map(|a| a.max(min).min(max))
                }
                fn snapped(&self, step: &$name) -> $name {
                    self.zip(step, |a, s| if s != 0.0 { (a / s + 0.5).floor() * s } else { a })
                }
                fn snappedf(&self, step: f64) -> $name {
                    self.map(|a| if step != 0.0 { (a / step + 0.5).floor() * step } else { a })
                }
                fn is_equal_approx(&self, to: &$name) -> bool {
                    $(approx(self.$c, to.$c))&&+
                }
                fn is_zero_approx(&self) -> bool {
                    $(self.$c.abs() < 0.00001)&&+
                }
                fn is_finite(&self) -> bool {
                    $(self.$c.is_finite())&&+
                }
                fn inverse(&self) -> $name {
                    self.map(|a| 1.0 / a)
                }
                fn posmod(&self, m: f64) -> $name {
                    self.map(|a| a.rem_euclid(m))
                }
                fn max_axis_index(&self) -> i64 {
                    let a = self.arr();
                    (0..$n).fold(0, |b, k| if a[k] > a[b] { k } else { b }) as i64
                }
                fn min_axis_index(&self) -> i64 {
                    let a = self.arr();
                    (0..$n).fold(0, |b, k| if a[k] < a[b] { k } else { b }) as i64
                }
            }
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
                    (0.0 $(+ (self.$c as f64) * (self.$c as f64))+).sqrt()
                }
                fn length_squared(&self) -> i64 {
                    0 $(+ self.$c * self.$c)+
                }
                fn abs(&self) -> $name {
                    self.map(i64::abs)
                }
                fn sign(&self) -> $name {
                    self.map(i64::signum)
                }
                fn min(&self, with: &$name) -> $name {
                    self.zip(with, i64::min)
                }
                fn max(&self, with: &$name) -> $name {
                    self.zip(with, i64::max)
                }
                fn mini(&self, with: i64) -> $name {
                    self.map(|a| a.min(with))
                }
                fn maxi(&self, with: i64) -> $name {
                    self.map(|a| a.max(with))
                }
                fn clamp(&self, min: &$name, max: &$name) -> $name {
                    $name { $($c: self.$c.max(min.$c).min(max.$c)),+ }
                }
                fn clampi(&self, min: i64, max: i64) -> $name {
                    self.map(|a| a.max(min).min(max))
                }
                fn snapped(&self, step: &$name) -> $name {
                    self.zip(step, |a, s| if s != 0 { ((a as f64 / s as f64 + 0.5).floor() as i64) * s } else { a })
                }
                fn snappedi(&self, step: i64) -> $name {
                    self.map(|a| if step != 0 { ((a as f64 / step as f64 + 0.5).floor() as i64) * step } else { a })
                }
                fn distance_to(&self, to: &$name) -> f64 {
                    self.zip(to, |a, b| a - b).length()
                }
                fn distance_squared_to(&self, to: &$name) -> i64 {
                    self.zip(to, |a, b| a - b).length_squared()
                }
            }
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
            format!("[P: {}, S: {}]", s2(&self.position), s2(&self.size))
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
            self.size.x * self.size.y
        }
        fn has_point(&self, point: &Vector2) -> bool {
            point.x >= self.position.x && point.y >= self.position.y && point.x < self.position.x + self.size.x && point.y < self.position.y + self.size.y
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
            format!("[P: ({}, {}), S: ({}, {})]", self.position.x, self.position.y, self.size.x, self.size.y)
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
            self.size.x * self.size.y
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
            Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 }
        }
    }

    const fn rgb(r: f64, g: f64, b: f64) -> Color {
        Color { r, g, b, a: 1.0 }
    }

    fn named_color(name: &str) -> Option<Color> {
        let n: String = name.chars().filter(|c| !matches!(c, ' ' | '_' | '-')).collect::<String>().to_lowercase();
        Some(match n.as_str() {
            "red" => rgb(1.0, 0.0, 0.0),
            "green" => rgb(0.0, 1.0, 0.0),
            "blue" => rgb(0.0, 0.0, 1.0),
            "white" => rgb(1.0, 1.0, 1.0),
            "black" => rgb(0.0, 0.0, 0.0),
            "yellow" => rgb(1.0, 1.0, 0.0),
            "cyan" | "aqua" => rgb(0.0, 1.0, 1.0),
            "magenta" | "fuchsia" => rgb(1.0, 0.0, 1.0),
            "gray" => rgb(0.745098, 0.745098, 0.745098),
            "transparent" => Color { r: 1.0, g: 1.0, b: 1.0, a: 0.0 },
            _ => return None,
        })
    }

    /// `#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa` (the `#` optional).
    fn html_color(s: &str) -> Option<Color> {
        let h = s.strip_prefix('#').unwrap_or(s);
        if !h.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        let d: Vec<u32> = h.chars().map(|c| c.to_digit(16).unwrap_or(0)).collect();
        let (r, g, b, a) = match d.len() {
            3 => (d[0] * 17, d[1] * 17, d[2] * 17, 255),
            4 => (d[0] * 17, d[1] * 17, d[2] * 17, d[3] * 17),
            6 => (d[0] * 16 + d[1], d[2] * 16 + d[3], d[4] * 16 + d[5], 255),
            8 => (d[0] * 16 + d[1], d[2] * 16 + d[3], d[4] * 16 + d[5], d[6] * 16 + d[7]),
            _ => return None,
        };
        Some(Color { r: r as f64 / 255.0, g: g as f64 / 255.0, b: b as f64 / 255.0, a: a as f64 / 255.0 })
    }

    #[methods]
    impl Color {
        #[constant(name = "RED")]
        const RED: Color = rgb(1.0, 0.0, 0.0);
        #[constant(name = "GREEN")]
        const GREEN: Color = rgb(0.0, 1.0, 0.0);
        #[constant(name = "BLUE")]
        const BLUE: Color = rgb(0.0, 0.0, 1.0);
        #[constant(name = "WHITE")]
        const WHITE: Color = rgb(1.0, 1.0, 1.0);
        #[constant(name = "BLACK")]
        const BLACK: Color = rgb(0.0, 0.0, 0.0);
        #[constant(name = "YELLOW")]
        const YELLOW: Color = rgb(1.0, 1.0, 0.0);
        #[constant(name = "TRANSPARENT")]
        const TRANSPARENT: Color = Color { r: 1.0, g: 1.0, b: 1.0, a: 0.0 };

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
            format!("({}, {}, {}, {})", real(self.r), real(self.g), real(self.b), real(self.a))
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
            let c = |x: f64| format!("{:02x}", (x.clamp(0.0, 1.0) * 255.0).round() as u8);
            let mut s = c(self.r) + &c(self.g) + &c(self.b);
            if with_alpha {
                s += &c(self.a);
            }
            s
        }
        fn inverted(&self) -> Color {
            Color { r: 1.0 - self.r, g: 1.0 - self.g, b: 1.0 - self.b, a: self.a }
        }
        fn lerp(&self, to: &Color, weight: f64) -> Color {
            let l = |a: f64, b: f64| a + (b - a) * weight;
            Color { r: l(self.r, to.r), g: l(self.g, to.g), b: l(self.b, to.b), a: l(self.a, to.a) }
        }
        fn is_equal_approx(&self, to: &Color) -> bool {
            approx(self.r, to.r) && approx(self.g, to.g) && approx(self.b, to.b) && approx(self.a, to.a)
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
            format!("[N: {}, D: {}]", s3(&self.normal), num(self.d))
        }
        #[proto(eq)]
        fn eq_(&self, o: Either<&Plane, f64>) -> bool {
            matches!(o, Either::Left(v) if v == self)
        }
        #[proto(copy)]
        fn copy_(&self) -> Plane {
            *self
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
            Quaternion { x: 0.0, y: 0.0, z: 0.0, w: 1.0 }
        }
    }

    #[methods]
    impl Quaternion {
        #[constant(name = "IDENTITY")]
        const IDENTITY: Quaternion = Quaternion { x: 0.0, y: 0.0, z: 0.0, w: 1.0 };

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
            format!("({}, {}, {}, {})", num(self.x), num(self.y), num(self.z), num(self.w))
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
            (self.x * self.x + self.y * self.y + self.z * self.z + self.w * self.w).sqrt()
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
            format!("[P: {}, S: {}]", s3(&self.position), s3(&self.size))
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
            self.size.x * self.size.y * self.size.z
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
            Basis { x: v3(1.0, 0.0, 0.0), y: v3(0.0, 1.0, 0.0), z: v3(0.0, 0.0, 1.0) }
        }
    }

    impl Basis {
        fn text(&self) -> String {
            format!("[X: {}, Y: {}, Z: {}]", s3(&self.x), s3(&self.y), s3(&self.z))
        }
    }

    #[methods]
    impl Basis {
        #[constant(name = "IDENTITY")]
        const IDENTITY: Basis = Basis { x: Vector3::new(1.0, 0.0, 0.0), y: Vector3::new(0.0, 1.0, 0.0), z: Vector3::new(0.0, 0.0, 1.0) };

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
            Transform2D { x: v2(1.0, 0.0), y: v2(0.0, 1.0), origin: v2(0.0, 0.0) }
        }
    }

    #[methods]
    impl Transform2D {
        #[constant(name = "IDENTITY")]
        const IDENTITY: Transform2D = Transform2D { x: Vector2::new(1.0, 0.0), y: Vector2::new(0.0, 1.0), origin: Vector2::new(0.0, 0.0) };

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
            format!("[X: {}, Y: {}, O: {}]", s2(&self.x), s2(&self.y), s2(&self.origin))
        }
        #[proto(eq)]
        fn eq_(&self, o: Either<&Transform2D, f64>) -> bool {
            matches!(o, Either::Left(v) if v == self)
        }
        #[proto(copy)]
        fn copy_(&self) -> Transform2D {
            *self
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
        const IDENTITY: Transform3D = Transform3D {
            basis: Basis { x: Vector3::new(1.0, 0.0, 0.0), y: Vector3::new(0.0, 1.0, 0.0), z: Vector3::new(0.0, 0.0, 1.0) },
            origin: Vector3::new(0.0, 0.0, 0.0),
        };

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
            format!("[X: {}, Y: {}, Z: {}, O: {}]", s3(&self.basis.x), s3(&self.basis.y), s3(&self.basis.z), s3(&self.origin))
        }
        #[proto(eq)]
        fn eq_(&self, o: Either<&Transform3D, f64>) -> bool {
            matches!(o, Either::Left(v) if v == self)
        }
        #[proto(copy)]
        fn copy_(&self) -> Transform3D {
            *self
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
            Projection::IDENTITY
        }
    }

    #[methods]
    impl Projection {
        #[constant(name = "IDENTITY")]
        const IDENTITY: Projection = Projection {
            x: Vector4::new(1.0, 0.0, 0.0, 0.0),
            y: Vector4::new(0.0, 1.0, 0.0, 0.0),
            z: Vector4::new(0.0, 0.0, 1.0, 0.0),
            w: Vector4::new(0.0, 0.0, 0.0, 1.0),
        };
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
            format!("[X: {}, Y: {}, Z: {}, W: {}]", s4(&self.x), s4(&self.y), s4(&self.z), s4(&self.w))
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
