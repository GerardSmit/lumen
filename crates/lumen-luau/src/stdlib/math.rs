//! The `math` library (`lmathlib.cpp`), with Luau's PCG32 `random` and Perlin `noise`.

use lumen_vm::numeric::Extremum;

use crate::error::{LResult, LuauError};
use crate::ops;
use crate::runtime::{LuauCtx, Runtime};
use crate::value::Value;

const PCG32_INC: u64 = 105;

fn pcg32(state: &mut u64) -> u32 {
    let old = *state;
    *state = old.wrapping_mul(6364136223846793005).wrapping_add(PCG32_INC | 1);
    let xorshifted = (((old >> 18) ^ old) >> 27) as u32;
    let rot = (old >> 59) as u32;
    xorshifted.rotate_right(rot)
}

/// `pcg32_seed`.
pub fn seed(rt: &mut Runtime, seed: u64) {
    let mut s = 0u64;
    pcg32(&mut s);
    s = s.wrapping_add(seed);
    pcg32(&mut s);
    rt.rng = (s, PCG32_INC);
}

fn check_num(v: &Value, argn: usize, fname: &str) -> LResult<f64> {
    ops::to_number(v).ok_or_else(|| {
        LuauError::rt(format!(
            "invalid argument #{argn} to '{fname}' (number expected, got {})",
            v.type_name()
        ))
    })
}

fn min_max(first: f64, rest: &[Value], fname: &str, op: Extremum) -> LResult<f64> {
    let mut r = first;
    for (i, v) in rest.iter().enumerate() {
        let d = check_num(v, i + 2, fname)?;
        r = op.ordered(r, d);
    }
    Ok(r)
}

const PERLIN_HASH: [u8; 257] = [
    151, 160, 137, 91, 90, 15, 131, 13, 201, 95, 96, 53, 194, 233, 7, 225, 140, 36, 103, 30, 69,
    142, 8, 99, 37, 240, 21, 10, 23, 190, 6, 148, 247, 120, 234, 75, 0, 26, 197, 62, 94, 252, 219,
    203, 117, 35, 11, 32, 57, 177, 33, 88, 237, 149, 56, 87, 174, 20, 125, 136, 171, 168, 68, 175,
    74, 165, 71, 134, 139, 48, 27, 166, 77, 146, 158, 231, 83, 111, 229, 122, 60, 211, 133, 230,
    220, 105, 92, 41, 55, 46, 245, 40, 244, 102, 143, 54, 65, 25, 63, 161, 1, 216, 80, 73, 209, 76,
    132, 187, 208, 89, 18, 169, 200, 196, 135, 130, 116, 188, 159, 86, 164, 100, 109, 198, 173,
    186, 3, 64, 52, 217, 226, 250, 124, 123, 5, 202, 38, 147, 118, 126, 255, 82, 85, 212, 207, 206,
    59, 227, 47, 16, 58, 17, 182, 189, 28, 42, 223, 183, 170, 213, 119, 248, 152, 2, 44, 154, 163,
    70, 221, 153, 101, 155, 167, 43, 172, 9, 129, 22, 39, 253, 19, 98, 108, 110, 79, 113, 224, 232,
    178, 185, 112, 104, 218, 246, 97, 228, 251, 34, 242, 193, 238, 210, 144, 12, 191, 179, 162,
    241, 81, 51, 145, 235, 249, 14, 239, 107, 49, 192, 214, 31, 181, 199, 106, 157, 184, 84, 204,
    176, 115, 121, 50, 45, 127, 4, 150, 254, 138, 236, 205, 93, 222, 114, 67, 29, 24, 72, 243, 141,
    128, 195, 78, 66, 215, 61, 156, 180, 151,
];

const PERLIN_GRAD: [[f32; 3]; 16] = [
    [1., 1., 0.],
    [-1., 1., 0.],
    [1., -1., 0.],
    [-1., -1., 0.],
    [1., 0., 1.],
    [-1., 0., 1.],
    [1., 0., -1.],
    [-1., 0., -1.],
    [0., 1., 1.],
    [0., -1., 1.],
    [0., 1., -1.],
    [0., -1., -1.],
    [1., 1., 0.],
    [0., -1., 1.],
    [-1., 1., 0.],
    [0., -1., -1.],
];

fn fade(t: f32) -> f32 {
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}

fn lerp(t: f32, a: f32, b: f32) -> f32 {
    a + t * (b - a)
}

fn grad(hash: u8, x: f32, y: f32, z: f32) -> f32 {
    let g = PERLIN_GRAD[(hash & 15) as usize];
    g[0] * x + g[1] * y + g[2] * z
}

fn perlin(x: f32, y: f32, z: f32) -> f32 {
    let (xf0, yf0, zf0) = (x.floor(), y.floor(), z.floor());
    let xi = (xf0 as i32 & 255) as usize;
    let yi = (yf0 as i32 & 255) as usize;
    let zi = (zf0 as i32 & 255) as usize;
    let (xf, yf, zf) = (x - xf0, y - yf0, z - zf0);
    let (u, v, w) = (fade(xf), fade(yf), fade(zf));
    let p = &PERLIN_HASH;
    let a = (p[xi] as usize + yi) & 255;
    let aa = (p[a] as usize + zi) & 255;
    let ab = (p[a + 1] as usize + zi) & 255;
    let b = (p[xi + 1] as usize + yi) & 255;
    let ba = (p[b] as usize + zi) & 255;
    let bb = (p[b + 1] as usize + zi) & 255;
    let la = lerp(u, grad(p[aa], xf, yf, zf), grad(p[ba], xf - 1., yf, zf));
    let lb = lerp(u, grad(p[ab], xf, yf - 1., zf), grad(p[bb], xf - 1., yf - 1., zf));
    let la1 = lerp(u, grad(p[aa + 1], xf, yf, zf - 1.), grad(p[ba + 1], xf - 1., yf, zf - 1.));
    let lb1 = lerp(
        u,
        grad(p[ab + 1], xf, yf - 1., zf - 1.),
        grad(p[bb + 1], xf - 1., yf - 1., zf - 1.),
    );
    lerp(w, lerp(v, la, lb), lerp(v, la1, lb1))
}

/// `frexp`: mantissa in [0.5, 1) and exponent.
fn frexp(x: f64) -> (f64, i32) {
    if x == 0.0 || !x.is_finite() {
        return (x, 0);
    }
    let bits = x.to_bits();
    let exp = ((bits >> 52) & 0x7ff) as i32;
    if exp == 0 {
        let (m, e) = frexp(x * f64::from_bits(0x4350_0000_0000_0000));
        return (m, e - 54);
    }
    let m = f64::from_bits((bits & !(0x7ffu64 << 52)) | (1022u64 << 52));
    (m, exp - 1022)
}

fn ldexp(x: f64, e: i32) -> f64 {
    let mut x = x;
    let mut e = e;
    while e > 1000 {
        x *= 2f64.powi(1000);
        e -= 1000;
    }
    while e < -1000 {
        x *= 2f64.powi(-1000);
        e += 1000;
    }
    x * 2f64.powi(e)
}

#[lumen_bind::module(name = "math")]
pub mod math {
    use super::*;

    #[constant(name = "pi")]
    pub const PI: f64 = std::f64::consts::PI;
    #[constant(name = "huge")]
    pub const HUGE: f64 = f64::INFINITY;
    #[constant(name = "nan")]
    pub const NAN: f64 = f64::NAN;
    #[constant(name = "e")]
    pub const E: f64 = std::f64::consts::E;
    #[constant(name = "phi")]
    pub const PHI: f64 = 1.618_033_988_749_895;
    #[constant(name = "sqrt2")]
    pub const SQRT2: f64 = std::f64::consts::SQRT_2;
    #[constant(name = "tau")]
    pub const TAU: f64 = std::f64::consts::TAU;

    #[op(coerce)]
    pub fn abs(x: f64) -> f64 {
        x.abs()
    }
    #[op(coerce)]
    pub fn sin(x: f64) -> f64 {
        x.sin()
    }
    #[op(coerce)]
    pub fn sinh(x: f64) -> f64 {
        x.sinh()
    }
    #[op(coerce)]
    pub fn cos(x: f64) -> f64 {
        x.cos()
    }
    #[op(coerce)]
    pub fn cosh(x: f64) -> f64 {
        x.cosh()
    }
    #[op(coerce)]
    pub fn tan(x: f64) -> f64 {
        x.tan()
    }
    #[op(coerce)]
    pub fn tanh(x: f64) -> f64 {
        x.tanh()
    }
    #[op(coerce)]
    pub fn asin(x: f64) -> f64 {
        x.asin()
    }
    #[op(coerce)]
    pub fn acos(x: f64) -> f64 {
        x.acos()
    }
    #[op(coerce)]
    pub fn atan(x: f64) -> f64 {
        x.atan()
    }
    #[op(coerce)]
    pub fn atan2(y: f64, x: f64) -> f64 {
        y.atan2(x)
    }
    #[op(coerce)]
    pub fn ceil(x: f64) -> f64 {
        x.ceil()
    }
    #[op(coerce)]
    pub fn floor(x: f64) -> f64 {
        x.floor()
    }
    #[op(coerce)]
    pub fn fmod(a: f64, b: f64) -> f64 {
        lumen_common::float::fmod(a, b)
    }
    #[op(coerce)]
    pub fn modf(x: f64) -> (f64, f64) {
        if x.is_infinite() {
            return (x, 0.0f64.copysign(x));
        }
        let ip = x.trunc();
        (ip, x - ip)
    }
    #[op(coerce)]
    pub fn sqrt(x: f64) -> f64 {
        x.sqrt()
    }
    #[op(coerce)]
    pub fn pow(a: f64, b: f64) -> f64 {
        a.powf(b)
    }
    #[op(coerce)]
    pub fn log(x: f64, base: Option<f64>) -> f64 {
        match base {
            None => x.ln(),
            Some(2.0) => x.log2(),
            Some(10.0) => x.log10(),
            Some(b) => x.ln() / b.ln(),
        }
    }
    #[op(coerce)]
    pub fn log10(x: f64) -> f64 {
        x.log10()
    }
    #[op(coerce)]
    pub fn exp(x: f64) -> f64 {
        x.exp()
    }
    #[op(coerce)]
    pub fn deg(x: f64) -> f64 {
        x / (std::f64::consts::PI / 180.0)
    }
    #[op(coerce)]
    pub fn rad(x: f64) -> f64 {
        x * (std::f64::consts::PI / 180.0)
    }
    #[op(coerce)]
    pub fn frexp(x: f64) -> (f64, f64) {
        let (m, e) = super::frexp(x);
        (m, e as f64)
    }
    #[op(coerce)]
    pub fn ldexp(x: f64, e: i32) -> f64 {
        super::ldexp(x, e)
    }
    #[op(coerce)]
    pub fn min(x: f64, #[varargs] rest: &[Value]) -> LResult<f64> {
        min_max(x, rest, "min", Extremum::Min)
    }
    #[op(coerce)]
    pub fn max(x: f64, #[varargs] rest: &[Value]) -> LResult<f64> {
        min_max(x, rest, "max", Extremum::Max)
    }

    #[op(coerce)]
    pub fn random(rt: &mut LuauCtx, #[varargs] args: &[Value]) -> LResult<f64> {
        let state = &mut rt.rng.0;
        let int = |v: &Value, n: usize| -> LResult<i32> {
            check_num(v, n, "random").map(|d| (d.trunc() as i64).clamp(i32::MIN as i64, i32::MAX as i64) as i32)
        };
        match args.len() {
            0 => {
                let rl = pcg32(state) as u64;
                let rh = pcg32(state) as u64;
                Ok((rl | rh << 32) as f64 * 2f64.powi(-64))
            }
            1 => {
                let u = int(&args[0], 1)?;
                if u < 1 {
                    return Err(LuauError::rt("invalid argument #1 to 'random' (interval is empty)"));
                }
                let x = u as u64 * pcg32(state) as u64;
                Ok((1 + (x >> 32) as i64) as f64)
            }
            2 => {
                let l = int(&args[0], 1)?;
                let u = int(&args[1], 2)?;
                if l > u {
                    return Err(LuauError::rt("invalid argument #2 to 'random' (interval is empty)"));
                }
                let ul = (u as u32).wrapping_sub(l as u32);
                if ul == u32::MAX {
                    return Err(LuauError::rt("invalid argument #2 to 'random' (interval is too large)"));
                }
                let x = (ul as u64 + 1) * pcg32(state) as u64;
                Ok((l as i64 + (x >> 32) as i64) as i32 as f64)
            }
            _ => Err(LuauError::rt("wrong number of arguments")),
        }
    }

    #[op(coerce)]
    pub fn randomseed(rt: &mut LuauCtx, seed: i32) {
        super::seed(rt, seed as i64 as u64);
    }

    #[op(coerce)]
    pub fn noise(x: f64, y: Option<f64>, z: Option<f64>) -> f64 {
        let (x, y, z) = (x % 256.0, y.unwrap_or(0.0) % 256.0, z.unwrap_or(0.0) % 256.0);
        perlin(x as f32, y as f32, z as f32) as f64
    }

    #[op(coerce)]
    pub fn clamp(v: f64, min: f64, max: f64) -> LResult<f64> {
        if min.partial_cmp(&max).is_none_or(|o| o.is_gt()) {
            return Err(LuauError::rt(
                "invalid argument #3 to 'clamp' (max must be greater than or equal to min)",
            ));
        }
        let r = if v < min { min } else { v };
        Ok(if r > max { max } else { r })
    }

    #[op(coerce)]
    pub fn sign(v: f64) -> f64 {
        if v > 0.0 {
            1.0
        } else if v < 0.0 {
            -1.0
        } else {
            0.0
        }
    }

    #[op(coerce)]
    pub fn round(v: f64) -> f64 {
        v.round()
    }

    #[op(coerce)]
    pub fn map(x: f64, inmin: f64, inmax: f64, outmin: f64, outmax: f64) -> f64 {
        outmin + (x - inmin) * (outmax - outmin) / (inmax - inmin)
    }

    #[op(coerce)]
    pub fn lerp(a: f64, b: f64, t: f64) -> f64 {
        if t == 1.0 {
            b
        } else {
            a + (b - a) * t
        }
    }

    #[op(coerce)]
    pub fn isnan(x: f64) -> bool {
        x.is_nan()
    }
    #[op(coerce)]
    pub fn isinf(x: f64) -> bool {
        x.is_infinite()
    }
    #[op(coerce)]
    pub fn isfinite(x: f64) -> bool {
        x.is_finite()
    }
}

/// Install `math`, seeded like Luau (address, time and clock mixed).
pub fn open(rt: &mut Runtime) -> LResult<()> {
    crate::bind::install_module::<math::Module>(rt, Some("math"))?;
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    let addr = rt as *const Runtime as u64;
    seed(rt, t ^ addr);
    Ok(())
}
