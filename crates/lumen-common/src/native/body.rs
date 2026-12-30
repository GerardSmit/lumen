//! What a native does, as steps that a compiler can put in place of a call of it.
//!
//! `lumen_bind` writes them out of the Rust source of an `#[op(inline)]`, so there is one source for both. The text is
//! the types of the parameters, then a semicolon and a step for each line, with registers that have one type each. The
//! parameters are in the first of them.
//!
//! ```text
//! f64,f64,f64; lt 3 1 0; unless 3 4; ...
//! ```
//!
//! [`Step::Decline`] leaves the call to the native itself. Nothing has happened yet where a body does that.
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

/// The type of a register.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    F64,
    I32,
    U32,
    Bool,
    /// A function of the script that the native calls only while it runs.
    Callback,
}

impl Kind {
    pub const ALL: [(Self, &'static str); 5] =
        [(Self::F64, "f64"), (Self::I32, "i32"), (Self::U32, "u32"), (Self::Bool, "bool"), (Self::Callback, "fn")];

    pub fn whole(self) -> bool { matches!(self, Self::I32 | Self::U32) }
}

/// An operation on two numbers of 64 bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arith { Add, Sub, Mul, Div }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Compare { Lt, Le, Eq, Ne }

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Value { Number(f64), Whole(i64), Bool(bool) }

/// What a body wants of the result of a callback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wants {
    Nothing,
    /// A number, as the arithmetic of the language takes the result for one.
    Number,
    /// Whether the language takes it for true.
    Truth,
}

/// Registers are numbers of this type, places in the code are indices of steps.
pub type Reg = u32;

#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    Const { dst: Reg, value: Value },
    Copy { dst: Reg, src: Reg },
    /// The 64-bit number that a whole one is.
    Float { dst: Reg, src: Reg },
    Arith { dst: Reg, op: Arith, a: Reg, b: Reg },
    Negate { dst: Reg, src: Reg },
    Compare { dst: Reg, op: Compare, a: Reg, b: Reg },
    Not { dst: Reg, src: Reg },
    /// The next whole number, which the type of the register has.
    Next { reg: Reg },
    Call { dst: Reg, wants: Wants, f: Reg, args: Vec<Reg> },
    Jump { to: usize },
    Branch { test: Reg, when: bool, to: usize },
    Return { value: Option<Reg> },
    Decline,
}

impl Step {
    pub fn target(&self) -> Option<usize> {
        match *self { Self::Jump { to } | Self::Branch { to, .. } => Some(to), _ => None }
    }

    fn writes(&self) -> Option<Reg> {
        match *self {
            Self::Const { dst, .. } | Self::Copy { dst, .. } | Self::Float { dst, .. } | Self::Arith { dst, .. } | Self::Negate { dst, .. }
            | Self::Compare { dst, .. } | Self::Not { dst, .. } | Self::Next { reg: dst } => Some(dst),
            Self::Call { dst, wants, .. } => (wants != Wants::Nothing).then_some(dst),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Body {
    pub params: Vec<Kind>,
    /// How many registers there are.
    pub regs: u32,
    pub steps: Vec<Step>,
}

/// More than any body in a source file has. A text with more is none of the macro.
const MOST: usize = 4096;

impl Body {
    /// The body that `text` spells, or None for a text that is none.
    pub fn parse(text: &str) -> Option<Self> {
        let mut lines = text.split(';').map(str::trim);
        let head = lines.next()?;
        let kind = |s: &str| Kind::ALL.iter().find(|k| k.1 == s.trim()).map(|k| k.0);
        let params: Vec<Kind> = if head.is_empty() { Vec::new() } else { head.split(',').map(kind).collect::<Option<_>>()? };
        let steps: Vec<Step> = lines.filter(|line| !line.is_empty()).map(step).collect::<Option<_>>()?;
        let count = steps.len();
        if count > MOST || steps.iter().any(|s| s.target().is_some_and(|to| to >= count)) { return None; }
        // Control does not run past the end.
        if !matches!(steps.last()?, Step::Return { .. } | Step::Decline | Step::Jump { .. }) { return None; }
        let regs = steps.iter().filter_map(Step::writes).map(|r| r + 1).chain([params.len() as u32]).max()?;
        let read = |r: Reg| r < regs;
        let known = steps.iter().all(|s| match s {
            Step::Copy { src, .. } | Step::Float { src, .. } | Step::Negate { src, .. } | Step::Not { src, .. } => read(*src),
            Step::Arith { a, b, .. } | Step::Compare { a, b, .. } => read(*a) && read(*b),
            Step::Call { f, args, .. } => params.get(*f as usize) == Some(&Kind::Callback) && args.iter().all(|&a| read(a)),
            Step::Branch { test, .. } => read(*test),
            Step::Return { value } => value.is_none_or(read),
            Step::Const { .. } | Step::Next { .. } | Step::Jump { .. } | Step::Decline => true,
        });
        (known && regs as usize <= MOST).then_some(Self { params, regs, steps })
    }

    /// Whether it calls functions of the script.
    pub fn calls(&self) -> bool { self.steps.iter().any(|s| matches!(s, Step::Call { .. })) }
}

fn step(line: &str) -> Option<Step> {
    let mut words = line.split_ascii_whitespace();
    let name = words.next()?;
    let rest: Vec<&str> = words.collect();
    let reg = |k: usize| rest.get(k)?.parse::<Reg>().ok();
    let place = |k: usize| rest.get(k)?.parse::<usize>().ok();
    let count = |n: usize| (rest.len() == n).then_some(());
    let arith = |op| { count(3)?; Some(Step::Arith { dst: reg(0)?, op, a: reg(1)?, b: reg(2)? }) };
    let compare = |op| { count(3)?; Some(Step::Compare { dst: reg(0)?, op, a: reg(1)?, b: reg(2)? }) };
    let call = |wants| Some(Step::Call { dst: reg(0)?, wants, f: reg(1)?, args: (2..rest.len()).map(reg).collect::<Option<_>>()? });
    match name {
        "f64" => { count(2)?; Some(Step::Const { dst: reg(0)?, value: Value::Number(rest[1].parse().ok()?) }) }
        "int" => { count(2)?; Some(Step::Const { dst: reg(0)?, value: Value::Whole(rest[1].parse().ok()?) }) }
        "bool" => { count(2)?; Some(Step::Const { dst: reg(0)?, value: Value::Bool(rest[1].parse().ok()?) }) }
        "copy" => { count(2)?; Some(Step::Copy { dst: reg(0)?, src: reg(1)? }) }
        "float" => { count(2)?; Some(Step::Float { dst: reg(0)?, src: reg(1)? }) }
        "neg" => { count(2)?; Some(Step::Negate { dst: reg(0)?, src: reg(1)? }) }
        "not" => { count(2)?; Some(Step::Not { dst: reg(0)?, src: reg(1)? }) }
        "next" => { count(1)?; Some(Step::Next { reg: reg(0)? }) }
        "add" => arith(Arith::Add),
        "sub" => arith(Arith::Sub),
        "mul" => arith(Arith::Mul),
        "div" => arith(Arith::Div),
        "lt" => compare(Compare::Lt),
        "le" => compare(Compare::Le),
        "eq" => compare(Compare::Eq),
        "ne" => compare(Compare::Ne),
        "call" => call(Wants::Nothing),
        "call-number" => call(Wants::Number),
        "call-truth" => call(Wants::Truth),
        "jump" => { count(1)?; Some(Step::Jump { to: place(0)? }) }
        "if" | "unless" => { count(2)?; Some(Step::Branch { test: reg(0)?, when: name == "if", to: place(1)? }) }
        "return" => match rest.len() { 0 => Some(Step::Return { value: None }), _ => { count(1)?; Some(Step::Return { value: Some(reg(0)?) }) } },
        "decline" => { count(0)?; Some(Step::Decline) }
        _ => None,
    }
}

impl fmt::Display for Body {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (at, p) in self.params.iter().enumerate() {
            let name = Kind::ALL.iter().find(|k| k.0 == *p).map_or("", |k| k.1);
            write!(f, "{}{name}", if at == 0 { "" } else { "," })?;
        }
        for s in &self.steps {
            f.write_str("; ")?;
            match s {
                Step::Const { dst, value: Value::Number(x) } => write!(f, "f64 {dst} {x:?}")?,
                Step::Const { dst, value: Value::Whole(n) } => write!(f, "int {dst} {n}")?,
                Step::Const { dst, value: Value::Bool(b) } => write!(f, "bool {dst} {b}")?,
                Step::Copy { dst, src } => write!(f, "copy {dst} {src}")?,
                Step::Float { dst, src } => write!(f, "float {dst} {src}")?,
                Step::Negate { dst, src } => write!(f, "neg {dst} {src}")?,
                Step::Not { dst, src } => write!(f, "not {dst} {src}")?,
                Step::Next { reg } => write!(f, "next {reg}")?,
                Step::Arith { dst, op, a, b } => {
                    let name = match op { Arith::Add => "add", Arith::Sub => "sub", Arith::Mul => "mul", Arith::Div => "div" };
                    write!(f, "{name} {dst} {a} {b}")?;
                }
                Step::Compare { dst, op, a, b } => {
                    let name = match op { Compare::Lt => "lt", Compare::Le => "le", Compare::Eq => "eq", Compare::Ne => "ne" };
                    write!(f, "{name} {dst} {a} {b}")?;
                }
                Step::Call { dst, wants, f: callback, args } => {
                    let name = match wants { Wants::Nothing => "call", Wants::Number => "call-number", Wants::Truth => "call-truth" };
                    write!(f, "{name} {dst} {callback}")?;
                    for a in args { write!(f, " {a}")?; }
                }
                Step::Jump { to } => write!(f, "jump {to}")?,
                Step::Branch { test, when, to } => write!(f, "{} {test} {to}", if *when { "if" } else { "unless" })?,
                Step::Return { value: Some(r) } => write!(f, "return {r}")?,
                Step::Return { value: None } => f.write_str("return")?,
                Step::Decline => f.write_str("decline")?,
            }
        }
        Ok(())
    }
}

impl From<&Body> for String {
    fn from(body: &Body) -> Self { alloc::format!("{body}") }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::ToString;

    #[test]
    fn a_text_gives_the_steps_that_write_it() {
        let text = "u32,fn; f64 2 0.0; int 3 0; lt 4 3 0; unless 4 9; call-number 5 1 3; add 2 2 5; next 3; jump 2; decline; return 2";
        let body = Body::parse(text).unwrap();
        assert_eq!((body.params.as_slice(), body.regs, body.calls()), (&[Kind::U32, Kind::Callback][..], 6, true));
        assert_eq!(body.steps[4], Step::Call { dst: 5, wants: Wants::Number, f: 1, args: alloc::vec![3] });
        assert_eq!(body.to_string(), text);
        assert_eq!(Body::parse("; return").unwrap().steps, [Step::Return { value: None }]);
    }

    #[test]
    fn numbers_keep_their_bits() {
        for x in [0.1, -0.0, 1e300, 5e-324, f64::INFINITY] {
            let body = Body { params: Vec::new(), regs: 1, steps: alloc::vec![Step::Const { dst: 0, value: Value::Number(x) }, Step::Return { value: Some(0) }] };
            let Step::Const { value: Value::Number(y), .. } = Body::parse(&body.to_string()).unwrap().steps[0] else { panic!("{body}") };
            assert_eq!(x.to_bits(), y.to_bits());
        }
    }

    #[test]
    fn a_text_that_is_no_body_is_refused() {
        for text in [
            "", "f64", "f64; add 1 0 0", "f64; jump 1", "f64; return 1", "f64; call 1 0; return", "f32; return", "f64; mod 1 0 0; return",
            "f64; add 1 0; return", "f64; add 1 0 0 0; return", "f64; unless 3 1; return", "f64; return 0 0",
        ] {
            assert_eq!(Body::parse(text), None, "{text}");
        }
    }
}
