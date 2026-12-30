//! The standard functions, constants and types a script sees without declaring them.

mod dates;
mod format;
pub(crate) mod lists;
mod numbers;
pub(crate) mod streams;
mod strings;
mod variants;

use std::rc::Rc;

use lumen_bind::Var;

use crate::ops::{self, R};
use crate::runtime::{PasCtx, Runtime};
use crate::types::Type;
use crate::value::Value;

pub use format::{format_float, format_text, general_text};

/// The locale data the formatting and parsing functions use.
#[derive(Clone, Debug)]
pub struct Formats {
    pub decimal: char,
    pub thousand: char,
    pub short_date: String,
    pub long_date: String,
    pub short_time: String,
    pub long_time: String,
    pub date_sep: char,
    pub time_sep: char,
    pub am: String,
    pub pm: String,
    pub currency: String,
    pub month_names: Vec<String>,
    pub short_month_names: Vec<String>,
    /// Sunday first.
    pub day_names: Vec<String>,
    pub short_day_names: Vec<String>,
    /// Text of `Write` calls that no `WriteLn` has ended yet.
    pub pending: String,
}

fn names(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| (*s).to_string()).collect()
}

impl Default for Formats {
    fn default() -> Self {
        Formats {
            decimal: '.',
            thousand: ',',
            short_date: "yyyy-mm-dd".into(),
            long_date: "dddd, d mmmm yyyy".into(),
            short_time: "hh:nn".into(),
            long_time: "hh:nn:ss".into(),
            date_sep: '-',
            time_sep: ':',
            am: "AM".into(),
            pm: "PM".into(),
            currency: "$".into(),
            month_names: names(&[
                "January", "February", "March", "April", "May", "June", "July", "August", "September", "October",
                "November", "December",
            ]),
            short_month_names: names(&["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"]),
            day_names: names(&["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"]),
            short_day_names: names(&["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"]),
            pending: String::new(),
        }
    }
}

/// Ordinals of `TIFException`.
pub(crate) mod kind {
    pub const OUT_OF_RANGE: u8 = 10;
    pub const MATH_ERROR: u8 = 16;
    pub const EXCEPTION: u8 = 20;
    pub const CUSTOM_ERROR: u8 = 24;
}

pub(crate) fn custom(message: String) -> Value {
    ops::throw(kind::CUSTOM_ERROR, &message)
}

pub(crate) fn math_error() -> Value {
    ops::throw(kind::MATH_ERROR, "")
}

pub(crate) fn out_of_range(message: &str) -> Value {
    ops::throw(kind::OUT_OF_RANGE, message)
}

pub(crate) fn rd<T: Clone>(v: &Var<T>) -> T {
    (**v).clone()
}

pub(crate) fn wr<T>(v: &mut Var<T>, x: T) {
    **v = x;
}

const TIF_NAMES: [&str; 25] = [
    "ErNoError",
    "erCannotImport",
    "erInvalidType",
    "ErInternalError",
    "erInvalidHeader",
    "erInvalidOpcode",
    "erInvalidOpcodeParameter",
    "erNoMainProc",
    "erOutOfGlobalVarsRange",
    "erOutOfProcRange",
    "ErOutOfRange",
    "erOutOfStackRange",
    "ErTypeMismatch",
    "erUnexpectedEof",
    "erVersionError",
    "ErDivideByZero",
    "ErMathError",
    "erCouldNotCallProc",
    "erOutofRecordRange",
    "erOutOfMemory",
    "erException",
    "erNullPointerException",
    "erNullVariantError",
    "erInterfaceNotSupported",
    "erCustomError",
];

pub(crate) const VAR_TYPES: [(&str, i64); 25] = [
    ("varEmpty", 0),
    ("varNull", 1),
    ("varSmallInt", 2),
    ("varInteger", 3),
    ("varSingle", 4),
    ("varDouble", 5),
    ("varCurrency", 6),
    ("varDate", 7),
    ("varOleStr", 8),
    ("varDispatch", 9),
    ("varError", 10),
    ("varBoolean", 11),
    ("varVariant", 12),
    ("varUnknown", 13),
    ("varShortInt", 16),
    ("varByte", 17),
    ("varWord", 18),
    ("varLongWord", 19),
    ("varInt64", 20),
    ("varStrArg", 0x48),
    ("varString", 0x100),
    ("varUString", 0x102),
    ("varTypeMask", 0xFFF),
    ("varArray", 0x2000),
    ("varByRef", 0x4000),
];

const UNITS: [&str; 13] = [
    "system", "sysutils", "classes", "strutils", "math", "dateutils", "variants", "windows", "messages", "graphics",
    "controls", "forms", "dialogs",
];

/// The ordinals of `TIFException`, in order.
#[lumen_bind::enumeration(name = "TIFException")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IfException {
    NoError = 0,
    CannotImport,
    InvalidType,
    InternalError,
    InvalidHeader,
    InvalidOpcode,
    InvalidOpcodeParameter,
    NoMainProc,
    OutOfGlobalVarsRange,
    OutOfProcRange,
    OutOfRange,
    OutOfStackRange,
    TypeMismatch,
    UnexpectedEof,
    VersionError,
    DivideByZero,
    MathError,
    CouldNotCallProc,
    OutofRecordRange,
    OutOfMemory,
    Exception,
    NullPointerException,
    NullVariantError,
    InterfaceNotSupported,
    CustomError,
}

impl IfException {
    const ALL: [IfException; 25] = [
        IfException::NoError,
        IfException::CannotImport,
        IfException::InvalidType,
        IfException::InternalError,
        IfException::InvalidHeader,
        IfException::InvalidOpcode,
        IfException::InvalidOpcodeParameter,
        IfException::NoMainProc,
        IfException::OutOfGlobalVarsRange,
        IfException::OutOfProcRange,
        IfException::OutOfRange,
        IfException::OutOfStackRange,
        IfException::TypeMismatch,
        IfException::UnexpectedEof,
        IfException::VersionError,
        IfException::DivideByZero,
        IfException::MathError,
        IfException::CouldNotCallProc,
        IfException::OutofRecordRange,
        IfException::OutOfMemory,
        IfException::Exception,
        IfException::NullPointerException,
        IfException::NullVariantError,
        IfException::InterfaceNotSupported,
        IfException::CustomError,
    ];

    fn of(kind: u8) -> IfException {
        IfException::ALL.get(kind as usize).copied().unwrap_or(IfException::NoError)
    }
}

fn pending_text(v: &Value) -> R<String> {
    match v {
        Value::Nil => Ok(String::new()),
        Value::Null => Ok("Null".into()),
        v => ops::variant_text(v),
    }
}

#[lumen_bind::module(name = "system")]
pub mod runtime_fns {
    use super::*;

    #[op(only(pascal))]
    pub fn write(cx: &mut PasCtx, s: Option<Value>) -> R<()> {
        if let Some(v) = s {
            let text = pending_text(&v)?;
            cx.formats.pending.push_str(&text);
        }
        Ok(())
    }

    #[op(only(pascal))]
    pub fn write_ln(cx: &mut PasCtx, s: Option<Value>) -> R<()> {
        if let Some(v) = s {
            let text = pending_text(&v)?;
            cx.formats.pending.push_str(&text);
        }
        let line = std::mem::take(&mut cx.formats.pending);
        (cx.output)(&line);
        Ok(())
    }

    #[op(only(pascal))]
    pub fn raise_exception(ex: IfException, param: &str) -> R<()> {
        Err(ops::throw(ex as u8, param))
    }

    #[op(only(pascal))]
    pub fn raise_last_exception(cx: &mut PasCtx) -> R<()> {
        match &cx.current_exc {
            Some(e) => Err(e.clone()),
            None => Ok(()),
        }
    }

    #[op(only(pascal))]
    pub fn exception_type(cx: &mut PasCtx) -> IfException {
        let kind = cx.current_exc.as_ref().and_then(ops::exc).map_or(0, |e| e.kind);
        IfException::of(kind)
    }

    #[op(only(pascal))]
    pub fn exception_param(cx: &mut PasCtx) -> String {
        cx.current_exc.as_ref().and_then(ops::exc).map_or_else(String::new, |e| e.param.to_string())
    }

    #[op(only(pascal))]
    pub fn exception_proc(_cx: &mut PasCtx) -> u32 {
        0
    }

    #[op(only(pascal))]
    pub fn exception_pos(cx: &mut PasCtx) -> u32 {
        cx.current_exc.as_ref().and_then(ops::exc).map_or(0, |e| e.pos.line)
    }

    #[op(only(pascal))]
    pub fn exception_to_string(er: IfException, param: &str) -> String {
        ops::exc_text(er as u8, param)
    }

    #[op(only(pascal))]
    pub fn sleep(cx: &mut PasCtx, ms: i32) {
        use std::time::{Duration, Instant};
        let end = Instant::now() + Duration::from_millis(ms.max(0) as u64);
        while !cx.interrupted() {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            std::thread::sleep(left.min(Duration::from_millis(10)));
        }
    }
}


/// Adds everything a script can name without declaring it.
pub fn install(rt: &mut Runtime) {
    let tif: Vec<(&str, i64)> = TIF_NAMES.iter().enumerate().map(|(i, n)| (*n, i as i64)).collect();
    rt.env.add_enum("TIFException", &tif);
    let flag = rt.env.add_enum("TReplaceFlag", &[("rfReplaceAll", 0), ("rfIgnoreCase", 1)]);
    rt.env.add_type("TReplaceFlags", Rc::new(Type::Set(flag)));
    if let Some(word) = rt.env.type_named("Word") {
        rt.env.add_type("TVarType", word.clone());
        for (name, v) in VAR_TYPES {
            rt.env.add_const(name, word.clone(), Value::Int(v));
        }
    }
    for unit in UNITS {
        rt.env.units.insert(unit.to_string());
    }
    let done = [
        rt.add_module::<runtime_fns::Module>(),
        rt.add_module::<strings::fns::Module>(),
        rt.add_module::<numbers::fns::Module>(),
        rt.add_module::<format::fns::Module>(),
        rt.add_module::<dates::fns::Module>(),
        rt.add_module::<variants::fns::Module>(),
        rt.add_module::<lists::fns::Module>(),
        rt.add_module::<streams::fns::Module>(),
    ];
    for r in done {
        r.expect("the standard modules install");
    }
}
