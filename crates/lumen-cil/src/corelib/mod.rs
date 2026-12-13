//! The base class library surface.
//!
//! P0 has no corelib: calls into the framework resolve through a small **temporary internal-call
//! table**, keyed `Namespace.Type::name(param,..)` with the short parameter names of
//! [`SigType::short_name`](crate::metadata::SigType::short_name) (`i4`, `string`, ...). Each entry
//! is a plain Rust native. P1-6 replaces the table: framework methods come from the real
//! `System.Private.CoreLib` IL where it can run, and the remaining internal calls are declared
//! once with `lumen_bind` attributes in `bind.rs` (the project rule for every native); the
//! `lookup` seam below is the only thing the type system calls.

use crate::heap::NativeEntry;
use crate::runtime::Runtime;
use crate::value::{Value, W};

mod format;
pub mod hash;
pub mod icalls_inventory;
pub mod math;
pub mod objects;
pub mod span;
pub mod sysnative;
pub mod text;

pub use format::{format_r4, format_r8};

/// The native implementing the framework method `key`, if the table has it.
pub fn lookup(key: &str) -> Option<NativeEntry> {
    Some(match key {
        "System.Console::WriteLine()" => |rt, _| {
            rt.write_out("\n");
            Ok(Value::Null)
        },
        "System.Console::WriteLine(string)" => |rt, a| {
            let s = text(&a[0]);
            rt.write_out(&s);
            rt.write_out("\n");
            Ok(Value::Null)
        },
        "System.Console::Write(string)" => |rt, a| {
            let s = text(&a[0]);
            rt.write_out(&s);
            Ok(Value::Null)
        },
        "System.Console::WriteLine(i4)" => |rt, a| line(rt, display(&a[0], Show::I4)),
        "System.Console::WriteLine(u4)" => |rt, a| line(rt, display(&a[0], Show::U4)),
        "System.Console::WriteLine(i8)" => |rt, a| line(rt, display(&a[0], Show::I8)),
        "System.Console::WriteLine(u8)" => |rt, a| line(rt, display(&a[0], Show::U8)),
        "System.Console::WriteLine(r8)" => |rt, a| line(rt, display(&a[0], Show::R8)),
        "System.Console::WriteLine(r4)" => |rt, a| line(rt, display(&a[0], Show::R4)),
        "System.Console::WriteLine(bool)" => |rt, a| line(rt, display(&a[0], Show::Bool)),
        "System.Console::WriteLine(char)" => |rt, a| line(rt, display(&a[0], Show::Char)),
        "System.Console::Write(i4)" => |rt, a| raw(rt, display(&a[0], Show::I4)),
        "System.Console::Write(u4)" => |rt, a| raw(rt, display(&a[0], Show::U4)),
        "System.Console::Write(i8)" => |rt, a| raw(rt, display(&a[0], Show::I8)),
        "System.Console::Write(u8)" => |rt, a| raw(rt, display(&a[0], Show::U8)),
        "System.Console::Write(r8)" => |rt, a| raw(rt, display(&a[0], Show::R8)),
        "System.Console::Write(r4)" => |rt, a| raw(rt, display(&a[0], Show::R4)),
        "System.Console::Write(bool)" => |rt, a| raw(rt, display(&a[0], Show::Bool)),
        "System.Console::Write(char)" => |rt, a| raw(rt, display(&a[0], Show::Char)),
        _ => return objects::lookup(key),
    })
}

/// The natives that replace virtual and managed methods of the base library (reached through
/// vtables and by `MethodDef`, never bound at a call site).
pub fn replacement(key: &str) -> Option<NativeEntry> {
    objects::replacement(key)
}

fn text(v: &Value) -> String {
    match v {
        Value::Str(s) => s.as_str().to_string(),
        v => crate::objects::text_of(v).unwrap_or_default(),
    }
}

fn line(rt: &mut Runtime, s: String) -> Result<Value, Value> {
    rt.write_out(&s);
    rt.write_out("\n");
    Ok(Value::Null)
}

fn raw(rt: &mut Runtime, s: String) -> Result<Value, Value> {
    rt.write_out(&s);
    Ok(Value::Null)
}

#[derive(Clone, Copy)]
enum Show {
    I4,
    U4,
    I8,
    U8,
    R8,
    R4,
    Bool,
    Char,
}

fn display(v: &Value, how: Show) -> String {
    match (how, v) {
        (Show::I4, Value::I4(W(x))) => x.to_string(),
        (Show::U4, Value::I4(W(x))) => (*x as u32).to_string(),
        (Show::I8, Value::I8(x)) => x.to_string(),
        (Show::U8, Value::I8(x)) => (*x as u64).to_string(),
        (Show::R8, Value::R8(x)) => format_r8(*x),
        (Show::R4, Value::R4(W(x))) => format_r4(*x),
        (Show::Bool, Value::I4(W(x))) => if *x != 0 { "True" } else { "False" }.to_string(),
        (Show::Char, Value::I4(W(x))) => char::from_u32(*x as u32 & 0xffff).unwrap_or('\u{fffd}').to_string(),
        _ => String::new(),
    }
}
