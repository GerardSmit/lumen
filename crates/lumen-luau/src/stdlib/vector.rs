//! The `vector` library (`lveclib.cpp`): three f32 components.

use lumen_vm::numeric::Extremum;

use crate::bind::{wrong_type, Luau};
use crate::error::{LResult, LuauError};
use lumen_bind::Host;
use crate::obj::{entry_of, new_entry, new_table};
use crate::ops;
use crate::runtime::Runtime;
use crate::table::Table;
use crate::value::{Value, Vec3};

fn check_vec(v: &Value, argn: usize, fname: &str) -> LResult<Vec3> {
    match v {
        Value::Vector(x) => Ok(*x),
        o => Err(LuauError::rt(format!(
            "invalid argument #{argn} to '{fname}' (vector expected, got {})",
            o.type_name()
        ))),
    }
}

fn sign(v: f32) -> f32 {
    if v > 0.0 {
        1.0
    } else if v < 0.0 {
        -1.0
    } else {
        0.0
    }
}

fn clampf(v: f32, min: f32, max: f32) -> f32 {
    let r = if v < min { min } else { v };
    if r > max {
        max
    } else {
        r
    }
}

fn cross(a: Vec3, b: Vec3) -> [f32; 3] {
    [a.y * b.z - a.z * b.y, a.z * b.x - a.x * b.z, a.x * b.y - a.y * b.x]
}

fn fold(mut v: Vec3, rest: &[Value], fname: &str, op: Extremum) -> LResult<Vec3> {
    for (i, b) in rest.iter().enumerate() {
        let b = check_vec(b, i + 2, fname)?;
        v = v.zip(b, |x, y| op.ordered(x, y));
    }
    Ok(v)
}

/// The vector metatable's `__index` (`vector_index`).
fn vector_index(rt: &mut Runtime, args: &[Value], out: &mut Vec<Value>) -> LResult<()> {
    let this = args.first().unwrap_or_else(|| Luau::absent());
    let &Value::Vector(v) = this else {
        return Err(wrong_type(this, 1, None, "vector", &ops::type_name(rt, this)));
    };
    let k = args.get(1).unwrap_or_else(|| Luau::absent());
    let name = ops::to_str_coerce(k).ok_or_else(|| wrong_type(k, 2, None, "string", &ops::type_name(rt, k)))?;
    if name.len() == 1 {
        let ic = (name[0] | b' ').wrapping_sub(b'x');
        if ic < 3 {
            out.push(Value::Num(v.to_array()[ic as usize] as f64));
            return Ok(());
        }
    }
    Err(LuauError::rt(format!(
        "attempt to index vector with '{}'",
        String::from_utf8_lossy(&name)
    )))
}

#[lumen_bind::module(name = "vector")]
pub mod vector {
    use super::*;

    #[constant(name = "zero")]
    pub const ZERO: Vec3 = Vec3::new(0.0, 0.0, 0.0);
    #[constant(name = "one")]
    pub const ONE: Vec3 = Vec3::new(1.0, 1.0, 1.0);

    #[op(coerce)]
    pub fn create(x: f64, y: f64, #[varargs] rest: &[Value]) -> LResult<Vec3> {
        let z = match rest.first() {
            None => 0.0,
            Some(v) => ops::to_number(v).ok_or_else(|| {
                LuauError::rt(format!(
                    "invalid argument #3 to 'create' (number expected, got {})",
                    v.type_name()
                ))
            })?,
        };
        Ok(Vec3::new(x as f32, y as f32, z as f32))
    }

    #[op(coerce)]
    pub fn magnitude(v: Vec3) -> f64 {
        (v.x * v.x + v.y * v.y + v.z * v.z).sqrt() as f64
    }

    #[op(coerce)]
    pub fn normalize(v: Vec3) -> Vec3 {
        let inv = 1.0 / (v.x * v.x + v.y * v.y + v.z * v.z).sqrt();
        v.map(|c| c * inv)
    }

    #[op(coerce)]
    pub fn cross(a: Vec3, b: Vec3) -> Vec3 {
        Vec3::from_array(super::cross(a, b))
    }

    #[op(coerce)]
    pub fn dot(a: Vec3, b: Vec3) -> f64 {
        (a.x * b.x + a.y * b.y + a.z * b.z) as f64
    }

    #[op(coerce)]
    pub fn angle(a: Vec3, b: Vec3, axis: Option<Vec3>) -> f64 {
        let c = super::cross(a, b);
        let sin_a = ((c[0] * c[0] + c[1] * c[1] + c[2] * c[2]) as f64).sqrt();
        let cos_a = (a.x * b.x + a.y * b.y + a.z * b.z) as f64;
        let mut angle = sin_a.atan2(cos_a);
        if let Some(ax) = axis {
            if c[0] * ax.x + c[1] * ax.y + c[2] * ax.z < 0.0 {
                angle = -angle;
            }
        }
        angle
    }

    #[op(coerce)]
    pub fn floor(v: Vec3) -> Vec3 {
        v.map(f32::floor)
    }

    #[op(coerce)]
    pub fn ceil(v: Vec3) -> Vec3 {
        v.map(f32::ceil)
    }

    #[op(coerce)]
    pub fn abs(v: Vec3) -> Vec3 {
        v.map(f32::abs)
    }

    #[op(coerce)]
    pub fn sign(v: Vec3) -> Vec3 {
        v.map(super::sign)
    }

    #[op(coerce)]
    pub fn clamp(v: Vec3, min: Vec3, max: Vec3) -> LResult<Vec3> {
        for (a, b, c) in [(min.x, max.x, 'x'), (min.y, max.y, 'y'), (min.z, max.z, 'z')] {
            if a.partial_cmp(&b).is_none_or(|o| o.is_gt()) {
                return Err(LuauError::rt(format!(
                    "invalid argument #3 to 'clamp' (max.{c} must be greater than or equal to min.{c})"
                )));
            }
        }
        Ok(Vec3::new(
            clampf(v.x, min.x, max.x),
            clampf(v.y, min.y, max.y),
            clampf(v.z, min.z, max.z),
        ))
    }

    #[op(coerce)]
    pub fn max(v: Vec3, #[varargs] rest: &[Value]) -> LResult<Vec3> {
        fold(v, rest, "max", Extremum::Max)
    }

    #[op(coerce)]
    pub fn min(v: Vec3, #[varargs] rest: &[Value]) -> LResult<Vec3> {
        fold(v, rest, "min", Extremum::Min)
    }

    #[op(coerce)]
    pub fn lerp(a: Vec3, b: Vec3, t: f64) -> Vec3 {
        let t = t as f32;
        a.zip(b, |a, b| if t == 1.0 { b } else { a + (b - a) * t })
    }
}

/// Install `vector` and the vector metatable (component access by name).
pub fn open(rt: &mut Runtime) -> LResult<()> {
    crate::bind::install_module::<vector::Module>(rt, Some("vector"))?;
    let mut mt = Table::new();
    mt.set_str("__index", new_entry("__index", entry_of!(vector_index), Vec::new()));
    mt.readonly = true;
    if let Value::Table(g) = new_table(mt) {
        rt.type_meta[3] = Some(g);
    }
    Ok(())
}
