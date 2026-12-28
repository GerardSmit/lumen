//! Numbers that are integers wherever they go, kept in an I64 instead of an F64.
//!
//! An F64 is one when it is an integer constant, was converted from an integer, or is what integer
//! arithmetic on such numbers gives as long as nothing gets past the integers an F64 holds exactly.
//! That is found for the whole function at once, so a counter may be passed through any number of
//! places where ways meet: loops inside of others, their copies, a step that only some iterations
//! make. Numbers that meet are kept in the same way, when more is done with them that takes integers
//! than that takes an F64.
use super::induction::tested_within;
use super::{const_of, incoming_all, remove_params, signed_float_condition, Constants};
use crate::cfg::Cfg;
use crate::ir::*;
use crate::settle::way_past;
use crate::version::Fast;
use lumen_common::fasthash::FastMap;

/// How far from zero a number may be, at least 1. Unknown while 0.
pub(super) type Size = u64;

/// What one operation adds to another stays below this.
pub(super) const SMALL: Size = MemFlags::MAX_LENGTH;
/// Block parameters: they start at a small number and grow by steps of at most [`STEP`], which takes
/// one loop hours to get past the integers an F64 holds.
const COUNTER: Size = 1 << 52;
/// A counter and a small number.
const FAR: Size = 1 << 53;
const NONE: Size = u64::MAX;

const STEP: Size = 1024;

/// The integer `v` is a constant of, including both exact endpoints.
pub(super) fn exact_const(f: &Function, v: Value) -> Option<i64> {
    if f.value_type(v) != Type::F64 {
        return None;
    }
    let bits = const_of(f, v)?;
    let x = f64::from_bits(bits);
    (x.fract() == 0.0 && x.abs() <= FAR as f64 && bits != (-0.0f64).to_bits()).then_some(x as i64)
}

/// A small integer for the arithmetic range analysis.
pub(super) fn whole_const(f: &Function, v: Value) -> Option<i64> {
    exact_const(f, v).filter(|n| n.unsigned_abs() < SMALL)
}

/// How far from zero the I64 or I32 `v` is at most, looking through `depth` places where ways meet.
fn reach(f: &Function, cfg: &Cfg, v: Value, depth: u32) -> Size {
    reach_within(f, cfg, v, depth, &mut Vec::new(), &mut 96)
}

/// [`reach`], after looking at `left` values at most. `open`: the parameters whose arguments are looked at, which
/// are counters if those are.
fn reach_within(f: &Function, cfg: &Cfg, v: Value, depth: u32, open: &mut Vec<Value>, left: &mut u32) -> Size {
    let v = f.resolve(v);
    let short = f.value_type(v) == Type::I32;
    // What wraps around may be anything.
    let fits = |n: Option<Size>| match n {
        Some(n) if n <= if short { 1 << 31 } else { SMALL } => n.max(1),
        _ if short => 1 << 31,
        Some(COUNTER) => COUNTER,
        _ => NONE,
    };
    if let Some(n) = const_of(f, v) {
        return fits(Some(if short { (n as i32).unsigned_abs().into() } else { (n as i64).unsigned_abs() }));
    }
    if *left == 0 {
        return fits(None);
    }
    *left -= 1;
    match f.values[v.index()].def {
        ValueDef::Param(..) if open.contains(&v) => fits(Some(COUNTER)),
        ValueDef::Param(b, k) if depth > 0 && b != f.entry() => {
            let mut most = 1;
            // (A block made since then.)
            if b.index() >= cfg.idom.len() {
                return fits(None);
            }
            open.push(v);
            for &p in &cfg.preds[b.index()] {
                let Some(t) = f.terminator(p) else {
                    most = NONE;
                    break;
                };
                for c in f.inst(t).successors() {
                    if c.block != b || most == NONE {
                        continue;
                    }
                    // (A parameter that the ways to its block do not give a value yet.)
                    let Some(&arg) = c.args.get(k as usize) else {
                        most = NONE;
                        continue;
                    };
                    if f.resolve(arg) != v {
                        let mut size = reach_within(f, cfg, arg, depth - 1, open, left);
                        if size == NONE && !short {
                            size = fits(tested_within(f, cfg, arg, p));
                        }
                        most = most.max(size);
                    }
                }
            }
            open.pop();
            most
        }
        ValueDef::Result(i, 0) => {
            let mut of = |v: Value| Some(reach_within(f, cfg, v, depth, open, left)).filter(|&n| n != NONE);
            let by = |n: Value| const_of(f, n).filter(|&n| n < f.value_type(v).bits().into());
            let step = |v: Value| const_of(f, v).is_some_and(|n| (n as i64).unsigned_abs() <= STEP);
            match *f.inst(i) {
                InstData::Load { kind, .. } => match f.mem_flags(i).length_max(kind) {
                    Some(max) => max,
                    None if kind.bytes() < 4 || (kind.bytes() == 4 && !short) => 1 << (8 * kind.bytes()),
                    None => fits(None),
                },
                InstData::IntCmp { .. } | InstData::FloatCmp { .. } => 1,
                InstData::Convert { op: ConvOp::Uext, .. } => 1 << 32,
                InstData::Convert { op: ConvOp::Sext | ConvOp::Wrap, arg, .. } => fits(of(arg)),
                // An integer that was an F64 in between.
                InstData::Convert { op: ConvOp::ToSintAny | ConvOp::ToSint, arg, .. } => match f.values[f.resolve(arg).index()].def {
                    ValueDef::Result(i, 0) => match *f.inst(i) {
                        InstData::Convert { op: ConvOp::FromSint | ConvOp::FromUint, arg, .. } if f.value_type(arg) == Type::I32 => fits(Some(1 << 32)),
                        InstData::Convert { op: ConvOp::FromSint, arg, .. } => fits(of(arg)),
                        _ => fits(None),
                    },
                    _ => fits(None),
                },
                InstData::Select { if_true, if_false, .. } => fits(of(if_true).and_then(|n| Some(n.max(of(if_false)?)))),
                InstData::Binary { op, args: [a, b] } => fits(match op {
                    BinaryOp::Band => const_of(f, b).filter(|&m| m <= if short { i32::MAX as u64 } else { SMALL }),
                    BinaryOp::Ushr => by(b).filter(|&n| n > 0).map(|n| 1 << (f.value_type(v).bits() as u64 - n)),
                    BinaryOp::Sshr => by(b).and_then(|n| Some((of(a)? + (1 << n) - 1) >> n)),
                    BinaryOp::Iadd | BinaryOp::Isub => of(a).and_then(|x| if x == COUNTER && step(b) { Some(x) } else { Some(x + of(b)?) }),
                    BinaryOp::Imul => of(a).and_then(|x| x.checked_mul(of(b)?)),
                    _ => None,
                }),
                _ => fits(None),
            }
        }
        _ => fits(None),
    }
}

/// The I64 or I32 that `i` converts, and whether as an unsigned number, when all it can be is exact.
pub(super) fn leaf(f: &Function, cfg: &Cfg, i: Inst) -> Option<(Value, bool, Size)> {
    any_leaf(f, cfg, i).filter(|l| l.2 <= SMALL)
}

/// [`leaf`], which may be a counter too.
fn any_leaf(f: &Function, cfg: &Cfg, i: Inst) -> Option<(Value, bool, Size)> {
    match *f.inst(i) {
        InstData::Convert { op: ConvOp::FromSint, to: Type::F64, arg } => Some((arg, false, reach(f, cfg, arg, 12))).filter(|l| l.2 <= COUNTER),
        InstData::Convert { op: ConvOp::FromUint, to: Type::F64, arg } if f.value_type(arg) == Type::I32 => Some((arg, true, 1 << 32)),
        _ => None,
    }
}

/// What may be a negative zero, which an integer is not, where that makes a difference: it is not only added
/// to something, compared or converted to integers.
fn lost_zeros(f: &Function, cfg: &Cfg) -> Vec<bool> {
    let mut minus = vec![false; f.values.len()];
    let mut seen = vec![false; f.values.len()];
    for &i in cfg.rpo.iter().flat_map(|b| &f.blocks[b.index()].insts) {
        let data = f.inst(i);
        if let InstData::Binary { op, args } = data {
            let [a, b] = args.map(|a| f.resolve(a));
            let of = |v: Value| minus[v.index()];
            let result = match op {
                BinaryOp::Fmul => of(a) || of(b) || ![a, b].iter().any(|&v| whole_const(f, v).is_some_and(|n| n > 0)),
                BinaryOp::Fadd => of(a) && of(b),
                BinaryOp::Fsub => of(a),
                _ => false,
            };
            minus[f.results(i)[0].index()] = result;
        }
        let blind = match data {
            InstData::Binary { op: BinaryOp::Fadd | BinaryOp::Fsub | BinaryOp::Fmul, .. } | InstData::FloatCmp { .. } => true,
            InstData::Convert { op: ConvOp::ToSintAny | ConvOp::ToSint | ConvOp::ToSintSat | ConvOp::ToSintWhole | ConvOp::ToInt32Modulo, .. } => true,
            _ => false,
        };
        if !blind {
            data.for_each_arg(|a| seen[f.resolve(a).index()] = true);
        }
    }
    minus.iter_mut().zip(seen).for_each(|(m, seen)| *m &= seen);
    minus
}

/// What `i` gives, for operands of the sizes `of`.
fn result_size(f: &Function, cfg: &Cfg, i: Inst, of: &dyn Fn(Value) -> Size) -> Size {
    match *f.inst(i) {
        InstData::Binary { op: BinaryOp::Fadd | BinaryOp::Fsub, args: [a, b] } => {
            let (x, y) = (of(a), of(b));
            let step = |v: Value, n: Size| n <= STEP && whole_const(f, f.resolve(v)).is_some();
            match (x, y) {
                (NONE, _) | (_, NONE) => NONE,
                (0, _) | (_, 0) => 0,
                _ if x <= SMALL && y <= SMALL => Some(x + y).filter(|&n| n <= SMALL).unwrap_or(NONE),
                (COUNTER, _) if step(b, y) => COUNTER,
                (_, COUNTER) if step(a, x) => COUNTER,
                (COUNTER, _) if y <= SMALL => FAR,
                (_, COUNTER) if x <= SMALL => FAR,
                _ => NONE,
            }
        }
        InstData::Binary { op: BinaryOp::Fmul, args: [a, b] } => match (of(a), of(b)) {
            (NONE, _) | (_, NONE) => NONE,
            (0, _) | (_, 0) => 0,
            (x, y) => x.checked_mul(y).filter(|&n| n <= SMALL).unwrap_or(NONE),
        },
        InstData::Select { if_true, if_false, .. } if f.value_type(if_true) == Type::F64 => match (of(if_true), of(if_false)) {
            (0, x) if x != NONE => 0,
            (x, 0) if x != NONE => 0,
            (x, y) => x.max(y),
        },
        _ => any_leaf(f, cfg, i).map_or(NONE, |l| l.2),
    }
}

/// What tests on the way to a block say of how far from zero numbers are there.
struct Limits(FastMap<Value, Vec<(Block, Size)>>);

impl Limits {
    /// For the numbers that are converted between I64 and F64.
    fn new(f: &Function, cfg: &Cfg) -> Limits {
        // By I64: the F64 it was made of, or the number itself where one is made of it.
        let mut of: FastMap<Value, Value> = FastMap::default();
        for &i in cfg.rpo.iter().flat_map(|b| &f.blocks[b.index()].insts) {
            match *f.inst(i) {
                InstData::Convert { op: ConvOp::FromSint, to: Type::F64, arg } if f.value_type(arg) == Type::I64 => {
                    let n = f.resolve(arg);
                    of.entry(n).or_insert(n);
                }
                InstData::Convert { op: ConvOp::ToSintAny | ConvOp::ToSint, to: Type::I64, arg } if f.value_type(arg) == Type::F64 => {
                    of.insert(f.results(i)[0], f.resolve(arg));
                }
                _ => {}
            }
        }
        let mut limits = Limits(FastMap::default());
        let mut all = Vec::new();
        for &b in cfg.rpo.iter().filter(|_| !of.is_empty()) {
            let Some(&InstData::Brif { cond, ref then, ref else_, .. }) = f.terminator(b).map(|t| f.inst(t)) else { continue };
            for (to, holds) in [(then.block, true), (else_.block, false)] {
                if then.block == else_.block || cfg.preds[to.index()].len() != 1 {
                    continue;
                }
                all.push(f.resolve(cond));
                while let Some(cond) = all.pop() {
                    let ValueDef::Result(i, 0) = f.values[cond.index()].def else { continue };
                    let (x, y) = match *f.inst(i) {
                        InstData::Binary { op, args } if op == if holds { BinaryOp::Band } else { BinaryOp::Bor } && all.len() < 8 => {
                            all.extend(args.map(|a| f.resolve(a)));
                            continue;
                        }
                        InstData::IntCmp { cc, args: [x, y] } => match if holds { cc } else { cc.inverse() } {
                            IntCC::Ult | IntCC::Ule => (x, y),
                            IntCC::Ugt | IntCC::Uge => (y, x),
                            _ => continue,
                        },
                        _ => continue,
                    };
                    let Some(&number) = of.get(&f.resolve(x)) else { continue };
                    let most = reach(f, cfg, y, 2);
                    if most <= SMALL {
                        limits.0.entry(number).or_default().push((to, most));
                    }
                }
            }
        }
        limits
    }

    /// How far from zero the integer `v`, which is `size` at most, is in `b`.
    fn at(&self, f: &Function, cfg: &Cfg, v: Value, b: Block, size: Size) -> Size {
        let made_of = |v: Value| match f.values[v.index()].def {
            ValueDef::Result(i, 0) => match *f.inst(i) {
                InstData::Convert { op: ConvOp::FromSint, arg, .. } => Some(f.resolve(arg)),
                _ => None,
            },
            _ => None,
        };
        let known = [Some(v), made_of(v)].into_iter().flatten().filter_map(|v| self.0.get(&v)).flatten();
        known.filter(|&&(from, _)| cfg.dominates(from, b)).fold(size, |size, &(_, most)| size.min(most))
    }
}

/// Of a comparison that tells whether an F64 is an integer: the F64, and whether the comparison
/// holds when it is one.
pub(super) fn whole_test(f: &Function, i: Inst) -> Option<(Value, bool)> {
    let InstData::FloatCmp { cc, args } = *f.inst(i) else { return None };
    let holds = match cc {
        FloatCC::Eq => true,
        FloatCC::Ne => false,
        _ => return None,
    };
    let made = |v: Value, op: ConvOp| match f.values[f.resolve(v).index()].def {
        ValueDef::Result(i, 0) => match *f.inst(i) {
            InstData::Convert { op: by, arg, .. } if by == op => Some(f.resolve(arg)),
            _ => None,
        },
        _ => None,
    };
    let [a, b] = args.map(|v| f.resolve(v));
    [(a, b), (b, a)].into_iter().find(|&(back, x)| made(back, ConvOp::FromSint).and_then(|n| made(n, ConvOp::ToSintAny)) == Some(x)).map(|(_, x)| (x, holds))
}

/// The I32 of a [`whole_test`] that also tells whether the number is one.
fn narrow_test(f: &Function, i: Inst) -> Option<Value> {
    let InstData::FloatCmp { args, .. } = *f.inst(i) else { return None };
    args.iter().find_map(|&back| match f.values[f.resolve(back).index()].def {
        ValueDef::Result(i, 0) => match *f.inst(i) {
            InstData::Convert { op: ConvOp::FromSint, arg, .. } => Some(f.resolve(arg)).filter(|&n| f.value_type(n) == Type::I32),
            _ => None,
        },
        _ => None,
    })
}

/// Whether an integer compares with `y` as with the I64 this gives.
fn bound(cc: FloatCC, y: f64) -> i64 {
    match cc {
        FloatCC::Eq | FloatCC::Ne => {
            let n = y as i64;
            if n as f64 == y { n } else { i64::MIN }
        }
        FloatCC::Lt | FloatCC::Ge if !y.is_nan() => y.ceil() as i64,
        FloatCC::Le | FloatCC::Gt if !y.is_nan() => y.floor() as i64,
        FloatCC::Lt | FloatCC::Le => i64::MIN,
        FloatCC::Gt | FloatCC::Ge => i64::MAX,
    }
}

/// [`bound`] of the value `y`, for integers up to [`FAR`] from zero.
fn put_bound(f: &mut Function, constants: &mut Constants, put: &mut dyn FnMut(&mut Function, InstData) -> Value, cc: FloatCC, y: Value) -> Value {
    let to_int = |arg| InstData::Convert { op: ConvOp::ToSintAny, to: Type::I64, arg };
    if matches!(cc, FloatCC::Eq | FloatCC::Ne) {
        let n = put(f, to_int(y));
        let back = put(f, InstData::Convert { op: ConvOp::FromSint, to: Type::F64, arg: n });
        let same = put(f, InstData::FloatCmp { cc: FloatCC::Eq, args: [back, y] });
        let none = constants.get(f, Type::I64, i64::MIN as u64);
        return put(f, InstData::Select { cond: same, if_true: n, if_false: none });
    }
    let end = (4 * FAR) as f64;
    // What is no number goes to the end that no integer is beyond.
    let (up, first) = match cc {
        FloatCC::Lt => (true, (FloatCC::Gt, -end)),
        FloatCC::Le => (false, (FloatCC::Gt, -end)),
        FloatCC::Gt => (false, (FloatCC::Lt, end)),
        _ => (true, (FloatCC::Lt, end)),
    };
    let mut y = y;
    for (cc, end) in [first, (if first.0 == FloatCC::Gt { FloatCC::Lt } else { FloatCC::Gt }, -first.1)] {
        let end = constants.get(f, Type::F64, end.to_bits());
        let within = put(f, InstData::FloatCmp { cc, args: [y, end] });
        y = put(f, InstData::Select { cond: within, if_true: y, if_false: end });
    }
    let y = put(f, InstData::Unary { op: if up { UnaryOp::Ceil } else { UnaryOp::Floor }, arg: y });
    put(f, to_int(y))
}

fn swapped(cc: FloatCC) -> FloatCC {
    match cc {
        FloatCC::Eq | FloatCC::Ne => cc,
        FloatCC::Lt => FloatCC::Gt,
        FloatCC::Le => FloatCC::Ge,
        FloatCC::Gt => FloatCC::Lt,
        FloatCC::Ge => FloatCC::Le,
    }
}

/// Numbers that meet, by union.
struct Webs(Vec<u32>);

impl Webs {
    fn root(&mut self, v: Value) -> usize {
        let mut x = v.index();
        while self.0[x] as usize != x {
            self.0[x] = self.0[self.0[x] as usize];
            x = self.0[x] as usize;
        }
        x
    }

    fn join(&mut self, a: Value, b: Value) {
        let (a, b) = (self.root(a), self.root(b));
        self.0[a] = b as u32;
    }
}

/// The way into the fast copy of a loop, where a number is tested once.
pub(crate) struct Door {
    pub(crate) header: Block,
    pub(crate) from: Block,
    /// Where it leads when the number is no integer, and what that takes.
    fail: Block,
    pub(crate) past: Vec<Value>,
}

pub(crate) fn doors(f: &Function, cfg: &Cfg, copies: &[Fast]) -> Vec<Door> {
    let mut doors: Vec<Door> = Vec::new();
    for c in copies {
        if !cfg.is_reachable(c.header) || !cfg.is_reachable(c.fail) || doors.iter().any(|d| d.header == c.header) {
            continue;
        }
        let mut from = cfg.preds[c.header.index()].iter().filter(|&&p| !cfg.dominates(c.header, p));
        let (Some(&from), None) = (from.next(), from.next()) else { continue };
        if !matches!(f.terminator(from).map(|t| f.inst(t)), Some(InstData::Jump { .. })) {
            continue;
        }
        if let Some(past) = way_past(f, cfg, from, c.fail) {
            doors.push(Door { header: c.header, from, fail: c.fail, past });
        }
    }
    doors
}

/// Keep numbers that are integers in an I64. `copies`: the fast copies of loops, which a number that
/// may be none enters when a test finds it to be one.
pub(crate) fn keep_integers(f: &mut Function, cfg_slot: &mut Option<Cfg>, copies: &[Fast]) -> bool {
    let entry = f.entry();
    let floats = |f: &Function, b: Block| b != entry && f.blocks[b.index()].params.iter().any(|&v| f.value_type(v) == Type::F64);
    let low = |f: &Function, i: Inst| matches!(*f.inst(i), InstData::Convert { op: ConvOp::ToInt32Modulo, arg, .. } if f.i64_source(arg).is_some());
    if !f.layout.iter().any(|&b| floats(f, b) || f.blocks[b.index()].insts.iter().any(|&i| low(f, i))) {
        return false;
    }
    f.resolve_aliases();
    let cfg = cfg_slot.get_or_insert_with(|| Cfg::new(f));
    f.layout.retain(|&b| cfg.is_reachable(b));
    let doors = doors(f, cfg, copies);
    let incoming = incoming_all(f);

    // Sizes, assuming that parameters are counters until they are not.
    let n = f.values.len();
    let mut sizes: Vec<Size> = vec![0; n];
    let lost = lost_zeros(f, cfg);
    let limits = Limits::new(f, cfg);
    let mut changed = true;
    while changed {
        changed = false;
        for &b in &cfg.rpo {
            for (k, &p) in f.blocks[b.index()].params.iter().enumerate() {
                if f.value_type(p) != Type::F64 || sizes[p.index()] == NONE {
                    continue;
                }
                let mut size = if b == entry { NONE } else { 0 };
                for &(t, slot) in incoming.of(b) {
                    let a = f.resolve(f.inst(t).successors()[slot as usize].args[k]);
                    let from = if whole_const(f, a).is_some() { 1 } else { sizes[a.index()] };
                    size = match from {
                        0 => size,
                        NONE | FAR if !doors.iter().any(|d| d.header == b && f.terminator(d.from) == Some(t)) => NONE,
                        _ => size.max(COUNTER),
                    };
                }
                changed |= std::mem::replace(&mut sizes[p.index()], size) != size;
            }
            for &i in &f.blocks[b.index()].insts {
                let &[v] = f.results(i) else { continue };
                if f.value_type(v) != Type::F64 || sizes[v.index()] == NONE {
                    continue;
                }
                let of = |a: Value| {
                    let a = f.resolve(a);
                    match whole_const(f, a) {
                        Some(n) => n.unsigned_abs().max(1),
                        None if matches!(sizes[a.index()], COUNTER | FAR) => limits.at(f, cfg, a, b, sizes[a.index()]),
                        None => sizes[a.index()],
                    }
                };
                let size = if lost[v.index()] { NONE } else { result_size(f, cfg, i, &of) };
                changed |= std::mem::replace(&mut sizes[v.index()], size) != size;
            }
        }
    }
    let whole = |v: Value| !matches!(sizes[v.index()], 0 | NONE);

    // What meets, what is done with it, and what needs an F64.
    let mut webs = Webs((0..n as u32).collect());
    let mut gain = vec![0u64; n];
    let mut need = vec![0u64; n];
    let mut some = vec![false; n];
    let mut depth = vec![0u32; f.blocks.len()];
    for lp in cfg.natural_loops() {
        lp.blocks.iter().for_each(|b| depth[b.index()] += 1);
    }
    let mut home = vec![entry; n];
    for &b in &cfg.rpo {
        let block = &f.blocks[b.index()];
        block.params.iter().chain(block.insts.iter().flat_map(|&i| f.results(i))).for_each(|v| home[v.index()] = b);
    }
    // What an integer in `b` is compared with that is the same all through a loop around `b`.
    let fixed = |f: &Function, v: Value, b: Block| const_of(f, v).is_some() || depth[home[v.index()].index()] < depth[b.index()];
    // Whether converted integers are read as such.
    let mut bounds = false;
    let weight = |f: &Function, b: Block| if f.blocks[b.index()].cold { 0 } else { 1u64 << (3 * depth[b.index()].min(6)) };
    for &b in &cfg.rpo {
        let w = weight(f, b);
        for &i in &f.blocks[b.index()].insts {
            let data = f.inst(i);
            match *data {
                InstData::Convert { op: ConvOp::ToSintAny | ConvOp::ToSint | ConvOp::ToSintSat | ConvOp::ToSintWhole | ConvOp::ToInt32Modulo, arg, .. } if whole(arg) => {
                    gain[arg.index()] += w.max(1);
                    bounds |= low(f, i);
                    continue;
                }
                InstData::FloatCmp { args: [a, c], .. } => {
                    if let Some((x, _)) = whole_test(f, i) {
                        if whole(x) {
                            gain[x.index()] += w.max(1);
                        }
                        continue;
                    }
                    let known = |v: Value| whole(v) || whole_const(f, v).is_some();
                    if known(a) && known(c) {
                        [a, c].into_iter().filter(|&v| whole(v)).for_each(|v| gain[v.index()] += w);
                        continue;
                    }
                    if let Some((x, _)) = [(a, c), (c, a)].into_iter().find(|&(x, y)| whole(x) && fixed(f, y, b)) {
                        gain[x.index()] += w;
                        bounds |= w != 0;
                        continue;
                    }
                }
                InstData::Binary { .. } | InstData::Select { .. } => {
                    if let &[v] = f.results(i) {
                        if whole(v) {
                            some[v.index()] = true;
                            data.for_each_arg(|a| {
                                if whole(a) && whole_const(f, a).is_none() {
                                    webs.join(v, a);
                                }
                            });
                            continue;
                        }
                    }
                }
                _ => {}
            }
            if data.is_terminator() {
                for c in data.successors() {
                    let to = weight(f, c.block).min(w);
                    for (&p, &a) in f.blocks[c.block.index()].params.iter().zip(&c.args) {
                        if whole(p) {
                            some[p.index()] = true;
                            if whole(a) {
                                webs.join(p, a);
                            }
                        } else if whole(a) {
                            need[a.index()] = need[a.index()].max(to);
                        }
                    }
                }
                if !data.successors().is_empty() {
                    continue;
                }
            }
            data.for_each_arg(|a| {
                if whole(a) {
                    need[a.index()] = need[a.index()].max(w);
                }
            });
        }
    }
    let mut total = vec![(0u64, 0u64, false); n];
    for v in (0..n as u32).map(Value).filter(|&v| whole(v)) {
        // Where only arithmetic takes a converted integer, that needs no conversion then.
        let spared = match f.values[v.index()].def {
            ValueDef::Result(i, 0) if need[v.index()] == 0 && matches!(f.inst(i), InstData::Convert { .. }) => weight(f, home[v.index()]),
            _ => 0,
        };
        let t = &mut total[webs.root(v)];
        *t = (t.0 + gain[v.index()] + spared, t.1 + need[v.index()], t.2 | some[v.index()]);
    }
    let kept: Vec<bool> = (0..n as u32)
        .map(Value)
        .map(|v| {
            whole(v) && whole_const(f, v).is_none() && {
                let (gain, need, some) = total[webs.root(v)];
                some && gain > 0 && gain >= need
            }
        })
        .collect();
    if !kept.contains(&true) && !bounds {
        return false;
    }

    // The I64 for each.
    let mut constants = Constants::default();
    let mut shadow: Vec<Option<Value>> = vec![None; n];
    let mut added: Vec<Vec<usize>> = vec![Vec::new(); f.blocks.len()];
    let rpo = cfg.rpo.clone();
    for &b in &rpo {
        for k in 0..f.blocks[b.index()].params.len() {
            let p = f.blocks[b.index()].params[k];
            if kept.get(p.index()) == Some(&true) {
                shadow[p.index()] = Some(f.append_block_param(b, Type::I64));
                added[b.index()].push(k);
            }
        }
    }
    let mut swap: Vec<(Value, Value)> = Vec::new();
    // Conversions to an I32, which their tests say are exact.
    let mut narrowed: Vec<(Inst, Value)> = Vec::new();
    let mut tests: Vec<(usize, Vec<Value>)> = Vec::new();
    let mut bounded: FastMap<(Value, FloatCC), Value> = FastMap::default();
    for &b in &rpo {
        let mut out = InstList::new();
        for &k in &added[b.index()] {
            let p = f.blocks[b.index()].params[k];
            let i = f.make_inst(InstData::Convert { op: ConvOp::FromSint, to: Type::F64, arg: shadow[p.index()].expect("a parameter kept") });
            out.push(i);
            swap.push((p, f.results(i)[0]));
        }
        for i in std::mem::take(&mut f.blocks[b.index()].insts) {
            let mut put = |f: &mut Function, data: InstData| {
                let i = f.make_inst(data);
                out.push(i);
                f.results(i)[0]
            };
            let int = |f: &mut Function, constants: &mut Constants, put: &mut dyn FnMut(&mut Function, InstData) -> Value, v: Value| -> Option<Value> {
                if let Some(n) = whole_const(f, v) {
                    return Some(constants.get(f, Type::I64, n as u64));
                }
                if let Some(&Some(s)) = shadow.get(v.index()) {
                    return Some(s);
                }
                let ValueDef::Result(i, 0) = f.values[v.index()].def else { return None };
                if !whole(v) {
                    return None;
                }
                let (from, unsigned) = match *f.inst(i) {
                    InstData::Convert { op: ConvOp::FromSint, arg, .. } => (arg, false),
                    InstData::Convert { op: ConvOp::FromUint, arg, .. } => (arg, true),
                    _ => return None,
                };
                Some(match f.value_type(from) {
                    Type::I32 => put(f, InstData::Convert { op: if unsigned { ConvOp::Uext } else { ConvOp::Sext }, to: Type::I64, arg: from }),
                    _ => from,
                })
            };
            let data = f.inst(i).clone();
            let result = match f.results(i) {
                &[v] if v.index() < n && kept[v.index()] => Some(v),
                _ => None,
            };
            if let Some(v) = result {
                let new = match data {
                    InstData::Binary { op, args } => {
                        let args = args.map(|a| int(f, &mut constants, &mut put, a).expect("an operand that is an integer"));
                        let op = match op {
                            BinaryOp::Fadd => BinaryOp::Iadd,
                            BinaryOp::Fsub => BinaryOp::Isub,
                            _ => BinaryOp::Imul,
                        };
                        Some(put(f, InstData::Binary { op, args }))
                    }
                    InstData::Select { cond, if_true, if_false } => {
                        let [if_true, if_false] = [if_true, if_false].map(|a| int(f, &mut constants, &mut put, a).expect("an operand that is an integer"));
                        Some(put(f, InstData::Select { cond, if_true, if_false }))
                    }
                    _ => None,
                };
                match new {
                    Some(s) => {
                        shadow[v.index()] = Some(s);
                        f.insts[i.index()] = InstData::Convert { op: ConvOp::FromSint, to: Type::F64, arg: s };
                        out.push(i);
                    }
                    None => {
                        let s = int(f, &mut constants, &mut put, v).expect("a number converted from an integer");
                        shadow[v.index()] = Some(s);
                        out.push(i);
                    }
                }
                continue;
            }
            let is = |v: Value| kept.get(v.index()) == Some(&true);
            match data {
                InstData::Convert { op: ConvOp::ToSintAny | ConvOp::ToSint | ConvOp::ToSintSat, to: Type::I64, arg } if is(arg) => {
                    let s = int(f, &mut constants, &mut put, arg).expect("an integer");
                    swap.push((f.results(i)[0], s));
                    continue;
                }
                InstData::Convert { op: ConvOp::ToSintAny | ConvOp::ToSint | ConvOp::ToSintWhole, to: Type::I32, arg } if is(arg) => {
                    narrowed.push((i, int(f, &mut constants, &mut put, arg).expect("an integer")));
                }
                InstData::Convert { op: ConvOp::ToInt32Modulo, arg, .. } if is(arg) || whole(arg) && low(f, i) => {
                    let arg = int(f, &mut constants, &mut put, arg).expect("an integer");
                    f.insts[i.index()] = InstData::Convert { op: ConvOp::Wrap, to: Type::I32, arg };
                }
                InstData::FloatCmp { cc, args: [a, c] } => {
                    if let Some((x, holds)) = whole_test(f, i).filter(|t| is(t.0)) {
                        f.insts[i.index()] = match narrow_test(f, i).filter(|_| sizes[x.index()] >= 1 << 31) {
                            Some(n) => {
                                let x = int(f, &mut constants, &mut put, x).expect("an integer");
                                let n = put(f, InstData::Convert { op: ConvOp::Sext, to: Type::I64, arg: n });
                                InstData::IntCmp { cc: if holds { IntCC::Eq } else { IntCC::Ne }, args: [n, x] }
                            }
                            None => InstData::Iconst { ty: Type::I32, imm: i64::from(holds) },
                        };
                    } else if whole(a) || whole(c) {
                        let known = |f: &Function, v: Value| is(v) || whole_const(f, v).is_some() || whole(v) && matches!(f.values[v.index()].def, ValueDef::Result(i, 0) if any_leaf(f, cfg, i).is_some());
                        let side = [(a, c, cc), (c, a, swapped(cc))].into_iter().find(|&(x, y, _)| whole(x) && known(f, x) && fixed(f, y, b));
                        if (is(a) || is(c)) && known(f, a) && known(f, c) {
                            let args = [a, c].map(|v| int(f, &mut constants, &mut put, v).expect("an integer"));
                            f.insts[i.index()] = InstData::IntCmp { cc: signed_float_condition(cc), args };
                        } else if let Some((x, y, cc)) = side.filter(|_| weight(f, b) != 0) {
                            let x = int(f, &mut constants, &mut put, x).expect("an integer");
                            let to = match (const_of(f, y), bounded.get(&(y, cc))) {
                                (Some(y), _) => constants.get(f, Type::I64, bound(cc, f64::from_bits(y)) as u64),
                                (None, Some(&to)) => to,
                                (None, None) => {
                                    let mut code = Vec::new();
                                    let mut put = |f: &mut Function, data: InstData| {
                                        let i = f.make_inst(data);
                                        code.push(i);
                                        f.results(i)[0]
                                    };
                                    let to = put_bound(f, &mut constants, &mut put, cc, y);
                                    let insts = &mut f.blocks[home[y.index()].index()].insts;
                                    let end = insts.len() - 1;
                                    insts.splice(end..end, code);
                                    bounded.insert((y, cc), to);
                                    to
                                }
                            };
                            f.insts[i.index()] = InstData::IntCmp { cc: signed_float_condition(cc), args: [x, to] };
                        }
                    }
                }
                _ if data.is_terminator() => {
                    let mut new = data;
                    let mut slots: Vec<(Block, ValueList)> = new.successors().iter().map(|c| (c.block, c.args.clone())).collect();
                    for (to, args) in &mut slots {
                        for &k in &added[to.index()] {
                            let a = args[k];
                            let door = doors.iter().position(|d| d.header == *to && d.from == b).filter(|_| !whole(a) && whole_const(f, a).is_none() || sizes[a.index()] == FAR);
                            let s = match door {
                                None => int(f, &mut constants, &mut put, a).expect("an argument that is an integer"),
                                Some(d) => {
                                    let (s, mut all) = match int(f, &mut constants, &mut put, a) {
                                        Some(s) => (s, Vec::new()),
                                        None => {
                                            let s = put(f, InstData::Convert { op: ConvOp::ToSintAny, to: Type::I64, arg: a });
                                            let back = put(f, InstData::Convert { op: ConvOp::FromSint, to: Type::F64, arg: s });
                                            // Its bits, so that minus zero is none.
                                            let bits = [back, a].map(|arg| put(f, InstData::Convert { op: ConvOp::Bitcast, to: Type::I64, arg }));
                                            (s, vec![put(f, InstData::IntCmp { cc: IntCC::Eq, args: bits })])
                                        }
                                    };
                                    let (up, most) = (constants.get(f, Type::I64, SMALL), constants.get(f, Type::I64, 2 * SMALL));
                                    let above = put(f, InstData::Binary { op: BinaryOp::Iadd, args: [s, up] });
                                    all.push(put(f, InstData::IntCmp { cc: IntCC::Ule, args: [above, most] }));
                                    match tests.iter_mut().find(|t| t.0 == d) {
                                        Some(t) => t.1.append(&mut all),
                                        None => tests.push((d, all)),
                                    }
                                    s
                                }
                            };
                            args.push(s);
                        }
                    }
                    let mut slots = slots.into_iter();
                    new.for_each_successor_mut(|c| c.args = slots.next().expect("as many as before").1);
                    f.insts[i.index()] = new;
                }
                _ => {}
            }
            out.push(i);
        }
        f.blocks[b.index()].insts = out;
    }
    // What the ways past the copies take now.
    let past: Vec<Vec<Value>> = tests
        .iter()
        .map(|&(d, _)| {
            let Door { fail, past, .. } = &doors[d];
            let ints = &added[fail.index()];
            let as_before = past.iter().enumerate().filter(|(k, _)| !ints.contains(k)).map(|(_, &a)| a).collect::<Vec<_>>();
            let as_ints = ints.iter().map(|&k| {
                let a = f.resolve(past[k]);
                match whole_const(f, a) {
                    Some(n) => constants.get(f, Type::I64, n as u64),
                    None => shadow[a.index()].expect("an argument that is an integer"),
                }
            });
            as_before.into_iter().chain(as_ints.collect::<Vec<_>>()).collect()
        })
        .collect();
    for &b in rpo.iter().filter(|b| !added[b.index()].is_empty()) {
        let mut drop = vec![false; f.blocks[b.index()].params.len()];
        added[b.index()].iter().for_each(|&k| drop[k] = true);
        remove_params(f, b, &drop, incoming.of(b));
    }
    for (i, arg) in narrowed {
        f.insts[i.index()] = InstData::Convert { op: ConvOp::Wrap, to: Type::I32, arg };
    }
    for (from, to) in swap {
        f.replace_uses(from, to);
    }
    constants.insert(f);
    f.resolve_aliases();
    for ((d, all), past) in tests.into_iter().zip(past) {
        test_door(f, &doors[d], &all, &past);
        *cfg_slot = None;
    }
    true
}

/// How far from zero a counter starts in the fast copy of a loop that computes other numbers from it.
const START: Size = 1 << 24;

/// Test on the way into the fast copies of loops that their counters start near zero where a sum or
/// a product with another number is computed from one: that is known to be exact then.
pub(crate) fn bound_starts(f: &mut Function, cfg_slot: &mut Option<Cfg>, copies: &[Fast]) -> bool {
    f.resolve_aliases();
    let cfg = cfg_slot.get_or_insert_with(|| Cfg::new(f));
    let doors = doors(f, cfg, copies);
    if doors.is_empty() {
        return false;
    }
    let mut computed = vec![false; f.values.len()];
    for &i in cfg.rpo.iter().filter(|b| !f.blocks[b.index()].cold).flat_map(|b| &f.blocks[b.index()].insts) {
        let InstData::Binary { op: op @ (BinaryOp::Fadd | BinaryOp::Fsub | BinaryOp::Fmul), args: [a, b] } = *f.inst(i) else { continue };
        for (x, y) in [(a, b), (b, a)] {
            if let Some(n) = f.i64_source(x).filter(|_| op == BinaryOp::Fmul || const_of(f, y).is_none()) {
                computed[n.index()] = true;
            }
        }
    }
    let mut constants = Constants::default();
    let mut tests: Vec<(usize, Vec<Value>)> = Vec::new();
    for (d, door) in doors.iter().enumerate() {
        let enter = f.terminator(door.from).expect("a block ends in a branch");
        let starts = f.inst(enter).successors()[0].args.clone();
        let all: Vec<Value> = f.blocks[door.header.index()]
            .params
            .iter()
            .zip(starts)
            .filter(|&(&p, a)| f.value_type(p) == Type::I64 && computed[p.index()] && const_of(f, a).is_none() && reach(f, cfg, a, 3) > START)
            .map(|(_, a)| f.resolve(a))
            .collect();
        if all.is_empty() {
            continue;
        }
        let near = all
            .into_iter()
            .map(|a| {
                let (up, most) = (constants.get(f, Type::I64, START), constants.get(f, Type::I64, 2 * START));
                let put = |f: &mut Function, data: InstData| {
                    let i = f.make_inst(data);
                    let insts = &mut f.blocks[door.from.index()].insts;
                    insts.insert(insts.len() - 1, i);
                    f.results(i)[0]
                };
                let above = put(f, InstData::Binary { op: BinaryOp::Iadd, args: [a, up] });
                put(f, InstData::IntCmp { cc: IntCC::Ule, args: [above, most] })
            })
            .collect();
        tests.push((d, near));
    }
    if tests.is_empty() {
        return false;
    }
    constants.insert(f);
    for (d, near) in tests {
        test_door(f, &doors[d], &near, &doors[d].past);
    }
    *cfg_slot = None;
    true
}

/// The numbers that a counter in a loop inside of the one at `header` starts at and that stay the same all
/// through that one. A counter goes on by a step that is an integer.
fn inner_starts(f: &Function, cfg: &Cfg, header: Block, home: &[Block]) -> (Vec<Value>, Vec<Block>) {
    let Some(around) = cfg.natural_loops().iter().find(|l| l.header == header) else { return Default::default() };
    let mut inside = vec![false; f.blocks.len()];
    around.blocks.iter().for_each(|b| inside[b.index()] = true);
    let mut found = Vec::new();
    for lp in cfg.natural_loops().iter().filter(|l| l.header != header && inside[l.header.index()] && !f.blocks[l.header.index()].cold) {
        for (k, &p) in f.blocks[lp.header.index()].params.iter().enumerate().filter(|(_, &p)| f.value_type(p) == Type::F64) {
            let mut start = None;
            let mut counts = true;
            for &from in &cfg.preds[lp.header.index()] {
                let Some(t) = f.terminator(from) else { continue };
                for c in f.inst(t).successors().iter().filter(|c| c.block == lp.header) {
                    let a = f.resolve(c.args[k]);
                    if cfg.dominates(lp.header, from) {
                        counts &= a == p
                            || matches!(f.values[a.index()].def, ValueDef::Result(i, 0)
                                if matches!(*f.inst(i), InstData::Binary { op: BinaryOp::Fadd | BinaryOp::Fsub, args: [x, by] } if f.resolve(x) == p && whole_const(f, f.resolve(by)).is_some()));
                    } else {
                        counts &= start.is_none_or(|s| s == a);
                        start = Some(a);
                    }
                }
            }
            let Some(a) = start.filter(|&a| counts && !inside[home[a.index()].index()] && const_of(f, a).is_none()) else { continue };
            let known = matches!(f.values[a.index()].def, ValueDef::Result(i, 0) if any_leaf(f, cfg, i).is_some());
            if !known && !found.contains(&a) && found.len() < STARTS {
                found.push(a);
            }
        }
    }
    (found, around.blocks.clone())
}

/// The most of them that are tested for one loop.
const STARTS: usize = 4;

/// Test on the way into the fast copies of loops that what counters inside of them start at is an integer of
/// 32 bits, which it is then taken for in there.
pub(crate) fn whole_starts(f: &mut Function, cfg_slot: &mut Option<Cfg>, copies: &[Fast]) -> bool {
    f.resolve_aliases();
    let cfg = cfg_slot.get_or_insert_with(|| Cfg::new(f));
    let mut home = vec![f.entry(); f.values.len()];
    for &b in &cfg.rpo {
        let block = &f.blocks[b.index()];
        block.params.iter().chain(block.insts.iter().flat_map(|&i| f.results(i))).for_each(|v| home[v.index()] = b);
    }
    let mut tested = false;
    let mut tests = Vec::new();
    for door in doors(f, cfg, copies) {
        let (starts, inside) = inner_starts(f, cfg, door.header, &home);
        // (What the loop itself passes on is another value in there.)
        let starts: Vec<Value> = starts.into_iter().filter(|a| cfg.dominates(home[a.index()], door.from)).collect();
        if !starts.is_empty() {
            tests.push((door, starts, inside));
        }
    }
    for (door, starts, inside) in tests {
        let mut all = Vec::new();
        for a in starts {
            let put = |f: &mut Function, data: InstData| {
                let i = f.make_inst(data);
                let insts = &mut f.blocks[door.from.index()].insts;
                insts.insert(insts.len() - 1, i);
                f.results(i)[0]
            };
            let n = put(f, InstData::Convert { op: ConvOp::ToSintAny, to: Type::I32, arg: a });
            let back = put(f, InstData::Convert { op: ConvOp::FromSint, to: Type::F64, arg: n });
            // Its bits, so that minus zero is none.
            let bits = [back, a].map(|arg| put(f, InstData::Convert { op: ConvOp::Bitcast, to: Type::I64, arg }));
            all.push(put(f, InstData::IntCmp { cc: IntCC::Eq, args: bits }));
            for &i in inside.iter().flat_map(|b| &f.blocks[b.index()].insts) {
                f.insts[i.index()].map_args(|v| if v == a { back } else { v });
            }
        }
        test_door(f, &door, &all, &door.past);
        tested = true;
    }
    if tested {
        *cfg_slot = None;
    }
    tested
}

/// Take the way of `door` only when `all` hold; `past` is what the other one takes.
pub(crate) fn test_door(f: &mut Function, door: &Door, all: &[Value], past: &[Value]) {
    let Door { from, fail, .. } = door;
    let enter = f.blocks[from.index()].insts.pop().expect("a block ends in a branch");
    let mut every = all[0];
    for &ok in &all[1..] {
        let and = f.make_inst(InstData::Binary { op: BinaryOp::Band, args: [every, ok] });
        f.blocks[from.index()].insts.push(and);
        every = f.results(and)[0];
    }
    let next = f.create_block();
    let args = past.iter().map(|&a| f.resolve(a)).collect();
    let br = f.make_inst(InstData::Brif { cond: every, then: BlockCall { block: next, args: ValueList::new() }, else_: BlockCall { block: *fail, args }, odds: Odds::default() });
    f.blocks[from.index()].insts.push(br);
    f.blocks[next.index()].insts.push(enter);
    let at = f.layout.iter().position(|b| b == from).map_or(f.layout.len(), |k| k + 1);
    f.layout.insert(at, next);
}
