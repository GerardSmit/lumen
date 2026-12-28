//! Drops handlers that only throw on what they caught.
//!
//! A loop over an iterator closes that when its body fails. Where it counts through a list instead
//! ([`super::cursors`]), only the throw of its handler is left. Without the handler an error goes where it ends up
//! anyway, and the body of the loop is as free of handlers as any other code.
use super::flow::{Flow, Handler};
use super::{live, prune, Function, Module, Op, Reg};

/// Functions of more instructions keep their handlers.
const MOST_CODE: usize = 20_000;

pub(crate) fn module(m: &mut Module) {
    for f in &mut m.functions {
        if f.traits.elsewhere || f.code.len() > MOST_CODE { continue; }
        while function(f) {}
    }
}

/// Whether the handler at `at`, which gets the exception in `value`, does nothing but throw it on.
fn throws_on(f: &Function, mut at: usize, value: Reg) -> bool {
    for _ in 0..f.code.len() {
        at = match f.code[at].op {
            Op::Nop => at + 1,
            Op::Jump { to } => to,
            Op::Enter { .. } if matches!(f.code[at + 1].op, Op::Leave) => at + 2,
            Op::Throw { value: thrown, keeps_frames: true } => return thrown == value,
            _ => return false,
        };
    }
    false
}

fn function(f: &mut Function) -> bool {
    let mut idle: Vec<Handler> = f.code.iter().filter_map(|i| match i.op {
        Op::Enter { handler, value, cleanup } if throws_on(f, handler, value) => Some(Handler { at: handler, value, cleanup }),
        _ => None,
    }).collect();
    let words = f.regs.div_ceil(64).max(1);
    if idle.is_empty() || f.code.len().saturating_mul(words) > live::MAX_WORDS { return false; }
    let Ok(flow) = Flow::of(f) else { return false };
    let live = live::liveness(f, &live::pads(f, &flow), words);
    let read = |h: &Handler, r: Reg| live::bit(&live[h.at * words..(h.at + 1) * words], r);
    // Those further out must not see the exception in the register of this one.
    for &((state, _), _) in &flow.nodes {
        let active = flow.handlers(state);
        idle.retain(|h| active.iter().position(|a| a == h).is_none_or(|n| active[..n].iter().all(|out| out.value == h.value || !read(out, h.value))));
    }
    // A path can leave another handler at the same instruction.
    let leaves = || flow.nodes.iter().filter(|((_, at), _)| matches!(f.code[*at].op, Op::Leave)).filter_map(|&((state, at), _)| Some((at, *flow.handlers(state).last()?)));
    loop {
        let kept: Vec<usize> = leaves().filter(|(_, h)| !idle.contains(h)).map(|(at, _)| at).collect();
        let shared: Vec<Handler> = leaves().filter(|(at, h)| kept.contains(at) && idle.contains(h)).map(|(_, h)| h).collect();
        if shared.is_empty() { break; }
        idle.retain(|h| !shared.contains(h));
    }
    if idle.is_empty() { return false; }
    let gone: Vec<usize> = leaves().filter(|(_, h)| idle.contains(h)).map(|(at, _)| at).collect();
    for i in &mut f.code {
        if matches!(i.op, Op::Enter { handler, value, cleanup } if idle.contains(&Handler { at: handler, value, cleanup })) { i.op = Op::Nop; }
    }
    for at in gone { f.code[at].op = Op::Nop; }
    if let Ok(reached) = prune::reachable(f) { prune::function(f, &reached); }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::Builder;

    fn dropped(build: impl FnOnce(&mut Builder)) -> Vec<Op> {
        let mut b = Builder::new("main", 2);
        build(&mut b);
        let mut m = Module { functions: vec![b.finish().unwrap()], init: vec![0], ..Module::default() };
        m.check().unwrap();
        module(&mut m);
        m.check().unwrap();
        m.functions[0].code.iter().map(|i| i.op.clone()).collect()
    }

    /// A read of a field that `handler` guards, which gets the exception in the register it is given.
    fn guarded(b: &mut Builder, value: Reg, handler: impl FnOnce(&mut Builder)) {
        let (caught, end) = (b.label(), b.label());
        b.enter(caught, value);
        b.get_field(1, 0, "field");
        b.emit(Op::Leave);
        b.jump(end);
        b.bind(caught);
        handler(b);
        b.bind(end);
    }

    fn handlers(ops: &[Op]) -> usize { ops.iter().filter(|op| matches!(op, Op::Enter { .. } | Op::Leave)).count() }

    fn rethrow(b: &mut Builder, value: Reg) { b.emit(Op::Throw { value, keeps_frames: true }); }

    #[test]
    fn a_handler_that_only_throws_on_goes() {
        let ops = dropped(|b| {
            let (e, own) = (b.reg(), b.reg());
            guarded(b, e, |b| {
                // What is left of closing an iterator.
                let next = b.label();
                b.enter(next, own);
                b.emit(Op::Leave);
                b.bind(next);
                rethrow(b, e);
            });
            b.ret([1]);
        });
        assert_eq!(handlers(&ops), 0);
        assert!(!ops.iter().any(|op| matches!(op, Op::Throw { .. })));
        assert!(matches!(ops[0], Op::GetField { .. }));
    }

    #[test]
    fn a_handler_that_does_more_stays() {
        // It throws something else, starts the error anew, or runs something first.
        for case in 0..3 {
            let ops = dropped(|b| {
                let e = b.reg();
                guarded(b, e, |b| match case {
                    0 => rethrow(b, 0),
                    1 => b.emit(Op::Throw { value: e, keeps_frames: false }),
                    _ => { b.set_global("failed", e); rethrow(b, e); }
                });
                b.ret([1]);
            });
            assert_eq!(handlers(&ops), 2, "{case}");
        }
    }

    #[test]
    fn a_handler_whose_exception_is_read_further_out_stays() {
        for reads in [false, true] {
            let ops = dropped(|b| {
                let (e, outer) = (b.reg(), b.reg());
                b.copy(e, 0);
                let (caught, end) = (b.label(), b.label());
                b.enter(caught, outer);
                guarded(b, e, |b| rethrow(b, e));
                b.emit(Op::Leave);
                b.jump(end);
                b.bind(caught);
                b.ret([if reads { e } else { outer }]);
                b.bind(end);
                b.ret([1]);
            });
            assert_eq!(handlers(&ops), if reads { 4 } else { 2 });
        }
    }

    #[test]
    fn handlers_that_are_left_at_the_same_place_go_together() {
        for idle in [false, true] {
            let ops = dropped(|b| {
                let (e, first, second, on, end) = (b.reg(), b.label(), b.label(), b.label(), b.label());
                let other = b.label();
                b.branch(0, true, other);
                b.enter(first, e);
                b.jump(on);
                b.bind(other);
                b.enter(second, e);
                b.bind(on);
                b.get_field(1, 0, "field");
                b.emit(Op::Leave);
                b.jump(end);
                b.bind(first);
                rethrow(b, e);
                b.bind(second);
                if !idle { b.set_global("failed", e); }
                rethrow(b, e);
                b.bind(end);
                b.ret([1]);
            });
            assert_eq!(handlers(&ops), if idle { 0 } else { 3 });
        }
    }
}
