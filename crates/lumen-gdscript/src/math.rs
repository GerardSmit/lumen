//! The utility functions that are pure math on plain numbers (`Lang::math_call`). The ones
//! taking a float accept an int for it; the others treat ints apart.

use std::sync::OnceLock;

use lumen_bind::ModuleItems;
use lumen_vm::bytecode::{CmpOp, F64Op, IntArgs, IntMath, MathFn, MathTable};

use crate::bind::Gd;
use crate::builtins::utility::{self, gd_utility};

/// The math operation of the native at address `f`, if it is one.
#[inline]
pub(crate) fn math_fn(f: usize) -> Option<&'static MathFn> {
    static TABLE: OnceLock<MathTable> = OnceLock::new();
    TABLE
        .get_or_init(|| {
            let fns: Vec<(usize, MathFn)> = ModuleItems::<Gd>::of::<gd_utility::Module>()
                .functions
                .iter()
                .filter_map(|f| Some((f.entry as usize, utility_fn(f.desc.name)?)))
                .collect();
            MathTable::new(&fns)
        })
        .get(f)
}

fn utility_fn(name: &str) -> Option<MathFn> {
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
    let same = IntArgs::Own(IntMath::Same);
    let op = match name {
        "abs" => return Some(MathFn::new(F64Op::Abs).ints(IntArgs::Own(IntMath::Abs))),
        "floor" => return Some(MathFn::new(F64Op::Floor).ints(same)),
        "ceil" => return Some(MathFn::new(F64Op::Ceil).ints(same)),
        "round" => return Some(MathFn::new(f1!(f64::round)).ints(same)),
        // The first of equal arguments, and of unordered ones.
        "min" => return Some(MathFn::new(F64Op::Select { op: CmpOp::Lt, swap: true }).ints(IntArgs::Own(IntMath::Min))),
        "max" => return Some(MathFn::new(F64Op::Select { op: CmpOp::Gt, swap: true }).ints(IntArgs::Own(IntMath::Max))),
        "floori" => return Some(MathFn::new(F64Op::Floor).ints(IntArgs::Float).to_int()),
        "ceili" => return Some(MathFn::new(F64Op::Ceil).ints(IntArgs::Float).to_int()),
        "roundi" => return Some(MathFn::new(f1!(f64::round)).ints(IntArgs::Float).to_int()),
        // Cutting a float to an integer keeps its order, so it can be done after the operation.
        "absi" => return Some(MathFn::new(F64Op::Abs).ints(IntArgs::Own(IntMath::Abs)).to_int()),
        "mini" => return Some(MathFn::new(F64Op::Select { op: CmpOp::Lt, swap: true }).ints(IntArgs::Own(IntMath::Min)).to_int()),
        "maxi" => return Some(MathFn::new(F64Op::Select { op: CmpOp::Gt, swap: true }).ints(IntArgs::Own(IntMath::Max)).to_int()),
        "absf" => F64Op::Abs,
        "floorf" => F64Op::Floor,
        "ceilf" => F64Op::Ceil,
        "roundf" => f1!(f64::round),
        "signf" => f1!(gd_utility::signf),
        "minf" => f2!(f64::min),
        "maxf" => f2!(f64::max),
        "sqrt" => F64Op::Sqrt,
        "exp" => f1!(f64::exp),
        "log" => f1!(f64::ln),
        "sin" => f1!(f64::sin),
        "cos" => f1!(f64::cos),
        "tan" => f1!(f64::tan),
        "sinh" => f1!(f64::sinh),
        "cosh" => f1!(f64::cosh),
        "tanh" => f1!(f64::tanh),
        "asin" => f1!(gd_utility::asin),
        "acos" => f1!(gd_utility::acos),
        "atan" => f1!(f64::atan),
        "deg_to_rad" => f1!(f64::to_radians),
        "rad_to_deg" => f1!(f64::to_degrees),
        "pow" => f2!(f64::powf),
        "atan2" => f2!(f64::atan2),
        "fmod" => f2!(gd_utility::fmod),
        "fposmod" => f2!(utility::fposmod),
        _ => return None,
    };
    Some(MathFn::new(op).ints(IntArgs::Float))
}
