//! The internal-call layer: the Rust natives behind CoreLib's `InternalCall` methods (FCalls),
//! QCalls and the `libSystem.Native` P/Invokes (`corelib/icalls_inventory.rs` lists them all).
//!
//! Every native is declared once with `lumen_bind` attributes (`rename(cil = "<key>")`, see
//! [`crate::bind`]) in a submodule here, and the submodules' tables are merged into one registry.
//! A managed method finds its native by, in order:
//!
//! 1. `module!entry` for a P/Invoke or QCall (`libSystem.Native!SystemNative_Write`, `QCall!memmove`);
//! 2. `Namespace.Type::name(params)` with the canonical parameter names of
//!    [`TypeSystem::canon`](crate::types::TypeSystem::canon) (`System.Math::Atan2(r8,r8)`);
//! 3. `Namespace.Type::name`, for a native that serves every overload.

use std::sync::OnceLock;

use crate::bind::Table;
use crate::heap::NativeEntry;

mod intrinsics;
mod math;
mod runtime;
mod sys;

fn table() -> &'static Table {
    static TABLE: OnceLock<Table> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut t = Table::new();
        intrinsics::install(&mut t);
        math::install(&mut t);
        runtime::install(&mut t);
        sys::install(&mut t);
        t
    })
}

/// The native registered under `key`.
pub fn find(key: &str) -> Option<NativeEntry> {
    table().get(key).copied()
}

pub use intrinsics::override_for;

/// Every registered key, for diagnostics and the inventory test.
pub fn keys() -> impl Iterator<Item = &'static str> {
    table().keys().copied()
}

/// The native of a method: its P/Invoke key, else its exact signature key, else its bare name.
pub fn find_for(native: Option<&str>, signature_key: &str, bare_key: &str) -> Option<NativeEntry> {
    native.and_then(find).or_else(|| find(signature_key)).or_else(|| find(bare_key))
}

pub use runtime::exit_code;

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::super::icalls_inventory::{Kind, Tier, ICALLS};
    use super::*;
    use crate::metadata::Universe;
    use crate::runtime::Runtime;
    use crate::value::Value;

    fn call(key: &str, args: &[Value]) -> Value {
        let mut rt = Runtime::new(Universe::new());
        call_in(&mut rt, key, args)
    }

    fn call_in(rt: &mut Runtime, key: &str, args: &[Value]) -> Value {
        let f = find(key).unwrap_or_else(|| panic!("no native for {key}"));
        f(rt, args).unwrap_or_else(|e| panic!("{key} threw {e:?}"))
    }

    #[test]
    fn math_natives_take_and_return_stack_values() {
        assert!(matches!(call("System.Math::Sqrt(r8)", &[Value::R8(16.0)]), Value::R8(x) if x == 4.0));
        assert!(matches!(call("System.MathF::Sqrt(r4)", &[Value::r4(9.0)]), Value::R4(w) if w.0 == 3.0));
        assert!(matches!(call("System.Math::Atan2(r8,r8)", &[Value::R8(0.0), Value::R8(-1.0)]), Value::R8(x) if x == std::f64::consts::PI));
        assert!(matches!(call("System.Math::FusedMultiplyAdd(r8,r8,r8)", &[Value::R8(2.0), Value::R8(3.0), Value::R8(4.0)]), Value::R8(x) if x == 10.0));
    }

    #[test]
    fn math_natives_write_through_pointers() {
        let mut int_part = 0.0f64;
        let r = call("System.Math::ModF(r8,r8*)", &[Value::R8(-3.5), Value::Ptr(&mut int_part as *mut f64 as usize)]);
        assert!(matches!(r, Value::R8(x) if x == -0.5));
        assert_eq!(int_part, -3.0);
        let (mut s, mut c) = (0.0f32, 0.0f32);
        call("System.MathF::SinCos(r4,r4*,r4*)", &[Value::r4(0.0), Value::Ptr(&mut s as *mut f32 as usize), Value::Ptr(&mut c as *mut f32 as usize)]);
        assert_eq!((s, c), (0.0, 1.0));
    }

    #[test]
    fn integers_wrap_to_the_declared_width_and_widen_to_the_stack_type() {
        assert!(matches!(call("libSystem.Native!SystemNative_GetTimestamp", &[]), Value::I8(_)));
        assert!(matches!(call("libSystem.Native!SystemNative_GetErrNo", &[]), Value::I4(_)));
        call("libSystem.Native!SystemNative_SetErrNo", &[Value::i4(7)]);
        assert!(matches!(call("libSystem.Native!SystemNative_GetErrNo", &[]), Value::I4(w) if w.0 == 7));
        assert!(matches!(call("QCall!GCInterface_GetTotalMemory", &[]), Value::I8(0)));
        assert!(matches!(call("QCall!Environment_GetProcessorCount", &[]), Value::I4(w) if w.0 >= 1));
        assert!(matches!(call("libSystem.Native!SystemNative_Malloc", &[Value::NInt(32)]), Value::Ptr(p) if p != 0));
    }

    #[test]
    fn console_writes_reach_the_captured_output_even_when_a_character_is_split() {
        let seen = Rc::new(RefCell::new(String::new()));
        let sink = seen.clone();
        let mut rt = Runtime::new(Universe::new());
        rt.capture_output(Box::new(move |s| sink.borrow_mut().push_str(s)));
        let stdout = match call_in(&mut rt, "libSystem.Native!SystemNative_Dup", &[Value::NInt(1)]) {
            Value::NInt(fd) => fd,
            other => panic!("Dup returned {other:?}"),
        };
        assert!(stdout > 2);
        let write = |rt: &mut Runtime, bytes: &[u8]| {
            let r = call_in(rt, "libSystem.Native!SystemNative_Write", &[Value::NInt(stdout), Value::Ptr(bytes.as_ptr() as usize), Value::i4(bytes.len() as i32)]);
            assert!(matches!(r, Value::I4(w) if w.0 as usize == bytes.len()));
        };
        let euro = "\u{20ac}".as_bytes();
        write(&mut rt, b"a");
        write(&mut rt, &euro[..2]);
        assert_eq!(&*seen.borrow(), "a");
        write(&mut rt, &euro[2..]);
        write(&mut rt, b"\n");
        assert_eq!(&*seen.borrow(), "a\u{20ac}\n");
        call_in(&mut rt, "libSystem.Native!SystemNative_Close", &[Value::NInt(stdout)]);
    }

    #[test]
    fn memory_primitives_move_and_fill() {
        let mut buf = [1u8, 2, 3, 4, 5, 6, 7, 8];
        let p = buf.as_mut_ptr() as usize;
        call("QCall!memmove", &[Value::Ptr(p + 2), Value::Ptr(p), Value::NInt(4)]);
        assert_eq!(buf, [1, 2, 1, 2, 3, 4, 7, 8]);
        call("QCall!memset", &[Value::Ptr(p), Value::i4(0xAB), Value::NInt(3)]);
        assert_eq!(buf[..4], [0xAB, 0xAB, 0xAB, 2]);
    }

    #[test]
    fn isa_classes_and_vector_acceleration_fold_to_false() {
        let f = override_for("System.Runtime.Intrinsics.X86.Sse2+X64", "get_IsSupported", "").expect("folded");
        let mut rt = Runtime::new(Universe::new());
        assert!(matches!(f(&mut rt, &[]), Ok(Value::I4(w)) if w.0 == 0));
        assert!(override_for("System.Runtime.Intrinsics.Vector128", "get_IsHardwareAccelerated", "").is_some());
        assert!(override_for("System.Runtime.Intrinsics.Vector128`1", "get_IsSupported", "").is_none());
        assert!(override_for("System.Math", "Max", "System.Math::Max(i4,i4)").is_none());
    }

    #[test]
    fn tier_one_internal_call_coverage() {
        let stems: std::collections::HashSet<&str> = keys().map(|k| k.split('(').next().unwrap_or(k)).collect();
        let covered = |c: &super::super::icalls_inventory::Icall| match c.kind {
            Kind::InternalCall => stems.contains(format!("{}::{}", c.ty.replace('+', "."), c.name).as_str()),
            _ => find(c.native).is_some(),
        };
        let (mut math, mut math_total, mut t1, mut t1_total) = (0, 0, 0, 0);
        for c in ICALLS.iter() {
            if c.ty == "System.Math" || c.ty == "System.MathF" {
                math_total += 1;
                math += covered(c) as usize;
            }
            if c.tier == Tier::T1 {
                t1_total += 1;
                t1 += covered(c) as usize;
            }
        }
        println!("tier 1 internal calls with a native: {t1} of {t1_total}; Math and MathF: {math} of {math_total}");
        assert_eq!(math, math_total);
        assert!(t1 >= 60, "only {t1} tier-1 natives");
    }
}