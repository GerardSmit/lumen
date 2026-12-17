//! The text form of a module, for people.
use super::{Const, Function, Module, Op};
use std::fmt::{Debug, Display, Formatter, Result};

impl Debug for Const {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        match self {
            Self::Nil => f.write_str("nil"),
            Self::Null => f.write_str("null"),
            Self::Hole => f.write_str("hole"),
            Self::Bool(v) => write!(f, "{v}"),
            Self::Int(v) => write!(f, "{v}i64"),
            Self::Num(v) => write!(f, "{v:?}"),
            Self::Int32(v) => write!(f, "{v}i32"),
            Self::Float32(v) => write!(f, "{v:?}f32"),
            Self::Native(id) => write!(f, "{id:?}"),
            Self::Text(t) => match std::str::from_utf8(t) {
                Ok(t) => write!(f, "{t:?}"),
                Err(_) => write!(f, "b\"{}\"", t.escape_ascii()),
            },
            Self::Big { negative, magnitude } => {
                write!(f, "{}0x", if *negative { "-" } else { "" })?;
                magnitude.iter().rev().try_for_each(|b| write!(f, "{b:02x}"))
            }
            Self::Bytes(b) => write!(f, "bytes\"{}\"", b.escape_ascii()),
            Self::List(v) => f.debug_list().entries(v).finish(),
            Self::Tuple(v) => { f.write_str("tuple")?; f.debug_list().entries(v).finish() }
            Self::Set(v) => { f.write_str("set")?; f.debug_list().entries(v).finish() }
            Self::FrozenSet(v) => { f.write_str("frozenset")?; f.debug_list().entries(v).finish() }
            Self::Map(v) => f.debug_map().entries(v.iter().map(|(k, v)| (k, v))).finish(),
        }
    }
}

impl Display for Function {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        let t = &self.traits;
        let traits: String = [
            (t.variadic, " variadic"), (t.generator, " generator"), (t.asynchronous, " async"), (t.promise, " promise"), (t.method, " method"),
            (t.collects_named, " collects-named"), (t.defaults_captured, " defaults"), (t.named_defaults_captured, " named-defaults"), (t.traced, " traced"),
        ].into_iter().filter_map(|(on, name)| on.then_some(name)).collect();
        writeln!(f, "{}: {} of {} parameters required, {} captures, {} registers{traits}", self.name, self.required, self.params, self.captures, self.regs)?;
        if let Some(h) = &self.frame_handler { writeln!(f, "  errors continue at {} with r{}", h.at, h.value)?; }
        let mut line = 0;
        for (at, i) in self.code.iter().enumerate() {
            if i.at.line != line { line = i.at.line; writeln!(f, "  line {line}")?; }
            writeln!(f, "  {at:5} {:?}", i.op)?;
        }
        Ok(())
    }
}

impl Display for Module {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        for (id, function) in self.functions.iter().enumerate() {
            let runs = if self.init.contains(&id) { " (runs at start)" } else { "" };
            let exports: String = self.exports.iter().filter(|e| e.1 == id).map(|e| format!(" exported as {:?}", e.0)).collect();
            writeln!(f, "function {id}{runs}{exports} {function}")?;
        }
        Ok(())
    }
}

impl Op {
    /// The name of the operation.
    pub fn name(&self) -> String { format!("{self:?}").chars().take_while(char::is_ascii_alphanumeric).collect() }
}
