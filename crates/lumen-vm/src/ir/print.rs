//! The text form of a module, for people.
use super::{Const, Function, Module, Op, Rules};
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
            Self::Symbol(t) => write!(f, "symbol\"{}\"", t.escape_ascii()),
            Self::Spelled(text) => write!(f, "spelled {text}"),
            Self::Regex { source, flags } => write!(f, "regex\"{}\" \"{}\"", source.escape_ascii(), flags.escape_ascii()),
            Self::Bytes(b) => write!(f, "bytes\"{}\"", b.escape_ascii()),
            Self::List(v) => f.debug_list().entries(v).finish(),
            Self::Tuple(v) => { f.write_str("tuple")?; f.debug_list().entries(v).finish() }
            Self::Set(v) => { f.write_str("set")?; f.debug_list().entries(v).finish() }
            Self::FrozenSet(v) => { f.write_str("frozenset")?; f.debug_list().entries(v).finish() }
            Self::Map(v) => f.debug_map().entries(v.iter().map(|(k, v)| (k, v))).finish(),
            Self::Value(v) => { f.write_str(&v.prototype)?; f.debug_map().entries(v.fields.iter().map(|(k, v)| (k, v))).finish() }
        }
    }
}

/// The policies of a set of rules and the names of its flags.
fn describe(rules: Rules) -> String {
    let flags: Vec<&str> = Rules::FLAGS.iter().filter(|(_, flag)| rules.has(*flag)).map(|(name, _)| *name).collect();
    format!(
        "index {} units {} format {:?} display {:?} [{}]",
        rules.index(), rules.units(), rules.format(), rules.display(), flags.join(" "),
    )
}

impl Display for Function {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        let t = &self.traits;
        let traits: String = [
            (t.variadic, " variadic"), (t.generator, " generator"), (t.asynchronous, " async"), (t.promise, " promise"), (t.method, " method"),
            (t.collects_named, " collects-named"), (t.defaults_captured, " defaults"), (t.named_defaults_captured, " named-defaults"), (t.traced, " traced"), (t.marks_missing, " marks-missing"), (t.in_place, " in-place"),
        ].into_iter().filter_map(|(on, name)| on.then_some(name)).collect();
        writeln!(f, "{}: {} of {} parameters required, {} captures, {} registers{traits}", self.name, self.required, self.params, self.captures, self.regs)?;
        if !self.names.is_empty() || self.only_positional + self.only_named > 0 || self.defaults.iter().any(Option::is_some) {
            let shown: Vec<String> = (0..self.params).map(|i| {
                let name = self.names.get(i).map_or("_", String::as_str);
                let prefix = if i < self.only_positional { "positional " } else if i + self.only_named >= self.params { "named " } else { "" };
                match self.defaults.get(i) {
                    Some(Some(value)) => format!("{prefix}{name} = {value:?}"),
                    _ => format!("{prefix}{name}"),
                }
            }).collect();
            writeln!(f, "  parameters {}", shown.join(", "))?;
        }
        for e in &self.expects { writeln!(f, "  expects r{} to hold {:?} at {}", e.reg, e.ty, e.at)?; }
        if let Some(h) = &self.frame_handler { writeln!(f, "  errors continue at {} with r{}", h.at, h.value)?; }
        if let Some(rules) = self.rules { writeln!(f, "  rules {}", describe(rules))?; }
        let mut line = 0;
        for (at, i) in self.code.iter().enumerate() {
            if i.at.line != line { line = i.at.line; writeln!(f, "  line {line}")?; }
            match i.rules {
                Some(rules) => writeln!(f, "  {at:5} {:?}  with rules {}", i.op, describe(rules))?,
                None => writeln!(f, "  {at:5} {:?}", i.op)?,
            }
        }
        Ok(())
    }
}

impl Display for Module {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        writeln!(f, "module rules {}", describe(self.rules))?;
        if self.statics != 0 { writeln!(f, "statics {}", self.statics)?; }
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
