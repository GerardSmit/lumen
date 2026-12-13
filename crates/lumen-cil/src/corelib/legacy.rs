//! The temporary internal-call table of P0: `Console` output as plain natives, keyed
//! `Namespace.Type::name(param,..)` (see [`SigType::short_name`](crate::metadata::SigType::short_name)).
//!
//! It overrides the framework's own `Console` while CoreLib's real implementation cannot run yet;
//! `corelib::set_legacy_console(false)` (or `LUMEN_CIL_REAL_CONSOLE=1`) turns it off so
//! `Console.WriteLine` runs CoreLib's IL over `libSystem.Native!SystemNative_Write`.

use crate::heap::NativeEntry;
use crate::runtime::Runtime;
use crate::value::{Value, W};

use super::{format_r4, format_r8};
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
        _ => return None,
    })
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
