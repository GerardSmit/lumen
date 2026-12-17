//! The userdata types of upstream's test host (`Conformance.test.cpp`): `int64`, `vec2` and
//! `vertex`, as `lumen_bind` classes. Their metatables (`__index` / `__newindex` from
//! `getitem` / `setitem`, the arithmetic and comparison metamethods, `__type`) are what the
//! C++ host builds by hand.

use lumen_bind::Host;
use lumen_luau::bind::Luau;
use lumen_luau::error::{LResult, LuauError};
use lumen_luau::obj::{table, ObjKind};
use lumen_luau::value::Vec3;
use lumen_luau::{LuauCtx, Value};

fn userdata<T: Copy + 'static>(v: &Value) -> Option<T> {
    let Value::Userdata(g) = v else { return None };
    match &g.borrow().kind {
        ObjKind::Userdata(u) => u.data.downcast_ref::<T>().copied(),
        _ => None,
    }
}

#[lumen_bind::module(name = "hostudata")]
pub mod hostudata {
    use super::*;

    /// `kInt64Tag`'s type: a 64-bit integer with its own arithmetic.
    #[class(name = "int64")]
    #[derive(Clone, Copy)]
    pub struct Int64(i64);

    fn get_i64(v: &Value) -> LResult<i64> {
        if let Some(Int64(n)) = userdata::<Int64>(v) {
            return Ok(n);
        }
        match v {
            Value::Num(n) => Ok(*n as i64),
            o => Err(LuauError::rt(format!("invalid argument #1 (int64 expected, got {})", o.type_name()))),
        }
    }

    #[methods]
    impl Int64 {
        #[constructor]
        fn new(v: f64) -> Int64 {
            Int64(v as i64)
        }
        #[proto(getitem)]
        fn index(&self, key: &str) -> LResult<Value> {
            match key {
                "value" => Ok(Value::Num(self.0 as f64)),
                k => Err(LuauError::rt(format!("unknown field {k}"))),
            }
        }
        #[proto(setitem)]
        fn newindex(&mut self, key: &str, value: f64) -> LResult<()> {
            match key {
                "value" => {
                    self.0 = value as i64;
                    Ok(())
                }
                k => Err(LuauError::rt(format!("unknown field {k}"))),
            }
        }
        #[proto(eq)]
        fn eq(&self, other: &Value) -> LResult<bool> {
            Ok(self.0 == get_i64(other)?)
        }
        #[proto(lt)]
        fn lt(&self, other: &Value) -> LResult<bool> {
            Ok(self.0 < get_i64(other)?)
        }
        #[proto(le)]
        fn le(&self, other: &Value) -> LResult<bool> {
            Ok(self.0 <= get_i64(other)?)
        }
        #[proto(add)]
        fn add(&self, other: &Value) -> LResult<Int64> {
            Ok(Int64(self.0.wrapping_add(get_i64(other)?)))
        }
        #[proto(sub)]
        fn sub(&self, other: &Value) -> LResult<Int64> {
            Ok(Int64(self.0.wrapping_sub(get_i64(other)?)))
        }
        #[proto(mul)]
        fn mul(&self, other: &Value) -> LResult<Int64> {
            Ok(Int64(self.0.wrapping_mul(get_i64(other)?)))
        }
        /// Truncates, where `//` floors.
        #[proto(truediv)]
        fn div(&self, other: &Value) -> LResult<Int64> {
            match get_i64(other)? {
                0 => Err(LuauError::rt("division by zero")),
                b => Ok(Int64(self.0.wrapping_div(b))),
            }
        }
        #[proto(floordiv)]
        fn idiv(&self, other: &Value) -> LResult<Int64> {
            Ok(Int64(((self.0 as f64) / (get_i64(other)? as f64)).floor() as i64))
        }
        #[proto(mod)]
        fn rem(&self, other: &Value) -> LResult<Int64> {
            match get_i64(other)? {
                0 => Err(LuauError::rt("division by zero")),
                b => Ok(Int64(self.0.wrapping_rem(b))),
            }
        }
        #[proto(pow)]
        fn pow(&self, other: &Value) -> LResult<Int64> {
            Ok(Int64((self.0 as f64).powf(get_i64(other)? as f64) as i64))
        }
        #[proto(neg)]
        fn neg(&self) -> Int64 {
            Int64(self.0.wrapping_neg())
        }
        #[proto(repr)]
        fn repr(&self) -> String {
            self.0.to_string()
        }
    }

    #[class(name = "vec2")]
    #[derive(Clone, Copy)]
    pub struct Vec2 {
        x: f32,
        y: f32,
    }

    /// The components of a `vec2` userdata.
    #[cfg(feature = "jit")]
    pub fn vec2_of(v: &Value) -> Option<(f32, f32)> {
        userdata::<Vec2>(v).map(|p| (p.x, p.y))
    }

    #[cfg(feature = "jit")]
    pub fn new_vec2(rt: &mut LuauCtx, x: f32, y: f32) -> LResult<Value> {
        Luau::new_instance(rt, Vec2 { x, y })
    }

    #[methods]
    impl Vec2 {
        #[constructor]
        fn new(x: f64, y: f64) -> Vec2 {
            Vec2 { x: x as f32, y: y as f32 }
        }
        #[proto(getitem)]
        fn index(&self, rt: &mut LuauCtx, key: &str) -> LResult<Value> {
            Ok(match key {
                "X" => Value::Num(self.x as f64),
                "Y" => Value::Num(self.y as f64),
                "Magnitude" => Value::Num((self.x * self.x + self.y * self.y).sqrt() as f64),
                "Unit" => {
                    let inv = 1.0 / (self.x * self.x + self.y * self.y).sqrt();
                    Luau::new_instance(rt, Vec2 { x: self.x * inv, y: self.y * inv })?
                }
                "sizeof" => Value::Num(std::mem::size_of::<Vec2>() as f64),
                k => return Err(LuauError::rt(format!("{k} is not a valid member of vector"))),
            })
        }
        #[proto(setitem)]
        fn newindex(&mut self, key: &str, value: f64) -> LResult<()> {
            match key {
                "X" => self.x = value as f32,
                "Y" => self.y = value as f32,
                k => return Err(LuauError::rt(format!("{k} is not a writable member of vec2"))),
            }
            Ok(())
        }
        #[method(name = "Dot")]
        fn dot(&self, b: &Vec2) -> f64 {
            (self.x * b.x + self.y * b.y) as f64
        }
        #[method(name = "Min")]
        fn min(&self, b: &Vec2) -> Vec2 {
            Vec2 { x: self.x.min(b.x), y: self.y.min(b.y) }
        }
        #[method(name = "Clone")]
        fn duplicate(&self) -> Vec2 {
            *self
        }
        /// Runs the global `reenterCallback` (protected), then returns `x + y`.
        #[method(name = "Reenter")]
        fn reenter(&self, rt: &mut LuauCtx) -> LResult<f64> {
            let f = rt.get_global("reenterCallback");
            if !matches!(f, Value::Function(_)) {
                return Err(LuauError::rt("reenterCallback is not a function"));
            }
            let _ = rt.call(&f, &[]);
            Ok((self.x + self.y) as f64)
        }
        /// The argument count (the receiver included, as the C function sees its stack) and 42.
        #[method(name = "Results")]
        fn results(&self, #[varargs] rest: &[Value]) -> (i64, i64) {
            (rest.len() as i64 + 1, 42)
        }
        #[method(name = "Yield")]
        fn yield_(&self, rt: &mut LuauCtx) -> f64 {
            rt.request_yield();
            55.0
        }
        #[proto(add)]
        fn add(&self, b: &Vec2) -> Vec2 {
            Vec2 { x: self.x + b.x, y: self.y + b.y }
        }
        #[proto(sub)]
        fn sub(&self, b: &Vec2) -> Vec2 {
            Vec2 { x: self.x - b.x, y: self.y - b.y }
        }
        #[proto(mul)]
        fn mul(&self, b: &Vec2) -> Vec2 {
            Vec2 { x: self.x * b.x, y: self.y * b.y }
        }
        #[proto(truediv)]
        fn div(&self, b: &Vec2) -> Vec2 {
            Vec2 { x: self.x / b.x, y: self.y / b.y }
        }
        #[proto(neg)]
        fn neg(&self) -> Vec2 {
            Vec2 { x: -self.x, y: -self.y }
        }
    }

    #[class(name = "vertex")]
    #[derive(Clone, Copy)]
    pub struct Vertex {
        pos: [f32; 3],
        normal: [f32; 3],
        uv: [f32; 2],
    }

    fn vector_arg(v: &Value) -> LResult<Vec3> {
        match v {
            Value::Vector(v) => Ok(*v),
            o => Err(LuauError::rt(format!("invalid argument #3 (vector expected, got {})", o.type_name()))),
        }
    }

    #[methods]
    impl Vertex {
        #[constructor]
        fn new(pos: Vec3, normal: Vec3, uv: &Vec2) -> Vertex {
            Vertex { pos: pos.to_array(), normal: normal.to_array(), uv: [uv.x, uv.y] }
        }
        #[proto(getitem)]
        fn index(&self, rt: &mut LuauCtx, key: &str) -> LResult<Value> {
            Ok(match key {
                "pos" => Value::Vector(Vec3::from_array(self.pos)),
                "normal" => Value::Vector(Vec3::from_array(self.normal)),
                "uv" => Luau::new_instance(rt, Vec2 { x: self.uv[0], y: self.uv[1] })?,
                "sizeof" => Value::Num(std::mem::size_of::<Vertex>() as f64),
                k => return Err(LuauError::rt(format!("{k} is not a valid member of vertex"))),
            })
        }
        #[proto(setitem)]
        fn newindex(&mut self, key: &str, value: &Value) -> LResult<()> {
            match key {
                "pos" => self.pos = vector_arg(value)?.to_array(),
                "normal" => self.normal = vector_arg(value)?.to_array(),
                "uv" => {
                    let Some(Vec2 { x, y }) = userdata::<Vec2>(value) else {
                        return Err(LuauError::rt(format!(
                            "invalid argument #3 (vec2 expected, got {})",
                            value.type_name()
                        )));
                    };
                    self.uv = [x, y];
                }
                k => return Err(LuauError::rt(format!("{k} is not a writable member of vertex"))),
            }
            Ok(())
        }
        #[method(name = "Clone")]
        fn duplicate(&self) -> Vertex {
            *self
        }
    }
}

/// The module installed, then the constructors as globals (`int64`, `vec2`, `vertex`).
pub fn install(rt: &mut lumen_luau::Runtime, globals: &[(&str, &str)]) {
    let m = lumen_luau::bind::install_module::<hostudata::Module>(rt, Some("hostudata")).expect("userdata classes");
    rt.set_global("hostudata", Value::Nil);
    let Value::Table(m) = m else { return };
    for (global, class) in globals {
        if let Value::Table(c) = table(&m).get_str(class.as_bytes()) {
            let ctor = table(&c).get_str(b"new");
            rt.set_global(global, ctor);
        }
    }
}

/// The members `NativeAtomicCalls` lowers to atomic calls for a `vec2`-typed parameter
/// (`atomicOpsUserdataAccess`): native code only, the VM has no such members. `GcGatedDenied`'s
/// gate declines, so the read falls back to the VM's (which raises).
#[cfg(feature = "jit")]
pub fn atomic_access(rt: &mut LuauCtx, ty: &str, obj: &Value, key: &[u8]) -> Option<LResult<Value>> {
    const CTX_ADDEND: f64 = 1000.0;
    if ty != "vec2" {
        return None;
    }
    let (x, y) = hostudata::vec2_of(obj)?;
    Some(Ok(match key {
        b"NoGcNum" => Value::Num(x as f64 + CTX_ADDEND),
        b"NoGcInt" => Value::Bool(x > 0.0),
        b"NoGcVec" => Value::Vector(Vec3::new(x, y, x + y)),
        b"NoGcBoxed" => return Some(hostudata::new_vec2(rt, x * 2.0, y * 2.0)),
        b"GcStr" => Value::str("vec2!"),
        b"GcGated" => Value::Num(x as f64),
        _ => return None,
    }))
}
