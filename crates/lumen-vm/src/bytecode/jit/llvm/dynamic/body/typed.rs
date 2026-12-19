//! Typed bodies: a second lowering of a function with loops that keeps numbers in machine
//! registers. A value of unknown type is expected to be a number where arithmetic reads it.
//! When it is not, or a result does not fit, the numbers return to the activation and the
//! general body continues at the same instruction.
//!
//! A register that holds a number here is out of date in the activation, but its slot there
//! never holds a reference, so writing it back is a plain store.
use super::Lower;
use super::super::twin::{arith_kind, comparable, const_kind, converts, counter_kind, join, put, rhs_kind, Act, Acts, Kind, Numbers, Regs, Rhs, Vars};
use crate::aot_abi::dynamic::{self as abi, Rules, Service};
use crate::bytecode::{ArithOp, CmpOp};
use crate::ir::{self, successors, Const, Flow, Node};
use lumen_codegen::{BinaryOp as Bin, Block, ConvOp, FunctionBuilder, MemKind, Type, UnaryOp, Value};
use std::collections::{BTreeMap, BTreeSet};

/// Larger functions only get the general body.
const MAX_INSTRUCTIONS: usize = 4000;
const MAX_ROUNDS: usize = 32;

#[derive(Clone, Copy)]
pub(in super::super) struct Policy {
    pub rules: Rules,
    /// What an unknown operand is expected to be.
    pub guess: Kind,
    /// Calls may leave and resume the activation.
    pub suspends: bool,
}

/// An operand to read from the activation first.
#[derive(Clone, Copy)]
struct Need {
    reg: u32,
    kind: Kind,
    /// Accept an integer too, as the float `kind`. The register stays unknown.
    widen: bool,
}

pub(in super::super) struct Typed {
    acts: Acts,
    /// The handler state after each node, and the handlers active before it.
    nodes: BTreeMap<Node, (usize, Vec<usize>)>,
    first: usize,
    /// Where ordinary control falls into the frame handler, which the general body does.
    end: Option<Node>,
    /// What is known before each instruction. A number is in a machine register.
    states: BTreeMap<Node, Regs>,
    live: BTreeMap<usize, BTreeSet<u32>>,
    /// Nodes at which the general body may take over.
    falls_back: BTreeSet<Node>,
    /// The rules of the function.
    policy: Policy,
    /// The instructions that follow rules of their own.
    special: BTreeMap<usize, Rules>,
    /// The registers whose slot in the activation holds no reference.
    clean: ir::live::Clean,
}

/// The registers an operation uses when the general lowering runs it. None means all.
struct Uses { reads: Vec<u32>, writes: Vec<u32>, result: Option<Kind> }

/// The registers an operation reads and writes, or None when it can use any.
pub(in super::super) fn touches(act: &Act) -> Option<(Vec<u32>, Vec<u32>)> {
    uses(act, &Regs::new(), false).map(|u| (u.reads, u.writes))
}

fn uses(act: &Act, regs: &Regs, suspends: bool) -> Option<Uses> {
    let of = |reads: Vec<u32>, writes: Vec<u32>| Some(Uses { reads, writes, result: None });
    let holds = |reads: Vec<u32>, to: u32, result| Some(Uses { reads, writes: vec![to], result });
    match act {
        Act::Set(r, Const::Nil) => holds(vec![], *r, Some(Kind::Nil)),
        Act::Set(r, _) => holds(vec![], *r, Some(Kind::Object)),
        Act::Copy(a, b) => holds(vec![*b], *a, regs.get(b).copied().filter(|k| k.ty().is_none())),
        Act::Func(a, _) => holds(vec![], *a, Some(Kind::Object)),
        Act::Arith(op, a, x, y) => {
            let mut reads = vec![*x];
            if let Rhs::Reg(y) = y { reads.push(*y); }
            let text = matches!(y, Rhs::Const(k) if const_kind(k).is_none())
                || reads.iter().any(|r| regs.get(r) == Some(&Kind::Object));
            holds(reads, *a, (*op == ArithOp::Add && text).then_some(Kind::Object))
        }
        Act::Cmp(_, a, x, y) => of(vec![*x, *y], vec![*a]),
        Act::Truth { dst, src, .. } => of(vec![*src], vec![*dst]),
        Act::Neg(a, b) | Act::GetCell(a, b) | Act::Convert(a, b, ..) => of(vec![*b], vec![*a]),
        Act::Args { first, count } => of(vec![], (*first..first + count).collect()),
        Act::Global(a, _) | Act::Upvalue(a, _) => of(vec![], vec![*a]),
        Act::Call { .. } if suspends => None,
        Act::Call { at, args, receiver, want } =>
            of(args.iter().chain(receiver).copied().chain([*at]).collect(), (*at..at + want.max(&2) - 1).collect()),
        Act::Goto(_) | Act::Nop | Act::Line => of(vec![], vec![]),
        Act::If { test, .. } | Act::IfNil { test, .. } => of(vec![*test], vec![]),
        Act::IfCmp { x, y, .. } => of(vec![*x, *y], vec![]),
        Act::ForPrep(a, _) | Act::ForLoop(a, _) => of((*a..a + 3).collect(), (*a..a + 3).collect()),
        Act::Return(src) => of(src.iter().copied().collect(), vec![]),
        Act::Leave(reads) => of(reads.clone(), vec![]),
        Act::NewCell(a, b) => holds(vec![*b], *a, Some(Kind::Object)),
        Act::SetCell(a, b) => of(vec![*a, *b], vec![]),
        Act::SetUpvalue(_, a) | Act::StoreGlobal(_, a) => of(vec![*a], vec![]),
        Act::Capture { closure, from, outer, .. } =>
            of(if *outer { vec![*closure] } else { vec![*closure, *from] }, vec![]),
        Act::Lookup { dst, on, receiver, .. } => of(vec![*on], std::iter::once(*dst).chain(*receiver).collect()),
        Act::Effect { reads, writes, result, .. } =>
            Some(Uses { reads: reads.clone(), writes: writes.clone(), result: *result }),
        Act::Unknown => None,
    }
}

fn numeric(k: Kind) -> bool { matches!(k, Kind::Num | Kind::Int | Kind::Int32) }

impl Policy {
    /// What two operands must be read as so that `fits` holds. None leaves the operation to
    /// the general lowering.
    fn pair(&self, (x, kx): (u32, Option<Kind>), (y, ky): (Option<u32>, Option<Kind>), widens: bool) -> Option<Vec<Need>> {
        let need = |reg, other: Option<Kind>| {
            let kind = other.unwrap_or(self.guess);
            let widen = other == Some(Kind::Num) && self.guess != Kind::Num;
            (numeric(kind) && (widens || !widen)).then_some(Need { reg, kind, widen })
        };
        let mut needs = Vec::new();
        if kx.is_none() { needs.push(need(x, ky)?); }
        if ky.is_none() { if y != Some(x) { needs.push(need(y?, kx)?); } }
        Some(needs)
    }

    /// How registers carry out an operation after `needs` are read. None when they do not.
    fn native(&self, act: &Act, regs: &Regs) -> Option<Vec<Need>> {
        let known = |r: &u32| regs.get(r).copied();
        let typed = |r: &u32| known(r).is_some_and(|k| k.ty().is_some()).then(Vec::new);
        match act {
            Act::Set(_, value) => const_kind(value)?.ty().map(|_| vec![]),
            Act::Copy(_, b) => typed(b),
            Act::Arith(op, _, x, y) => {
                let (kx, ky) = (known(x), rhs_kind(regs, y));
                let from = match y { Rhs::Reg(r) => Some(*r), Rhs::Const(_) => None };
                let needs = self.pair((*x, kx), (from, ky), true)?;
                let read = |k: Option<Kind>, r: Option<u32>| k.or_else(|| needs.iter().find(|n| Some(n.reg) == r).map(|n| n.kind));
                arith_kind(self.rules, *op, read(kx, Some(*x))?, read(ky, from)?).map(|_| needs)
            }
            Act::Cmp(op, _, x, y) | Act::IfCmp { op, x, y, .. } => {
                let (kx, ky) = (known(x), known(y));
                if kx.is_none() && ky.is_none() && matches!(op, CmpOp::Eq | CmpOp::Ne) { return None; }
                let needs = self.pair((*x, kx), (Some(*y), ky), false)?;
                let kind = kx.or(ky).unwrap_or(self.guess);
                comparable(*op, kx.or(Some(kind)), ky.or(Some(kind))).then_some(needs)
            }
            Act::Truth { src: r, .. } | Act::If { test: r, .. } | Act::IfNil { test: r, .. } => typed(r),
            Act::Neg(_, b) => known(b).filter(|&k| k == Kind::Num || k == Kind::Int).map(|_| vec![]),
            Act::ForPrep(a, _) | Act::ForLoop(a, _) => {
                let mut needs = Vec::new();
                let kind = (*a..a + 3).find_map(|r| known(&r)).unwrap_or(self.guess);
                if !matches!(kind, Kind::Num | Kind::Int) { return None; }
                for reg in *a..a + 3 {
                    match known(&reg) {
                        Some(k) if k == kind => {}
                        None => needs.push(Need { reg, kind, widen: false }),
                        Some(_) => return None,
                    }
                }
                Some(needs)
            }
            Act::Convert(_, b, to, _) => match known(b) {
                Some(k) => converts(k, *to).then(Vec::new),
                None => converts(self.guess, *to).then(|| vec![Need { reg: *b, kind: self.guess, widen: false }]),
            },
            Act::Goto(_) | Act::Nop => Some(vec![]),
            _ => None,
        }
    }

    /// Apply an operation to what is known. Returns what it reads first, or None when the
    /// general lowering runs it. After an effect nothing may fall back, as the instruction
    /// would repeat.
    /// `clean` tells which slots of the activation hold no reference here.
    fn apply(&self, act: &Act, regs: &mut Regs, live: &BTreeSet<u32>, committed: &mut bool, clean: &dyn Fn(u32) -> bool) -> Option<Vec<Need>> {
        let risky = risky(act);
        let Some(needs) = self.native(act, regs).filter(|needs| !*committed || needs.is_empty() && !risky) else {
            // An instruction can repeat what only fills registers that it does not read itself.
            let repeats = matches!(act, Act::Set(..) | Act::Copy(..) | Act::Effect { pure: true, .. });
            match uses(act, regs, self.suspends) {
                None => regs.clear(),
                Some(u) => {
                    *committed |= !matches!(act, Act::Line) && !(repeats && u.writes.iter().all(|r| !live.contains(r)));
                    for r in u.writes { put(regs, r, u.result); }
                    return None;
                }
            }
            *committed = true;
            return None;
        };
        for n in &needs { if !n.widen { regs.insert(n.reg, n.kind); } }
        let read = |r: &u32| needs.iter().find(|n| n.reg == *r).map(|n| n.kind).or_else(|| regs.get(r).copied());
        let result = match act {
            Act::Set(r, value) => Some((*r, const_kind(value))),
            Act::Copy(a, b) | Act::Neg(a, b) => Some((*a, read(b))),
            Act::Arith(op, a, x, y) => {
                let y = match y { Rhs::Reg(r) => read(r), Rhs::Const(k) => const_kind(k) };
                Some((*a, read(x).zip(y).and_then(|(x, y)| arith_kind(self.rules, *op, x, y))))
            }
            Act::Convert(a, _, to, _) => Some((*a, Some(*to))),
            Act::Cmp(_, a, ..) | Act::Truth { dst: a, .. } => Some((*a, Some(Kind::Bool))),
            _ => None,
        };
        if let Some((r, kind)) = result {
            // The activation may hold a reference there, which is released first.
            *committed |= live.contains(&r) && regs.get(&r).is_none_or(|k| k.ty().is_none()) && !clean(r);
            put(regs, r, kind);
        }
        Some(needs)
    }
}

/// Whether registers may give up on an operation.
fn risky(act: &Act) -> bool {
    matches!(act, Act::Arith(..) | Act::Neg(..) | Act::ForPrep(..) | Act::ForLoop(..) | Act::Convert(..))
}

fn target(act: &Act) -> Option<usize> {
    match *act {
        Act::Goto(to) | Act::If { to, .. } | Act::IfNil { to, .. } | Act::IfCmp { to, .. }
        | Act::ForPrep(_, to) | Act::ForLoop(_, to) => Some(to),
        _ => None,
    }
}

impl Typed {
    pub fn of(f: &ir::Function, flow: &Flow, acts: &Acts, policy: Policy, clean: &ir::live::Clean) -> Option<Self> {
        let loops = acts.iter().any(|(&pc, acts)| acts.iter().any(|a| target(a).is_some_and(|to| to <= pc)));
        if !loops || acts.len() > MAX_INSTRUCTIONS { return None; }
        let nodes = flow.nodes.iter().map(|&((state, pc), out)| {
            ((state, pc), (out, flow.handlers(state).iter().map(|h| h.at).collect()))
        }).collect();
        let first = flow.start();
        let end = f.frame_handler.map(|h| (first, h.at));
        let mut acts = acts.clone();
        for acts in acts.values_mut() {
            // One lowering builds a closure with all it captures.
            if acts.len() < 2 { continue; }
            if let Act::Func(a, _) = acts[0] {
                let reads = acts.iter().filter_map(|act| match act { Act::Capture { from, outer: false, .. } => Some(*from), _ => None });
                *acts = vec![Act::Effect { reads: reads.collect(), writes: vec![a], result: Some(Kind::Object), pure: false }];
            }
        }
        // Control the operations do not describe needs the general body.
        for (&pc, acts) in &acts {
            let mut to: BTreeSet<usize> = acts.iter().filter_map(target).collect();
            to.insert(pc + 1);
            if successors(pc, &f.code[pc].op).any(|n| !to.contains(&n)) { return None; }
        }
        let special = f.code.iter().enumerate().filter_map(|(pc, i)| i.rules.map(|rules| (pc, rules))).collect();
        let mut t = Self {
            acts, nodes, first, end, states: BTreeMap::new(), live: BTreeMap::new(), falls_back: BTreeSet::new(), policy, special,
            clean: clean.clone(),
        };
        t.liveness(f);
        t.solve()?;
        Some(t)
    }

    /// The policy of the instruction at `pc`.
    fn policy_at(&self, pc: usize) -> Policy {
        match self.special.get(&pc) {
            Some(&rules) => Policy { rules, ..self.policy },
            None => self.policy,
        }
    }

    /// The instructions at which control can enter when the numbers known there are present.
    pub fn entries(&self) -> impl Iterator<Item = Node> + '_ {
        let checked = |k: &Kind| matches!(k, Kind::Nil | Kind::Object) || k.ty().is_some();
        self.states.iter().filter(move |(_, regs)| regs.values().all(checked)).map(|(&node, _)| node)
    }

    pub fn fallbacks(&self) -> impl Iterator<Item = Node> + '_ { self.falls_back.iter().copied() }

    fn liveness(&mut self, f: &ir::Function) {
        let all: BTreeSet<u32> = self.acts.values().flatten().filter_map(|a| uses(a, &Regs::new(), false))
            .flat_map(|u| u.reads.into_iter().chain(u.writes)).collect();
        let mut pads: BTreeMap<usize, BTreeSet<usize>> = BTreeMap::new();
        for ((_, pc), (_, handlers)) in &self.nodes { pads.entry(*pc).or_default().extend(handlers); }
        loop {
            let mut changed = false;
            for (&pc, acts) in self.acts.iter().rev() {
                let at = |live: &BTreeMap<usize, BTreeSet<u32>>, pc| live.get(&pc).cloned().unwrap_or_default();
                let falls = successors(pc, &f.code[pc].op).any(|to| to == pc + 1);
                let mut live = if falls { at(&self.live, pc + 1) } else { BTreeSet::new() };
                for act in acts.iter().rev() {
                    if let Act::Goto(to) = act { live = at(&self.live, *to); continue; }
                    if matches!(act, Act::Return(_) | Act::Leave(_)) { live.clear(); }
                    if let Some(to) = target(act) { live.extend(at(&self.live, to)); }
                    match uses(act, &Regs::new(), false) {
                        None => live.clone_from(&all),
                        Some(u) => {
                            for r in &u.writes { live.remove(r); }
                            live.extend(u.reads);
                        }
                    }
                }
                for pad in &pads[&pc] { live.extend(at(&self.live, *pad)); }
                if self.live.get(&pc) != Some(&live) { self.live.insert(pc, live); changed = true; }
            }
            if !changed { return; }
        }
    }

    /// What every path into an instruction knows, where `promoted` values are read on entry
    /// to a loop because the loop itself keeps them in registers.
    fn solve(&mut self) -> Option<()> {
        let mut promoted: BTreeMap<Node, Regs> = BTreeMap::new();
        let mut banned: BTreeSet<(Node, u32)> = BTreeSet::new();
        for _ in 0..MAX_ROUNDS {
            self.falls_back.clear();
            let edges = self.flow(&promoted)?;
            let mut into: BTreeMap<Node, Vec<(bool, &Regs)>> = BTreeMap::new();
            for (from, to, regs) in &edges { into.entry(*to).or_default().push((to.1 <= from.1, regs)); }
            let mut changed = false;
            for (to, edges) in into {
                let mut backs = edges.iter().filter(|e| e.0).map(|e| e.1);
                let Some(first) = backs.next() else { continue };
                let mut stays: Regs = first.iter().filter(|(_, k)| k.ty().is_some()).map(|(&r, &k)| (r, k)).collect();
                for regs in backs { join(&mut stays, regs); }
                stays.retain(|r, k| !banned.contains(&(to, *r)) && self.live[&to.1].contains(r)
                    && edges.iter().all(|(_, regs)| regs.get(r).is_none_or(|found| found == k)));
                let held = promoted.entry(to).or_default();
                held.retain(|r, k| {
                    let keep = stays.get(r) == Some(k);
                    if !keep { banned.insert((to, *r)); changed = true; }
                    keep
                });
                for (r, k) in stays {
                    if self.states[&to].contains_key(&r) || held.contains_key(&r) || banned.contains(&(to, r)) { continue; }
                    held.insert(r, k);
                    changed = true;
                }
            }
            if !changed {
                self.falls_back.extend(promoted.iter().filter(|(_, regs)| !regs.is_empty()).map(|(&node, _)| node));
                return Some(());
            }
        }
        None
    }

    /// Solve the states and return what is known along every edge.
    fn flow(&mut self, promoted: &BTreeMap<Node, Regs>) -> Option<Vec<(Node, Node, Regs)>> {
        self.states = BTreeMap::from([((self.first, 0), Regs::new())]);
        let mut work = vec![(self.first, 0usize)];
        let mut out: BTreeMap<Node, Vec<(Node, Regs)>> = BTreeMap::new();
        while let Some(node) = work.pop() {
            let pc = node.1;
            let state = self.nodes.get(&node)?.0;
            let mut regs = self.states[&node].clone();
            let (mut edges, mut live, mut committed) = (Vec::new(), true, false);
            let policy = self.policy_at(pc);
            for act in self.acts.get(&pc)? {
                let needs = policy.apply(act, &mut regs, &self.live[&pc], &mut committed, &|r| self.clean.at(pc, r as usize));
                if needs.is_some_and(|n| risky(act) || !n.is_empty()) { self.falls_back.insert(node); }
                edges.extend(target(act).map(|to| ((state, to), regs.clone())));
                if matches!(act, Act::Goto(_) | Act::Return(_) | Act::Leave(_)) { live = false; break; }
            }
            if live && self.acts.contains_key(&(pc + 1)) { edges.push(((state, pc + 1), regs)); }
            edges.retain(|(to, _)| Some(*to) != self.end);
            for (to, regs) in &mut edges {
                let live = self.live.get(&to.1)?;
                regs.retain(|r, _| live.contains(r));
                let mut entering = regs.clone();
                for (r, k) in promoted.get(to).into_iter().flatten() { entering.entry(*r).or_insert(*k); }
                match self.states.get_mut(to) {
                    None => { self.states.insert(*to, entering); work.push(*to); }
                    Some(old) => if join(old, &entering) { work.push(*to); },
                }
            }
            out.insert(node, edges);
        }
        Some(out.into_iter().flat_map(|(from, edges)| edges.into_iter().map(move |(to, regs)| (from, to, regs))).collect())
    }
}

/// The typed body while it is lowered.
pub(super) struct Overlay {
    vars: Vars,
    /// What is known at the current point.
    regs: Regs,
    /// Edges whose values have not moved to where their target expects them.
    edges: Vec<(Block, Node, Regs)>,
}

impl Overlay {
    pub fn edge(&mut self, b: &mut FunctionBuilder<'_>, to: Node) -> Block {
        let block = b.create_block();
        self.edges.push((block, to, self.regs.clone()));
        block
    }
}

impl<'f> Lower<'_, 'f, '_> {
    fn overlay(&mut self) -> Result<&mut Overlay, String> { self.overlay.as_mut().ok_or_else(|| "no typed body".into()) }

    fn numbers(&mut self, bail: Block) -> Result<Numbers<'_, 'f>, String> {
        let o = self.overlay.as_mut().ok_or("no typed body")?;
        Ok(Numbers { b: &mut self.b, vars: &mut o.vars, bail, rules: self.rules })
    }

    /// Write numbers back to the activation.
    fn write_back(&mut self, values: &[(u32, Kind, Value)]) -> Result<(), String> {
        for &(r, kind, v) in values {
            let tag = kind.tag().ok_or("a value without a tag")?;
            let word = self.int(tag);
            match kind {
                Kind::Num => self.put(r, word, MemKind::F64, v),
                Kind::Int => self.put(r, word, MemKind::I64, v),
                _ => { let v = self.b.convert(ConvOp::Sext, Type::I64, v); self.put(r, word, MemKind::I64, v); }
            }
            self.known.insert(r, tag);
        }
        Ok(())
    }

    fn held(&mut self, regs: &Regs, keep: impl Fn(u32) -> bool) -> Result<Vec<(u32, Kind, Value)>, String> {
        let bail = self.b.current_block().ok_or("no current block")?;
        let mut n = self.numbers(bail)?;
        Ok(regs.iter().filter(|(r, _)| keep(**r)).filter_map(|(&r, &k)| Some((r, k, n.get(r, k.ty()?)))).collect())
    }

    /// Read a number from the activation, or continue at `bail` when it is something else.
    fn fetch(&mut self, need: Need, bail: Block) -> Result<Value, String> {
        let Need { reg, kind, widen } = need;
        let tag = kind.tag().ok_or("a value without a tag")?;
        let mut fits = self.has_tag(reg, tag);
        let float = fits;
        if widen {
            let int = self.has_tag(reg, abi::INT);
            fits = self.b.binary(Bin::Bor, fits, int);
        }
        self.numbers(bail)?.branch(fits, false, bail);
        Ok(match kind {
            Kind::Num => {
                let v = self.bits(MemKind::F64, reg);
                if !widen { return Ok(v); }
                let n = self.bits(MemKind::I64, reg);
                let n = self.b.convert(ConvOp::FromSint, Type::F64, n);
                self.b.select(float, v, n)
            }
            _ => self.number(reg, kind),
        })
    }

    /// The number of this kind that the activation holds.
    fn number(&mut self, reg: u32, kind: Kind) -> Value {
        match kind {
            Kind::Num => self.bits(MemKind::F64, reg),
            Kind::Int => self.bits(MemKind::I64, reg),
            _ => { let v = self.bits(MemKind::I64, reg); self.b.convert(ConvOp::Wrap, Type::I32, v) }
        }
    }

    /// Lower the typed body and return its entry.
    pub(super) fn typed_body(&mut self, t: Typed, labels: &BTreeSet<Node>) -> Result<Block, String> {
        let blocks: BTreeMap<Node, Block> = t.states.keys().map(|&node| (node, self.b.create_block())).collect();
        self.overlay = Some(Overlay { vars: Vars::new(), regs: Regs::new(), edges: vec![] });
        for (&(state, pc), entering) in &t.states {
            let (out, handlers) = &t.nodes[&(state, pc)];
            (self.state, self.out) = (state, *out);
            self.b.switch_to_block(blocks[&(state, pc)]);
            self.known.clear();
            if labels.contains(&(state, pc)) { self.spellings.clear(); }
            self.pc = pc;
            self.rules = self.build.ir.rules_at(self.f, pc);
            let policy = t.policy_at(pc);
            let place = self.f.code[pc].at;
            self.b.set_source(place.line, place.column);
            let bail = self.b.create_block();
            let start = self.held(entering, |_| true)?;
            let (mut regs, mut committed, mut live) = (entering.clone(), false, true);
            for act in &t.acts[&pc] {
                let before = regs.clone();
                let Some(needs) = policy.apply(act, &mut regs, &t.live[&pc], &mut committed, &|r| t.clean.at(pc, r as usize)) else {
                    let used = uses(act, &before, t.policy.suspends);
                    let values = self.held(&before, |r| {
                        // A handler continues in the general body.
                        used.as_ref().is_none_or(|u| u.reads.contains(&r)) || handlers.iter().any(|pad| t.live[pad].contains(&r))
                    })?;
                    self.write_back(&values)?;
                    self.overlay()?.regs = regs.clone();
                    live = self.op()?;
                    if !live { break; }
                    if let Some(Uses { writes, result: Some(kind), .. }) = used {
                        if let Some(ty) = kind.ty() {
                            for r in writes {
                                let v = self.number(r, kind);
                                self.numbers(bail)?.set(r, v, ty);
                            }
                        }
                    }
                    continue;
                };
                self.overlay()?.regs = regs.clone();
                live = self.native(act, &before, &needs, &regs, bail)?;
                if !live { break; }
            }
            if live {
                let to = self.reach(*out, pc + 1)?;
                self.b.jump(to, &[]);
            }
            self.b.switch_to_block(bail);
            if t.falls_back.contains(&(state, pc)) {
                self.b.mark_cold();
                self.write_back(&start)?;
                let to = self.general((state, pc))?;
                self.b.jump(to, &[]);
            } else {
                self.b.jump(bail, &[]);
            }
            while let Some((block, to, regs)) = self.overlay()?.edges.pop() {
                self.b.switch_to_block(block);
                self.known.clear();
                if Some(to) == t.end {
                    let values = self.held(&regs, |r| t.live[&to.1].contains(&r))?;
                    self.write_back(&values)?;
                    let ended = *self.ended.get_or_insert_with(|| self.b.create_block());
                    self.b.jump(ended, &[]);
                    continue;
                }
                // Entering a loop that releases registers on the way in. A handler continues in the
                // general body with what it reads.
                if let Some(released) = t.clean.entering(self.pc, to.1) {
                    let released: Vec<u32> = released.iter().map(|&r| r as u32).collect();
                    let handlers = &t.nodes[&to].1;
                    let values = self.held(&regs, |r| handlers.iter().any(|pad| t.live[pad].contains(&r)))?;
                    self.write_back(&values)?;
                    self.release_entering(to, &released)?;
                }
                let (expected, live) = (t.states.get(&to).ok_or("a branch leaves the typed body")?, &t.live[&to.1]);
                let missing: Vec<Need> = expected.iter().filter(|(r, k)| k.ty().is_some() && !regs.contains_key(r))
                    .map(|(&reg, &kind)| Need { reg, kind, widen: false }).collect();
                let refused = (!missing.is_empty()).then(|| self.b.create_block());
                for need in missing {
                    let v = self.fetch(need, refused.unwrap())?;
                    self.numbers(block)?.set(need.reg, v, need.kind.ty().unwrap());
                }
                let leaving = self.held(&regs, |r| live.contains(&r) && expected.get(&r).is_none_or(|k| k.ty().is_none()))?;
                self.write_back(&leaving)?;
                self.b.jump(blocks[&to], &[]);
                if let Some(refused) = refused {
                    self.b.switch_to_block(refused);
                    self.b.mark_cold();
                    self.known.clear();
                    let all = self.held(&regs, |r| live.contains(&r))?;
                    self.write_back(&all)?;
                    let to = self.general(to)?;
                    self.b.jump(to, &[]);
                }
            }
        }
        for (block, node) in std::mem::take(&mut self.returns) {
            self.b.switch_to_block(block);
            self.known.clear();
            let general = self.general(node)?;
            let expected: Vec<(u32, Kind)> = t.states[&node].iter().map(|(&r, &k)| (r, k)).collect();
            for &(r, kind) in &expected {
                let Some(tag) = kind.tag() else { continue };
                let (fits, next) = (self.has_tag(r, tag), self.b.create_block());
                self.b.brif(fits, next, &[], general, &[]);
                self.b.switch_to_block(next);
            }
            for (reg, kind) in expected {
                let Some(ty) = kind.ty() else { continue };
                let v = self.number(reg, kind);
                self.numbers(general)?.set(reg, v, ty);
            }
            self.b.jump(blocks[&node], &[]);
        }
        self.overlay = None;
        self.known.clear();
        Ok(blocks[&(t.first, 0)])
    }

    fn general(&self, node: Node) -> Result<Block, String> {
        self.blocks.get(&node).copied().ok_or_else(|| format!("no general code at pc {}", node.1))
    }

    /// Carry out an operation in registers. Whether control continues after it.
    fn native(&mut self, act: &Act, before: &Regs, needs: &[Need], regs: &Regs, bail: Block) -> Result<bool, String> {
        let mut wide = None;
        for need in needs {
            let v = self.fetch(*need, bail)?;
            if need.widen { wide = Some((need.reg, v)); } else { self.numbers(bail)?.set(need.reg, v, need.kind.ty().unwrap()); }
        }
        let kind = |r: u32| before.get(&r).copied().or_else(|| needs.iter().find(|n| n.reg == r).map(|n| n.kind));
        let result = |r: u32| regs.get(&r).copied().ok_or("an operation without a result");
        let mut n = self.numbers(bail)?;
        let (to, v) = match act {
            Act::Set(r, k) => (*r, n.constant(k).ok_or("invalid constant")?.0),
            Act::Copy(a, b) => (*a, n.get(*b, kind(*b).and_then(Kind::ty).ok_or("invalid copy")?)),
            Act::Arith(op, a, x, y) => {
                let read = |n: &mut Numbers<'_, '_>, r: u32| -> Result<(Value, Kind), String> {
                    if let Some((_, v)) = wide.filter(|w| w.0 == r) { return Ok((v, Kind::Num)); }
                    let k = kind(r).ok_or("an unknown operand")?;
                    Ok((n.get(r, k.ty().ok_or("invalid operand")?), k))
                };
                let x = read(&mut n, *x)?;
                let y = match y {
                    Rhs::Reg(r) => read(&mut n, *r)?,
                    Rhs::Const(k) => (n.constant(k).ok_or("invalid constant")?.0, const_kind(k).ok_or("invalid constant")?),
                };
                let k = arith_kind(n.rules, *op, x.1, y.1).ok_or("invalid operands")?;
                (*a, n.mixed(*op, x, y, k))
            }
            Act::Cmp(op, a, x, y) => (*a, n.compare(*op, (*x, kind(*x).ok_or("an unknown operand")?), (*y, kind(*y).ok_or("an unknown operand")?))?),
            Act::Truth { dst, src, negate } => {
                let v = n.truth(*src, kind(*src).ok_or("an unknown operand")?);
                (*dst, if *negate { n.b.unary(UnaryOp::Eqz, v) } else { v })
            }
            Act::Convert(a, b, to, mode) => (*a, n.convert(*b, kind(*b).ok_or("an unknown operand")?, *to, *mode)?),
            Act::Neg(a, b) => {
                let k = kind(*b).ok_or("an unknown operand")?;
                let v = n.get(*b, k.ty().ok_or("invalid operand")?);
                (*a, if k == Kind::Num { n.b.unary(UnaryOp::Fneg, v) } else {
                    let zero = n.zero(Type::I64);
                    n.arith(ArithOp::Sub, zero, v, k)
                })
            }
            Act::IfCmp { op, x, y, when, to } => {
                let v = n.compare(*op, (*x, kind(*x).ok_or("an unknown operand")?), (*y, kind(*y).ok_or("an unknown operand")?))?;
                self.branch(v, *when, *to)?;
                return Ok(true);
            }
            Act::If { test, when, to } => {
                let v = n.truth(*test, kind(*test).ok_or("an unknown operand")?);
                self.branch(v, *when, *to)?;
                return Ok(true);
            }
            Act::IfNil { when, to, .. } => {
                let v = self.int(0);
                self.branch(v, *when, *to)?;
                return Ok(true);
            }
            Act::ForPrep(r, to) | Act::ForLoop(r, to) => {
                let prepares = matches!(act, Act::ForPrep(..));
                let mut read = before.clone();
                for need in needs { read.insert(need.reg, need.kind); }
                let v = n.counted(*r, counter_kind(&read, *r).ok_or("an invalid loop")?, prepares);
                self.branch(v, !prepares, *to)?;
                return Ok(true);
            }
            Act::Goto(to) => {
                let to = self.at(*to)?;
                self.b.jump(to, &[]);
                return Ok(false);
            }
            _ => return Ok(true),
        };
        if before.get(&to).is_none_or(|k| k.ty().is_none()) && !self.never_held(to) {
            let (held, free) = (self.b.create_block(), self.b.create_block());
            let plain = self.plain(to);
            self.b.brif(plain, free, &[], held, &[]);
            self.b.switch_to_block(held);
            self.call(Service::Clear, to, 0, 0, 0)?;
            self.b.jump(free, &[]);
            self.b.switch_to_block(free);
            self.known.clear();
        }
        let ty = result(to)?.ty().ok_or("an operation without a number")?;
        self.numbers(bail)?.set(to, v, ty);
        Ok(true)
    }
}
