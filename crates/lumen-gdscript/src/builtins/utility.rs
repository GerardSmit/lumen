//! `@GlobalScope` and `@GDScript` utility functions.

use crate::ops::{self, err, R};
use crate::runtime::{GdCtx, Runtime};
use crate::value::{vt, Value};

fn join(rt: &mut Runtime, args: &[Value], sep: &str) -> String {
    let mut s = String::new();
    for (i, a) in args.iter().enumerate() {
        if i > 0 {
            s.push_str(sep);
        }
        s.push_str(&ops::stringify(rt, a));
    }
    s
}

fn num(v: &Value, f: &str, arg: &str) -> R<f64> {
    v.as_f64().ok_or_else(|| err(format!("Error calling utility function \"{f}()\": Argument \"{arg}\" must be \"int\" or \"float\".")))
}

/// Applies a float function to numbers (keeping ints where Godot does) and to host vectors
/// component-wise through their method of the same name.
fn math1(rt: &mut Runtime, name: &str, x: &Value, fi: fn(i64) -> i64, ff: fn(f64) -> f64) -> R<Value> {
    match x {
        Value::Int(i) => Ok(Value::Int(fi(*i))),
        Value::Float(f) => Ok(Value::Float(ff(*f))),
        Value::Host(_) => match crate::bind::host_method(x, name) {
            Some(m) => rt.call_fn(&m, std::slice::from_ref(x)),
            None => Err(vec_arg_error(name)),
        },
        _ => Err(vec_arg_error(name)),
    }
}

fn vec_arg_error(name: &str) -> Value {
    err(format!(
        "Error calling utility function \"{name}()\": Argument \"x\" must be \"int\", \"float\", \"Vector2\", \"Vector2i\", \"Vector3\", \"Vector3i\", \"Vector4\", or \"Vector4i\"."
    ))
}

/// Godot's Xorshift-free stand-in: a PCG step (deterministic per runtime).
fn next_rand(rt: &mut Runtime) -> u32 {
    let old = rt.rng;
    rt.rng = old.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
    let x = (((old >> 18) ^ old) >> 27) as u32;
    let r = (old >> 59) as u32;
    x.rotate_right(r)
}

fn snapped(x: f64, step: f64) -> f64 {
    if step != 0.0 {
        (x / step + 0.5).floor() * step
    } else {
        x
    }
}

fn posmod(a: i64, b: i64) -> i64 {
    let v = a % b;
    if (v < 0 && b > 0) || (v > 0 && b < 0) {
        v + b
    } else {
        v
    }
}

fn fposmod(a: f64, b: f64) -> f64 {
    let v = a % b;
    if (v < 0.0 && b > 0.0) || (v > 0.0 && b < 0.0) {
        v + b
    } else {
        v
    }
}

#[lumen_bind::module(name = "gd_utility")]
pub mod gd_utility {
    use super::*;

    #[op]
    pub fn print(rt: &mut GdCtx, #[varargs] args: &[Value]) {
        let s = join(rt, args, "");
        rt.print_line(&s);
    }

    #[op]
    pub fn print_rich(rt: &mut GdCtx, #[varargs] args: &[Value]) {
        let s = join(rt, args, "");
        rt.print_line(&s);
    }

    #[op]
    pub fn print_verbose(_rt: &mut GdCtx, #[varargs] _args: &[Value]) {}

    #[op]
    pub fn prints(rt: &mut GdCtx, #[varargs] args: &[Value]) {
        let s = join(rt, args, " ");
        rt.print_line(&s);
    }

    #[op]
    pub fn printt(rt: &mut GdCtx, #[varargs] args: &[Value]) {
        let s = join(rt, args, "\t");
        rt.print_line(&s);
    }

    #[op]
    pub fn printraw(rt: &mut GdCtx, #[varargs] args: &[Value]) {
        let s = join(rt, args, "");
        rt.print_raw(&s);
    }

    #[op]
    pub fn printerr(rt: &mut GdCtx, #[varargs] args: &[Value]) {
        let s = join(rt, args, "");
        rt.print_err(&s);
    }

    #[op]
    pub fn push_error(rt: &mut GdCtx, #[varargs] args: &[Value]) {
        let s = join(rt, args, "");
        rt.engine_error(&s, None);
    }

    #[op]
    pub fn push_warning(rt: &mut GdCtx, #[varargs] args: &[Value]) {
        let s = join(rt, args, "");
        rt.engine_warning(&s);
    }

    #[op]
    pub fn str(rt: &mut GdCtx, #[varargs] args: &[Value]) -> String {
        join(rt, args, "")
    }

    #[op]
    pub fn len(var: &Value) -> R<i64> {
        Ok(match var {
            Value::Str(s) | Value::StrName(s) | Value::NodePath(s) => s.chars().count() as i64,
            Value::Array(g) => ops::with_array(g, |a| a.items.len() as i64),
            Value::Dict(g) => ops::with_dict(g, |d| d.map.len() as i64),
            Value::Packed(g) => ops::with_packed(g, |p| p.len() as i64),
            v => return Err(err(format!("Error calling GDScript utility function \"len()\": Value of type '{}' can't provide a length.", ops::type_name(v)))),
        })
    }

    #[op]
    pub fn range(#[varargs] args: &[Value]) -> R<Value> {
        let mut v = [0i64; 3];
        if args.is_empty() || args.len() > 3 {
            return Err(err(format!("Invalid call to function 'range' in base 'GDScript'. Expected 1 to 3 arguments.")));
        }
        for (k, a) in args.iter().enumerate() {
            v[k] = match a {
                Value::Int(i) => *i,
                Value::Float(f) => *f as i64,
                Value::Bool(b) => *b as i64,
                o => {
                    return Err(err(format!(
                        "Error calling GDScript utility function \"range()\": Argument {} must be \"int\" or \"float\" but is \"{}\".",
                        k + 1,
                        o.variant_name()
                    )))
                }
            };
        }
        let (start, end, step) = match args.len() {
            1 => (0, v[0], 1),
            2 => (v[0], v[1], 1),
            _ => (v[0], v[1], v[2]),
        };
        if step == 0 {
            return Err(err("Error calling GDScript utility function \"range()\": Step argument is zero!"));
        }
        let mut out = Vec::new();
        let mut i = start;
        while (step > 0 && i < end) || (step < 0 && i > end) {
            out.push(Value::Int(i));
            i += step;
        }
        Ok(ops::new_array(out, None))
    }

    #[op(name = "typeof")]
    pub fn typeof_(var: &Value) -> i64 {
        var.type_id()
    }

    #[op]
    pub fn type_string(ty: i64) -> R<String> {
        vt::NAMES.get(ty as usize).map(|s| s.to_string()).ok_or_else(|| err(format!("Invalid type id {ty}.")))
    }

    #[op]
    pub fn type_exists(ty: &str) -> bool {
        vt::by_name(ty).is_some()
    }

    #[op]
    pub fn abs(rt: &mut GdCtx, x: &Value) -> R<Value> {
        math1(rt, "abs", x, i64::wrapping_abs, f64::abs)
    }
    #[op]
    pub fn absi(x: i64) -> i64 {
        x.wrapping_abs()
    }
    #[op]
    pub fn absf(x: f64) -> f64 {
        x.abs()
    }
    #[op]
    pub fn sign(rt: &mut GdCtx, x: &Value) -> R<Value> {
        math1(rt, "sign", x, i64::signum, |f| if f > 0.0 { 1.0 } else if f < 0.0 { -1.0 } else { 0.0 })
    }
    #[op]
    pub fn signi(x: i64) -> i64 {
        x.signum()
    }
    #[op]
    pub fn signf(x: f64) -> f64 {
        if x > 0.0 {
            1.0
        } else if x < 0.0 {
            -1.0
        } else {
            0.0
        }
    }
    #[op]
    pub fn floor(rt: &mut GdCtx, x: &Value) -> R<Value> {
        math1(rt, "floor", x, |i| i, f64::floor)
    }
    #[op]
    pub fn floorf(x: f64) -> f64 {
        x.floor()
    }
    #[op]
    pub fn floori(x: f64) -> i64 {
        x.floor() as i64
    }
    #[op]
    pub fn ceil(rt: &mut GdCtx, x: &Value) -> R<Value> {
        math1(rt, "ceil", x, |i| i, f64::ceil)
    }
    #[op]
    pub fn ceilf(x: f64) -> f64 {
        x.ceil()
    }
    #[op]
    pub fn ceili(x: f64) -> i64 {
        x.ceil() as i64
    }
    #[op]
    pub fn round(rt: &mut GdCtx, x: &Value) -> R<Value> {
        math1(rt, "round", x, |i| i, f64::round)
    }
    #[op]
    pub fn roundf(x: f64) -> f64 {
        x.round()
    }
    #[op]
    pub fn roundi(x: f64) -> i64 {
        x.round() as i64
    }
    #[op]
    pub fn sqrt(x: f64) -> f64 {
        x.sqrt()
    }
    #[op]
    pub fn pow(base: f64, exp: f64) -> f64 {
        base.powf(exp)
    }
    #[op]
    pub fn exp(x: f64) -> f64 {
        x.exp()
    }
    #[op]
    pub fn log(x: f64) -> f64 {
        x.ln()
    }
    #[op]
    pub fn sin(x: f64) -> f64 {
        x.sin()
    }
    #[op]
    pub fn cos(x: f64) -> f64 {
        x.cos()
    }
    #[op]
    pub fn tan(x: f64) -> f64 {
        x.tan()
    }
    #[op]
    pub fn sinh(x: f64) -> f64 {
        x.sinh()
    }
    #[op]
    pub fn cosh(x: f64) -> f64 {
        x.cosh()
    }
    #[op]
    pub fn tanh(x: f64) -> f64 {
        x.tanh()
    }
    #[op]
    pub fn asin(x: f64) -> f64 {
        x.clamp(-1.0, 1.0).asin()
    }
    #[op]
    pub fn acos(x: f64) -> f64 {
        x.clamp(-1.0, 1.0).acos()
    }
    #[op]
    pub fn atan(x: f64) -> f64 {
        x.atan()
    }
    #[op]
    pub fn atan2(y: f64, x: f64) -> f64 {
        y.atan2(x)
    }
    #[op]
    pub fn fmod(x: f64, y: f64) -> f64 {
        x % y
    }
    #[op]
    pub fn fposmod(x: f64, y: f64) -> f64 {
        super::fposmod(x, y)
    }
    #[op]
    pub fn posmod(x: i64, y: i64) -> R<i64> {
        if y == 0 {
            return Err(err("Error calling utility function \"posmod()\": Division by zero."));
        }
        Ok(super::posmod(x, y))
    }
    #[op]
    pub fn deg_to_rad(deg: f64) -> f64 {
        deg.to_radians()
    }
    #[op]
    pub fn rad_to_deg(rad: f64) -> f64 {
        rad.to_degrees()
    }
    #[op]
    pub fn lerp(rt: &mut GdCtx, from: &Value, to: &Value, weight: &Value) -> R<Value> {
        match (from, to) {
            (Value::Int(_) | Value::Float(_), Value::Int(_) | Value::Float(_)) => {
                let (a, b, w) = (num(from, "lerp", "from")?, num(to, "lerp", "to")?, num(weight, "lerp", "weight")?);
                Ok(Value::Float(a + (b - a) * w))
            }
            _ => match crate::bind::host_method(from, "lerp") {
                Some(m) => rt.call_fn(&m, &[from.clone(), to.clone(), weight.clone()]),
                None => Err(err("Error calling utility function \"lerp()\": Argument \"from\" must be \"int\", \"float\", \"Vector2\", \"Vector3\", \"Vector4\", \"Color\", \"Quaternion\", \"Basis\", \"Transform2D\", or \"Transform3D\".")),
            },
        }
    }
    #[op]
    pub fn lerpf(from: f64, to: f64, weight: f64) -> f64 {
        from + (to - from) * weight
    }
    #[op]
    pub fn inverse_lerp(from: f64, to: f64, weight: f64) -> f64 {
        (weight - from) / (to - from)
    }
    #[op]
    pub fn remap(value: f64, istart: f64, istop: f64, ostart: f64, ostop: f64) -> f64 {
        ostart + (ostop - ostart) * ((value - istart) / (istop - istart))
    }
    #[op]
    pub fn smoothstep(from: f64, to: f64, x: f64) -> f64 {
        if from == to {
            return if x < from { 0.0 } else { 1.0 };
        }
        let s = ((x - from) / (to - from)).clamp(0.0, 1.0);
        s * s * (3.0 - 2.0 * s)
    }
    #[op]
    pub fn move_toward(from: f64, to: f64, delta: f64) -> f64 {
        if (to - from).abs() <= delta {
            to
        } else {
            from + (to - from).signum() * delta
        }
    }
    #[op]
    pub fn snapped(rt: &mut GdCtx, x: &Value, step: &Value) -> R<Value> {
        match (x, step) {
            (Value::Int(a), Value::Int(b)) => Ok(Value::Int(super::snapped(*a as f64, *b as f64) as i64)),
            _ => match (x.as_f64(), step.as_f64()) {
                (Some(a), Some(b)) => Ok(Value::Float(super::snapped(a, b))),
                _ => match crate::bind::host_method(x, "snapped") {
                    Some(m) => rt.call_fn(&m, &[x.clone(), step.clone()]),
                    None => Err(vec_arg_error("snapped")),
                },
            },
        }
    }
    #[op]
    pub fn snappedf(x: f64, step: f64) -> f64 {
        super::snapped(x, step)
    }
    #[op]
    pub fn snappedi(x: f64, step: i64) -> i64 {
        super::snapped(x, step as f64) as i64
    }
    #[op]
    pub fn wrapi(value: i64, min: i64, max: i64) -> i64 {
        let range = max - min;
        if range == 0 {
            min
        } else {
            min + super::posmod(value - min, range)
        }
    }
    #[op]
    pub fn wrapf(value: f64, min: f64, max: f64) -> f64 {
        let range = max - min;
        if range == 0.0 {
            min
        } else {
            min + super::fposmod(value - min, range)
        }
    }
    #[op]
    pub fn wrap(value: &Value, min: &Value, max: &Value) -> R<Value> {
        match (value, min, max) {
            (Value::Int(v), Value::Int(a), Value::Int(b)) => Ok(Value::Int(wrapi(*v, *a, *b))),
            _ => Ok(Value::Float(wrapf(num(value, "wrap", "value")?, num(min, "wrap", "min")?, num(max, "wrap", "max")?))),
        }
    }
    #[op]
    pub fn max(rt: &mut GdCtx, #[varargs] args: &[Value]) -> R<Value> {
        if args.len() < 2 {
            return Err(err("Invalid call to function 'max' in base '@GlobalScope'. Expected at least 2 arguments."));
        }
        let mut best = args[0].clone();
        for a in &args[1..] {
            if ops::truthy(&ops::binop(rt, ops::Op::Gt, a, &best)?) {
                best = a.clone();
            }
        }
        if args.iter().any(|a| matches!(a, Value::Float(_))) {
            if let Value::Int(i) = best {
                best = Value::Float(i as f64);
            }
        }
        Ok(best)
    }
    #[op]
    pub fn min(rt: &mut GdCtx, #[varargs] args: &[Value]) -> R<Value> {
        if args.len() < 2 {
            return Err(err("Invalid call to function 'min' in base '@GlobalScope'. Expected at least 2 arguments."));
        }
        let mut best = args[0].clone();
        for a in &args[1..] {
            if ops::truthy(&ops::binop(rt, ops::Op::Lt, a, &best)?) {
                best = a.clone();
            }
        }
        if args.iter().any(|a| matches!(a, Value::Float(_))) {
            if let Value::Int(i) = best {
                best = Value::Float(i as f64);
            }
        }
        Ok(best)
    }
    #[op]
    pub fn maxi(a: i64, b: i64) -> i64 {
        a.max(b)
    }
    #[op]
    pub fn mini(a: i64, b: i64) -> i64 {
        a.min(b)
    }
    #[op]
    pub fn maxf(a: f64, b: f64) -> f64 {
        a.max(b)
    }
    #[op]
    pub fn minf(a: f64, b: f64) -> f64 {
        a.min(b)
    }
    #[op]
    pub fn clamp(rt: &mut GdCtx, value: &Value, min: &Value, max: &Value) -> R<Value> {
        if let (Value::Int(v), Value::Int(a), Value::Int(b)) = (value, min, max) {
            return Ok(Value::Int((*v).max(*a).min(*b)));
        }
        if let (Some(v), Some(a), Some(b)) = (value.as_f64(), min.as_f64(), max.as_f64()) {
            return Ok(Value::Float(v.max(a).min(b)));
        }
        match crate::bind::host_method(value, "clamp") {
            Some(m) => rt.call_fn(&m, &[value.clone(), min.clone(), max.clone()]),
            None => Err(err("Error calling utility function \"clamp()\": Argument \"value\" must be \"int\", \"float\", \"Vector2\", \"Vector2i\", \"Vector3\", \"Vector3i\", \"Vector4\", or \"Vector4i\".")),
        }
    }
    #[op]
    pub fn clampi(value: i64, min: i64, max: i64) -> i64 {
        value.max(min).min(max)
    }
    #[op]
    pub fn clampf(value: f64, min: f64, max: f64) -> f64 {
        value.max(min).min(max)
    }
    #[op]
    pub fn is_nan(x: f64) -> bool {
        x.is_nan()
    }
    #[op]
    pub fn is_inf(x: f64) -> bool {
        x.is_infinite()
    }
    #[op]
    pub fn is_finite(x: f64) -> bool {
        x.is_finite()
    }
    #[op]
    pub fn is_zero_approx(x: f64) -> bool {
        x.abs() < 0.00001
    }
    #[op]
    pub fn is_equal_approx(a: f64, b: f64) -> bool {
        if a == b {
            return true;
        }
        let tol = (0.00001 * a.abs()).max(0.00001);
        (a - b).abs() < tol
    }
    #[op]
    pub fn nearest_po2(x: i64) -> i64 {
        if x <= 0 {
            0
        } else {
            (x as u64).next_power_of_two() as i64
        }
    }
    #[op]
    pub fn step_decimals(step: f64) -> i64 {
        let s = format!("{step}");
        match s.find('.') {
            Some(i) => (s.len() - i - 1) as i64,
            None => 0,
        }
    }
    #[op]
    pub fn ease(x: f64, curve: f64) -> f64 {
        let x = x.clamp(0.0, 1.0);
        if curve > 0.0 {
            if curve < 1.0 {
                1.0 - (1.0 - x).powf(1.0 / curve)
            } else {
                x.powf(curve)
            }
        } else if curve < 0.0 {
            if x < 0.5 {
                (x * 2.0).powf(-curve) * 0.5
            } else {
                (1.0 - (1.0 - (x - 0.5) * 2.0).powf(-curve)) * 0.5 + 0.5
            }
        } else {
            0.0
        }
    }
    #[op]
    pub fn randi(rt: &mut GdCtx) -> i64 {
        next_rand(rt) as i64
    }
    #[op]
    pub fn randf(rt: &mut GdCtx) -> f64 {
        next_rand(rt) as f64 / 4294967296.0
    }
    #[op]
    pub fn randi_range(rt: &mut GdCtx, from: i64, to: i64) -> i64 {
        let (lo, hi) = if from <= to { (from, to) } else { (to, from) };
        let span = (hi - lo + 1) as u64;
        lo + (next_rand(rt) as u64 % span.max(1)) as i64
    }
    #[op]
    pub fn randf_range(rt: &mut GdCtx, from: f64, to: f64) -> f64 {
        from + (to - from) * (next_rand(rt) as f64 / 4294967296.0)
    }
    #[op]
    pub fn randomize(rt: &mut GdCtx) {
        rt.rng ^= 0x9e37_79b9_7f4a_7c15;
    }
    #[op]
    pub fn seed(rt: &mut GdCtx, base: i64) {
        rt.rng = base as u64;
    }
    #[op]
    pub fn hash(var: &Value) -> i64 {
        (ops::key_hash(var) & 0xffff_ffff) as i64
    }
    #[op]
    pub fn is_instance_valid(instance: &Value) -> bool {
        match instance {
            Value::Object(_) => !ops::is_freed(instance),
            _ => false,
        }
    }
    #[op]
    pub fn is_instance_of(rt: &mut GdCtx, value: &Value, r#type: &Value) -> R<bool> {
        let t = match r#type {
            Value::Int(id) if (0..vt::NAMES.len() as i64).contains(id) => crate::types::TypeSpec::Builtin(*id),
            Value::Class(c) => crate::types::TypeSpec::Object(c.clone()),
            _ => return Err(err("Invalid type argument to is_instance_of(), use TYPE_* constants for built-in types.")),
        };
        if ops::is_freed(value) {
            return Err(err("Left operand of 'is' is a previously freed instance."));
        }
        Ok(!(value.is_nil() && matches!(t, crate::types::TypeSpec::Object(_))) && ops::type_matches(rt, value, &t))
    }
    #[op]
    pub fn is_same(a: &Value, b: &Value) -> bool {
        match (a, b) {
            (Value::Object(_), _) | (Value::Array(_), _) | (Value::Dict(_), _) => a.identity() == b.identity() && a.tag() == b.tag(),
            _ => ops::variant_eq(a, b) && a.type_id() == b.type_id(),
        }
    }
    #[op]
    pub fn instance_from_id(_id: i64) -> Value {
        Value::Nil
    }
    #[op]
    pub fn char(code: i64) -> String {
        char::from_u32(code as u32).map(|c| c.to_string()).unwrap_or_default()
    }
    #[op]
    pub fn ord(s: &str) -> i64 {
        s.chars().next().map_or(0, |c| c as i64)
    }
    #[op]
    pub fn var_to_str(rt: &mut GdCtx, var: &Value) -> String {
        crate::builtins::string::var_to_str(rt, var)
    }
    #[op]
    pub fn str_to_var(s: &str) -> Value {
        crate::builtins::string::str_to_var(s)
    }
    #[op]
    pub fn error_string(error: i64) -> String {
        match error {
            0 => "OK".into(),
            1 => "Failed".into(),
            _ => "(invalid error code)".into(),
        }
    }
    #[op]
    pub fn convert(rt: &mut GdCtx, what: &Value, ty: i64) -> R<Value> {
        let cls = vt::NAMES.get(ty as usize).and_then(|n| rt.class(n));
        match cls {
            Some(c) if what.type_id() != ty => crate::builtins::construct(rt, &c, std::slice::from_ref(what)).or_else(|_| ops::convert_to(rt, what, ty)),
            _ => Ok(what.clone()),
        }
    }
    #[op]
    pub fn load(rt: &mut GdCtx, path: &str) -> R<Value> {
        crate::compile::load_script(rt, path).map_err(|e| err(format!("Failed loading resource: {path}. {e}")))
    }
    #[op]
    pub fn get_stack(rt: &mut GdCtx) -> Value {
        crate::builtins::object::stack(rt)
    }
    #[op]
    pub fn print_stack(rt: &mut GdCtx) {
        let s = crate::builtins::object::stack(rt);
        let _ = s;
    }
    #[op]
    pub fn inst_to_dict(_rt: &mut GdCtx, _instance: &Value) -> Value {
        crate::ops::new_dict(None, None)
    }
    #[op]
    #[allow(non_snake_case)]
    pub fn Color8(rt: &mut GdCtx, r8: i64, g8: i64, b8: i64, #[default(255)] a8: i64) -> R<Value> {
        let c = rt.class("Color").ok_or_else(|| err("Color is not available"))?;
        crate::builtins::construct(rt, &c, &[Value::Float(r8 as f64 / 255.0), Value::Float(g8 as f64 / 255.0), Value::Float(b8 as f64 / 255.0), Value::Float(a8 as f64 / 255.0)])
    }
}
