//! The native functions that are pure math on plain numbers (`Lang::math_call`): most of the
//! `math` module, and `abs`, `min` and `max`.

use std::sync::OnceLock;

use lumen_bind::{Module, ModuleItems};
use lumen_vm::bytecode::{CmpOp, F64Op, IntArgs, IntMath, MathFn, MathTable};

use crate::bind::args::py_name;
use crate::bind::PyHost;
use crate::fmath;

/// The math operation of the native at address `f`, if it is one.
#[inline]
pub(super) fn math_fn(f: usize) -> Option<&'static MathFn> {
    static TABLE: OnceLock<MathTable> = OnceLock::new();
    TABLE
        .get_or_init(|| {
            let mut fns = Vec::new();
            collect::<crate::builtins::mathm::math::Module>(&mut fns, module_fn);
            collect::<crate::builtins::funcs::builtin_fns::Module>(&mut fns, builtin_fn);
            MathTable::new(&fns)
        })
        .get(f)
}

fn collect<M: Module<PyHost>>(out: &mut Vec<(usize, MathFn)>, of: fn(&str) -> Option<MathFn>) {
    for f in &ModuleItems::<PyHost>::of::<M>().functions {
        if let Some(m) = of(py_name(f.desc)) {
            out.push((f.entry as usize, m));
        }
    }
}

fn builtin_fn(name: &str) -> Option<MathFn> {
    Some(match name {
        "abs" => MathFn::new(F64Op::Abs).ints(IntArgs::Own(IntMath::Abs)),
        // The first of equal arguments, and of unordered ones.
        "min" => MathFn::new(F64Op::Select { op: CmpOp::Lt, swap: true }).ints(IntArgs::Own(IntMath::Min)),
        "max" => MathFn::new(F64Op::Select { op: CmpOp::Gt, swap: true }).ints(IntArgs::Own(IntMath::Max)),
        _ => return None,
    })
}

fn module_fn(name: &str) -> Option<MathFn> {
    macro_rules! f1 {
        ($f:expr) => {{
            extern "C" fn f(x: f64) -> f64 {
                $f(x)
            }
            F64Op::Call(f)
        }};
    }
    macro_rules! f2 {
        ($f:expr) => {{
            extern "C" fn f(x: f64, y: f64) -> f64 {
                $f(x, y)
            }
            F64Op::Call2(f)
        }};
    }
    let op = match name {
        "floor" => return Some(to_int(F64Op::Floor)),
        "ceil" => return Some(to_int(F64Op::Ceil)),
        "trunc" => return Some(to_int(F64Op::Trunc)),
        "fabs" => F64Op::Abs,
        "sqrt" => F64Op::Sqrt,
        "sin" => f1!(fmath::sin),
        "cos" => f1!(fmath::cos),
        "tan" => f1!(fmath::tan),
        "asin" => f1!(fmath::asin),
        "acos" => f1!(fmath::acos),
        "atan" => f1!(fmath::atan),
        "sinh" => f1!(fmath::sinh),
        "cosh" => f1!(fmath::cosh),
        "tanh" => f1!(fmath::tanh),
        "exp" => f1!(fmath::exp),
        "exp2" => f1!(fmath::exp2),
        "expm1" => f1!(fmath::exp_m1),
        "log" => f1!(fmath::ln),
        "log2" => f1!(fmath::log2),
        "log10" => f1!(fmath::log10),
        "log1p" => f1!(fmath::ln_1p),
        "cbrt" => f1!(fmath::cbrt),
        "degrees" => f1!(f64::to_degrees),
        "radians" => f1!(f64::to_radians),
        "pow" => f2!(fmath::powf),
        "atan2" => f2!(fmath::atan2),
        "copysign" => f2!(f64::copysign),
        "fmod" => f2!(lumen_common::float::fmod),
        _ => return None,
    };
    // Domain and range errors show as a result that is not finite.
    Some(MathFn::new(op).ints(IntArgs::Float).finite())
}

/// `op` with its result an `int`; an `int` is its own.
fn to_int(op: F64Op) -> MathFn {
    MathFn::new(op).ints(IntArgs::Own(IntMath::Same)).to_int()
}
