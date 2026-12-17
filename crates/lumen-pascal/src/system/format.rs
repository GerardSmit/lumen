//! `Format` and `FormatFloat` over the shared Delphi formatter.

use lumen_common::delphi_format::{self as shared, Arg, Locale};

use crate::ops::{self, R};
use crate::runtime::PasCtx;
use crate::system::{custom, Formats};
use crate::value::Value;

pub use shared::general_text;

fn locale(f: &Formats) -> Locale {
    Locale { decimal: f.decimal, thousand: f.thousand, currency: f.currency.clone() }
}

fn argument(v: &Value) -> Arg {
    match v {
        Value::Int(n) => Arg::Int(*n),
        Value::Float(x) => Arg::Float(*x),
        Value::Bool(b) => Arg::Bool(*b),
        Value::Str(s) => Arg::Text(s.as_str().to_string()),
        Value::Char(c) => Arg::Char(*c, ops::chars_to_string(&[*c])),
        Value::Nil => Arg::Empty,
        _ => Arg::Other,
    }
}

/// Delphi's `Format`. The error is the message of the exception.
pub fn format_text(fmt: &str, args: &[Value], f: &Formats) -> Result<String, String> {
    let args: Vec<Arg> = args.iter().map(argument).collect();
    shared::format_text(fmt, &args, &locale(f))
}

/// Delphi's `FormatFloat`.
pub fn format_float(fmt: &str, x: f64, f: &Formats) -> String {
    shared::format_float(fmt, x, &locale(f))
}

#[lumen_bind::module(name = "sysutils")]
pub mod fns {
    use super::*;

    #[op(only(pascal))]
    pub fn format(cx: &mut PasCtx, fmt: &str, args: Vec<Value>) -> R<String> {
        format_text(fmt, &args, &cx.formats).map_err(custom)
    }

    #[op(only(pascal))]
    pub fn format_float(cx: &mut PasCtx, fmt: &str, x: f64) -> String {
        super::format_float(fmt, x, &cx.formats)
    }
}
