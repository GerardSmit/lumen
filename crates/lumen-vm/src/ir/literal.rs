//! Containers of constants, made by one operation for each of their parts.
use super::{Args, Const, Op, Reg};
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
        value => emit(Op::Const { dst, value }),
    }
    end.max(dst + 1)
}

/// Whether the keys are different texts, none of which could be the number of an element.
fn named(pairs: &[(Const, Const)]) -> bool {
    pairs.iter().enumerate().all(|(k, (key, _))| matches!(key, Const::Text(t) if t.iter().any(|c| !c.is_ascii_digit()))
        && pairs[..k].iter().all(|(other, _)| other != key))
}
