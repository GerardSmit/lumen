//! Does what a call of a library method does in place, with one test of its receiver.
//!
//! In front of a call of a method whose name suggests one that compiled code has an operation for, an
//! [`Op::Attempt`] does the same when the receiver is an ordinary container or text. Then there is no lookup of
//! the method, no test of what was found, and nothing is put in a row for a call. When it is anything else, the
//! attempt has done nothing and the call happens as it was written, with the lookup before it.
//!
//! The lookup, and the copies that only put operands in their places, move behind the attempt where only
//! operations that see nothing of that lie between them and the call. Otherwise the lookup stays where it is, as
//! it comes before what the arguments do, and the attempt tests what it found.
use super::infer::{self, Types};
use super::live::{entered, Ends};
use super::op::{attempt_gives, attempted, attempted_as};
use super::splice::{replace, replace_with, Sequence};
use super::{joins, opt, Const, Function, Intrinsic, Kinds, Module, Op, Reg, Results, Rules, Type};
use crate::aot_abi::{dynamic as abi, ZERO_BASED};
use std::collections::{BTreeMap, BTreeSet};

/// Functions of more instructions, and those with more registers, keep their calls.
const MOST_CODE: usize = 20_000;
const MOST_REGS: usize = 8_000;
/// Instructions looked at before a call for what can move behind the attempt.
const MOST_BEFORE: usize = 64;
/// And for the lookup. What the arguments run can be in place between the two.
const MOST_LOOKED: usize = 512;

pub(crate) fn module(m: &mut Module) {
    let methods = m.library.methods.iter().any(|&(kind, _, id)| attempted(attempt(kind, id)).is_some());
    let fits = |f: &Function| !f.traits.elsewhere && f.code.len() <= MOST_CODE && f.regs <= MOST_REGS;
    let hinted = |m: &Module, f: &Function| methods && (0..f.code.len()).any(|pc| method(m, f, pc).is_some());
    if !m.functions.iter().any(|f| fits(f) && (hinted(m, f) || joins::hinted(m, f) || joins::formats(f))) { return; }
    let types = infer::module(m);
    for (id, types) in types.iter().enumerate() {
        let f = &m.functions[id];
        if !fits(f) { continue; }
        if joins::formats(f) {
            for pc in joins::plain(f, types, &Ends::of(f), &entered(f)) {
                let f = &mut m.functions[id];
                if let Op::Format { dst, src, .. } = f.code[pc].op { f.code[pc].op = Op::Copy { dst, src }; }
            }
        }
        let f = &m.functions[id];
        // A chain keeps the places of its instructions, for which the types are.
        let chains = if joins::hinted(m, f) { joins::find(m, f, types, &Ends::of(f)) } else { vec![] };
        let (mut joined, mut late) = (BTreeSet::new(), BTreeMap::new());
        for c in chains {
            let c = c.write(&mut m.functions[id]);
            if !c.runs { joined.insert(c.at); }
            for (at, op) in c.before { late.entry(at).or_insert_with(Vec::new).push(op); }
        }
        let f = &m.functions[id];
        if !hinted(m, f) {
            if !late.is_empty() {
                replace(&mut m.functions[id], |pc, op, out| {
                    out.extend(late.remove(&pc).unwrap_or_default());
                    out.push(op);
                });
            }
            continue;
        }
        let (ends, enters) = (Ends::of(f), entered(f));
        let mut found: BTreeMap<usize, Found> = (0..f.code.len())
            .filter_map(|pc| Some((pc, find(m, f, types, &ends, &enters, &joined, pc)?))).collect();
        let mut gone: BTreeSet<usize> = found.values().flat_map(|c| c.behind.iter().copied()).collect();
        let f = &mut m.functions[id];
        let moved: BTreeMap<usize, Vec<Op>> = found.iter()
            .map(|(&pc, c)| (pc, c.behind.iter().map(|&at| f.code[at].op.clone()).collect())).collect();
        // One register for results of a kind, so that those for numbers never hold a reference.
        let first = f.regs;
        f.regs += 3 + usize::from(found.values().any(|c| c.register() == TEXTS));
        replace_with(f, |pc, op, out| {
            out.extend(late.remove(&pc).unwrap_or_default());
            if gone.remove(&pc) { return vec![]; }
            let Some(c) = found.remove(&pc) else {
                out.push(op);
                return vec![];
            };
            c.write(first, moved.get(&pc).map_or(&[][..], Vec::as_slice), op).finish(out)
        });
    }
}

/// Which of the registers for results of a kind texts go to.
const TEXTS: usize = 3;

/// A call with an attempt in front of it.
struct Found {
    id: Intrinsic,
    kinds: Kinds,
    on: Reg,
    args: Vec<Reg>,
    /// What the lookup found, where that stays before the arguments.
    callee: Option<Reg>,
    /// The instructions that move behind the attempt, in their order.
    behind: Vec<usize>,
    dst: Option<Reg>,
}

/// The lookup that the call at `pc` seems to run what it found of, and what that would be. Only a guess: something
/// between them can jump.
fn method(m: &Module, f: &Function, pc: usize) -> Option<(usize, Intrinsic, Kinds)> {
    let Op::Call { callee, receiver: Some(_), args, results: Results::To { count: 0 | 1, .. } } = &f.code[pc].op else { return None };
    if args.open { return None; }
    for at in (0..pc).rev().take(MOST_LOOKED) {
        let op = &f.code[at].op;
        if let Op::GetField { dst, name: Const::Text(name), called: true, .. } = op {
            if dst == callee { return declared(m, m.rules_at(f, pc), name, args.regs.len()).map(|(id, kinds)| (at, id, kinds)); }
        }
        let mut written = false;
        op.visit(&mut |r, writes| written |= writes && r == *callee);
        if written { return None; }
    }
    None
}

/// The attempt that does what the function `id` of values of `kind` does, or `id` itself.
fn attempt(kind: u8, id: Intrinsic) -> Intrinsic {
    use Intrinsic as I;
    [I::TextFind, I::TextFindLast, I::TextContains, I::TextSlice, I::TextConcat, I::TextAt].into_iter()
        .find(|&of| attempted_as(of, kind) == id).unwrap_or(id)
}

/// The one library method with an operation that the name can stand for, and the kinds of values that have it.
fn declared(m: &Module, rules: Rules, name: &[u8], count: usize) -> Option<(Intrinsic, Kinds)> {
    use Intrinsic as I;
    if rules.has(Rules::FIELD_ROLES) || rules.has(Rules::NIL_MUTATORS) || rules.has(Rules::NIL_REMOVES) { return None; }
    let named = |kind: u8, all: &[(u8, String, Intrinsic)]| all.iter().filter(|(k, n, _)| *k == kind && n.as_bytes() == name).count();
    let mut found: Option<(Intrinsic, Kinds)> = None;
    for &(kind, ref n, id) in &m.library.methods {
        let id = attempt(kind, id);
        if n.as_bytes() != name || attempted(id).is_none_or(|n| !n.contains(&count)) { continue; }
        let fits = match id {
            I::ListPush | I::ListPop | I::ListShift | I::ListReverse | I::TextJoin => kind == abi::ON_LIST,
            I::TextUnitAt | I::TextCodePointAt | I::TextCharAt => kind == abi::ON_TEXT && rules.index() == ZERO_BASED,
            I::TextAt => matches!(kind, abi::ON_TEXT | abi::ON_LIST) && rules.index() == ZERO_BASED,
            I::TextFind | I::TextFindLast | I::TextContains | I::TextSlice | I::TextConcat => matches!(kind, abi::ON_TEXT | abi::ON_LIST),
            I::TextStartsWith | I::TextEndsWith | I::TextCollate | I::TextLower | I::TextUpper | I::TextTrim | I::TextTrimStart | I::TextTrimEnd
            | I::TextBetween | I::TextRepeat | I::TextSubstringBack | I::TextPadStart | I::TextPadEnd | I::PatternSplit | I::PatternReplace
            | I::PatternReplaceAll => kind == abi::ON_TEXT,
            I::NumberToRadix | I::NumberToFixed => kind == abi::ON_NUMBER,
            I::PatternTest | I::PatternExec => kind == abi::ON_REGEX,
            I::MapGet | I::MapSet => kind == abi::ON_MAP,
            I::SetAdd => kind == abi::ON_SET,
            I::MapHas | I::MapDelete | I::MapClear => matches!(kind, abi::ON_MAP | abi::ON_SET),
            _ => false,
        };
        if !fits || named(kind, &m.library.methods) != 1 || named(kind, &m.library.properties) != 0 { continue; }
        let kinds = Kinds::of(&[kind]);
        found = Some(match found {
            None => (id, kinds),
            Some((same, all)) if same == id => (id, Kinds(all.0 | kinds.0)),
            // Programs ask for the text of a number far more often than for that of a list.
            Some((I::TextJoin, _)) if id == I::NumberToRadix => (id, kinds),
            Some(all @ (I::NumberToRadix, _)) if id == I::TextJoin => all,
            Some(_) => return None,
        });
    }
    found
}

/// Whether a lookup sees nothing of the operation, nor that of the lookup, in whatever order they run.
fn quiet(op: &Op, rules: Rules, types: &Types, pc: usize) -> bool {
    match op {
        Op::Nop => true,
        Op::Const { .. } | Op::Copy { .. } | Op::GetCapture { .. } | Op::GetStatic { once: true, .. } | Op::Binary { .. } | Op::Negate { .. } | Op::Increment { .. }
        | Op::Invert { .. } | Op::Compare { .. } | Op::Truth { .. } | Op::Convert { .. } | Op::IsKind { .. } | Op::Library { .. }
        | Op::New { kind: abi::LIST | abi::TUPLE, .. } | Op::NewSized { .. } | Op::Closure { .. } | Op::NewCell { .. } => opt::pure(op, rules, types, pc),
        // A key that is a text is one as it is.
        Op::New { kind: abi::OBJECT | abi::MAP, items, .. } => items.iter().step_by(2).all(|&key| types.get(pc, key) == Type::Text),
        _ => false,
    }
}

/// `joined` are the instructions that join texts and numbers alone.
fn find(m: &Module, f: &Function, types: &Types, ends: &Ends, enters: &BTreeSet<usize>, joined: &BTreeSet<usize>, pc: usize) -> Option<Found> {
    let (lookup, id, mut kinds) = method(m, f, pc)?;
    let Op::Call { callee, receiver: Some(on), args, results: Results::To { first, count } } = &f.code[pc].op else { return None };
    let only = match types.get(pc, *on) {
        Type::Text => Some(abi::ON_TEXT),
        Type::Num => Some(abi::ON_NUMBER),
        _ => None,
    };
    if let Some(kind) = only {
        if !kinds.has(kind) { return None; }
        kinds = Kinds::of(&[kind]);
    }
    let dst = (*count == 1).then_some(*first);
    // Nothing but the call reads what these hold.
    let ours = |r: Reg| (r == *callee || r == *on || args.regs.contains(&r)) && (ends.ends(pc, r) || dst == Some(r));
    let mut from: BTreeMap<Reg, Reg> = BTreeMap::new();
    let (mut read, mut written) = (BTreeSet::new(), BTreeSet::new());
    let (mut behind, mut looked) = (vec![], false);
    for at in (0..pc).rev().take(MOST_BEFORE) {
        if enters.contains(&(at + 1)) { break; }
        let op = &f.code[at].op;
        let free = |r: Reg| ours(r) && !read.contains(&r) && !written.contains(&r) && !from.values().any(|&x| x == r);
        if at == lookup {
            let Op::GetField { on: at_on, .. } = op else { break };
            if at_on != on || written.contains(on) || !free(*callee) || callee == on || args.regs.contains(callee) { break; }
            looked = true;
            written.insert(*callee);
            behind.push(at);
            continue;
        }
        match *op {
            Op::Copy { dst: to, src } if to != src && free(to) && !written.contains(&src) => {
                from.insert(to, src);
                written.insert(to);
                behind.push(at);
            }
            _ if joined.contains(&at) || quiet(op, m.rules_at(f, at), types, at) => op.visit(&mut |r, writes| { if writes { written.insert(r); } else { read.insert(r); } }),
            _ => break,
        }
    }
    behind.reverse();
    let source = |r: &Reg| from.get(r).copied().unwrap_or(*r);
    Some(Found {
        id, kinds, on: source(on), args: args.regs.iter().map(source).collect(), callee: (!looked).then_some(*callee), behind, dst,
    })
}

impl Found {
    /// Which of the registers for results its own goes to.
    fn register(&self) -> usize {
        match attempt_gives(self.id, self.kinds, Type::Num) {
            Type::Num => 0,
            Type::Bool => 1,
            Type::Text => TEXTS,
            _ => 2,
        }
    }

    /// The attempt, the instructions that moved and the call itself. `first` is the first of the registers for results.
    fn write(self, first: Reg, behind: &[Op], call: Op) -> Sequence {
        use Intrinsic as I;
        let mut s = Sequence::default();
        let (other, end) = (s.label(), s.label());
        let result = first + self.register();
        s.branch(Op::Attempt { dst: result, id: self.id, on: self.on, kinds: self.kinds, callee: self.callee, args: self.args, other: 0 }, other);
        match self.dst {
            Some(dst) => s.op(Op::Copy { dst, src: result }),
            // What nobody takes goes at once.
            None if matches!(self.id, I::ListPop | I::ListShift) => s.op(Op::Release { src: result }),
            None => {}
        }
        s.jump(end);
        s.bind(other);
        behind.iter().for_each(|op| s.op(op.clone()));
        s.op(call);
        s.bind(end);
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{Args, Arith, Builder};

    fn program(rules: Rules, build: impl FnOnce(&mut Builder)) -> Vec<Op> {
        let mut b = Builder::new("main", 3);
        build(&mut b);
        b.ret([]);
        let mut m = Module { rules, functions: vec![b.finish().unwrap()], init: vec![0], ..Module::default() };
        m.library.methods = [
            (abi::ON_LIST, "push", Intrinsic::ListPush), (abi::ON_LIST, "pop", Intrinsic::ListPop), (abi::ON_TEXT, "unit", Intrinsic::TextUnitAt),
            (abi::ON_TEXT, "find", Intrinsic::TextFind), (abi::ON_TEXT, "begins", Intrinsic::TextStartsWith),
            (abi::ON_MAP, "has", Intrinsic::MapHas), (abi::ON_SET, "has", Intrinsic::MapHas), (abi::ON_MAP, "get", Intrinsic::MapGet),
            (abi::ON_LIST, "find", Intrinsic::ListIndexOf), (abi::ON_LIST, "holds", Intrinsic::ListContains),
            (abi::ON_LIST, "part", Intrinsic::ListSlice), (abi::ON_TEXT, "part", Intrinsic::TextSlice), (abi::ON_TEXT, "lower", Intrinsic::TextLower),
            (abi::ON_LIST, "show", Intrinsic::TextJoin), (abi::ON_NUMBER, "show", Intrinsic::NumberToRadix), (abi::ON_TEXT, "show", Intrinsic::ToText),
            (abi::ON_LIST, "twice", Intrinsic::ListPush), (abi::ON_MAP, "twice", Intrinsic::MapGet), (abi::ON_LIST, "size", Intrinsic::ListPop),
        ].map(|(kind, name, id)| (kind, name.to_string(), id)).to_vec();
        m.library.properties = vec![(abi::ON_LIST, "size".into(), Intrinsic::Length)];
        m.check().unwrap();
        module(&mut m);
        m.check().unwrap();
        m.functions[0].code.iter().map(|i| i.op.clone()).collect()
    }

    fn find(b: &mut Builder, on: Reg, name: &str) -> Reg {
        let f = b.reg();
        b.emit(Op::GetField { dst: f, on, name: Const::text(name), called: true });
        f
    }

    fn call(b: &mut Builder, callee: Reg, on: Reg, args: &[Reg], dst: Option<Reg>) {
        let results = dst.map_or(Results::NONE, Results::one);
        b.emit(Op::Call { callee, receiver: Some(on), args: Args::from(args.to_vec()), results });
    }

    fn attempts(ops: &[Op]) -> Vec<&Op> { ops.iter().filter(|op| matches!(op, Op::Attempt { .. })).collect() }

    #[test]
    fn a_lookup_and_copies_move_behind_the_attempt() {
        let ops = program(Rules::DOUBLE_NUMBERS, |b| {
            let on = b.reg();
            b.copy(on, 0);
            let f = find(b, on, "push");
            let (item, two) = (b.reg(), b.reg());
            b.constant(two, Const::Num(2.0));
            b.emit(Op::Binary { dst: two, op: Arith::Mul, lhs: two, rhs: Const::Num(3.0).into(), in_place: false });
            b.copy(item, two);
            call(b, f, on, &[item], None);
        });
        let (on, f, item, two) = (3, 4, 5, 6);
        assert_eq!(ops[2..], [
            Op::Attempt { dst: 7, id: Intrinsic::ListPush, on: 0, kinds: Kinds::of(&[abi::ON_LIST]), callee: None, args: vec![two], other: 4 },
            Op::Jump { to: 8 },
            Op::Copy { dst: on, src: 0 }, Op::GetField { dst: f, on, name: Const::text("push"), called: true }, Op::Copy { dst: item, src: two },
            Op::Call { callee: f, receiver: Some(on), args: Args::one(item), results: Results::NONE },
            Op::Return { values: Args::none() },
        ]);
    }

    #[test]
    fn a_lookup_moves_behind_what_makes_the_arguments() {
        let moved = |make: &dyn Fn(&mut Builder, Reg)| {
            let ops = program(Rules::DOUBLE_NUMBERS, |b| {
                let (f, item) = (find(b, 0, "push"), b.reg());
                make(b, item);
                call(b, f, 0, &[item], None);
            });
            let [Op::Attempt { callee, .. }] = attempts(&ops)[..] else { panic!("{ops:?}") };
            callee.is_none()
        };
        let object = |kind: u32, key: Const| move |b: &mut Builder, item: Reg| {
            let name = b.reg();
            b.constant(name, key.clone());
            b.emit(Op::New { dst: item, kind, items: vec![name, 1] });
        };
        assert!(moved(&object(abi::OBJECT, Const::text("name"))));
        assert!(moved(&object(abi::MAP, Const::text("name"))));
        // Another key is made one, and a class is told of what derives from it.
        assert!(!moved(&object(abi::OBJECT, Const::Num(1.0))));
        assert!(!moved(&object(abi::CLASS, Const::text("name"))));
        assert!(!moved(&|b, item| b.emit(Op::New { dst: item, kind: abi::OBJECT, items: vec![2, 1] })));
        assert!(moved(&|b, item| b.emit(Op::New { dst: item, kind: abi::LIST, items: vec![0, 1, 2] })));
        assert!(moved(&|b, item| b.emit(Op::New { dst: item, kind: abi::OBJECT, items: vec![] })));
    }

    #[test]
    fn a_lookup_stays_before_arguments_that_can_run_code() {
        let ops = program(Rules::DOUBLE_NUMBERS, |b| {
            let (f, item, out) = (find(b, 0, "get"), b.reg(), b.reg());
            b.get_field(item, 1, "field");
            call(b, f, 0, &[item], Some(out));
        });
        assert!(matches!(ops[0], Op::GetField { dst: 3, called: true, .. }));
        assert!(matches!(attempts(&ops)[..], [Op::Attempt { callee: Some(3), on: 0, .. }]));
        // A remainder runs nothing, but where it can raise.
        for (rules, moves) in [(Rules::DOUBLE_NUMBERS, true), (Rules::DOUBLE_NUMBERS.with(Rules::ZERO_DIVISION_THROWS), false)] {
            let ops = program(rules, |b| {
                let n = b.reg();
                b.constant(n, Const::Num(2.0));
                let (f, item, out) = (find(b, 0, "get"), b.reg(), b.reg());
                b.emit(Op::Binary { dst: item, op: Arith::Mod, lhs: n, rhs: Const::Num(3.0).into(), in_place: false });
                call(b, f, 0, &[item], Some(out));
            });
            assert!(matches!(attempts(&ops)[..], [Op::Attempt { callee, .. }] if callee.is_none() == moves));
        }
        // A register that is written on the way holds another receiver by the call.
        let ops = program(Rules::DOUBLE_NUMBERS, |b| {
            let f = find(b, 0, "pop");
            b.copy(0, 1);
            call(b, f, 0, &[], None);
        });
        assert!(matches!(attempts(&ops)[..], [Op::Attempt { callee: Some(3), .. }]));
    }

    #[test]
    fn a_name_of_several_kinds_is_attempted_when_all_run_the_same() {
        let one = |rules: Rules, name: &str, args: &[Reg]| {
            let ops = program(rules, |b| {
                let (f, out) = (find(b, 0, name), b.reg());
                call(b, f, 0, args, Some(out));
            });
            attempts(&ops).first().map(|op| match op { Op::Attempt { id, kinds, .. } => (*id, *kinds), _ => unreachable!() })
        };
        let both = Kinds::of(&[abi::ON_MAP, abi::ON_SET]);
        let text = Kinds::of(&[abi::ON_TEXT]);
        assert_eq!(one(Rules::DOUBLE_NUMBERS, "find", &[1]), Some((Intrinsic::TextFind, Kinds::of(&[abi::ON_TEXT, abi::ON_LIST]))));
        assert_eq!(one(Rules::DOUBLE_NUMBERS, "holds", &[1]), Some((Intrinsic::TextContains, Kinds::of(&[abi::ON_LIST]))));
        assert_eq!(one(Rules::DOUBLE_NUMBERS, "begins", &[1]), Some((Intrinsic::TextStartsWith, text)));
        assert_eq!(one(Rules::DOUBLE_NUMBERS, "find", &[1, 2]), None);
        assert_eq!(one(Rules::DOUBLE_NUMBERS, "has", &[1]), Some((Intrinsic::MapHas, both)));
        // Two functions, a property, another number of arguments, and rules under which a call does more.
        assert_eq!(one(Rules::DOUBLE_NUMBERS, "twice", &[1]), None);
        assert_eq!(one(Rules::DOUBLE_NUMBERS, "size", &[]), None);
        assert_eq!(one(Rules::DOUBLE_NUMBERS, "push", &[1, 2]), None);
        assert_eq!(one(Rules::DOUBLE_NUMBERS, "other", &[1]), None);
        for rule in [Rules::FIELD_ROLES, Rules::NIL_MUTATORS, Rules::NIL_REMOVES] {
            assert_eq!(one(Rules::DOUBLE_NUMBERS.with(rule), "push", &[1]), None);
        }
    }

    #[test]
    fn a_receiver_of_a_known_type_leaves_one_kind() {
        let one = |on: Option<Const>, name: &str| {
            let ops = program(Rules::DOUBLE_NUMBERS, |b| {
                let (on, out) = (match on { None => 0, Some(on) => { let r = b.reg(); b.constant(r, on); r } }, b.reg());
                let f = find(b, on, name);
                call(b, f, on, &[], Some(out));
            });
            attempts(&ops).first().map(|op| match op { Op::Attempt { id, kinds, .. } => (*id, *kinds), _ => unreachable!() })
        };
        let text = || Some(Const::text("some"));
        assert_eq!(one(None, "part"), Some((Intrinsic::TextSlice, Kinds::of(&[abi::ON_TEXT, abi::ON_LIST]))));
        assert_eq!(one(text(), "part"), Some((Intrinsic::TextSlice, Kinds::of(&[abi::ON_TEXT]))));
        assert_eq!(one(Some(Const::Num(1.5)), "part"), None);
        // The text of a number before that of a list. Nothing makes one of a text.
        assert_eq!(one(None, "show"), Some((Intrinsic::NumberToRadix, Kinds::of(&[abi::ON_NUMBER]))));
        assert_eq!(one(text(), "show"), None);
    }

    #[test]
    fn results_that_are_always_texts_have_a_register_of_their_own() {
        let into = |name: &str| {
            let ops = program(Rules::DOUBLE_NUMBERS, |b| {
                let (f, out) = (find(b, 0, name), b.reg());
                call(b, f, 0, &[], Some(out));
            });
            attempts(&ops).first().map(|op| match op { Op::Attempt { dst, .. } => *dst, _ => unreachable!() })
        };
        assert_eq!([into("part"), into("lower"), into("show")], [Some(5 + 2), Some(5 + TEXTS), Some(5 + TEXTS)]);
    }

    #[test]
    fn an_operand_that_is_read_later_keeps_its_copy() {
        let ops = program(Rules::DOUBLE_NUMBERS, |b| {
            let (f, item) = (find(b, 0, "push"), b.reg());
            b.copy(item, 1);
            call(b, f, 0, &[item], None);
            b.set_global("kept", item);
        });
        assert!(matches!(ops[0], Op::Copy { .. }));
        assert!(matches!(&attempts(&ops)[..], [Op::Attempt { args, .. }] if args[..] == [4]));
    }
}
