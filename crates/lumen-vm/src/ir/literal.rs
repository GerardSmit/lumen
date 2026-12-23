//! Containers of constants, made by one operation for each of their parts.
use super::{Args, Const, Intrinsic, Op, Reg};
use lumen_common::json;
use crate::aot_abi::dynamic as abi;

/// How many values one operation takes.
const RUN: usize = 16;

/// Give `emit` the operations that leave the literal `value` in `dst`. Registers from `free` on may be
/// used; the result is the first that none of them names.
pub(super) fn pieces(dst: Reg, value: Const, maps: u32, free: Reg, emit: &mut dyn FnMut(Op)) -> Reg {
    let mut end = free;
    match value {
        Const::List(items) => {
            emit(Op::New { dst, kind: abi::LIST, items: vec![] });
            let mut items = items.into_iter();
            while items.len() > 0 {
                let count = items.len().min(RUN);
                for (k, item) in items.by_ref().take(count).enumerate() {
                    end = end.max(pieces(free + k, item, maps, free + count, emit));
                }
                emit(Op::Append { to: dst, items: Args::run(free, count) });
            }
        }
        Const::Map(pairs) if pairs.len() <= RUN && named(&pairs) => {
            let count = 2 * pairs.len();
            for (k, (key, item)) in pairs.into_iter().enumerate() {
                emit(Op::Const { dst: free + 2 * k, value: key });
                end = end.max(pieces(free + 2 * k + 1, item, maps, free + count, emit));
            }
            emit(Op::New { dst, kind: maps, items: (free..free + count).collect() });
            end = end.max(free + count);
        }
        Const::Map(pairs) => {
            emit(Op::New { dst, kind: maps, items: vec![] });
            let (key, src) = (free, free + 1);
            for (name, item) in pairs {
                emit(Op::Const { dst: key, value: name });
                end = end.max(pieces(src, item, maps, free + 2, emit));
                emit(if maps == abi::OBJECT { Op::Define { on: dst, key, src, enumerable: true } } else { Op::SetIndex { on: dst, key, src } });
            }
        }
        Const::Spelled(text) => {
            let value = read(&text).expect("a frontend spells constants only");
            end = pieces(dst, value, maps, free, emit);
        }
        Const::Regex { source, flags } => {
            emit(Op::Const { dst: free, value: Const::Text(source) });
            emit(Op::Const { dst: free + 1, value: Const::Text(flags) });
            emit(Op::library(dst, Intrinsic::RegexCompile, [free, free + 1]));
            end = end.max(free + 2);
        }
        value => emit(Op::Const { dst, value }),
    }
    end.max(dst + 1)
}

/// The constant of a [`Const::Spelled`].
pub(super) fn read(text: &str) -> Option<Const> {
    json::Parser::new(text, json::Options::LITERAL).document(&mut Reader).ok()
}

struct Reader;

impl<'a> json::Sink<'a> for Reader {
    type Value = Const;
    type Key = Const;
    type Object = Vec<(Const, Const)>;
    type Array = Vec<Const>;
    type Error = ();

    fn error(&mut self, _: json::Error) {}
    fn null(&mut self) -> Result<Const, ()> { Ok(Const::Null) }
    fn bool(&mut self, b: bool) -> Result<Const, ()> { Ok(Const::Bool(b)) }
    fn number(&mut self, n: json::Number<'a>) -> Result<Const, ()> { Ok(Const::Num(n.to_f64())) }
    fn string(&mut self, s: json::Str<'a>) -> Result<Const, ()> { Ok(Const::Text(s.text.into_owned().into_bytes())) }
    fn constant(&mut self, _: json::Constant) -> Result<Const, ()> { Err(()) }
    fn object(&mut self) -> Result<Self::Object, ()> { Ok(Vec::new()) }
    fn key(&mut self, s: json::Str<'a>) -> Result<Const, ()> { self.string(s) }
    fn member(&mut self, pairs: &mut Self::Object, key: Const, value: Const) -> Result<(), ()> {
        pairs.push((key, value));
        Ok(())
    }
    fn end_object(&mut self, pairs: Self::Object) -> Result<Const, ()> { Ok(Const::Map(pairs)) }
    fn array(&mut self) -> Result<Vec<Const>, ()> { Ok(Vec::new()) }
    fn element(&mut self, items: &mut Vec<Const>, value: Const) -> Result<(), ()> {
        items.push(value);
        Ok(())
    }
    fn end_array(&mut self, items: Vec<Const>) -> Result<Const, ()> { Ok(Const::List(items)) }
}

/// Whether the keys are different texts, none of which could be the number of an element.
fn named(pairs: &[(Const, Const)]) -> bool {
    pairs.iter().enumerate().all(|(k, (key, _))| matches!(key, Const::Text(t) if t.iter().any(|c| !c.is_ascii_digit()))
        && pairs[..k].iter().all(|(other, _)| other != key))
}
