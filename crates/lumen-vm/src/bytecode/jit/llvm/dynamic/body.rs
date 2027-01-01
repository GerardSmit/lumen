//! Lower one function over register words. Values live in memory between
//! instructions, so every join and backedge is trivially consistent. Tags
//! already proven in the current block skip their check.
use super::{big, direct};
use super::program::{body_signature, Build, Host, Refs};
use super::twin::{self, Kind, Sites};
use crate::aot_abi::{self, dynamic::{self as abi, Intrinsic, Rules, Service}};
use crate::bytecode::jit::emit;
use crate::bytecode::ArithOp;
use crate::ir::{self, Args, Arith, Capture, Compare, Const, Flow, Node, Number, Op, Operand, Part, Reg, Results, Spread};
use lumen_codegen::{
    BinaryOp as Bin, Block, CheckedOp, ConvOp, FloatCC, FuncRef, Function, FunctionBuilder, IntCC, MemKind, Type, UnaryOp, Value,
};
use std::collections::{BTreeMap, BTreeSet};

use ir::scalars::table_answer;
use predicates::Predicate;

/// Identity can compare values of different numeric kinds and the contents
/// of distinct objects. An immediate with no other representation rules both out.
fn word_identity(tags: [Option<u32>; 2], rules: Rules) -> bool {
    tags.iter().all(|t| matches!(t, Some(abi::INT | abi::INT32))) ||
        tags.into_iter().flatten().any(|t| match t {
            abi::NIL | abi::NULL | abi::HOLE | abi::NATIVE | abi::SHORT => true,
            abi::BOOL => !rules.has(Rules::BOOL_IS_INT) || tags == [Some(abi::BOOL); 2],
            _ => false,
        })
}

/// Bit of a continuation id: an exception is pending at that point.
const RAISED: u32 = 1 << 31;

/// The first of consecutive registers, or zero when there are none.
fn first(regs: &[Reg]) -> u32 { regs.first().map_or(0, |&r| r as u32) }

/// A bit for each part that is a list.
fn lists(parts: &[Part]) -> u32 { parts.iter().rev().fold(0, |all, p| all << 1 | u32::from(matches!(p, Part::All(_)))) }

/// The operands of a service that takes `count + 1`, or zero and where the open values start.
fn counted(first: u32, args: &Args) -> (u32, u32) {
    let count = args.regs.len() as u32;
    if args.open { (0, first + count) } else { (count + 1, 0) }
}

/// Where a typed body wants a result: `dst` as a number of `kind` for the parameter of `join`, or the integer
/// it is when it `counts`. The register is `vacant` when it owns nothing before the instruction.
#[derive(Clone, Copy)]
struct Wanted {
    dst: u32,
    kind: twin::Kind,
    join: Block,
    counts: bool,
    vacant: bool,
}

mod added;
mod attempts;
mod bitwise;
pub(super) mod borrowed;
mod cells;
mod closures;
mod copied;
mod defined;
mod entries;
pub(super) mod found;
mod initialization;
pub(super) mod joined;
pub(super) mod limb;
mod literals;
mod located;
pub(super) mod named;
mod orders;
mod owners;
mod present;
mod predicates;
mod instances;
mod records;
pub(super) mod released;
mod steps;
pub(super) mod units;
mod characters;
mod requests;
mod streams;
mod walked;
pub(super) mod words;
pub(super) use words::index as word_index;
pub(super) mod typed;

/// Branches that share one returning block. A function with thousands of calls would give
/// a single one that many predecessors, which costs the backend quadratic time.
const EXIT_USES: u32 = 64;
/// A function of more instructions than this lowers what runs outside its loops to services
/// alone: such code runs about once, as the body of a module does, and its inline cases would
/// only make the object larger and its compilation slower.
const LARGE: usize = 512;
const SMALL: usize = 200;

/// A guard failure can put every iteration of a loop in the general
/// body. Keep its inline paths even when there is also a typed entry.
fn share_fallback(len: usize, in_loop: bool) -> bool {
    len > SMALL && !in_loop
}
/// Bound both a single expanded cleanup and the sum over distinct exits.
const EXIT_COST: usize = 128;
const EXIT_BUDGET: usize = 256;
/// Reads of captures from which on they are found once. One in a loop is as many.
const OFTEN: u32 = 2;
const MOST_CELLS: usize = 16;

/// The owner of a set of captures. A closure literal feeding one
/// pure scan can read the original register or outer capture directly.
#[derive(Clone, Copy)]
enum Environment<'a> { Unused, Data(Value), Literal(&'a [Capture]) }

type Cleanup = Vec<words::Span>;

struct Lower<'a, 'f, 'p> {
    build: &'a mut Build<'p>,
    sites: &'a Sites,
    f: &'p ir::Function,
    pc: usize,
    b: FunctionBuilder<'f>,
    refs: Refs,
    unit: u32,
    ctx: Value,
    base: Value,
    rules: Rules,
    /// A uniform function installs its rules once, before resume dispatch.
    uniform_rules: bool,
    scratch: u32,
    /// Reused key/value temporaries for an escaping scalar result.
    record_base: Option<u32>,
    iterators: BTreeMap<usize, u32>,
    streams: BTreeMap<usize, twin::Stream>,
    scans: BTreeMap<usize, streams::Projection>,
    initializations: BTreeMap<usize, ir::classes::initialization::Initialization>,
    numeric: BTreeMap<usize, twin::NumericCall>,
    /// There is evidence that this function computes with BigInts.
    limbs: bool,
    /// The private words of each confined iterator, [`abi::ITERATOR_WORDS`]. A range uses all three.
    /// A list or tuple holds only the next zero-based position here. The parts of
    /// a pair follow where a step in `splits` can leave them.
    ranges: BTreeMap<u32, u32>,
    /// The steps whose value is only taken apart.
    splits: BTreeSet<usize>,
    /// Where the inline steps of the private iterators go on.
    fused: BTreeMap<Node, steps::Fused>,
    /// The parts of the pair that an `Unpack` can find instead of its operand.
    pairs: BTreeMap<usize, u32>,
    /// The captures of the running function, and the words in the cells of those it reads often: zero where
    /// only the service can read them. A closure keeps its captures and a cell its place.
    environment: Option<Value>,
    cells: BTreeMap<u32, Value>,
    /// First and last instruction of each loop.
    loops: Vec<(usize, usize)>,
    /// Instructions the typed body has, and the loops on which the general body goes back to it, with the
    /// instruction it does so from.
    typed: BTreeSet<Node>,
    returns: Vec<(Block, Node, usize)>,
    known: BTreeMap<u32, u32>,
    /// How the function in a register was named by the instruction that loaded it, in the current block.
    spellings: BTreeMap<u32, String>,
    /// The same where an [`Op::Attempt`] that missed continues.
    missed: BTreeMap<usize, BTreeMap<u32, String>>,
    blocks: BTreeMap<Node, Block>,
    /// The landing pad of each state whose instructions can fail.
    pads: BTreeMap<usize, Block>,
    /// Entries for an exception out of a resumed call, per handler state.
    raised: BTreeMap<usize, Block>,
    /// Blocks that return a status, with the branches to the last one counted.
    exits: Vec<(Block, u32)>,
    /// Entry of the frame handler for ordinary control, which carries no exception.
    ended: Option<Block>,
    /// Present while the typed body is lowered.
    overlay: Option<typed::Overlay>,
    /// The register, kind and block a typed body wants the result of the instruction in, see `deliver`.
    wanted: Option<Wanted>,
    /// Where the current instruction goes instead of asking the runtime, with nothing changed.
    one_way: Option<Block>,
    /// The truth value that an [`Op::Attempt`] of a typed body gave for this register.
    answered: Option<(u32, Value)>,
    /// The arguments that the typed body gives the call it lowers now, see `typed/calls.rs`.
    passing: typed::Passing,
    flow: Flow,
    /// The state of the current instruction, and the one after it.
    state: usize,
    out: usize,
    /// Continuations in id order, with the entry for a raised exception.
    resumes: Vec<(Block, Option<Block>)>,
    /// Where the value of a register is read for the last time.
    ends: ir::live::Ends,
    /// The exit of every return of one value, once one needs it.
    returned: Option<Block>,
    /// Share a return only with another return with the same obligations.
    cleanups: BTreeMap<Cleanup, Block>,
    touched: Option<ir::live::Touched>,
    /// The registers that hold no reference, and those to release on the way into a loop.
    clean: ir::live::Clean,
    owners: owners::Owners,
    /// Where control enters such loops from outside them, by the node it enters at and what is released then.
    preheaders: BTreeMap<(Node, Vec<Reg>), Block>,
    /// See [`LARGE`].
    large: bool,
    /// Destinations of constructions. A hint for which way to try a store first.
    instances: BTreeSet<u32>,
    /// Outer module initialization executes once. Its loops and the
    /// numeric callees it invokes still merit a specialized body.
    initializer: bool,
    /// Ordered pool indices used by constant runs in this function.
    literals: Vec<u8>,
    /// There is no activation: see [`quick`].
    frameless: bool,
}

/// What the analysis of a function lets its lowering do.
pub(super) struct Plan {
    pub flow: Flow,
    pub typed: Option<typed::Typed>,
    /// Where an iterator is made that only `Next` reads, with its register.
    pub iterators: BTreeMap<usize, u32>,
    pub streams: BTreeMap<usize, twin::Stream>,
    pub numeric: BTreeMap<usize, twin::NumericCall>,
    pub ends: ir::live::Ends,
    pub clean: ir::live::Clean,
}

/// Place optional pairs after range cursors and before any reserved
/// suffix. A function close to the image register limit can still use
/// the original call without growing the frame.
fn record_area(before: usize, words: usize, after: usize) -> (usize, Option<u32>) {
    let ordinary = before + after;
    if words == 0 || ordinary.saturating_add(words) > u16::MAX as usize {
        (ordinary, None)
    } else {
        (ordinary + words, Some(before as u32))
    }
}

/// Returns the function and how many registers its activation needs.
pub(super) fn lower(build: &mut Build<'_>, sites: &Sites, plan: Plan, unit: u32) -> Result<(Function, usize), String> {
    let p = &build.ir.functions[unit as usize];
    let Plan { flow, mut typed, iterators, ends, clean, streams, numeric } = plan;
    let distinct: BTreeSet<u32> = iterators.values().copied().collect();
    let mut splits = steps::splits(p, build.ir, &ends, &distinct);
    let words = |pairs: usize| p.regs + abi::ITERATOR_WORDS as usize * distinct.len() + abi::PAIR_WORDS as usize * pairs;
    // A function close to the register limit of the image builds its pairs.
    if words(distinct.len()) > usize::from(u16::MAX) / 2 { splits.clear(); }
    let paired: BTreeSet<u32> = splits.values().map(|&(it, _)| it).collect();
    let private = words(paired.len());
    let mut next = p.regs as u32;
    let ranges: BTreeMap<u32, u32> = distinct.iter().map(|&it| {
        let at = next;
        next += abi::ITERATOR_WORDS + if paired.contains(&it) { abi::PAIR_WORDS } else { 0 };
        (it, at)
    }).collect();
    let pairs = splits.values().map(|&(it, at)| (at, ranges[&it] + abi::ITERATOR_WORDS)).collect();
    let splits = splits.into_keys().collect();
    // At most one producer/consumer pair can be active. A compiler-private
    // numeric slot carries the result across the ordinary generator creation.
    let pending = streams.values().any(|s| matches!(s.op, twin::Operation::Produce { .. }));
    let words = sites.range((unit, 0)..=(unit, usize::MAX))
        .map(|(_, site)| 2 * site.materialize.len()).max().unwrap_or(0);
    let (registers, record_base) = record_area(private, words, usize::from(pending));
    let mut f = Function::new(&*p.name, body_signature());
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    let (ctx, base, at) = (b.block_params(entry)[0], b.block_params(entry)[1], b.block_params(entry)[2]);
    let first = flow.entry();
    let order: Vec<(Node, usize)> = flow.nodes.clone();
    let mut leaders = BTreeSet::from([first]);
    let scans = streams::projections(p, build.ir, &streams, &ends);
    let initializations = ir::classes::initialization::plans(build.ir, p, &ends, &clean, true);
    let mut alternate = Vec::new();
    if let Some(exit) = sites.get(&(unit, twin::ENTRY)).and_then(twin::Site::exit) {
        leaders.insert((flow.none(), exit.pc));
        alternate.push(exit.pc);
    }
    let mut loops = Vec::new();
    for (n, &((state, pc), out)) in order.iter().enumerate() {
        let op = &p.code[pc].op;
        let following = order.get(n + 1).map(|&(node, _)| node);
        loops.extend(op.target().filter(|&to| to <= pc).map(|to| (to, pc)));
        leaders.extend(op.target().map(|to| flow.node(out, to)));
        if let Some((field, _)) = following_field(p, pc, &ends) {
            // The way there over both reads leaves an owner in as many registers as the one past them.
            leaders.insert(flow.node(out, field + 1));
        }
        if let Some(next) = sites.get(&(unit, pc)).and_then(twin::Site::continuation) {
            leaders.insert(flow.node(out, next));
            alternate.push(next);
        }
        if let Some(plan) = numeric.get(&pc) {
            leaders.insert(flow.node(out, plan.pack.next));
            alternate.push(plan.pack.next);
        }
        if let Some(plan) = scans.get(&pc) {
            leaders.insert(flow.node(out, plan.call + 1));
            alternate.push(plan.call + 1);
        }
        if let Some(plan) = initializations.get(&pc) {
            // Unlike a projected call this leaves no extra owner. The new
            // object reaches the same slot and every skipped temporary is plain.
            leaders.insert(flow.node(out, plan.next));
        }
        let apart = matches!(op, Op::ForInLoop { .. });
        if !op.ends() && (apart || Some(flow.node(out, pc + 1)) != following) { leaders.insert(flow.node(out, pc + 1)); }
        if let Op::Enter { handler, .. } = op { leaders.insert(flow.node(state, *handler)); }
    }
    let fused = steps::fused(p, &flow, &ends, &ranges);
    leaders.extend(fused.values().flat_map(steps::Fused::nodes));
    let frame = flow.none();
    leaders.extend(p.frame_handler.map(|h| (frame, h.at)));
    // Where the typed body can fall back to this one.
    let labels = leaders.clone();
    if let Some(t) = &mut typed {
        let types = &build.types[unit as usize];
        let (large, once) = (p.code.len() > LARGE, p.params == 0 && p.captures == 0 && build.ir.init.contains(&(unit as usize)));
        let around = typed::Around {
            windows: &|pc| {
                let next = [
                    scans.get(&pc).map(|p| p.call + 1), numeric.get(&pc).map(|p| p.pack.next),
                    sites.get(&(unit, pc)).and_then(twin::Site::continuation), initializations.get(&pc).map(|p| p.next),
                ];
                let next: Vec<usize> = next.into_iter().flatten().collect();
                if next.is_empty() && sites.contains_key(&(unit, pc)) { vec![pc] } else { next }
            },
            made: &|pc| initializations.get(&pc),
            fields: &|pc| match &p.code[pc].op {
                // A getter takes a call, for which the one way of the typed body would leave every time.
                Op::GetField { name: Const::Text(name), .. } if build.getters.contains(name) => false,
                Op::GetField { on, name: name @ Const::Text(_), called: false, .. } | Op::SetField { on, name: name @ Const::Text(_), .. } => !build.ir.rules_at(p, pc).has(Rules::FIELD_ROLES)
                    && !matches!((types.get(pc, *on), name), (ir::Type::Object(layout), Const::Text(name)) if build.ir.field_slot(layout, name).is_some()),
                _ => false,
            },
            given: &|name| build.given.contains(name),
            elements: &|pc, r| types.elements(pc, r as usize),
            usual: build.elements,
            literals: &|pc, entered| records::literal(p, &ends, build.ir.rules_at(p, pc), entered, pc),
            warm: &|pc| !(large || once) || loops.iter().any(|&(from, to)| (from..=to).contains(&pc)),
        };
        t.find_loans(p, &ends, &around);
        for (&(_, pc), step) in &fused {
            for jump in step.jumps() { t.jump(pc, &jump); }
        }
        t.find_spans(p, build.ir, &around);
        leaders.extend(t.fallbacks());
    }
    let blocks = leaders.into_iter().map(|node| (node, b.create_block())).collect();
    let rules = build.ir.function_rules(p);
    let uniform_rules = p.code.iter().all(|i| i.rules.is_none_or(|r| r == rules));
    let mut l = Lower {
        instances: p.code.iter().filter_map(|i| match i.op { Op::Instance { dst, .. } => Some(dst as u32), _ => None }).collect(),
        initializer: p.params == 0 && p.captures == 0 && build.ir.init.contains(&(unit as usize)),
        owners: owners::Owners::of(build.ir, p, &build.types[unit as usize], &ends, alternate.into_iter()),
        limbs: p.code.iter().any(|i| matches!(i.op, Op::Const { value: Const::Big { .. }, .. }
            | Op::Binary { rhs: Operand::Const(Const::Big { .. }), .. })),
        uniform_rules, streams, scans, numeric, initializations,
        build, sites, f: p, pc: 0, b, refs: Refs::new(), unit, ctx, base, rules, scratch: registers as u32, record_base, iterators, ranges, splits, fused, pairs, loops,
        environment: None, cells: BTreeMap::new(),
        typed: typed.iter().flat_map(|t| t.entries()).collect(), returns: vec![], known: BTreeMap::new(), spellings: BTreeMap::new(), missed: BTreeMap::new(),
        blocks, pads: BTreeMap::new(), raised: BTreeMap::new(), exits: vec![], ended: None, overlay: None, wanted: None, one_way: None, answered: None, passing: Default::default(), flow, state: 0, out: 0, resumes: vec![],
        ends, returned: None, cleanups: BTreeMap::new(), touched: None, clean, preheaders: BTreeMap::new(), large: p.code.len() > LARGE, literals: vec![], frameless: false,
    };
    let entered = l.find_captures(entry);
    // Where control falls from the previous instruction.
    let mut falls = None;
    let mut nodes = order.as_slice();
    while let Some((&((state, pc), out), rest)) = nodes.split_first() {
        nodes = rest;
        if let Some(&block) = l.blocks.get(&(state, pc)) {
            if let Some((from, to)) = falls.take() {
                let to = l.reach(from, to)?;
                l.b.jump(to, &[]);
            }
            l.b.switch_to_block(block);
            l.known.clear();
            if labels.contains(&(state, pc)) { l.spellings = l.missed.get(&pc).cloned().unwrap_or_default(); }
        } else if falls.take().map(|(from, to)| l.flow.node(from, to)) != Some((state, pc)) {
            return Err(format!("the instruction at {pc} has no incoming edge"));
        }
        (l.state, l.out, l.pc) = (state, out, pc);
        l.rules = l.build.ir.rules_at(p, pc);
        let place = p.code[pc].at;
        l.b.set_source(place.line, place.column);
        if matches!(p.code[pc].op, Op::GetCapture { .. }) && l.captured_cell_pair(rest)? {
            nodes = &rest[1..];
            falls = Some((out, pc + 2));
            continue;
        }
        if l.large && matches!(p.code[pc].op, Op::Const { .. }) {
            if let Some(count) = l.constant_run(rest)? {
                nodes = &rest[count - 1..];
                l.pc = pc + count - 1;
                falls = Some((out, pc + count));
                continue;
            }
        }
        if l.op().map_err(|why| format!("line {}, at {pc}: {why}", place.line))? { falls = Some((out, pc + 1)); }
    }
    if let Some((from, to)) = falls {
        let to = l.reach(from, to)?;
        l.b.jump(to, &[]);
    }
    let quick = typed.map(|t| l.typed_body(t, &labels)).transpose()?;
    let general = quick.unwrap_or(l.blocks[&first]);
    let begin = match sites.get(&(unit, twin::ENTRY)).filter(|s| s.instances.is_some() || twin::computes(p)) {
        Some(site) => l.enter_twin(site, first, general)?,
        None => general,
    };
    l.rules = l.build.ir.function_rules(p);
    if let (Some(block), Some(h)) = (l.ended, p.frame_handler) {
        (l.state, l.out) = (frame, frame);
        l.b.switch_to_block(block);
        l.known.clear();
        // This synthetic edge has no instruction whose register facts apply.
        l.call(Service::Clear, h.value as u32, 0, 0, 0)?;
        let to = l.entry((frame, h.at))?;
        l.b.jump(to, &[]);
    }
    for (((state, at), regs), block) in std::mem::take(&mut l.preheaders) {
        l.b.switch_to_block(block);
        l.known.clear();
        l.rules = l.build.ir.rules_at(p, at);
        let regs: Vec<u32> = regs.iter().map(|&r| r as u32).collect();
        l.release_entering(&regs)?;
        let to = l.entry((state, at))?;
        l.b.jump(to, &[]);
    }
    l.landing_pads()?;
    for (words, block) in std::mem::take(&mut l.cleanups) {
        l.clear_frame(block, Some(&words))?;
    }
    if let Some(block) = l.returned { l.clear_frame(block, None)?; }
    for (exit, _) in std::mem::take(&mut l.exits) {
        l.b.switch_to_block(exit);
        let status = l.b.block_params(exit)[0];
        l.b.ret(&[status]);
    }
    // Dispatch last, once every continuation is known.
    l.b.switch_to_block(entered);
    // Both the runtime and direct call helpers restore the caller's rule set.
    if uniform_rules { l.write_rules(rules)?; }
    dispatch(&mut l.b, at, begin, &l.resumes);
    l.finish_literals()?;
    l.finish();
    Ok((f, registers))
}

/// The signature of an [`abi::Callee::quick`] entry.
pub(super) fn quick_signature() -> lumen_codegen::Signature {
    lumen_codegen::Signature::new(vec![Type::I64, Type::I64], vec![Type::I32])
}

/// The [`abi::Callee::quick`] entry of a function that has a twin for whoever enters it.
pub(super) fn quick(build: &mut Build<'_>, sites: &Sites, unit: u32) -> Result<Option<Function>, String> {
    let Some(site) = sites.get(&(unit, twin::ENTRY)).filter(|s| s.exit().is_none()) else { return Ok(None) };
    let p = &build.ir.functions[unit as usize];
    let flow = Flow::of(p)?;
    let ends = ir::live::Ends::of(p);
    let first = flow.entry();
    let mut f = Function::new(&format!("{} quick", p.name), quick_signature());
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    let (ctx, base) = (b.block_params(entry)[0], b.block_params(entry)[1]);
    let rules = build.ir.rules_at(p, first.1);
    let mut l = Lower {
        instances: BTreeSet::new(),
        initializer: false, owners: owners::Owners::of(build.ir, p, &build.types[unit as usize], &ends, std::iter::empty()), limbs: false,
        uniform_rules: true, streams: BTreeMap::new(), scans: BTreeMap::new(), numeric: BTreeMap::new(), initializations: BTreeMap::new(),
        build, sites, f: p, pc: first.1, b, refs: Refs::new(), unit, ctx, base, rules, scratch: p.regs as u32, record_base: None,
        iterators: BTreeMap::new(), ranges: BTreeMap::new(), splits: BTreeSet::new(), fused: BTreeMap::new(), pairs: BTreeMap::new(), loops: vec![], environment: None, cells: BTreeMap::new(), typed: BTreeSet::new(), returns: vec![], known: BTreeMap::new(),
        spellings: BTreeMap::new(), missed: BTreeMap::new(), blocks: BTreeMap::new(), pads: BTreeMap::new(), raised: BTreeMap::new(), exits: vec![], ended: None,
        overlay: None, wanted: None, one_way: None, answered: None, passing: Default::default(), flow, state: first.0, out: first.0, resumes: vec![], ends, returned: None, cleanups: BTreeMap::new(), touched: None, clean: Default::default(),
        preheaders: BTreeMap::new(), large: false, literals: vec![], frameless: true,
    };
    let (slow, done) = (l.b.create_block(), l.b.create_block());
    l.scalar_call(site, 0, 0, (slow, done), &[])?;
    l.b.switch_to_block(done);
    let tag = l.int(site.result.tag().ok_or("an entry without a scalar result")?);
    l.b.ret(&[tag]);
    l.b.switch_to_block(slow);
    let none = l.int(abi::NO_RESULT);
    l.b.ret(&[none]);
    l.finish();
    Ok(Some(f))
}

/// Resume ids start at one. Rotate the raised bit into the low bit to
/// interleave each normal entry and its handler. Zero (an ordinary call)
/// and unrecognized ids take the default edge without scanning the sites.
fn dispatch(b: &mut FunctionBuilder<'_>, at: Value, first: Block, resumes: &[(Block, Option<Block>)]) {
    match resumes {
        [] => b.jump(first, &[]),
        [(resume, handler)] => {
            let one = b.iconst(Type::I32, 1);
            let normal = b.icmp(IntCC::Eq, at, one);
            if let Some(handler) = handler {
                let other = b.create_block();
                b.brif(normal, *resume, &[], other, &[]);
                b.switch_to_block(other);
                let raised = b.iconst(Type::I32, i64::from((RAISED | 1) as i32));
                let caught = b.icmp(IntCC::Eq, at, raised);
                b.brif(caught, *handler, &[], first, &[]);
            } else {
                b.brif(normal, *resume, &[], first, &[]);
            }
        }
        _ => {
            let one = b.iconst(Type::I32, 1);
            let two = b.iconst(Type::I32, 2);
            let pair = b.binary(Bin::Rotl, at, one);
            let index = b.binary(Bin::Isub, pair, two);
            let targets: Vec<_> = resumes.iter().flat_map(|&(resume, handler)| {
                [(resume, vec![]), (handler.unwrap_or(first), vec![])]
            }).collect();
            b.br_table(index, &targets, (first, &[]));
        }
    }
}

/// Copy a non-owning word without discarding its auxiliary field. In
/// particular a short text can carry a name hint, including on an indexed
/// read followed by a record construction. Loading the two halves as-is
/// keeps the tag and hint in their native order on either endianness.
fn copy_word(b: &mut FunctionBuilder<'_>, src: Value, from: i32, dst: Value, to: i32) {
    let head = b.load_halves(src, from + abi::TAG_OFFSET as i32);
    let bits = b.load(MemKind::I64, src, from + abi::BITS_OFFSET as i32);
    b.store_halves(dst, head, to + abi::TAG_OFFSET as i32);
    b.store(MemKind::I64, dst, bits, to + abi::BITS_OFFSET as i32);
}

/// Loop-entry liveness excludes locals visible at that instruction. Keep
/// the original NIL for a slot whose debugger-only scope could begin later.
pub(super) fn unnamed_range(f: &ir::Function, first: u32, end: u32) -> bool {
    let regs = first as usize..end as usize;
    !f.locals.iter().any(|local| regs.contains(&local.reg))
}

impl Lower<'_, '_, '_> {
    /// End the body and the borrow of its function.
    fn finish(self) { self.b.finish(); }

    fn int(&mut self, n: u32) -> Value { self.b.iconst(Type::I32, i64::from(n as i32)) }

    /// The type of a register before the current instruction, as the analysis proved it.
    fn proven(&self, r: u32) -> ir::Type {
        self.build.types.get(self.unit as usize).map_or(ir::Type::Any, |t| t.get(self.pc, r as usize))
    }
    /// Whether a register holds no reference here (see `ir::live::Clean`).
    fn never_held(&self, r: u32) -> bool { self.clean.at(self.pc, r as usize) }
    /// The tag a register has here, when the block or the analysis tells it.
    fn tag_of(&self, r: u32) -> Option<u32> {
        self.known.get(&r).copied().or_else(|| Self::type_tag(self.proven(r)))
    }
    fn type_tag(ty: ir::Type) -> Option<u32> {
        match ty {
            ir::Type::Any | ir::Type::Text | ir::Type::Object(_) => None,
            ir::Type::Bool => Some(abi::BOOL),
            ir::Type::Int32 => Some(abi::INT32),
            ir::Type::Int => Some(abi::INT),
            ir::Type::Float32 => Some(abi::FLOAT32),
            ir::Type::Num => Some(abi::NUM),
        }
    }
    fn tag(&mut self, r: u32) -> Value {
        match self.tag_of(r) {
            Some(t) => self.int(t),
            None => match self.loan(r) {
                Some((head, _)) => self.b.convert(ConvOp::Wrap, Type::I32, head),
                None => self.b.load(MemKind::I32, self.base, (r * abi::WORD_BYTES + abi::TAG_OFFSET) as i32),
            },
        }
    }
    fn known_plain(&self, r: u32) -> bool {
        self.never_held(r) || self.owners.vacant(self.pc, r) || self.tag_of(r).is_some_and(|t| t < abi::REF)
    }
    /// The test that a register holds no reference, or None when that is known.
    fn tested_plain(&mut self, r: u32) -> Option<Value> {
        if self.known_plain(r) { None } else { Some(self.plain(r)) }
    }
    /// Store a number or bool of a known tag over a register. A reference there is released first.
    fn store(&mut self, r: u32, tag: u32, kind: MemKind, bits: Value) -> Result<(), String> {
        self.replace(r)?;
        let t = self.int(tag);
        self.put(r, t, kind, bits);
        self.known.insert(r, tag);
        Ok(())
    }
    /// The caller has checked every guard that can still use the old value.
    /// Only a counted word can require a write to the physical frame.
    fn vacate(&mut self, r: u32) -> Result<(), String> {
        let (last, done) = (self.b.create_block(), self.b.create_block());
        let delta = self.b.iconst(Type::I64, i64::from(r * abi::WORD_BYTES));
        let slot = self.b.binary(Bin::Iadd, self.base, delta);
        self.vacate_slot(slot, done, last)?;
        self.b.switch_to_block(last);
        self.b.mark_cold();
        self.call(Service::Clear, r, 0, 0, 0)?;
        self.forget_words()?;
        self.b.jump(done, &[]);
        self.b.switch_to_block(done);
        self.known.clear();
        Ok(())
    }

    fn has_tag(&mut self, r: u32, tag: u32) -> Value {
        let (a, b) = (self.tag(r), self.int(tag));
        self.b.icmp(IntCC::Eq, a, b)
    }
    fn bits(&mut self, kind: MemKind, r: u32) -> Value {
        if let Some((_, bits)) = self.loan(r) {
            return if kind == MemKind::F64 { self.b.convert(ConvOp::Bitcast, Type::F64, bits) } else { bits };
        }
        self.b.load(kind, self.base, (r * abi::WORD_BYTES + abi::BITS_OFFSET) as i32)
    }
    /// The register holds no reference, so it can be overwritten directly.
    fn plain(&mut self, r: u32) -> Value {
        if self.known_plain(r) { return self.int(1); }
        let (a, b) = (self.tag(r), self.int(abi::REF));
        self.b.icmp(IntCC::Ult, a, b)
    }
    fn put(&mut self, r: u32, tag: Value, kind: MemKind, bits: Value) {
        let at = r * abi::WORD_BYTES;
        self.put_tag(self.base, at as i32, tag);
        self.b.store(kind, self.base, bits, (at + abi::BITS_OFFSET) as i32);
    }
    /// Store the tag of a value without `aux`, at `offset` from `address`. Both halves are
    /// written, side by side, so that the backend stores them as one and a later load of the
    /// whole head (see [`Self::head`]) gets them from that store.
    fn put_tag(&mut self, address: Value, offset: i32, tag: Value) {
        let none = self.int(0);
        self.put_header(address, offset, tag, none);
    }
    fn put_header(&mut self, address: Value, offset: i32, tag: Value, aux: Value) {
        self.b.store(MemKind::I32, address, tag, offset + abi::TAG_OFFSET as i32);
        self.b.store(MemKind::I32, address, aux, offset + abi::AUX_OFFSET as i32);
    }
    /// The tag and `aux` of a register as one I64, to move a whole word.
    fn head(&mut self, r: u32) -> Value {
        self.b.load_halves(self.base, (r * abi::WORD_BYTES + abi::TAG_OFFSET) as i32)
    }
    fn put_word(&mut self, r: u32, head: Value, bits: Value) {
        let at = r * abi::WORD_BYTES;
        self.b.store_halves(self.base, head, (at + abi::TAG_OFFSET) as i32);
        self.b.store(MemKind::I64, self.base, bits, (at + abi::BITS_OFFSET) as i32);
    }
    /// The caller proved there is no owner to release. Only materialize
    /// nil when a successor, handler or debugger can observe the slot.
    fn clear_plain(&mut self, regs: impl Iterator<Item = u32>) {
        let mut zero = None;
        for r in regs {
            if self.ends.ends(self.pc, r as usize) {
                self.known.remove(&r);
                continue;
            }
            let nil = *zero.get_or_insert_with(|| self.b.iconst(Type::I64, 0));
            self.put_word(r, nil, nil);
            self.known.insert(r, abi::NIL);
        }
    }
    fn all(&mut self, tests: &[Value]) -> Value {
        emit::all(&mut self.b, tests)
    }
    fn is_status(&mut self, status: Value, expected: u32) -> Value {
        let n = self.int(expected);
        self.b.icmp(IntCC::Eq, status, n)
    }

    fn status_block(&mut self) -> Block {
        let block = self.b.create_block();
        self.b.append_block_param(block, Type::I32);
        block
    }
    fn exit_block(&mut self) -> Block {
        match self.exits.last_mut() {
            Some((block, uses)) if *uses < EXIT_USES => {
                *uses += 1;
                *block
            }
            _ => {
                let block = self.status_block();
                self.exits.push((block, 1));
                block
            }
        }
    }
    /// Where a nonzero status goes from the current instruction.
    fn failure(&mut self) -> Block {
        if self.flow.handlers(self.state).is_empty() { return self.exit_block(); }
        if let Some(&block) = self.pads.get(&self.state) { return block; }
        let block = self.status_block();
        self.pads.insert(self.state, block);
        block
    }
    /// Where a resumed call that threw continues, one block for every set of handlers.
    fn raised_block(&mut self) -> Block {
        if let Some(&block) = self.raised.get(&self.state) { return block; }
        let block = self.b.create_block();
        self.raised.insert(self.state, block);
        block
    }
    fn landing_pads(&mut self) -> Result<(), String> {
        for (state, block) in std::mem::take(&mut self.raised) {
            self.state = state;
            let fail = self.failure();
            self.b.switch_to_block(block);
            let exception = self.int(aot_abi::EXCEPTION);
            self.b.jump(fail, &[exception]);
        }
        // An exception that a handler lets pass goes to the handler around it, which can need a pad too.
        let mut written = BTreeSet::new();
        while let Some((&state, &block)) = self.pads.iter().find(|(state, _)| !written.contains(*state)) {
            written.insert(state);
            let mut outer = self.flow.handlers(state).to_vec();
            let Some(handler) = outer.pop() else { continue };
            let outer = self.flow.id(outer);
            self.b.switch_to_block(block);
            let status = self.b.block_params(block)[0];
            let hit = self.is_status(status, aot_abi::EXCEPTION);
            let (claim, exit) = (self.b.create_block(), self.exit_block());
            self.b.brif(hit, claim, &[], exit, &[status]);
            self.b.switch_to_block(claim);
            let status = self.raw(Service::Catch, handler.value as u32, u32::from(!handler.cleanup), 0, 0)?;
            let ok = self.is_status(status, aot_abi::OK);
            let pad = self.entry((outer, handler.at))?;
            self.state = outer;
            let passed = self.failure();
            self.b.brif(ok, pad, &[], passed, &[status]);
        }
        Ok(())
    }

    /// Tell the runtime which rules the next service runs under, in a program that has several sets.
    fn record_rules(&mut self) -> Result<(), String> {
        if self.uniform_rules { return Ok(()); }
        self.write_rules(self.rules)
    }

    fn write_rules(&mut self, rules: Rules) -> Result<(), String> {
        let Some(index) = self.build.rule_index(rules)? else { return Ok(()) };
        let stack = self.b.load(MemKind::I64, self.ctx, 0);
        let index = self.b.iconst(Type::I64, i64::from(index));
        self.b.store(MemKind::I64, stack, index, std::mem::offset_of!(abi::CallStack, rules) as i32);
        Ok(())
    }

    /// The rule set recorded before a call of compiled code that records its own, in a program
    /// that has several.
    fn save_rules(&mut self) -> Option<(Value, Value)> {
        if self.build.sets.len() < 2 { return None; }
        let stack = self.b.load(MemKind::I64, self.ctx, 0);
        Some((stack, self.b.load(MemKind::I64, stack, std::mem::offset_of!(abi::CallStack, rules) as i32)))
    }
    fn restore_rules(&mut self, saved: Option<(Value, Value)>) {
        let Some((stack, set)) = saved else { return };
        self.b.store(MemKind::I64, stack, set, std::mem::offset_of!(abi::CallStack, rules) as i32);
    }

    fn raw(&mut self, service: Service, a: u32, b: u32, c: u32, imm: u32) -> Result<Value, String> {
        // Record the emitted request, including guarded slow paths. An IR
        // library operation can have lowered entirely into native instructions
        // or a different service by this point.
        if service == Service::Intrinsic {
            let id = if imm == abi::PRIVATE_ENTRIES { Intrinsic::ObjectEntries as u32 } else { imm };
            self.build.pool.natives.insert(id);
        }
        self.record_rules()?;
        if let Some(status) = self.request(service, [a, b, c, imm])? { return Ok(status); }
        let f = self.build.service(&mut self.b, &mut self.refs, service)?;
        let args = [self.ctx, self.base, self.int(a), self.int(b), self.int(c), self.int(imm)];
        Ok(self.b.call_fn(f, &args)[0])
    }
    fn call(&mut self, service: Service, a: u32, b: u32, c: u32, imm: u32) -> Result<(), String> {
        let status = self.raw(service, a, b, c, imm)?;
        self.known.clear();
        if service.always_ok() { return Ok(()); }
        self.after(service, status)
    }
    /// Continue after `service` returned `status`: on OK here, else at the handler or the exit,
    /// parking the body when a call suspended it.
    fn after(&mut self, service: Service, status: Value) -> Result<(), String> {
        let ok = self.is_status(status, aot_abi::OK);
        let next = self.b.create_block();
        let fail = self.failure();
        let calls = matches!(service, Service::Call | Service::CallSite | Service::CallList | Service::Construct);
        if self.build.ir.suspends && calls {
            let (slow, park) = (self.b.create_block(), self.b.create_block());
            self.b.brif(ok, next, &[], slow, &[]);
            self.b.switch_to_block(slow);
            let parked = self.is_status(status, aot_abi::SUSPENDED);
            self.b.brif(parked, park, &[], fail, &[status]);
            let raised = self.raised_block();
            self.resumes.push((next, Some(raised)));
            let id = self.resumes.len() as u32;
            self.b.switch_to_block(park);
            let f = self.build.host(&mut self.b, &mut self.refs, Host::ContinueAt)?;
            let id = self.int(id);
            self.b.call_fn(f, &[self.ctx, id]);
            let exit = self.exit_block();
            self.b.jump(exit, &[status]);
        } else {
            self.b.brif(ok, next, &[], fail, &[status]);
        }
        self.b.switch_to_block(next);
        Ok(())
    }

    /// Whether the fixed arguments of a call follow its callee and nothing reads them after it,
    /// so that the call may hand them to the callee.
    fn args_end(&self, callee: ir::Reg, args: &Args) -> bool {
        !args.open && args.regs.iter().enumerate().all(|(i, &r)| r == callee + 1 + i && self.ends.ends(self.pc, r))
    }

    /// A call, through the numeric twin of the callee when the operands allow it. With `hands`
    /// a direct call moves the closure to the callee's frame and the arguments to its registers.
    fn ordinary_call_function(&mut self, a: u32, b: u32, c: u32, imm: u32, hands: bool) -> Result<(), String> {
        if imm != 0 || b == 0 || !matches!(c & (abi::RECEIVER - 1), 1 | 2) { return self.call(Service::Call, a, b, c, imm); }
        let call = self.build.call_site(self.unit, self.pc);
        if call == 0 { return self.call(Service::Call, a, b, c, imm); }
        let site = self.sites.get(&(self.unit, self.pc)).filter(|s| {
            (!self.large || self.in_loop()) && (s.unpack.is_none() || self.overlay.is_none())
                && (s.materialize.is_empty() || self.record_base.is_some())
        });
        let Some(site) = site else { return self.plain_call(a, b, c, call, hands) };
        let [slow, done] = std::array::from_fn(|_| self.b.create_block());
        self.scalar_call(site, a, b, (slow, done), &[])?;
        self.b.switch_to_block(slow);
        self.known.clear();
        self.plain_call(a, b, c, call, hands)?;
        self.b.jump(done, &[]);
        self.b.switch_to_block(done);
        self.known.clear();
        Ok(())
    }

    /// Try the function's own twin where an ordinary call enters the body, before anything ran, and
    /// return as a body does when it succeeds. A caller that knows the function calls the twin
    /// itself; this serves every other one. `general` runs the function otherwise.
    fn enter_twin(&mut self, site: &twin::Site, start: Node, general: Block) -> Result<Block, String> {
        let (begin, done) = (self.b.create_block(), self.b.create_block());
        (self.state, self.out, self.pc) = (start.0, start.0, start.1);
        self.rules = self.build.ir.rules_at(self.f, self.pc);
        self.b.switch_to_block(begin);
        self.known.clear();
        self.scalar_call(site, 0, 0, (general, done), &[])?;
        self.b.switch_to_block(done);
        self.known.clear();
        let exit = self.returned_exit();
        self.b.jump(exit, &[]);
        Ok(begin)
    }

    fn environment_word(
        &mut self, root: Environment<'_>, children: &[Value], parent: Option<u32>,
        index: u32, by_value: bool, slow: Block,
    ) -> Result<Value, String> {
        // Whoever reads it finds it there.
        if index >= ir::STATIC as u32 { return Ok(self.static_word(index)); }
        let data = match (parent, root) {
            (Some(p), _) => *children.get(p as usize).ok_or("missing enclosing closure guard")?,
            (None, Environment::Unused) => return Err("unverified closure projection".into()),
            (None, Environment::Data(data)) => data,
            (None, Environment::Literal(captures)) => {
                let at = match captures.get(index as usize).ok_or("bad capture in a projected callback")? {
                    Capture::Reg(r) => borrowed::word(&mut self.b, self.base, *r as u32),
                    Capture::Outer(i) => self.capture(*i as u32, slow),
                };
                return Ok(if by_value { at } else { self.cell_word(at, slow) });
            }
        };
        let at = borrowed::word(&mut self.b, data, index);
        Ok(if by_value { at } else { self.cell_word(at, slow) })
    }

    /// Follow checked parents first. A failed identity, representation
    /// or call-site check restarts before any result is published.
    fn checked_children(
        &mut self, (root, of): (Environment<'_>, u32), guards: &[twin::ChildGuard], slow: Block,
    ) -> Result<Vec<Value>, String> {
        let mut children = Vec::new();
        for child in guards {
            let word = match child.source {
                twin::Source::Capture { parent, index, by_value } => {
                    self.environment_word(root, &children, parent, index, by_value, slow)?
                }
                twin::Source::Global(name) => self.global_cell(name, slow),
            };
            let tag = self.b.load(MemKind::I32, word, abi::TAG_OFFSET as i32);
            let reference = self.int(abi::REF);
            let object = self.b.icmp(IntCC::Eq, tag, reference);
            self.check(object, slow);
            let bits = self.b.load(MemKind::I64, word, abi::BITS_OFFSET as i32);
            let holder = |parent: Option<u32>| parent.map_or(Some(of), |p| guards.get(p as usize).map(|g| g.unit));
            let known = match child.source {
                twin::Source::Capture { parent, index, .. } =>
                    holder(parent).and_then(|f| self.build.settled.capture(f as usize, index as usize)) == Some(child.unit as usize),
                twin::Source::Global(_) => false,
            };
            let data = if known { borrowed::known_closure(&mut self.b, bits) } else { self.check_callee(bits, child.unit, slow)? };
            if matches!(child.source, twin::Source::Capture { .. }) { children.push(data); }
        }
        Ok(children)
    }

    fn checked_capture(
        &mut self, root: Environment<'_>, children: &[Value], input: twin::Input, slow: Block,
    ) -> Result<Value, String> {
        let twin::Input::Capture { child, index, by_value, kind } = input else {
            return Err("a non-capture in a closure projection".into());
        };
        let word = self.environment_word(root, children, child, index, by_value, slow)?;
        if kind.borrowed() {
            borrowed::present(&mut self.b, word, slow);
            Ok(word)
        } else {
            Ok(self.numeric_word(word, slow))
        }
    }

    /// The pure call succeeds before any frame write, or the ordinary
    /// code retries from the exact instruction whose operands were read.
    fn scalar_call(
        &mut self, site: &twin::Site, a: u32, b: u32, (fallback, done): (Block, Block),
        promoted: &[(u32, Kind, Value)],
    ) -> Result<(), String> {
        let [quick, deliver] = std::array::from_fn(|_| self.b.create_block());
        // Reading fields between the call and its results can fail where the call cannot.
        let trial = site.tracks_failures().then(|| {
            let counter = self.b.symbol_addr(site.failures);
            let count = self.b.load(MemKind::I32, counter, 0);
            twin::attempt(&mut self.b, counter, count, fallback);
            (self.b.create_block(), counter, count)
        });
        // A private entry has its own counter. Count its argument and
        // layout misses and a failed late allocation, even if the numeric
        // body itself cannot fail. Never charge a skipped attempt again.
        let slow = match trial {
            Some((failed, ..)) if site.instances.is_some() => failed,
            _ => fallback,
        };
        // The typed predecessor has already established the exact
        // representation of these arguments. Its word may be stale.
        let machine = |r: u32, k: Kind| promoted.iter().find_map(|&(reg, kind, v)|
            (r == reg && k == kind && k.tag().is_some()).then_some(v));
        let function = if site.entry {
            Some(self.running_at())
        } else if let Some((on, at)) = site.pack.as_ref().and_then(|p| p.method) {
            // The lookup and the call check the receiver once. The record or the receiver's own
            // slot keeps the function while the pure call borrows it.
            let site = self.build.field_site(self.unit, at);
            let on = self.told(on, slow);
            Some(borrowed::called_word(&mut self.b, self.ctx, on, site, slow))
        } else if let Some((index, by_value)) = site.pack.as_ref().and_then(|p| p.capture) {
            Some(if by_value { self.capture(index, slow) } else { self.captured_cell(index, slow) })
        } else { None };
        let reference = if let Some(word) = function {
            let actual = borrowed::tag(&mut self.b, word);
            let object = self.int(abi::REF);
            self.b.icmp(IntCC::Eq, actual, object)
        } else { self.has_tag(a, abi::REF) };
        let mut tests = vec![reference];
        // Under field roles a missing first argument shifts the remaining
        // arguments. Even unused parameters must not alter their positions.
        if self.rules.has(Rules::FIELD_ROLES) && b > 1 {
            let hole = self.has_tag(a + 1, abi::HOLE);
            tests.push(self.b.unary(UnaryOp::Eqz, hole));
        }
        if site.passes && !site.pack.as_ref().is_some_and(|p| p.nil_receiver) {
            let receiver = match &site.pack {
                Some(p) => p.receiver,
                None => a.checked_sub(1),
            }.ok_or("missing receiver")?;
            let hole = self.has_tag(receiver, abi::HOLE);
            tests.push(self.b.unary(UnaryOp::Eqz, hole));
        }
        for &(r, kind) in &site.args {
            if machine(r, kind).is_some() { continue; }
            if kind.borrowed() {
                let hole = self.has_tag(r, abi::HOLE);
                tests.push(self.b.unary(UnaryOp::Eqz, hole));
                continue;
            }
            let tag = if matches!(kind, Kind::Record(_) | Kind::Packed) { abi::REF } else { kind.tag().ok_or("an argument without a tag")? };
            tests.push(self.has_tag(r, tag));
        }
        let guard = self.all(&tests);
        self.b.brif(guard, quick, &[], slow, &[]);
        self.b.switch_to_block(quick);
        let initialization::Checked { columns, image } = match &site.instances {
            Some(guards) => self.check_instances(guards, slow)?,
            None => Default::default(),
        };
        let (root, children) = if let Some(unit) = site.verify {
            let bits = match function {
                Some(word) => self.b.load(MemKind::I64, word, abi::BITS_OFFSET as i32),
                None => self.bits(MemKind::I64, a),
            };
            let known = site.entry || match site.pack.as_ref() {
                Some(twin::Pack { method: Some(_), .. }) => None,
                Some(twin::Pack { capture: Some((index, _)), .. }) => self.build.settled.capture(self.unit as usize, *index as usize),
                Some(p) => self.build.types[self.unit as usize].callee(p.call),
                None => self.build.types[self.unit as usize].callee(self.pc),
            } == Some(unit as usize);
            let data = if known { borrowed::known_closure(&mut self.b, bits) } else { self.check_callee(bits, unit, slow)? };
            let root = Environment::Data(data);
            (root, self.checked_children((root, unit), &site.children, slow)?)
        } else { (Environment::Unused, Vec::new()) };
        #[cfg(target_pointer_width = "64")]
        for guard in &site.library { self.check_library(guard, slow); }
        let mut args = vec![self.int(twin::DEPTH)];
        args.extend(columns.iter().map(|&(_, number)| number));
        if site.args.iter().any(|a| a.1.borrowed()) || site.inputs.iter().any(|i| i.kind().borrowed()) {
            args.push(self.ctx);
        }
        for &(r, kind) in &site.args {
            if let Some(value) = machine(r, kind) {
                args.push(value);
                continue;
            }
            args.push(match kind {
                Kind::Num => self.bits(MemKind::F64, r),
                Kind::Packed => self.packed_parameter(r, slow),
                Kind::Borrowed | Kind::NumericFields => borrowed::word(&mut self.b, self.base, r),
                Kind::Int | Kind::Big => self.bits(MemKind::I64, r),
                Kind::Int32 | Kind::Bool => { let v = self.bits(MemKind::I64, r); self.b.convert(ConvOp::Wrap, Type::I32, v) }
                _ => continue,
            });
        }
        for &input in &site.inputs {
            // These are borrowed words. Before the scalar-only call nothing
            // can run a getter, release an owner or invalidate a prior read.
            let at = match input {
                twin::Input::Global { name, .. } => {
                    // This cache only holds plain cells. A stale record
                    // takes the ordinary call and refreshes the cache.
                    args.push(self.global_cell(name, slow));
                    continue;
                }
                twin::Input::Field { on, site } => self.readable_slot(on, site, false, slow)?,
                twin::Input::Length { on, site } => {
                    let n = self.view_length(on, site, slow);
                    args.push(self.b.convert(ConvOp::FromUint, Type::F64, n));
                    continue;
                }
                twin::Input::Capture { .. } => {
                    args.push(self.checked_capture(root, &children, input, slow)?);
                    continue;
                }
            };
            args.push(self.numeric_word(at, slow));
        }
        if let Some((target, kind)) = site.staged {
            let cell = match target {
                twin::Location::Global(name) => self.writable_global(name, slow),
                twin::Location::Capture(index) => self.environment_word(root, &children, None, index, false, slow)?,
            };
            let tag = self.b.load(MemKind::I32, cell, abi::TAG_OFFSET as i32);
            let want = self.int(kind.tag().ok_or("a staged cell without a numeric tag")?);
            let fits = self.b.icmp(IntCC::Eq, tag, want);
            self.check(fits, slow);
            args.push(cell);
        }
        let f = match self.refs.get(&site.id) {
            Some(&f) => f,
            None => {
                let params = columns.iter().map(|_| Kind::Num).chain(site.args.iter().map(|a| a.1)).chain(site.inputs.iter().map(twin::Input::kind));
                let mut sig = twin::outer_signature(params, site.result, site.staged.is_some());
                if let Some(guards) = &site.instances { sig.results.extend(guards.outputs().iter().map(|_| Type::F64)); }
                let f = self.b.func.import_function(sig, site.id);
                self.refs.insert(site.id, f);
                f
            }
        };
        let saved = self.save_rules();
        let out = self.b.call_fn(f, &args);
        self.restore_rules(saved);
        match trial {
            Some((failed, ..)) if !site.sure => self.b.brif(out[0], failed, &[], deliver, &[]),
            _ => self.b.jump(deliver, &[]),
        }
        self.b.switch_to_block(deliver);
        if let Some(exit) = site.exit() {
            self.resume_with_instance(exit, image.ok_or("missing guarded instance image")?, &out[2..], slow)?;
        }
        // All exits that retry the body precede this point. Only an entry
        // with no unpack, materialization or staged cell borrows a receiver.
        // The owner still lives in the caller, even at a frameless entry.
        if !columns.is_empty() {
            let mut next = 1 + usize::from(site.result.ty().is_some());
            for (c, (slot, _)) in site.receiver_columns().iter().zip(columns) {
                if c.written {
                    self.b.store(MemKind::F64, slot, out[next], abi::BITS_OFFSET as i32);
                    next += 1;
                }
            }
        }
        if let Some(unpack) = &site.unpack {
            let failed = trial.ok_or("a projection without a way back")?.0;
            // The caller can compute between field reads. Guard every
            // captured operand before publishing a single result, so a
            // getter, an unset variable or a coercion takes the old path.
            let mut columns = out[1..].to_vec();
            self.calculate(&unpack.derived, &mut columns, &[], failed)?;
            // The final guard can select an own callable or an existing
            // method. Retain the actual word before releasing any input.
            if let Some(read) = unpack.called {
                let site = self.build.field_site(self.unit, read.pc);
                self.checked_called(read.dst, read.on, site, failed)?;
            }
            // All guards and the pure call succeeded. Replace each physical
            // destination once, releasing its incoming owner. No alias to the
            // record is live at the continuation, even on a handler edge.
            for (&dst, &column) in &unpack.writes {
                if let Some(i) = column {
                    self.store(dst, abi::NUM, MemKind::F64, columns[i])?;
                } else {
                    let nil = self.b.iconst(Type::I64, 0);
                    self.store(dst, abi::NIL, MemKind::I64, nil)?;
                }
            }
        } else if !site.materialize.is_empty() {
            // All guards succeeded. Put the names and values in fresh
            // private slots and let the usual allocation perform the only
            // guest-visible operation. An allocation failure propagates
            // through this call's handler without repeating the call.
            let first = self.record_base.ok_or("missing record temporaries")?;
            if out.len() != 1 + site.materialize.len() { return Err("wrong number of record components".into()); }
            for (i, &key) in site.materialize.iter().enumerate() {
                let r = first + 2 * i as u32;
                let src = borrowed::constant_at(&mut self.b, self.ctx, key);
                copy_word(&mut self.b, src, 0, self.base, (r * abi::WORD_BYTES) as i32);
                let tag = self.int(abi::NUM);
                self.put(r + 1, tag, MemKind::F64, out[1 + i]);
            }
            self.record_of(a, first, &site.materialize)?;
        } else if site.want == 2 {
            let dst = site.pack.as_ref().map_or(a, |p| p.result);
            let delivered = match out.get(1) { Some(&v) => self.deliver(dst, site.result, v, None)?, None => false };
            if !delivered { self.scalar_result(dst, site.result, &out[1..])?; }
        }
        if let Some(p) = &site.pack { self.retire_inputs(&p.dead)?; }
        let resume = if let Some(next) = site.continuation() { self.at(next)? } else { done };
        self.b.jump(resume, &[]);
        if let Some((failed, counter, count)) = trial {
            self.b.switch_to_block(failed);
            self.b.mark_cold();
            twin::failed(&mut self.b, counter, count);
            self.b.jump(fallback, &[]);
        }
        Ok(())
    }

    /// Whether nothing reads the receiver in the register before the callee `a` after this call, so
    /// that the call may hand it over. An error that names the callee can show its receiver.
    fn receiver_ends(&self, a: u32) -> bool {
        let (Op::Call { receiver: Some(r), .. } | Op::TailCall { receiver: Some(r), .. }) = &self.f.code[self.pc].op else { return false };
        *r + 1 == a as usize && self.ends.ends(self.pc, *r) && !self.rules.has(Rules::NAMES_CALLEES)
    }

    /// A call that hands `values` over. A number that is wanted comes back in a register.
    fn valued_call(&mut self, f: FuncRef, a: u32, (c, site): (u32, u32), number: bool, values: Vec<Value>) -> Result<(), String> {
        let mut args = vec![self.ctx, self.base, self.int(a), self.int(c), self.int(site)];
        args.extend(values);
        let out = self.b.call_fn(f, &args).to_vec();
        self.known.clear();
        if number {
            let (hit, other) = (self.b.create_block(), self.b.create_block());
            let given = self.is_status(out[0], direct::NUMBER);
            self.b.brif(given, hit, &[], other, &[]);
            self.b.switch_to_block(hit);
            self.known.insert(a, abi::NIL);
            self.deliver(a, Kind::Num, out[1], None)?;
            self.b.jump(other, &[]);
            self.b.switch_to_block(other);
            self.known.clear();
        }
        self.after(Service::CallSite, out[0])
    }

    /// A call through the service, by a call site that keeps its callee when the arguments are
    /// fixed and one result is wanted or none.
    fn plain_call(&mut self, a: u32, b: u32, c: u32, site: u32, hands: bool) -> Result<(), String> {
        let passing = std::mem::take(&mut self.passing);
        if b - 1 > direct::ARGS || self.cold() {
            self.settle(passing)?;
            return self.call(Service::CallSite, a, b, c, site);
        }
        // The helper enters every plain closure that takes these arguments, see `direct`.
        self.record_rules()?;
        let receives = c & abi::RECEIVER != 0;
        let f = if receives && self.calls_builtin(a) {
            self.settle(passing)?;
            super::native::helper(self.build, &mut self.b, &mut self.refs, b - 1, hands)?
        } else {
            let receiver = if !receives {
                direct::Receiver::None
            } else if self.receiver_ends(a) {
                direct::Receiver::Moved
            } else {
                direct::Receiver::Copied
            };
            let target = self.expected_callee().map(|unit| direct::Target {
                unit, quick: self.sites.get(&(unit, twin::ENTRY)).is_some_and(|s| s.exit().is_none()),
                sure: self.build.types[self.unit as usize].callee(self.pc) == Some(unit as usize),
            });
            // One argument of an unknown callee can be converted, which gives its result as any call does.
            let number = self.wanted.is_some_and(|w| w.dst == a && w.kind == Kind::Num && !w.counts)
                && c & (abi::RECEIVER - 1) == 2 && (target.is_some() || b != 2);
            let (shape, values) = passing.shape(a, number);
            if shape != direct::Shape::default() {
                if let Some(f) = direct::valued(self.build, &mut self.b, &mut self.refs, b - 1, hands, receiver, target, shape)? {
                    return self.valued_call(f, a, (c, site), number, values);
                }
                self.settle(passing)?;
            }
            let known = match target {
                Some(target) => direct::expected(self.build, &mut self.b, &mut self.refs, b - 1, hands, receiver, target)?,
                None => None,
            };
            match known {
                Some(f) => f,
                None => direct::helper(self.build, &mut self.b, &mut self.refs, b - 1, hands, receiver)?,
            }
        };
        let args = [self.ctx, self.base, self.int(a), self.int(c), self.int(site)];
        let status = self.b.call_fn(f, &args)[0];
        self.known.clear();
        self.after(Service::CallSite, status)
    }

    /// The function the call at the current instruction runs, as the types prove it or the plan of its twin expects it.
    fn expected_callee(&self) -> Option<u32> {
        self.build.types[self.unit as usize].callee(self.pc).map(|f| f as u32)
            .or_else(|| self.sites.get(&(self.unit, self.pc)).and_then(|site| site.verify))
    }

    /// Whether the callee in `a` was just read under a name that suggests a built-in which compiled
    /// code runs itself. Only a hint: the helper it chooses takes every callee.
    fn calls_builtin(&self, a: u32) -> bool {
        let mut callee = a as Reg;
        for inst in self.f.code[..self.pc].iter().rev().take(64) {
            match &inst.op {
                Op::GetField { dst, name: Const::Text(name), called: true, .. } | Op::Method { dst, name: Const::Text(name), .. }
                    if *dst == callee => return super::native::leads(self.build.ir, name),
                Op::Copy { dst, src } if *dst == callee => callee = *src,
                op => {
                    let mut replaced = false;
                    op.visit(&mut |r, writes| replaced |= writes && r == callee);
                    if replaced { return false; }
                }
            }
        }
        false
    }

    /// `R(a)` constructed with the `b - 1` arguments from `a + 1`, through the helper that enters
    /// the initializer itself when there are few enough of them.
    fn construct(&mut self, a: u32, b: u32) -> Result<(), String> {
        if b - 1 > direct::ARGS || self.cold() { return self.call(Service::Construct, a, b, 0, 0); }
        self.record_rules()?;
        let f = direct::construction(self.build, &mut self.b, &mut self.refs, b - 1)?;
        let args = [self.ctx, self.base, self.int(a), self.int(self.scratch + abi::SITE), self.int(0)];
        let status = self.b.call_fn(f, &args)[0];
        self.known.clear();
        self.after(Service::Construct, status)
    }

    /// [`Op::Instance`].
    fn instance(&mut self, dst: u32, init: u32, class: u32, asks: bool) -> Result<(), String> {
        if self.cold() { return self.give(dst, init, None); }
        let f = super::births::instance(self.build, &mut self.b, &mut self.refs, asks)?;
        let args = [self.ctx, self.base, self.int(self.scratch), self.int(class)];
        let made = self.b.call_fn(f, &args)[0];
        for r in [self.scratch, self.scratch + 1] { self.known.remove(&r); }
        self.give(dst, init, Some(made))
    }

    /// [`Op::FindInitializer`].
    fn find_initializer(&mut self, dst: u32, class: u32, member: &Const, asks: bool) -> Result<(), String> {
        let nil = self.b.iconst(Type::I64, 0);
        if self.cold() { return self.store(dst, abi::NIL, MemKind::I64, nil); }
        self.record_rules()?;
        let name = self.build.pool.add(member);
        let f = super::births::initializer(self.build, &mut self.b, &mut self.refs, asks)?;
        let args = [self.ctx, self.base, self.int(self.scratch), self.int(class), self.int(name)];
        let found = self.b.call_fn(f, &args)[0];
        self.take_found(dst, found)
    }

    /// Move the function that a helper left in the scratch word to `dst` where `found` holds, and make that NIL otherwise.
    fn take_found(&mut self, dst: u32, found: Value) -> Result<(), String> {
        let scratch = self.scratch;
        self.known.remove(&scratch);
        let other = self.b.create_block();
        self.check(found, other);
        self.hand(dst, scratch)?;
        self.or(other, |l| {
            let nil = l.b.iconst(Type::I64, 0);
            l.store(dst, abi::NIL, MemKind::I64, nil)
        })
    }

    /// Move the first two scratch words to `dst` and `init` where `found` holds, and make those NIL otherwise.
    fn give(&mut self, dst: u32, init: u32, found: Option<Value>) -> Result<(), String> {
        let nil = self.b.iconst(Type::I64, 0);
        let Some(found) = found else {
            self.store(dst, abi::NIL, MemKind::I64, nil)?;
            return self.store(init, abi::NIL, MemKind::I64, nil);
        };
        let other = self.b.create_block();
        self.check(found, other);
        self.hand(dst, self.scratch)?;
        self.hand(init, self.scratch + 1)?;
        self.or(other, |l| {
            let nil = l.b.iconst(Type::I64, 0);
            l.store(dst, abi::NIL, MemKind::I64, nil)?;
            l.store(init, abi::NIL, MemKind::I64, nil)
        })
    }

    /// Run the initializer that `class` itself has under `member` on `object`, with the `count` arguments behind it.
    fn initialize(&mut self, ran: u32, (class, target): (u32, u32), member: &Const, object: u32, count: u32) -> Result<(), String> {
        let no = self.int(0);
        if self.cold() || self.build.ir.suspends || count > direct::ARGS || class > 0xffff || target > 0xffff { return self.store_flag(ran, no); }
        self.record_rules()?;
        let name = self.build.pool.add(member);
        let f = direct::initialization(self.build, &mut self.b, &mut self.refs, count)?;
        let args = [self.ctx, self.base, self.int(object), self.int(class | target << 16), self.int(name)];
        let status = self.b.call_fn(f, &args)[0];
        self.known.clear();
        let declined = self.is_status(status, abi::NO_RESULT);
        let (entered, other, done) = (self.b.create_block(), self.b.create_block(), self.b.create_block());
        self.b.brif(declined, other, &[], entered, &[]);
        self.b.switch_to_block(entered);
        self.after(Service::InitializeEnter, status)?;
        let yes = self.int(1);
        self.store_flag(ran, yes)?;
        self.b.jump(done, &[]);
        self.b.switch_to_block(other);
        self.known.clear();
        let no = self.int(0);
        self.store_flag(ran, no)?;
        self.b.jump(done, &[]);
        self.b.switch_to_block(done);
        self.known.clear();
        Ok(())
    }

    /// Emit `fast` when `guard` holds and the service otherwise.
    fn fast(
        &mut self, guard: impl FnOnce(&mut Self) -> Value, fast: impl FnOnce(&mut Self), slow: impl FnOnce(&mut Self) -> Result<(), String>,
    ) -> Result<(), String> {
        if self.cold() {
            slow(self)?;
            self.known.clear();
            return Ok(());
        }
        let guard = guard(self);
        let (yes, no, done) = (self.b.create_block(), self.b.create_block(), self.b.create_block());
        self.b.brif(guard, yes, &[], no, &[]);
        self.b.switch_to_block(yes);
        fast(self);
        self.b.jump(done, &[]);
        self.b.switch_to_block(no);
        self.b.mark_cold();
        slow(self)?;
        self.b.jump(done, &[]);
        self.b.switch_to_block(done);
        self.known.clear();
        Ok(())
    }

    fn load(&mut self, dst: u32, value: &Const) -> Result<(), String> {
        let (tag, bits) = match *value {
            Const::Nil => (abi::NIL, 0),
            Const::Null => (abi::NULL, 0),
            Const::Hole => (abi::HOLE, 0),
            Const::Bool(b) => (abi::BOOL, i64::from(b)),
            Const::Int(n) => (abi::INT, n),
            Const::Num(n) => (abi::NUM, n.to_bits() as i64),
            Const::Int32(n) => (abi::INT32, i64::from(n)),
            Const::Float32(n) => (abi::FLOAT32, i64::from(n.to_bits())),
            Const::Native(id) => {
                self.build.pool.natives.insert(id as u32);
                (abi::NATIVE, i64::from(id as u32))
            }
            Const::Text(_) | Const::Symbol(_) => {
                let k = self.build.pool.add(value);
                return self.load_text(dst, k, super::image::inline_text(&self.build.sets, value, k));
            }
            Const::Big { .. } if self.rules.has(Rules::DISTINCT_BIGINTS) && big::literal(value).is_some() => {
                // Keep the feature requirement in the module image for the
                // arbitrary-precision fallback, even if all reads fold.
                self.build.pool.add(value);
                (abi::BIG_UINT, big::literal(value).unwrap() as i64)
            }
            Const::Value(_) => return Err("an instance that was not spelled out".into()),
            Const::Spelled(_) | Const::Regex { .. } => return Err("a literal that was not unfolded".into()),
            Const::Big { .. } | Const::Bytes(_) | Const::List(_) | Const::Tuple(_)
            | Const::Set(_) | Const::FrozenSet(_) | Const::Map(_) => {
                let k = self.build.pool.add(value);
                return self.call(Service::Load, dst, 0, 0, k);
            }
        };
        let bits = self.b.iconst(Type::I64, bits);
        self.store(dst, tag, MemKind::I64, bits)
    }

    /// [`Intrinsic::TagOf`]. The word tells the number of a value without a kind of its own and of
    /// a text.
    fn tag_number(&mut self, dst: u32, at: u32) -> Result<(), String> {
        let slow = self.b.create_block();
        let tag = self.tag(at);
        let aux = self.b.load(MemKind::I32, self.base, (at * abi::WORD_BYTES + abi::AUX_OFFSET) as i32);
        let (text, _) = words::primitive_text(&mut self.b, tag, aux);
        let short = self.int(abi::SHORT);
        let scalar = self.b.icmp(IntCC::Ult, tag, short);
        let told = self.b.binary(Bin::Bor, scalar, text);
        self.check(told, slow);
        let number = self.int(abi::REF + 1 + u32::from(abi::ON_TEXT));
        let n = self.b.select(scalar, tag, number);
        if self.rules.has(Rules::DOUBLE_NUMBERS) {
            let n = self.b.convert(ConvOp::FromSint, Type::F64, n);
            self.store(dst, abi::NUM, MemKind::F64, n)?;
        } else {
            let n = self.b.convert(ConvOp::Uext, Type::I64, n);
            self.store(dst, abi::INT, MemKind::I64, n)?;
        }
        self.or(slow, |l| l.call(Service::Intrinsic, dst, at, 1, Intrinsic::TagOf as u32))
    }

    /// [`Intrinsic::ToKey`]. A number is its own key.
    fn key(&mut self, dst: u32, at: u32) -> Result<(), String> {
        let slow = |l: &mut Self| l.call(Service::Intrinsic, dst, at, 1, Intrinsic::ToKey as u32);
        if self.cold() || self.tag_of(at).is_some() { return slow(self); }
        let miss = self.b.create_block();
        let tag = self.tag(at);
        let (first, span) = (self.int(abi::INT), self.int(abi::FLOAT32 - abi::INT));
        let offset = self.b.binary(Bin::Isub, tag, first);
        let numeric = self.b.icmp(IntCC::Ule, offset, span);
        self.check(numeric, miss);
        self.copy(dst, at)?;
        self.or(miss, slow)
    }

    /// A library function of numbers, computed here when all arguments are of the expected kinds. False when
    /// the service is as good.
    fn numeric_library(&mut self, dst: u32, id: Intrinsic, args: &[Reg]) -> Result<bool, String> {
        let usual = match self.build.ir.usual { Number::Double => Kind::Num, Number::Int => Kind::Int, Number::Int32 => Kind::Int32 };
        let mut kinds = Vec::with_capacity(args.len());
        let mut unknown = BTreeMap::new();
        let hint = |r| self.build.types.get(self.unit as usize).map(|types| types.expected(self.pc, r));
        for (r, hint) in args.iter().map(|&r| (r as u32, hint(r))) {
            kinds.push(match self.tag_of(r) {
                Some(abi::BOOL) => Kind::Bool,
                Some(abi::NUM) => Kind::Num,
                Some(abi::INT) => Kind::Int,
                Some(abi::INT32) => Kind::Int32,
                Some(_) => return Ok(false),
                None => {
                    let kind = if hint == Some(ir::Type::Bool) { Kind::Bool } else { usual };
                    unknown.insert(r, kind);
                    kind
                }
            });
        }
        if !unknown.is_empty() && self.cold() { return Ok(false); }
        let Some(result) = super::native::computed(id, self.rules, &kinds).filter(|k| *k != Kind::Big) else { return Ok(false) };
        let mut tests = Vec::with_capacity(unknown.len());
        for (&r, &kind) in &unknown { tests.push(self.has_tag(r, kind.tag().ok_or("a number without a tag")?)); }
        let slow = if tests.is_empty() { None } else {
            let slow = self.b.create_block();
            let fits = self.all(&tests);
            self.check(fits, slow);
            Some(slow)
        };
        let mut values = Vec::with_capacity(args.len());
        for (&r, &kind) in args.iter().zip(&kinds) {
            let r = r as u32;
            let v = match kind {
                Kind::Num => self.bits(MemKind::F64, r),
                Kind::Int => self.bits(MemKind::I64, r),
                _ => {
                    let v = self.bits(MemKind::I64, r);
                    self.b.convert(ConvOp::Wrap, Type::I32, v)
                }
            };
            values.push((v, kind));
        }
        // None of these gives up on arguments of the right kinds.
        let bail = match slow { Some(slow) => slow, None => self.b.current_block().ok_or("no current block")? };
        let mut vars = twin::Vars::new();
        let mut n = twin::Numbers { b: &mut self.b, vars: &mut vars, whole: None, bail, rules: self.rules };
        let v = n.primitive_value(id as u32, result, &values, Some(&mut *self.build), &mut self.refs)?;
        match result {
            Kind::Num => self.store(dst, abi::NUM, MemKind::F64, v)?,
            Kind::Int => self.store(dst, abi::INT, MemKind::I64, v)?,
            Kind::Bool => self.store_flag(dst, v)?,
            _ => {
                let v = self.b.convert(ConvOp::Sext, Type::I64, v);
                self.store(dst, abi::INT32, MemKind::I64, v)?;
            }
        }
        if let Some(slow) = slow {
            let (at, count) = (first(args), args.len() as u32);
            self.or(slow, |l| if reads_text(id) { l.read_number(dst, id, args) } else { l.call(Service::Intrinsic, dst, at, count, id as u32) })?;
        }
        Ok(true)
    }

    /// The call of a conversion for which [`reads_text`] holds. The runtime tells the number in a plain text at once.
    fn read_number(&mut self, dst: u32, id: Intrinsic, args: &[Reg]) -> Result<(), String> {
        let ask = |l: &mut Self| l.call(Service::Intrinsic, dst, first(args), args.len() as u32, id as u32);
        let text = args.first().is_some_and(|&on| matches!(self.tag_of(on as u32), None | Some(abi::SHORT | abi::TEXT)));
        let whole = id == Intrinsic::ParseInteger && !self.rules.has(Rules::PARSES_PREFIXES);
        if self.cold() || !text || whole || args.len() > 2 || !self.rules.has(Rules::DOUBLE_NUMBERS) { return ask(self); }
        self.record_rules()?;
        let (which, on) = (self.int(id as u32), self.word_of(args[0] as u32));
        let radix = match args.get(1) { Some(&r) => self.word_of(r as u32), None => self.b.iconst(Type::I64, 0) };
        let f = self.build.host(&mut self.b, &mut self.refs, Host::ReadNumber)?;
        let v = self.b.call_fn(f, &[self.ctx, which, on, radix])[0];
        let miss = self.b.create_block();
        let found = self.b.fcmp(FloatCC::Eq, v, v);
        self.check(found, miss);
        if !self.deliver(dst, Kind::Num, v, None)? { self.store(dst, abi::NUM, MemKind::F64, v)?; }
        self.or(miss, ask)
    }

    /// [`Intrinsic::IsList`]. Only a reference can be a list, and a plain list shows that it is one.
    fn is_list(&mut self, dst: u32, at: u32) -> Result<(), String> {
        let ask = |l: &mut Self| l.call(Service::Intrinsic, dst, at, 1, Intrinsic::IsList as u32);
        if self.tag_of(at).is_some_and(|t| t != abi::REF) {
            let no = self.int(0);
            return self.store_flag(dst, no);
        }
        if self.cold() { return ask(self); }
        let [object, ready, slow] = std::array::from_fn(|_| self.b.create_block());
        let answer = self.b.append_block_param(ready, Type::I32);
        let (reference, no) = (self.has_tag(at, abi::REF), self.int(0));
        self.b.brif(reference, object, &[], ready, &[no]);
        self.b.switch_to_block(object);
        let object = self.bits(MemKind::I64, at);
        let shape = self.b.load(MemKind::I64, object, abi::RECORD_SHAPE as i32);
        let list = borrowed::is_list(&mut self.b, shape);
        self.check(list, slow);
        let yes = self.int(1);
        self.b.jump(ready, &[yes]);
        self.b.switch_to_block(ready);
        self.store_flag(dst, answer)?;
        self.or(slow, ask)
    }

    /// [`Intrinsic::ToText`]. A text that is no symbol is its own.
    fn to_text(&mut self, dst: u32, at: u32) -> Result<(), String> {
        let ask = |l: &mut Self| l.call(Service::Intrinsic, dst, at, 1, Intrinsic::ToText as u32);
        if self.cold() || self.tag_of(at).is_some() { return ask(self); }
        let miss = self.b.create_block();
        let tag = self.tag(at);
        let aux = self.b.load(MemKind::I32, self.base, (at * abi::WORD_BYTES + abi::AUX_OFFSET) as i32);
        let (text, _) = words::primitive_text(&mut self.b, tag, aux);
        self.check(text, miss);
        self.copy(dst, at)?;
        self.or(miss, ask)
    }

    /// A named primitive type is already a module constant. For an
    /// unknown numeric width one range check suffices if all four tags
    /// share a spelling. Symbols, classes and hooks need the service.
    fn type_name(&mut self, dst: u32, at: u32) -> Result<(), String> {
        let slow = |l: &mut Self| l.call(Service::Intrinsic, dst, at, 1, Intrinsic::TypeName as u32);
        let names = &self.build.ir.library.kinds;
        let name = |tag| abi::declared_type_name(abi::simple_type_kind(tag)?, tag, |kind| {
            names.iter().find(|(k, _)| *k == kind).map(|(_, text)| text.as_str())
        });
        if let Some(tag) = self.tag_of(at) {
            let Some(name) = name(tag) else { return slow(self) };
            return self.load(dst, &Const::text(name));
        }
        let Some(number) = name(abi::NUM) else { return slow(self) };
        if self.cold() || name(abi::INT) != Some(number) { return slow(self); }
        let text = Const::text(number);
        let miss = self.b.create_block();
        let tag = self.tag(at);
        let (first, span) = (self.int(abi::INT), self.int(abi::FLOAT32 - abi::INT));
        let offset = self.b.binary(Bin::Isub, tag, first);
        let numeric = self.b.icmp(IntCC::Ule, offset, span);
        self.check(numeric, miss);
        self.load(dst, &text)?;
        self.or(miss, slow)
    }

    /// Whether the value is of one of `kinds`, inverted with `negate`. The tag tells the kind of all but
    /// references.
    fn is_kind(&mut self, dst: u32, at: u32, kinds: ir::Kinds, negate: bool) -> Result<(), String> {
        const TAGS: [u32; 10] = [
            abi::NIL, abi::NULL, abi::HOLE, abi::BOOL, abi::INT, abi::NUM, abi::INT32, abi::FLOAT32, abi::NATIVE, abi::SHORT,
        ];
        const NO_REFERENCE: ir::Kinds = ir::Kinds::of(&[abi::ON_NIL, abi::ON_NULL, abi::ON_BOOL, abi::ON_INTEGER, abi::ON_NUMBER]);
        let slow = |l: &mut Self| l.call(Service::IsKind, dst, at, u32::from(negate), kinds.0);
        let tag = self.tag_of(at);
        if let Some(kind) = tag.and_then(abi::simple_type_kind) {
            let is = self.int(u32::from(kinds.has(kind) != negate));
            return self.store_flag(dst, is);
        }
        if self.cold() || tag.is_some_and(|t| t != abi::REF) { return slow(self); }
        let set = |of: &dyn Fn(u8) -> bool| {
            TAGS.iter().filter(|&&t| abi::simple_type_kind(t).is_some_and(of)).fold(0, |set, t| set | 1 << t)
        };
        let (told, yes) = (set(&|_| true), set(&|k| kinds.has(k)));
        let tag = self.tag(at);
        let (one, last) = (self.int(1), self.int(31));
        // References and what the runtime adds later count as the highest tag.
        let small = self.b.icmp(IntCC::Ult, tag, last);
        let tag = self.b.select(small, tag, last);
        let test = |l: &mut Self, set: u32| {
            let set = l.int(set);
            let bit = l.b.binary(Bin::Ushr, set, tag);
            l.b.binary(Bin::Band, bit, one)
        };
        let by_tag = kinds.0 & NO_REFERENCE.others().0 == 0;
        let miss = self.b.create_block();
        let is = test(self, yes);
        let mut is = if negate { self.b.binary(Bin::Bxor, is, one) } else { is };
        if !by_tag {
            let told = test(self, told);
            if let Some(answer) = table_answer(kinds) {
                // A record shape proves this is a table. Its prototype can make it
                // callable, so only use this when that cannot change the answer.
                let (other, done) = (self.b.create_block(), self.status_block());
                self.b.brif(told, done, &[is], other, &[]);
                self.b.switch_to_block(other);
                let object = self.object(at, miss);
                let shape = self.b.load(MemKind::I64, object, abi::RECORD_SHAPE as i32);
                let none = self.b.iconst(Type::I64, 0);
                let table = self.b.icmp(IntCC::Ne, shape, none);
                self.check(table, miss);
                let value = self.int(u32::from(answer != negate));
                self.b.jump(done, &[value]);
                self.b.switch_to_block(done);
                is = self.b.block_params(done)[0];
            } else {
                self.check(told, miss);
            }
        }
        self.store_flag(dst, is)?;
        if by_tag { Ok(()) } else { self.or(miss, slow) }
    }

    /// Inline words need no constant-table load or reference counting.
    /// Always keep the image entry and the complete header, including aux.
    fn load_text(&mut self, dst: u32, k: u32, short: Option<abi::Word>) -> Result<(), String> {
        if let Some(word) = short {
            self.replace(dst)?;
            let (tag, aux) = (self.int(word.tag), self.int(word.aux));
            let bits = self.b.iconst(Type::I64, word.bits as i64);
            self.put_header(self.base, (dst * abi::WORD_BYTES) as i32, tag, aux);
            self.b.store(MemKind::I64, self.base, bits, (dst * abi::WORD_BYTES + abi::BITS_OFFSET) as i32);
            self.known.insert(dst, word.tag);
        } else if self.build.opt == lumen_llvm::Optimization::Size {
            // The VM already owns the retain/release path. Avoid emitting a
            // second copy of it in the module for reference-valued constants.
            return self.call(Service::Load, dst, 0, 0, k);
        } else {
            let at = borrowed::constant_at(&mut self.b, self.ctx, k);
            self.read_slot(dst, at, None, None)?;
            self.known.remove(&dst);
        }
        Ok(())
    }

    fn copy(&mut self, dst: u32, src: u32) -> Result<(), String> {
        if dst == src { return Ok(()); }
        let known = self.tag_of(src);
        if self.known_plain(src) {
            self.replace(dst)?;
            copy_word(&mut self.b, self.base, (src * abi::WORD_BYTES) as i32, self.base, (dst * abi::WORD_BYTES) as i32);
        } else if self.build.opt == lumen_llvm::Optimization::Size {
            self.call(Service::Copy, dst, src, 0, 0)?;
        } else {
            let delta = self.b.iconst(Type::I64, i64::from(src * abi::WORD_BYTES));
            let at = self.b.binary(Bin::Iadd, self.base, delta);
            self.read_slot(dst, at, None, None)?;
            self.known.remove(&dst);
        }
        if let Some(tag) = known { self.known.insert(dst, tag); }
        Ok(())
    }

    /// A dead plain source can stay untouched until overwrite or frame cleanup.
    /// Keep the usual NIL for return sources observable by a debugger or handler.
    /// A moved owner must disappear before any other release can see it.
    fn hand(&mut self, dst: u32, src: u32) -> Result<(), String> {
        if dst == src { return Ok(()); }
        if self.known_plain(src) && self.ends.ends(self.pc, src as usize) { return self.copy(dst, src); }
        let known = self.tag_of(src);
        self.replace(dst)?;
        copy_word(&mut self.b, self.base, (src * abi::WORD_BYTES) as i32, self.base, (dst * abi::WORD_BYTES) as i32);
        let zero = self.b.iconst(Type::I64, 0);
        self.put_word(src, zero, zero);
        self.known.insert(src, abi::NIL);
        if let Some(tag) = known { self.known.insert(dst, tag); }
        Ok(())
    }

    /// Count one more owner of the value of `tag` and `bits` when it is a reference, as
    /// `Value::clone` does: a count at its sticky maximum stays.
    fn retain(&mut self, tag: Value, bits: Value) { direct::retain(&mut self.b, tag, bits) }

    fn arith(&mut self, op: Arith, a: u32, x: u32, rhs: &Operand, in_place: bool) -> Result<(), String> {
        if !self.cold() && !in_place {
            if let Some(slow) = self.limb(op, a, x, rhs) {
                return self.or(slow, |l| l.ordinary_arith(op, a, x, rhs, in_place));
            }
        }
        self.ordinary_arith(op, a, x, rhs, in_place)
    }

    fn ordinary_arith(&mut self, op: Arith, a: u32, x: u32, rhs: &Operand, in_place: bool) -> Result<(), String> {
        let (k, y) = match rhs { Operand::Const(k) => (Some(k), 0), Operand::Reg(r) => (None, *r as u32) };
        let (c, imm) = match k {
            Some(k) => (self.build.pool.add(k), op as u32 | abi::CONSTANT),
            None => (y, op as u32),
        };
        let imm = if in_place { imm | abi::IN_PLACE } else { imm };
        let ask = move |l: &mut Self| l.call(Service::Arith, a, x, c, imm);
        let joins = if op == Arith::Add && k.is_none() { self.adds_texts(x, Some(y)) } else { None };
        let slow = move |l: &mut Self| if let Some(numbers) = joins { l.join_or(a, &[x, y], numbers, ask) } else { ask(l) };
        if self.arith_known(op, a, x, rhs, slow)? { return Ok(()); }
        if self.cold() { return slow(self); }
        let Some(number) = op.number() else { return self.bitwise(op, a, x, rhs, slow) };
        // A program on 32-bit integers rarely gets here with a double.
        if self.build.ir.usual == Number::Int32 { return slow(self); }
        let floats = self.float_arith_known(number) && matches!(k, None | Some(Const::Num(_)));
        let ints = self.int_arith_known(number) && matches!(k, None | Some(Const::Int(_)));
        let mixes = self.float_arith_known(number) && matches!(k, None | Some(Const::Num(_) | Const::Int(_)));
        if !floats && !ints && !mixes { return slow(self); }
        // Two numbers of one kind run inline, and an integer with a double as two doubles, as the
        // runtime takes them; anything else runs in the service.
        let (no, done) = (self.b.create_block(), self.b.create_block());
        let ready = self.b.create_block();
        let tag = self.b.append_block_param(ready, Type::I32);
        let payload = self.b.append_block_param(ready, Type::I64);
        let deliver = |l: &mut Self, code: u32, kind: MemKind, v: Value| {
            let bits = if matches!(kind, MemKind::F64) { l.b.convert(ConvOp::Bitcast, Type::I64, v) } else { v };
            let code = l.int(code);
            l.b.jump(ready, &[code, bits]);
        };
        if floats {
            let mut tests = vec![self.has_tag(x, abi::NUM)];
            if k.is_none() { tests.push(self.has_tag(y, abi::NUM)); }
            let guard = self.all(&tests);
            let (yes, next) = (self.b.create_block(), if ints || mixes { self.b.create_block() } else { no });
            self.b.brif(guard, yes, &[], next, &[]);
            self.b.switch_to_block(yes);
            let lhs = self.bits(MemKind::F64, x);
            let rhs = match k { Some(Const::Num(n)) => self.b.f64const(*n), _ => self.bits(MemKind::F64, y) };
            let v = self.float_arith(number, lhs, rhs)?;
            deliver(self, abi::NUM, MemKind::F64, v);
            if next != no { self.b.switch_to_block(next); }
        }
        if mixes {
            let (x_int, x_num) = (self.has_tag(x, abi::INT), self.has_tag(x, abi::NUM));
            let test = match k {
                Some(Const::Num(_)) => x_int,
                Some(Const::Int(_)) => x_num,
                _ => {
                    let (y_int, y_num) = (self.has_tag(y, abi::INT), self.has_tag(y, abi::NUM));
                    let (first, second) = (self.b.binary(Bin::Band, x_int, y_num), self.b.binary(Bin::Band, x_num, y_int));
                    self.b.binary(Bin::Bor, first, second)
                }
            };
            let (yes, next) = (self.b.create_block(), if ints { self.b.create_block() } else { no });
            self.b.brif(test, yes, &[], next, &[]);
            self.b.switch_to_block(yes);
            let lhs = self.double_of(x, x_int);
            let rhs = match k {
                Some(Const::Num(n)) => self.b.f64const(*n),
                Some(Const::Int(n)) => self.b.f64const(*n as f64),
                _ => {
                    let y_int = self.has_tag(y, abi::INT);
                    self.double_of(y, y_int)
                }
            };
            let v = self.float_arith(number, lhs, rhs)?;
            deliver(self, abi::NUM, MemKind::F64, v);
            if next != no { self.b.switch_to_block(next); }
        }
        if ints {
            let mut tests = vec![self.has_tag(x, abi::INT)];
            if k.is_none() { tests.push(self.has_tag(y, abi::INT)); }
            let guard = self.all(&tests);
            let yes = self.b.create_block();
            self.b.brif(guard, yes, &[], no, &[]);
            self.b.switch_to_block(yes);
            let lhs = self.bits(MemKind::I64, x);
            let rhs = match k { Some(Const::Int(n)) => self.b.iconst(Type::I64, *n), _ => self.bits(MemKind::I64, y) };
            let (tag, kind, v) = self.int_arith(number, lhs, rhs, no);
            deliver(self, tag, kind, v);
        }
        // Every operand check, overflow edge and conversion is complete.
        // Commit once, after the last possible bailout. An aliased input
        // was tested as numeric already, so cannot be an old owner.
        self.b.switch_to_block(ready);
        if a != x && (k.is_some() || a != y) { self.replace(a)?; }
        self.put(a, tag, MemKind::I64, payload);
        self.b.jump(done, &[]);
        self.b.switch_to_block(no);
        slow(self)?;
        self.b.jump(done, &[]);
        self.b.switch_to_block(done);
        self.known.clear();
        Ok(())
    }

    /// The number in register `r` as a double: an integer, where `int` holds, converted, else the
    /// double it holds.
    fn double_of(&mut self, r: u32, int: Value) -> Value {
        let (whole, double) = (self.bits(MemKind::I64, r), self.bits(MemKind::F64, r));
        let converted = self.b.convert(ConvOp::FromSint, Type::F64, whole);
        self.b.select(int, converted, double)
    }

    /// Truncating remainder is exact for two guarded whole operands.
    /// Floored remainder with mixed numeric representations and throwing
    /// division still require the service.
    fn float_arith_known(&self, op: ArithOp) -> bool {
        if matches!(op, ArithOp::Div | ArithOp::IDiv | ArithOp::Mod | ArithOp::Pow) && self.rules.has(Rules::ZERO_DIVISION_THROWS) { return false; }
        emit::float_op(op).is_some() || matches!(op, ArithOp::IDiv | ArithOp::Pow)
            || op == ArithOp::Mod && (!self.rules.has(Rules::FLOOR_MOD) || self.rules.has(Rules::DOUBLE_NUMBERS))
    }

    /// `op` on two doubles as the runtime's float arithmetic computes it. Only for an operator
    /// [`Self::float_arith_known`] accepts.
    fn float_arith(&mut self, op: ArithOp, x: Value, y: Value) -> Result<Value, String> {
        if let Some(v) = emit::float_arith(&mut self.b, op, x, y) { return Ok(v); }
        if let Some(pair) = super::native::Pair::operator(op, self.rules) {
            let f = pair.import(self.build, &mut self.b, &mut self.refs)?;
            return Ok(if op == ArithOp::Mod { emit::float_rem_or(&mut self.b, x, y, f) } else { pair.call(&mut self.b, f, x, y) });
        }
        if op == ArithOp::Mod { return Ok(emit::float_floor_mod(&mut self.b, x, y)); }
        let q = self.b.binary(Bin::Fdiv, x, y);
        Ok(self.b.unary(if self.rules.has(Rules::FLOOR_MOD) { UnaryOp::Floor } else { UnaryOp::Trunc }, q))
    }

    /// Whether [`Self::int_arith`] computes `op` on two integers.
    fn int_arith_known(&self, op: ArithOp) -> bool {
        matches!(op, ArithOp::Add | ArithOp::Sub | ArithOp::Mul | ArithOp::Div | ArithOp::IDiv | ArithOp::Mod)
    }

    /// `op` on two 64-bit integers as the runtime's integer arithmetic computes it: the tag, kind
    /// and value of the result. An overflow and a divisor of 0 or -1 go to `slow`, where the
    /// service applies the rules. Only for an operator [`Self::int_arith_known`] accepts.
    fn int_arith(&mut self, op: ArithOp, x: Value, y: Value, slow: Block) -> (u32, MemKind, Value) {
        let leave = |l: &mut Self, out: Value| {
            let next = l.b.create_block();
            l.b.brif(out, slow, &[], next, &[]);
            l.b.switch_to_block(next);
        };
        if let Some(checked) = emit::checked_op(op) {
            let (v, overflow) = emit::checked(&mut self.b, checked, x, y);
            leave(self, overflow);
            return (abi::INT, MemKind::I64, v);
        }
        if op == ArithOp::Div && self.rules.has(Rules::TRUE_DIVISION) {
            let zero = self.b.iconst(Type::I64, 0);
            let none = self.b.icmp(IntCC::Eq, y, zero);
            leave(self, none);
            let (p, q) = (self.b.convert(ConvOp::FromSint, Type::F64, x), self.b.convert(ConvOp::FromSint, Type::F64, y));
            return (abi::NUM, MemKind::F64, self.b.binary(Bin::Fdiv, p, q));
        }
        let special = emit::divisor_is_special(&mut self.b, y);
        leave(self, special);
        let round = if op != ArithOp::Div && self.rules.has(Rules::FLOOR_MOD) { emit::Round::Floor } else { emit::Round::Trunc };
        (abi::INT, MemKind::I64, emit::int_divide(&mut self.b, x, y, op != ArithOp::Mod, round))
    }

    /// Arithmetic on two operands of one known number type, without any test of their tags. False
    /// when the operator needs the service.
    fn arith_known(
        &mut self, op: Arith, a: u32, x: u32, rhs: &Operand, slow: impl FnOnce(&mut Self) -> Result<(), String>,
    ) -> Result<bool, String> {
        let Some(number) = op.number() else { return Ok(false) };
        let other = match rhs {
            Operand::Reg(y) => self.tag_of(*y as u32),
            Operand::Const(Const::Num(_)) => Some(abi::NUM),
            Operand::Const(Const::Int(_)) => Some(abi::INT),
            Operand::Const(Const::Int32(_)) => Some(abi::INT32),
            Operand::Const(_) => None,
        };
        let tag = match self.tag_of(x) {
            Some(t) if Some(t) == other => t,
            _ => return Ok(false),
        };
        let operand = |l: &mut Self, kind: MemKind| match rhs {
            Operand::Reg(y) => l.bits(kind, *y as u32),
            Operand::Const(Const::Num(n)) => l.b.f64const(*n),
            Operand::Const(Const::Int(n)) => l.b.iconst(Type::I64, *n),
            Operand::Const(Const::Int32(n)) => l.b.iconst(Type::I64, i64::from(*n)),
            Operand::Const(_) => l.b.iconst(Type::I64, 0),
        };
        match tag {
            abi::NUM => {
                if !self.float_arith_known(number) { return Ok(false); }
                let (left, right) = (self.bits(MemKind::F64, x), operand(self, MemKind::F64));
                let v = self.float_arith(number, left, right)?;
                self.store(a, abi::NUM, MemKind::F64, v)?;
            }
            abi::INT | abi::INT32 => {
                // An overflow recomputes in the service, which applies the rules.
                let wrapping = emit::wrapping_op(number);
                if if tag == abi::INT { !self.int_arith_known(number) } else { wrapping.is_none() } { return Ok(false); }
                let (left, right) = (self.bits(MemKind::I64, x), operand(self, MemKind::I64));
                let (no, done) = (self.b.create_block(), self.b.create_block());
                if let (abi::INT32, Some(wrapping)) = (tag, wrapping) {
                    let v = self.b.binary(wrapping, left, right);
                    let narrow = self.b.convert(ConvOp::Wrap, Type::I32, v);
                    let back = self.b.convert(ConvOp::Sext, Type::I64, narrow);
                    let fits = self.b.icmp(IntCC::Eq, back, v);
                    let store = self.b.create_block();
                    self.b.brif(fits, store, &[], no, &[]);
                    self.b.switch_to_block(store);
                    self.store(a, tag, MemKind::I64, v)?;
                } else {
                    let (tag, kind, v) = self.int_arith(number, left, right, no);
                    self.store(a, tag, kind, v)?;
                }
                self.b.jump(done, &[]);
                self.b.switch_to_block(no);
                slow(self)?;
                self.b.jump(done, &[]);
                self.b.switch_to_block(done);
                self.known.clear();
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// Compare inline when the known tags determine the operation.
    fn compare_known(&mut self, op: Compare, x: u32, y: u32) -> Option<Value> {
        if op == Compare::Same {
            let tags = [self.tag_of(x), self.tag_of(y)];
            if !word_identity(tags, self.rules) { return None; }
            let (left, right) = (self.bits(MemKind::I64, x), self.bits(MemKind::I64, y));
            let same = self.b.icmp(IntCC::Eq, left, right);
            if tags.iter().all(|t| matches!(t, Some(abi::INT | abi::INT32))) { return Some(same); }
            let (a, b) = (self.tag(x), self.tag(y));
            let kind = self.b.icmp(IntCC::Eq, a, b);
            return Some(self.b.binary(Bin::Band, same, kind));
        }
        let number = op.number()?;
        // An empty operand short-circuits equality before any conversions or hooks.
        if matches!(op, Compare::Eq | Compare::Ne | Compare::Strict) {
            for (known, other) in [(x, y), (y, x)] {
                if let Some(empty) = self.tag_of(known).filter(|&t| t <= abi::HOLE) {
                    let loose = op != Compare::Strict && self.rules.has(Rules::LOOSE_EQUALITY);
                    let tag = self.tag(other);
                    let limit = self.int(if loose { abi::HOLE } else { empty });
                    let cc = match (loose, op == Compare::Ne) {
                        (true, false) => IntCC::Ule,
                        (true, true) => IntCC::Ugt,
                        (false, false) => IntCC::Eq,
                        (false, true) => IntCC::Ne,
                    };
                    return Some(self.b.icmp(cc, tag, limit));
                }
            }
        }
        let (tx, ty) = (self.tag_of(x)?, self.tag_of(y)?);
        let kind = match tx {
            abi::NUM => MemKind::F64,
            abi::INT | abi::INT32 => MemKind::I64,
            abi::BOOL | abi::SHORT if matches!(op, Compare::Eq | Compare::Ne | Compare::Strict) => MemKind::I64,
            _ => return None,
        };
        // The ABI sign-extends both integer representations to I64.
        if tx != ty && !matches!((tx, ty), (abi::INT | abi::INT32, abi::INT | abi::INT32)) { return None; }
        let (a, b) = (self.bits(kind, x), self.bits(kind, y));
        Some(emit::compare(&mut self.b, number, a, b))
    }

    /// Send scalar pairs to a shared result block. Leave the builder on
    /// the fallback path, without generating tests for impossible operand tags.
    fn compare_scalars(&mut self, op: Compare, x: u32, y: u32) -> Result<Option<Block>, String> {
        let Some(number) = op.number() else { return Ok(None) };
        let tags = (self.tag_of(x), self.tag_of(y));
        let equal = matches!(op, Compare::Eq | Compare::Ne | Compare::Strict);
        if self.limbs && matches!(tags, (Some(abi::BIG_UINT), None | Some(abi::BIG_UINT)) | (None, Some(abi::BIG_UINT))) {
            let out = self.status_block();
            self.compare_limbs(number, x, y, out);
            return Ok(Some(out));
        }
        let text = |r| self.tag_of(r) == Some(abi::SHORT) || self.proven(r) == ir::Type::Text;
        if text(x) || text(y) {
            if !equal { return Ok(None); }
            let (left, right) = (self.tag(x), self.tag(y));
            let (a, b) = (self.bits(MemKind::I64, x), self.bits(MemKind::I64, y));
            let (out, next) = (self.status_block(), self.b.create_block());
            let known = |l: &Self, r| l.tag_of(r).filter(|t| matches!(*t, abi::SHORT | abi::TEXT));
            if op == Compare::Strict {
                let sides = known(self, y).map(|t| ((left, a), (t, b))).or_else(|| known(self, x).map(|t| ((right, b), (t, a))));
                if let Some((open, fixed)) = sides {
                    words::known_text_equal(&mut self.b, open, fixed, out, next);
                    self.b.switch_to_block(next);
                    return Ok(Some(out));
                }
            }
            let mut v = if self.cold() {
                self.test_predicate(Predicate::TextEqual, &[left, a, right, b], next)?
            } else {
                words::text_equal(&mut self.b, (left, a), (right, b), next)
            };
            if op == Compare::Ne { v = emit::not(&mut self.b, v); }
            self.b.jump(out, &[v]);
            self.b.switch_to_block(next);
            return Ok(Some(out));
        }
        // A proven double anchors the comparison. The other word can be
        // a double or an exactly representable integer, in either order.
        let mixed = match tags {
            (Some(abi::NUM), None | Some(abi::INT | abi::INT32)) => Some((x, y)),
            (None | Some(abi::INT | abi::INT32), Some(abi::NUM)) => Some((y, x)),
            _ => None,
        };
        if let Some((known, other)) = mixed {
            let (out, next) = (self.status_block(), self.b.create_block());
            let (tag, bits) = (self.tag(other), self.bits(MemKind::I64, other));
            let v = typed::widen_number(&mut self.b, tag, bits, true, next);
            let fixed = self.bits(MemKind::F64, known);
            let (a, b) = if known == x { (fixed, v) } else { (v, fixed) };
            let flag = emit::compare(&mut self.b, number, a, b);
            self.b.jump(out, &[flag]);
            self.b.switch_to_block(next);
            return Ok(Some(out));
        }
        Ok(match tags {
            (None, None | Some(abi::INT | abi::INT32)) | (Some(abi::INT | abi::INT32), None) => {
                let left = (self.tag(x), self.bits(MemKind::I64, x));
                let right = (self.tag(y), self.bits(MemKind::I64, y));
                let (out, next) = (self.status_block(), self.b.create_block());
                if self.limbs && tags == (None, None) { self.compare_limbs(number, x, y, out); }
                if self.cold() {
                    let result = self.test_predicate(Predicate::Numbers(number), &[left.0, left.1, right.0, right.1], next)?;
                    self.b.jump(out, &[result]);
                } else {
                    words::compare_numbers(&mut self.b, number, left, right, out, next);
                }
                self.b.switch_to_block(next);
                if equal {
                    let loose = op != Compare::Strict && self.rules.has(Rules::LOOSE_EQUALITY);
                    words::empty_equality(&mut self.b, left.0, right.0, loose, op == Compare::Ne, out);
                }
                Some(out)
            }
            (Some(abi::BOOL), None) | (None, Some(abi::BOOL)) if equal => {
                let other = if tags.0.is_some() { y } else { x };
                let (out, next) = (self.status_block(), self.b.create_block());
                let boolean = self.has_tag(other, abi::BOOL);
                self.check(boolean, next);
                let (a, b) = (self.bits(MemKind::I64, x), self.bits(MemKind::I64, y));
                let v = emit::compare(&mut self.b, number, a, b);
                self.b.jump(out, &[v]);
                self.b.switch_to_block(next);
                Some(out)
            }
            _ => None,
        })
    }

    /// An I32 truth value of a comparison.
    fn compare(&mut self, op: Compare, x: u32, y: u32) -> Result<Value, String> {
        if let Some(v) = self.compare_known(op, x, y) { return Ok(v); }
        let out = self.compare_quick(op, x, y)?;
        // Compare converts hook results to bool before returning.
        let s = self.scratch;
        let lent = self.lay_out([x, y]);
        self.call(Service::Compare, s, x, y, op as u32)?;
        let v = self.flag(s);
        self.take_back(lent)?;
        let Some(out) = out else { return Ok(v) };
        self.b.jump(out, &[v]);
        self.b.switch_to_block(out);
        Ok(self.b.block_params(out)[0])
    }

    /// Write the inline result once, or let the comparison service write it directly.
    fn compare_into(&mut self, dst: u32, op: Compare, x: u32, y: u32) -> Result<(), String> {
        if let Some(v) = self.compare_known(op, x, y) { return self.store_flag(dst, v); }
        if self.loan(x).is_some() || self.loan(y).is_some() {
            let v = self.compare(op, x, y)?;
            return self.store_flag(dst, v);
        }
        let fast = if self.cold() { None } else { self.compare_quick(op, x, y)? };
        let entry = core::mem::take(&mut self.known);
        self.call(Service::Compare, dst, x, y, op as u32)?;
        if let Some(fast) = fast {
            let done = self.b.create_block();
            self.b.jump(done, &[]);
            self.b.switch_to_block(fast);
            self.known = entry;
            let v = self.b.block_params(fast)[0];
            self.store_flag(dst, v)?;
            self.b.jump(done, &[]);
            self.b.switch_to_block(done);
            self.known.clear();
        }
        self.known.insert(dst, abi::BOOL);
        Ok(())
    }

    /// Store the I32 truth value of a test as a bool.
    fn store_flag(&mut self, dst: u32, flag: Value) -> Result<(), String> {
        let bits = self.b.convert(ConvOp::Uext, Type::I64, flag);
        self.store(dst, abi::BOOL, MemKind::I64, bits)
    }

    /// Convert a register of a known type without a service. False when the service decides.
    fn convert_known(&mut self, dst: u32, src: u32, to: u32) -> Result<bool, String> {
        let Some(from) = self.tag_of(src) else { return Ok(false) };
        let text = self.proven(src) == ir::Type::Text;
        match (from, to) {
            (abi::NUM | abi::INT | abi::INT32 | abi::FLOAT32 | abi::BOOL, _) if from == to => self.copy(dst, src)?,
            (abi::TEXT, abi::REF) if text => self.copy(dst, src)?,
            (abi::INT | abi::INT32, abi::NUM) => {
                let bits = self.bits(MemKind::I64, src);
                let v = self.b.convert(ConvOp::FromSint, Type::F64, bits);
                self.store(dst, abi::NUM, MemKind::F64, v)?;
            }
            (abi::INT32, abi::INT) => {
                let bits = self.bits(MemKind::I64, src);
                self.store(dst, abi::INT, MemKind::I64, bits)?;
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// The module constant that lists the names of a layout in slot order.
    fn layout_names(&mut self, layout: ir::LayoutId) -> u32 {
        let names = self.build.ir.layout_fields(layout).into_iter().map(|(name, _)| Const::text(name)).collect();
        self.build.pool.add(&Const::List(names))
    }

    /// The constant [`Service::UseLayout`] reads: the names, then a list of the declared types when a
    /// field has one.
    fn layout_fields(&mut self, layout: ir::LayoutId) -> u32 {
        let fields = self.build.ir.layout_fields(layout);
        let mut listed: Vec<_> = fields.iter().map(|(name, _)| Const::text(name)).collect();
        if fields.iter().any(|(_, ty)| *ty != ir::Type::Any) {
            listed.push(Const::List(fields.iter().map(|(_, ty)| match *ty {
                ir::Type::Any => Const::Nil,
                ir::Type::Text => Const::Int(i64::from(abi::TEXT)),
                ir::Type::Object(l) => Const::List(self.build.ir.layout_fields(l).into_iter().map(|(name, _)| Const::text(name)).collect()),
                number => Const::Int(Self::type_tag(number).map_or(0, i64::from)),
            }).collect()));
        }
        self.build.pool.add(&Const::List(listed))
    }

    /// `Typed`: check the tag of a register, or the type of a class, unless the analysis proved it.
    fn typed_value(&mut self, reg: u32, ty: ir::Type, proven: bool) -> Result<(), String> {
        if proven || self.proven(reg) == ty { return Ok(()); }
        let tag = match ty {
            ir::Type::Any => return Ok(()),
            ir::Type::Text => return self.call(Service::Check, reg, abi::CHECK_TEXT, 0, 0),
            ir::Type::Object(layout) => {
                let names = self.layout_names(layout);
                return self.call(Service::Check, reg, abi::CHECK_OBJECT, 0, names);
            }
            ir::Type::Bool => abi::BOOL,
            ir::Type::Int32 => abi::INT32,
            ir::Type::Int => abi::INT,
            ir::Type::Float32 => abi::FLOAT32,
            ir::Type::Num => abi::NUM,
        };
        let ok = self.has_tag(reg, tag);
        let (next, fail) = (self.b.create_block(), self.b.create_block());
        self.b.brif(ok, next, &[], fail, &[]);
        self.b.switch_to_block(fail);
        self.b.mark_cold();
        self.leave(Service::Fail, 0, abi::TYPE)?;
        self.b.switch_to_block(next);
        self.known.insert(reg, tag);
        Ok(())
    }

    /// The slot and type of a field of a class with a layout, when the register holds an instance of it.
    fn slot_of(&self, on: u32, name: &Const) -> Option<(usize, ir::Type)> {
        let (ir::Type::Object(layout), Const::Text(name)) = (self.proven(on), name) else { return None };
        self.build.ir.field_slot(layout, name)
    }

    /// The address of the word of a slot, when the object has it. Otherwise control goes to `slow`.
    fn slot_word(&mut self, on: u32, slot: usize, writes: bool, slow: Block) -> Value {
        let view = self.view(on, slow);
        self.even(view, true, slow);
        let field = if writes { std::mem::offset_of!(abi::Direct, stores) } else { std::mem::offset_of!(abi::Direct, fields) };
        let count = self.b.load(MemKind::I64U16, view, field as i32);
        let wanted = self.b.iconst(Type::I64, slot as i64);
        let inside = self.b.icmp(IntCC::Ugt, count, wanted);
        self.check(inside, slow);
        let data = self.b.load(MemKind::I64, view, std::mem::offset_of!(abi::Direct, data) as i32);
        let offset = self.b.iconst(Type::I64, i64::from(slot as u32 * abi::WORD_BYTES));
        self.b.binary(Bin::Iadd, data, offset)
    }

    /// Replace an uncounted value, including NIL in a fresh layout. A hole
    /// can denote a deleted field or an accessor behind an unchanged shape.
    fn store_scalar(&mut self, at: Value, src: u32, slow: Block) {
        let old = self.b.load(MemKind::I32, at, abi::TAG_OFFSET as i32);
        let (reference, hole) = (self.int(abi::REF), self.int(abi::HOLE));
        let plain = self.b.icmp(IntCC::Ult, old, reference);
        let present = self.b.icmp(IntCC::Ne, old, hole);
        let writable = self.all(&[plain, present]);
        self.check(writable, slow);
        self.store_plain_word(src, at, slow);
    }

    /// The caller has already checked that overwriting the destination is safe.
    fn store_plain_word(&mut self, src: u32, at: Value, slow: Block) {
        let tag = self.tag(src);
        let scalar = self.scalar(tag);
        self.check(scalar, slow);
        copy_word(&mut self.b, self.base, (src * abi::WORD_BYTES) as i32, at, 0);
    }

    /// What the object in a register says about its fields.
    fn told(&mut self, on: u32, slow: Block) -> borrowed::Told {
        let object = self.object(on, slow);
        borrowed::told(&mut self.b, object, slow)
    }

    /// Where the field that the record of `site` names for the shape of the object in `on` is replaced, and how that
    /// object takes stores. The same lasting shape has the same slot bounds.
    pub(super) fn writable_slot(&mut self, on: u32, site: u32, slow: Block) -> (Value, borrowed::Open) {
        let object = self.object(on, slow);
        let fields = borrowed::fields(&mut self.b, object, slow);
        let slot = borrowed::field_cache(&mut self.b, self.ctx, fields.shape, site, slow);
        let open = borrowed::open(&mut self.b, object);
        (borrowed::slot_at(&mut self.b, open.slots, slot, slow), open)
    }

    /// The same for a read. `ahead` as in [`borrowed::index_field`].
    fn readable_slot(&mut self, on: u32, site: u32, ahead: bool, slow: Block) -> Result<Value, String> {
        let object = self.object(on, slow);
        self.field_word(object, site, ahead, slow)
    }

    fn field_word(&mut self, object: Value, site: u32, ahead: bool, slow: Block) -> Result<Value, String> {
        let fields = borrowed::fields(&mut self.b, object, slow);
        let probe = if self.frugal() { borrowed::Probe::Shared } else { borrowed::Probe::Inline };
        borrowed::known_field(&mut self.b, self.build, &mut self.refs, self.ctx, fields, site, ahead, probe, slow)
    }

    /// The scratch register is always NIL. Older services simply overwrite
    /// the request with their legacy reply and leave the context cache cold.
    fn request_field(&mut self, site: u32) -> u32 {
        let scratch = self.scratch + abi::SITE;
        let at = (scratch * abi::WORD_BYTES) as i32;
        let word = abi::Word::field_site(site);
        let (id, bits) = (self.int(word.aux), self.b.iconst(Type::I64, word.bits as i64));
        self.b.store(MemKind::I32, self.base, id, at + abi::AUX_OFFSET as i32);
        self.b.store(MemKind::I64, self.base, bits, at + abi::BITS_OFFSET as i32);
        scratch
    }

    /// Reuse a checked word directly as the receiver of the next field
    /// read. A miss materializes the first result and leaves the second
    /// read to its original site. Do not retain a borrowed address over
    /// a write or an owner release.
    fn nested_read(&mut self, temp: u32, at: Value) -> Result<(), String> {
        if self.rules.has(Rules::FIELD_ROLES) { return Ok(()); }
        let Some((pc, dst)) = following_field(self.f, self.pc, &self.ends) else { return Ok(()) };
        for i in self.pc..=pc {
            if self.build.ir.rules_at(self.f, i) != self.rules || self.clean.entering(i, i + 1).is_some() {
                return Ok(());
            }
        }
        // The typed body has a better way for what is no number, see `loans.rs`.
        if self.overlay.as_ref().is_some_and(|o| o.lending.contains(&pc)) { return Ok(()); }
        let site = self.build.field_site(self.unit, pc);
        let miss = self.b.create_block();
        let object = borrowed::object(&mut self.b, at, miss);
        let word = self.field_word(object, site, true, miss)?;
        self.typed_read(dst, temp, word, pc + 1)?;
        self.read_slot(dst, word, None, Some(miss))?;
        if dst != temp && !self.known_plain(temp) { self.release_entering(&[temp])?; }
        let next = match &mut self.overlay {
            Some(o) => o.edge_after(&mut self.b, (self.out, pc + 1), Some(dst)),
            None => self.at(pc + 1)?,
        };
        self.b.jump(next, &[]);
        self.b.switch_to_block(miss);
        self.known.clear();
        Ok(())
    }

    /// `on.name` through the cache of the site: a present value in the slot the cache names is
    /// copied, and the service finds anything else and fills the cache.
    fn get_cached(&mut self, dst: u32, on: u32, field: &Const, name: u32) -> Result<(), String> {
        let service = if field.is_own_name() { Service::GetOwn } else { Service::GetField };
        if self.cold() { return self.call(service, dst, on, 0, name); }
        let site = self.build.field_site(self.unit, self.pc);
        let counted = self.counted_as(field);
        let ask = move |l: &mut Self| {
            let find = |l: &mut Self| {
                if l.gives_up() { return Ok(()); }
                let done = l.b.create_block();
                l.find_field(dst, on, name, done)?;
                let scratch = l.request_field(site);
                l.call(service, dst, on, scratch << 1, name)?;
                l.b.jump(done, &[]);
                l.b.switch_to_block(done);
                Ok(())
            };
            let Some(kinds) = counted else { return find(l) };
            let other = l.b.create_block();
            l.count_entries(dst, on, kinds, other)?;
            l.or(other, find)
        };
        // Only a property registered as Length can fill LENGTH_SLOT. Ordinary
        // fields such as point coordinates need no second cache lookup.
        // A small helper may be the body of its caller's loop. Cache
        // the resolution on any hot path, including a straight-line one.
        let length = matches!(field, Const::Text(key) if
            self.build.ir.library.properties.iter().any(|(_, spelling, id)|
                *id == Intrinsic::Length && spelling.as_bytes() == key.as_slice()));
        let slotted = |l: &mut Self| {
            let slow = l.b.create_block();
            let ahead = l.wanted.is_none();
            let at = l.readable_slot(on, site, ahead, slow)?;
            l.nested_read(dst, at)?;
            l.deliver_word(dst, at)?;
            l.read_slot(dst, at, None, Some(slow))?;
            l.or(slow, ask)
        };
        if !length { return slotted(self); }
        // The library alone says what the length of a plain list is.
        if self.build.ir.library.properties.iter().any(|(kind, name, id)| *kind == abi::ON_LIST && *id == Intrinsic::Length
            && matches!(field, Const::Text(key) if name.as_bytes() == key.as_slice())) {
            let other = self.b.create_block();
            let object = self.object(on, other);
            let shape = self.b.load(MemKind::I64, object, abi::RECORD_SHAPE as i32);
            let list = borrowed::is_list(&mut self.b, shape);
            self.check(list, other);
            let count = borrowed::own_items(&mut self.b, object).count;
            self.store_count(dst, count)?;
            let texts = self.build.ir.library.properties.iter().any(|(kind, name, id)| *kind == abi::ON_TEXT && *id == Intrinsic::Length
                && matches!(field, Const::Text(key) if name.as_bytes() == key.as_slice()));
            return self.or(other, |l| {
                let cached = |l: &mut Self| l.cached_length(dst, on, site, slotted);
                if texts { l.text_length(dst, on, cached) } else { cached(l) }
            });
        }
        self.cached_length(dst, on, site, slotted)
    }

    /// Which of maps and sets have how many entries they have under the name `field`.
    fn counted_as(&self, field: &Const) -> Option<ir::Kinds> {
        let Const::Text(key) = field else { return None };
        let kinds: Vec<u8> = self.build.ir.library.properties.iter()
            .filter(|(kind, name, id)| *id == Intrinsic::MapSize && matches!(*kind, abi::ON_MAP | abi::ON_SET) && name.as_bytes() == key.as_slice())
            .map(|p| p.0).collect();
        (!kinds.is_empty()).then(|| ir::Kinds::of(&kinds))
    }

    /// A property guard also verifies the prototype lookup and current
    /// span, even when the previous receiver had the same element kind.
    fn view_length(&mut self, on: u32, site: u32, slow: Block) -> Value {
        let view = self.packed_parameter(on, slow);
        borrowed::check_length(&mut self.b, self.ctx, view, site, slow);
        self.scan_span(view, slow).1
    }

    /// The length of the container in `on` into `dst`, when the cache of the site found the length
    /// of containers of its shape ([`abi::LENGTH_SLOT`]); `ask` otherwise.
    fn cached_length(&mut self, dst: u32, on: u32, site: u32, ask: impl FnOnce(&mut Self) -> Result<(), String>) -> Result<(), String> {
        let slow = self.b.create_block();
        let object = self.object(on, slow);
        let told = borrowed::told(&mut self.b, object, slow);
        let slot = borrowed::field_cache(&mut self.b, self.ctx, told.shape, site, slow);
        let length = self.b.iconst(Type::I64, i64::from(abi::LENGTH_SLOT));
        let hit = self.b.icmp(IntCC::Eq, slot, length);
        self.check(hit, slow);
        self.count_into(dst, object, Some(site), slow)?;
        self.or(slow, ask)
    }

    /// The method `on.name` and its receiver into `dst` and `dst + 1` through the [`abi::Method`]
    /// record of site `site`: a receiver that has the shape and prototype the record names,
    /// while no table its lookup read changed, finds the function there. The service finds the
    /// rest and keeps the record.
    /// Without `receives` only the function goes to `dst`, for a read that is only called, through
    /// [`Service::GetCalled`].
    fn method_cached(&mut self, dst: u32, on: u32, site: u32, name: u32, receives: bool) -> Result<(), String> {
        use std::mem::offset_of;
        let service = if receives { Service::Method } else { Service::GetCalled };
        if self.cold() { return self.call(service, dst, on, site, name); }
        let slow = self.b.create_block();
        if !receives {
            self.checked_called(dst, on, site, slow)?;
            return self.or(slow, |l| {
                if l.rules.has(Rules::FIELD_ROLES) || !l.rules.has(Rules::PROTOTYPE_FIELD) { return l.call(service, dst, on, site, name); }
                // Objects of several classes come here, and the site has room for one.
                let done = l.b.create_block();
                l.find_field(dst, on, name, done)?;
                l.call(service, dst, on, site, name)?;
                l.b.jump(done, &[]);
                l.b.switch_to_block(done);
                Ok(())
            });
        }
        let told = self.told(on, slow);
        // A map keeps the methods of its kind by its version.
        let record = self.method_record(told, site, offset_of!(abi::Method, passes), true, slow);
        let field = |f: usize| f as i32;
        // Own the function before the receiver's store can release anything.
        let at = field(offset_of!(abi::Method, function));
        let tag = self.b.load(MemKind::I32, record, at + abi::TAG_OFFSET as i32);
        let head = self.b.load_halves(record, at + abi::TAG_OFFSET as i32);
        let bits = self.b.load(MemKind::I64, record, at + abi::BITS_OFFSET as i32);
        self.retain(tag, bits);
        // The receiver moves where the function takes its register or nothing reads it any more.
        if on == dst || self.ends.ends(self.pc, on as usize) { self.hand(dst + 1, on)?; } else { self.copy(dst + 1, on)?; }
        self.replace(dst)?;
        self.put_word(dst, head, bits);
        self.or(slow, |l| l.call(service, dst, on, site, name))
    }

    /// The library method `id` that functions have under a name into `dst`, unless this one has a property there.
    fn function_method(&mut self, dst: u32, on: u32, site: u32, name: u32, id: Intrinsic) -> Result<(), String> {
        let other = self.b.create_block();
        let at = borrowed::word(&mut self.b, self.base, on);
        borrowed::plain_function(&mut self.b, self.ctx, at, site, other);
        self.check_methods(ir::Kinds::of(&[abi::ON_FUNCTION]), other);
        self.native_method(dst, id)?;
        self.or(other, |l| l.method_cached(dst, on, site, name, false))
    }

    /// The library method `id` that lists have under a name into `dst`, where the list has no names of its own, and else
    /// what `ask` finds.
    fn list_method(&mut self, dst: u32, on: u32, id: Intrinsic, ask: impl FnOnce(&mut Self) -> Result<(), String>) -> Result<(), String> {
        let other = self.b.create_block();
        let object = self.object(on, other);
        let shape = self.b.load(MemKind::I64, object, abi::RECORD_SHAPE as i32);
        let list = borrowed::is_list(&mut self.b, shape);
        self.check(list, other);
        self.check_methods(ir::Kinds::of(&[abi::ON_LIST]), other);
        self.native_method(dst, id)?;
        self.or(other, ask)
    }

    fn native_method(&mut self, dst: u32, id: Intrinsic) -> Result<(), String> {
        let bits = self.b.iconst(Type::I64, (id as u64 | abi::NATIVE_METHOD) as i64);
        self.store(dst, abi::NATIVE, MemKind::I64, bits)
    }

    fn checked_called(&mut self, dst: u32, on: u32, site: u32, slow: Block) -> Result<(), String> {
        let on = self.told(on, slow);
        let at = borrowed::called_word(&mut self.b, self.ctx, on, site, slow);
        self.read_slot(dst, at, None, Some(slow))
    }

    /// Current stack and the zero-based record of a cache in it. The
    /// runtime may grow the cache during any intervening ordinary call.
    fn cache_entry<T>(&mut self, index: u32, count: usize, first: usize, slow: Block) -> (Value, Value) {
        borrowed::cache_entry::<T>(&mut self.b, self.ctx, index, count, first, slow)
    }

    /// The call plan already checked the parameter layout and receiver
    /// rules for this unit. Take the captures of the actual unbound
    /// closure even when many instances share one image function.
    fn check_callee(&mut self, bits: Value, unit: u32, slow: Block) -> Result<Value, String> {
        let n = self.build.ir.functions[unit as usize].captures;
        let n = u16::try_from(n).map_err(|_| "too many closure captures")?;
        Ok(borrowed::closure(&mut self.b, bits, unit, n, slow))
    }

    fn method_entry(&mut self, site: u32, slow: Block) -> (Value, Value) {
        borrowed::method_entry(&mut self.b, self.ctx, site, slow)
    }

    /// The program's declaration nominates the operation. Only a current
    /// global, the exact unchanged receiver and the full native word prove it.
    /// No guest operation or collection can intervene before or inside the twin.
    #[cfg(target_pointer_width = "64")]
    /// 1 while the library is as declared, else 0. `which` is one of the words of [`abi::CallStack::library`].
    fn library_word(&mut self, which: usize) -> Value {
        let stack = self.b.load(MemKind::I64, self.ctx, 0);
        let at = self.b.load(MemKind::I64, stack, std::mem::offset_of!(abi::CallStack, library) as i32);
        self.b.load(MemKind::I32, at, (which * 4) as i32)
    }

    /// Go on only while the library goes over its values as declared: what a program put in the place of that is
    /// found by the runtime alone.
    pub(super) fn check_steps(&mut self, slow: Block) {
        let (kept, zero) = (self.library_word(abi::LIBRARY_STEPS), self.int(0));
        let kept = self.b.icmp(IntCC::Ne, kept, zero);
        self.check(kept, slow);
    }

    /// Go on only while the methods of all values of these kinds are those of the library.
    pub(super) fn check_methods(&mut self, kinds: ir::Kinds, slow: Block) {
        if !self.build.methods_change { return; }
        let (kept, kinds) = (self.library_word(abi::LIBRARY_METHODS), self.int(kinds.0));
        let kept = self.b.binary(Bin::Band, kept, kinds);
        let kept = self.b.icmp(IntCC::Eq, kept, kinds);
        self.check(kept, slow);
    }

    fn check_library(&mut self, guard: &twin::LibraryGuard, slow: Block) {
        use std::mem::offset_of;
        if guard.name == twin::INTACT {
            let (kept, zero) = (self.library_word(abi::LIBRARY_MEMBERS), self.int(0));
            let kept = self.b.icmp(IntCC::Ne, kept, zero);
            return self.check(kept, slow);
        }
        let cell = self.global_cell(guard.name, slow);
        let tag = self.b.load(MemKind::I32, cell, abi::TAG_OFFSET as i32);
        let reference = self.int(abi::REF);
        let is_object = self.b.icmp(IntCC::Eq, tag, reference);
        self.check(is_object, slow);
        let object = self.b.load(MemKind::I64, cell, abi::BITS_OFFSET as i32);
        for &(site, id) in &guard.hooks {
            let (stack, record) = self.cache_entry::<abi::Site>(
                site.wrapping_sub(1), offset_of!(abi::CallStack, site_count), offset_of!(abi::CallStack, sites), slow,
            );
            let actual = super::native::conversion_hook(&mut self.b, stack, record, object, slow);
            let expected = self.int(id);
            let same = self.b.icmp(IntCC::Eq, actual, expected);
            self.check(same, slow);
        }
        let view = self.b.load(MemKind::I64, object, abi::VIEW_OFFSET as i32);
        self.even(view, true, slow);
        for &(site, id) in &guard.fields {
            let (_, record) = self.method_entry(site, slow);
            let expected = self.b.load(MemKind::I32, record, offset_of!(abi::Method, spare) as i32);
            let zero = self.int(0);
            let tagged = self.b.icmp(IntCC::Ne, expected, zero);
            self.check(tagged, slow);
            let actual = self.b.load(MemKind::I32, view, offset_of!(abi::Direct, own_native) as i32);
            let at = offset_of!(abi::Method, function) as i32;
            let tag = self.b.load(MemKind::I32, record, at + abi::TAG_OFFSET as i32);
            let bits = self.b.load(MemKind::I64, record, at + abi::BITS_OFFSET as i32);
            let same = self.b.icmp(IntCC::Eq, actual, expected);
            let function = super::native::exact_native(&mut self.b, tag, bits, u64::from(id));
            let hit = self.b.binary(Bin::Band, same, function);
            self.check(hit, slow);
        }
    }

    fn method_record(&mut self, on: borrowed::Told, site: u32, kind: usize, called: bool, slow: Block) -> Value {
        borrowed::method_record(&mut self.b, self.ctx, on, site, kind, called, slow)
    }

    /// `on.name` where fields go through roles, through the [`abi::Method`] record of site `site`:
    /// a receiver that has the shape and prototype the record names, while no class the
    /// read went through changed, holds the field in the slot the record names. The service reads
    /// anything else and keeps the record.
    fn field_kept(&mut self, dst: u32, on: u32, site: u32, name: u32) -> Result<(), String> {
        use std::mem::offset_of;
        if self.cold() { return self.call(Service::GetKept, dst, on, site, name); }
        let slow = self.b.create_block();
        let told = self.told(on, slow);
        let record = self.method_record(told, site, offset_of!(abi::Method, slot), false, slow);
        let slot = self.b.load(MemKind::I64U32, record, offset_of!(abi::Method, slot) as i32);
        let at = borrowed::slot_at(&mut self.b, told.slots, slot, slow);
        self.read_slot(dst, at, None, Some(slow))?;
        self.or(slow, |l| l.call(Service::GetKept, dst, on, site, name))
    }

    /// The [`abi::Global`] record of the global the constant `name` names, when the globals did not
    /// change since the service kept it. Otherwise control goes to `slow`.
    fn global_record(&mut self, name: u32, slow: Block) -> Value {
        use std::mem::offset_of;
        let (stack, record) = self.cache_entry::<abi::Global>(name, offset_of!(abi::CallStack, global_count), offset_of!(abi::CallStack, globals), slow);
        let counter = self.b.load(MemKind::I64, stack, offset_of!(abi::CallStack, writes) as i32);
        let now = self.b.load(MemKind::I32, counter, 0);
        let then = self.b.load(MemKind::I32, record, offset_of!(abi::Global, writes) as i32);
        let hit = self.b.icmp(IntCC::Eq, now, then);
        self.check(hit, slow);
        record
    }

    /// The global the constant `name` names into `dst`, from the cell its [`abi::Global`] record
    /// names while the globals did not change since the service kept it.
    fn global_cell(&mut self, name: u32, slow: Block) -> Value {
        let record = self.global_record(name, slow);
        self.b.load(MemKind::I64, record, std::mem::offset_of!(abi::Global, cell) as i32)
    }

    fn get_global(&mut self, dst: u32, optional: u32, name: u32) -> Result<(), String> {
        if self.cold() { return self.call(Service::GetGlobal, dst, 0, optional, name); }
        let slow = self.b.create_block();
        let cell = self.global_cell(name, slow);
        self.nested_read(dst, cell)?;
        self.read_slot(dst, cell, None, Some(slow))?;
        self.or(slow, |l| l.call(Service::GetGlobal, dst, 0, optional, name))
    }

    /// The address of capture `index` of the running function, when it has captures. Otherwise
    /// control goes to `slow`.
    /// The word of a static, whose number has [`ir::STATIC`].
    fn static_word(&mut self, index: u32) -> Value {
        let stack = self.b.load(MemKind::I64, self.ctx, 0);
        let first = self.b.load(MemKind::I64, stack, std::mem::offset_of!(abi::CallStack, statics) as i32);
        borrowed::word(&mut self.b, first, index - ir::STATIC as u32)
    }

    fn capture(&mut self, index: u32, slow: Block) -> Value {
        if index >= ir::STATIC as u32 { return self.static_word(index); }
        if let Some(data) = self.environment {
            let zero = self.b.iconst(Type::I64, 0);
            let some = self.b.icmp(IntCC::Ne, data, zero);
            self.check(some, slow);
            return borrowed::word(&mut self.b, data, index);
        }
        let at = self.running_at();
        let tag = self.b.load(MemKind::I32, at, abi::TAG_OFFSET as i32);
        let reference = self.int(abi::REF);
        let is_object = self.b.icmp(IntCC::Eq, tag, reference);
        self.check(is_object, slow);
        let function = self.b.load(MemKind::I64, at, abi::BITS_OFFSET as i32);
        self.capture_at(function, index, slow)
    }

    /// The address of the word in the cell that is the capture `index` of the running function. Otherwise
    /// control goes to `slow`.
    /// The word of a captured variable, or of a static by its number with [`ir::STATIC`].
    fn captured_cell(&mut self, index: u32, slow: Block) -> Value {
        if index >= ir::STATIC as u32 { return self.static_word(index); }
        if let Some(&at) = self.cells.get(&index) {
            let zero = self.b.iconst(Type::I64, 0);
            let some = self.b.icmp(IntCC::Ne, at, zero);
            self.check(some, slow);
            return at;
        }
        let at = self.capture(index, slow);
        self.cell_word(at, slow)
    }

    /// Find the captures once, where the body is entered, for all that reads them. Gives the block that
    /// goes on from there.
    fn find_captures(&mut self, entry: Block) -> Block {
        let (mut reads, mut cells) = (0, BTreeMap::<u32, u32>::new());
        for (pc, i) in self.f.code.iter().enumerate() {
            let often = if self.loops.iter().any(|&(from, to)| (from..=to).contains(&pc)) { OFTEN } else if self.large { 0 } else { 1 };
            match i.op {
                Op::GetCapture { .. } => reads += often,
                Op::GetCapturedCell { index, .. } | Op::SetCapturedCell { index, .. } => {
                    reads += often;
                    *cells.entry(index as u32).or_default() += often;
                }
                _ => {}
            }
        }
        if reads < OFTEN { return entry; }
        let at = self.running_at();
        let data = borrowed::environment(&mut self.b, at);
        self.environment = Some(data);
        for (index, _) in cells.into_iter().filter(|&(_, n)| n >= OFTEN).take(MOST_CELLS) {
            let at = borrowed::captured_cell(&mut self.b, data, index);
            self.cells.insert(index, at);
        }
        let next = self.b.create_block();
        self.b.jump(next, &[]);
        self.b.switch_to_block(next);
        next
    }

    /// The address of the word of the running function in its activation.
    fn running_at(&mut self) -> Value {
        use std::mem::{offset_of, size_of};
        if self.frameless {
            let word = self.b.iconst(Type::I64, i64::from(abi::WORD_BYTES));
            return self.b.binary(Bin::Isub, self.base, word);
        }
        let stack = self.b.load(MemKind::I64, self.ctx, 0);
        let depth = self.b.load(MemKind::I64, stack, offset_of!(abi::CallStack, depth) as i32);
        let frames = self.b.load(MemKind::I64, stack, offset_of!(abi::CallStack, frames) as i32);
        let (one, size) = (self.b.iconst(Type::I64, 1), self.b.iconst(Type::I64, size_of::<abi::Frame>() as i64));
        let below = self.b.binary(Bin::Isub, depth, one);
        let skip = self.b.binary(Bin::Imul, below, size);
        let frame = self.b.binary(Bin::Iadd, frames, skip);
        let held = self.b.iconst(Type::I64, offset_of!(abi::Frame, function) as i64);
        self.b.binary(Bin::Iadd, frame, held)
    }

    /// The caller has proved the exact image function and its capture count.
    fn capture_at(&mut self, function: Value, index: u32, slow: Block) -> Value {
        use std::mem::offset_of;
        let view = self.b.load(MemKind::I64, function, abi::VIEW_OFFSET as i32);
        let data = self.b.load(MemKind::I64, view, offset_of!(abi::Direct, data) as i32);
        let zero = self.b.iconst(Type::I64, 0);
        let some = self.b.icmp(IntCC::Ne, data, zero);
        self.check(some, slow);
        borrowed::word(&mut self.b, data, index)
    }

    fn numeric_word(&mut self, at: Value, slow: Block) -> Value {
        borrowed::number(&mut self.b, at, slow)
    }

    /// The address of the word in the cell whose reference is at `at`. Otherwise control goes to `slow`.
    fn cell_word(&mut self, at: Value, slow: Block) -> Value {
        let tag = self.b.load(MemKind::I32, at, abi::TAG_OFFSET as i32);
        let reference = self.int(abi::REF);
        let is_object = self.b.icmp(IntCC::Eq, tag, reference);
        self.check(is_object, slow);
        let object = self.b.load(MemKind::I64, at, abi::BITS_OFFSET as i32);
        let view = self.b.load(MemKind::I64, object, abi::VIEW_OFFSET as i32);
        self.cell_at(view, slow)
    }

    /// The address of the word in a cell, from its view. Otherwise control goes to `slow`.
    fn cell_at(&mut self, view: Value, slow: Block) -> Value {
        self.even(view, false, slow);
        let one = self.b.iconst(Type::I64, 1);
        self.b.binary(Bin::Isub, view, one)
    }

    /// `dst =` capture `index` of the running function, or, with `cell`, what the cell it holds
    /// holds, read in place.
    fn get_capture(&mut self, dst: u32, index: u32, cell: bool) -> Result<(), String> {
        let service = if cell { Service::GetUpvalueCell } else { Service::GetUpvalue };
        if self.cold() { return self.call(service, dst, index, 0, 0); }
        let slow = self.b.create_block();
        let at = if cell { self.captured_cell(index, slow) } else { self.capture(index, slow) };
        if let Some(tag) = self.cell_tag(index).filter(|_| cell) {
            let bits = self.b.load(MemKind::I64, at, abi::BITS_OFFSET as i32);
            self.store(dst, tag, MemKind::I64, bits)?;
        } else {
            self.nested_read(dst, at)?;
            self.read_slot(dst, at, None, cell.then_some(slow))?;
        }
        self.or(slow, |l| l.call(service, dst, index, 0, 0))
    }

    /// [`Op::IsClosure`]. A closure that something changed, such as one with a bound receiver, is none.
    fn is_closure(&mut self, src: u32, function: u32) -> Result<Value, String> {
        let no = self.int(0);
        if self.tag_of(src).is_some_and(|t| t != abi::REF) { return Ok(no); }
        let [object, other, ready] = std::array::from_fn(|_| self.b.create_block());
        let answer = self.b.append_block_param(ready, Type::I32);
        let reference = self.has_tag(src, abi::REF);
        self.b.brif(reference, object, &[], other, &[]);
        self.b.switch_to_block(object);
        let bits = self.bits(MemKind::I64, src);
        self.check_callee(bits, function, other)?;
        let yes = self.int(1);
        self.b.jump(ready, &[yes]);
        self.b.switch_to_block(other);
        self.b.jump(ready, &[no]);
        self.b.switch_to_block(ready);
        Ok(answer)
    }

    /// The register that the current instruction writes and the truth it finds for it, when it only looks at things.
    fn tested(&mut self) -> Result<Option<(u32, Value)>, String> {
        let r = |r: usize| r as u32;
        Ok(Some(match &self.f.code[self.pc].op {
            Op::Intact { dst, steps } => (r(*dst), self.library_word(if *steps { abi::LIBRARY_STEPS } else { abi::LIBRARY_MEMBERS })),
            Op::IsClosure { dst, src, function } => (r(*dst), self.is_closure(r(*src), r(*function))?),
            Op::StepsPlainly { dst, src } => (r(*dst), self.steps_plainly(r(*src))?),
            Op::RunsBound { dst, src, index } => {
                let (native, bits) = (self.has_tag(r(*src), abi::NATIVE), self.bits(MemKind::I64, r(*src)));
                let wanted = self.b.iconst(Type::I64, i64::from(abi::BOUND_NATIVE + index));
                let same = self.b.icmp(IntCC::Eq, bits, wanted);
                (r(*dst), self.b.binary(Bin::Band, native, same))
            }
            Op::HasAccessor { dst, on, name, setter, function } => (r(*dst), self.accessor_test(r(*on), name, *setter, r(*function), None)?),
            _ => return Ok(None),
        }))
    }

    /// [`Op::CaptureOf`].
    fn capture_of(&mut self, dst: u32, closure: u32, index: u32) -> Result<(), String> {
        let bits = self.bits(MemKind::I64, closure);
        let data = borrowed::known_closure(&mut self.b, bits);
        let at = borrowed::word(&mut self.b, data, index);
        self.read_slot(dst, at, None, None)
    }

    /// Give the closure just made in `at` what it captures. Its captures have their place already and hold NIL,
    /// and nothing else has the closure.
    fn fill_captures(&mut self, at: u32, captures: &[Capture]) -> Result<(), String> {
        let ask = |l: &mut Self, n: usize, capture: &Capture| {
            let (from, outer) = match *capture { Capture::Reg(from) => (from, 0), Capture::Outer(from) => (from, 1) };
            l.call(Service::Capture, at, n as u32, from as u32, outer)
        };
        if self.cold() || captures.is_empty() {
            return captures.iter().enumerate().try_for_each(|(n, capture)| ask(self, n, capture));
        }
        let closure = self.bits(MemKind::I64, at);
        let data = borrowed::known_closure(&mut self.b, closure);
        for (n, capture) in captures.iter().enumerate() {
            let slow = matches!(capture, Capture::Outer(_)).then(|| self.b.create_block());
            let src = match (*capture, slow) {
                (Capture::Outer(index), Some(slow)) => self.capture(index as u32, slow),
                (Capture::Reg(from) | Capture::Outer(from), _) => borrowed::word(&mut self.b, self.base, from as u32),
            };
            let tag = borrowed::tag(&mut self.b, src);
            let dst = borrowed::word(&mut self.b, data, n as u32);
            words::copy_into(&mut self.b, src, tag, dst);
            if let Some(slow) = slow { self.or(slow, |l| ask(l, n, capture))?; }
        }
        Ok(())
    }

    /// The cell capture `index` of the running function holds `= src`: a bool or number replaces
    /// one in place, and the service does anything else.
    fn get_static(&mut self, dst: u32, index: u32, unset: bool) -> Result<(), String> {
        let (service, given) = (Service::GetStatic, u32::from(unset));
        if self.cold() { return self.call(service, dst, index, given, 0); }
        let at = self.static_word(index | ir::STATIC as u32);
        if let Some(tag) = self.cell_tag(index | ir::STATIC as u32) {
            let bits = self.b.load(MemKind::I64, at, abi::BITS_OFFSET as i32);
            return self.store(dst, tag, MemKind::I64, bits);
        }
        self.nested_read(dst, at)?;
        if unset { return self.read_slot(dst, at, None, None); }
        let slow = self.b.create_block();
        self.read_slot(dst, at, None, Some(slow))?;
        self.or(slow, |l| l.call(service, dst, index, given, 0))
    }

    /// Store in a captured cell, or in a static by its number with [`ir::STATIC`].
    fn set_captured_cell(&mut self, src: u32, index: u32) -> Result<(), String> {
        let (service, number) = if index >= ir::STATIC as u32 { (Service::SetStatic, index - ir::STATIC as u32) } else { (Service::SetUpvalueCell, index) };
        if self.cold() { return self.call(service, src, number, 0, 0); }
        let slow = self.b.create_block();
        let at = self.captured_cell(index, slow);
        match self.cell_tag(index) {
            Some(tag) if self.tag_of(src) == Some(tag) => copy_word(&mut self.b, self.base, (src * abi::WORD_BYTES) as i32, at, 0),
            _ => self.replace_word(src, at, slow)?,
        }
        self.or(slow, |l| l.call(service, src, number, 0, 0))
    }

    /// The tag of all that is in the cell that the capture `index` is, when that is known and no reference.
    fn cell_tag(&self, index: u32) -> Option<u32> {
        self.build.types.get(self.unit as usize).and_then(|t| Self::type_tag(t.cell(index as usize))).filter(|&tag| tag < abi::REF)
    }

    /// Replace the word at `at`, which is no register, with a copy of register `src`. Control goes to `slow` with
    /// nothing changed when either is a hole. The register gives its owner away when nothing reads it any more.
    fn replace_word(&mut self, src: u32, at: Value, slow: Block) -> Result<(), String> {
        borrowed::present(&mut self.b, at, slow);
        let from = borrowed::word(&mut self.b, self.base, src);
        borrowed::present(&mut self.b, from, slow);
        let tag = self.tag(src);
        let gives = self.ends.ends(self.pc, src as usize) && !self.known_plain(src);
        let drop = self.drop_word()?;
        let index = self.b.iconst(Type::I32, i64::from(src));
        words::replace(&mut self.b, drop, (self.ctx, self.base, index), (from, tag), at, gives);
        if gives { self.known.insert(src, abi::NIL); }
        Ok(())
    }

    /// Replace the field at `at` of an object as [`Self::replace_word`] does.
    fn replace_field(&mut self, src: u32, (at, open): (Value, borrowed::Open), slow: Block) -> Result<(), String> {
        self.check_kept(src, slow);
        open.forget_natives(&mut self.b);
        self.replace_word(src, at, slow)
    }

    /// Go to `slow` when register `src` holds a NIL that removes what it is stored to.
    fn check_kept(&mut self, src: u32, slow: Block) {
        if self.rules.has(Rules::NIL_REMOVES) && self.tag_of(src).is_none_or(|tag| tag == abi::NIL) {
            let nil = self.has_tag(src, abi::NIL);
            let some = emit::not(&mut self.b, nil);
            self.check(some, slow);
        }
    }

    /// The cell that the [`abi::Global`] record of the global the constant `name` names has, where that allows
    /// another value there. Otherwise control goes to `slow`.
    fn writable_global(&mut self, name: u32, slow: Block) -> Value {
        use std::mem::offset_of;
        let record = self.global_record(name, slow);
        let replaces = self.b.load(MemKind::I32, record, offset_of!(abi::Global, replaces) as i32);
        let none = self.int(0);
        let open = self.b.icmp(IntCC::Ne, replaces, none);
        self.check(open, slow);
        self.b.load(MemKind::I64, record, offset_of!(abi::Global, cell) as i32)
    }

    fn set_global(&mut self, src: u32, name: u32) -> Result<(), String> {
        if self.cold() { return self.call(Service::SetGlobal, src, 0, 0, name); }
        let slow = self.b.create_block();
        let cell = self.writable_global(name, slow);
        self.check_kept(src, slow);
        self.replace_word(src, cell, slow)?;
        self.or(slow, |l| l.call(Service::SetGlobal, src, 0, 0, name))
    }

    /// `on.name = src` through the cache of the site: a bool or number replaces what is in the
    /// slot the cache names when that is no reference, and the service does anything else and
    /// fills the cache.
    fn set_cached(&mut self, src: u32, on: u32, field: &Const, name: u32) -> Result<(), String> {
        let service = if field.is_own_name() { Service::SetOwn } else { Service::SetField };
        if self.cold() { return self.call(service, src, on, 0, name); }
        let site = self.build.field_site(self.unit, self.pc);
        if self.instances.contains(&on) && self.loan(src).is_none() && self.loan(on).is_none() {
            let miss = self.b.create_block();
            self.initial_store(src, on, site, miss);
            return self.or(miss, |l| l.store_cached(src, on, name, site, service));
        }
        self.store_cached(src, on, name, site, service)
    }

    fn store_cached(&mut self, src: u32, on: u32, name: u32, site: u32, service: Service) -> Result<(), String> {
        let slow = self.b.create_block();
        let (at, open) = self.writable_slot(on, site, slow);
        if self.rules.has(Rules::FIELD_ROLES) || self.tag_of(src).is_some_and(|tag| tag >= abi::BOOL && tag < abi::REF) {
            self.store_scalar(at, src, slow);
        } else {
            self.replace_field(src, (at, open), slow)?;
        }
        self.or(slow, |l| {
            let done = l.b.create_block();
            if service == Service::SetField {
                let added = l.add_field(src, on, site, name)?;
                let ask = l.b.create_block();
                l.b.brif(added, done, &[], ask, &[]);
                l.b.switch_to_block(ask);
            }
            l.put_field(src, on, name, done)?;
            let scratch = l.request_field(site);
            l.call(service, src, on, scratch, name)?;
            l.b.jump(done, &[]);
            l.b.switch_to_block(done);
            Ok(())
        })
    }

    /// `on.name` where `on` holds an instance of a class with a layout. A bool or number is
    /// copied from its slot, and the service finds anything else without a lookup of the name.
    fn get_slot(&mut self, dst: u32, on: u32, slot: usize, ty: ir::Type, name: u32) -> Result<(), String> {
        if self.cold() { return self.call(Service::GetSlot, dst, on, slot as u32, name); }
        let slow = self.b.create_block();
        let at = self.slot_word(on, slot, false, slow);
        self.read_slot(dst, at, Self::type_tag(ty), Some(slow))?;
        self.or(slow, |l| l.call(Service::GetSlot, dst, on, slot as u32, name))
    }

    /// `on.name = src` where `on` holds an instance of a class with a layout. A bool or number
    /// replaces what is in the slot when that is no reference. Anything else goes to the service,
    /// which still needs no lookup of the name, and which converts a value that is not known to have
    /// the type the field declares.
    fn set_slot(&mut self, src: u32, on: u32, slot: usize, ty: ir::Type, name: u32) -> Result<(), String> {
        let fits = ir::infer::fits(&self.build.ir, self.proven(src), ty);
        let to = slot as u32 | if fits { 0 } else { abi::SLOT_CONVERTS };
        let tag = Self::type_tag(ty);
        if self.cold() || !fits && tag.is_none() { return self.call(Service::SetSlot, src, on, to, name); }
        let slow = self.b.create_block();
        if let Some(tag) = tag.filter(|_| !fits) {
            let ok = self.has_tag(src, tag);
            self.check(ok, slow);
        }
        let at = self.slot_word(on, slot, true, slow);
        self.store_scalar(at, src, slow);
        self.or(slow, |l| l.call(Service::SetSlot, src, on, to, name))
    }

    /// The bool a service just stored, as I32.
    fn flag(&mut self, r: u32) -> Value {
        let bits = self.bits(MemKind::I64, r);
        emit::int_truth(&mut self.b, bits)
    }

    /// The truth of a register whose number type is known, without a test of its tag.
    fn truth_known(&mut self, r: u32) -> Option<Value> {
        let zero_is_false = self.rules.has(Rules::FALSY_ZERO);
        match self.tag_of(r)? {
            abi::NIL | abi::NULL | abi::HOLE => Some(self.int(0)),
            abi::BOOL => Some(self.flag(r)),
            abi::NUM | abi::FLOAT32 if zero_is_false => {
                let bits = self.bits(MemKind::I64, r);
                let x = if self.tag_of(r) == Some(abi::FLOAT32) {
                    let lo = self.b.convert(ConvOp::Wrap, Type::I32, bits);
                    self.b.convert(ConvOp::Bitcast, Type::F32, lo)
                } else {
                    self.b.convert(ConvOp::Bitcast, Type::F64, bits)
                };
                Some(emit::float_truth(&mut self.b, x, self.rules.has(Rules::FALSY_NAN)))
            }
            abi::SHORT if self.rules.has(Rules::FALSY_EMPTY_TEXT) => {
                let bits = self.bits(MemKind::I64, r);
                Some(words::short_truth(&mut self.b, bits))
            }
            abi::SHORT | abi::NATIVE => Some(self.int(1)),
            abi::INT | abi::INT32 | abi::BIG_UINT if zero_is_false => {
                let bits = self.bits(MemKind::I64, r);
                Some(emit::int_truth(&mut self.b, bits))
            }
            abi::INT | abi::INT32 | abi::NUM | abi::FLOAT32 if !zero_is_false => Some(self.int(1)),
            _ => None,
        }
    }

    fn truth(&mut self, r: u32) -> Result<Value, String> {
        if let Some(v) = self.truth_known(r) { return Ok(v); }
        let out = self.status_block();
        let slow = self.b.create_block();
        let tag = self.tag(r);
        let word = borrowed::word(&mut self.b, self.base, r);
        if self.cold() {
            let answer = self.test_predicate(Predicate::Truth(self.rules), &[tag, word], slow)?;
            self.b.jump(out, &[answer]);
        } else {
            borrowed::truth(&mut self.b, word, tag, &self.build.ir.library, self.rules, out, slow);
        }
        self.b.switch_to_block(slow);
        let s = self.scratch + 2;
        self.call(Service::Test, s, r, 0, 0)?;
        let v = self.flag(s);
        self.b.jump(out, &[v]);
        self.b.switch_to_block(out);
        self.known.clear();
        Ok(self.b.block_params(out)[0])
    }

    fn entry(&self, node: Node) -> Result<Block, String> {
        self.blocks.get(&node).copied().ok_or_else(|| format!("missing branch target {}", node.1))
    }
    fn at(&mut self, pc: usize) -> Result<Block, String> { self.reach(self.out, pc) }
    fn in_loop(&self) -> bool { self.loops.iter().any(|&(from, to)| (from..=to).contains(&self.pc)) }
    fn infrequent(&self) -> bool { (self.large || self.initializer) && !self.in_loop() }
    /// Prefer the shared operation to inlining a fast path and its fallback.
    /// Size builds make that trade even in loops and small functions.
    fn cold(&self) -> bool {
        self.build.opt == lumen_llvm::Optimization::Size || self.infrequent()
            || (self.overlay.is_none() && !self.frameless && self.f.code.len() > SMALL
                && share_fallback(self.f.code.len(), self.in_loop()))
    }
    /// Whether to count references by a call: the way to do it in place is worth its size only in small functions
    /// and in loops.
    fn frugal(&self) -> bool { self.large || self.cold() || self.f.code.len() > SMALL && !self.in_loop() }

    /// Go to where the instruction gives up, if there is such a place. What follows is not reached then.
    fn gives_up(&mut self) -> bool {
        let Some(bail) = self.one_way else { return false };
        self.b.jump(bail, &[]);
        let after = self.b.create_block();
        self.b.switch_to_block(after);
        true
    }

    fn access(&mut self, service: Service, a: u32, b: u32, c: u32, imm: u32) -> Result<(), String> {
        if self.direct(service, a, b, c, imm)? { Ok(()) } else { self.call(service, a, b, c, imm) }
    }

    /// Lower a service on elements, cells and ranges with its common case inline, unless the
    /// instruction is cold. False when there is none.
    fn direct(&mut self, service: Service, a: u32, b: u32, c: u32, imm: u32) -> Result<bool, String> {
        if let (Service::Iterate, Some(&at)) = (service, self.ranges.get(&a).filter(|_| self.iterators.get(&self.pc) == Some(&a))) {
            let values = self.rules.item_values(imm);
            let ask = |l: &mut Self| {
                // The first scratch word is NIL or an unboxed integer. Touch
                // only its unused aux, preserving any live position if Iterate
                // raises. An older runtime ignores the request.
                let marker = l.int(if l.build.packed { abi::FRAME_VIEWS } else { abi::FRAME_ITEMS });
                l.b.store(MemKind::I32, l.base, marker, (at * abi::WORD_BYTES + abi::AUX_OFFSET) as i32);
                let entries = l.int(abi::FRAME_ENTRIES);
                l.b.store(MemKind::I32, l.base, entries, ((at + 1) * abi::WORD_BYTES + abi::AUX_OFFSET) as i32);
                l.call(service, a, b, at + 1, imm)
            };
            if !values || self.cold() { ask(self)?; }
            else {
                // With no own names or prototypes a list has no Iterate
                // or Next hook. The iterator stays private to this frame.
                let slow = self.b.create_block();
                self.check_steps(slow);
                let object = self.object(b, slow);
                borrowed::listed(&mut self.b, object, slow);
                self.copy(a, b)?;
                self.mark_items(a);
                let (int, zero) = (self.int(abi::INT), self.b.iconst(Type::I64, 0));
                self.put(at, int, MemKind::I64, zero);
                self.or(slow, ask)?;
            }
            return Ok(true);
        }
        if let (Service::Next, Some(&at)) = (service, self.ranges.get(&b)) {
            self.next_of_range(a, b, c, at)?;
            return Ok(true);
        }
        if self.cold() { return Ok(false); }
        match service {
            Service::GetIndex if self.reads_units(b) => {
                let slow = self.b.create_block();
                let at = self.index_of(c, slow);
                self.read_unit(a, b, at, slow)?;
                self.or(slow, |l| l.call(service, a, b, c, imm))?;
            }
            Service::Len => self.length(a, b, |l| if l.gives_up() { Ok(()) } else { l.call(service, a, b, c, imm) })?,
            // A readable, present element needs no prototype lookup.
            // An own index hook can still take priority over that element.
            Service::GetIndex | Service::SetIndex => {
                if borrowed::own_index_hook(&self.build.ir.library, self.rules, service == Service::SetIndex) {
                    return Ok(false);
                }
                let slow = self.b.create_block();
                let writes = service == Service::SetIndex;
                let named = !writes && imm == 0 && self.rules.has(Rules::FIELDS_ARE_KEYS)
                    && !self.rules.has(Rules::FIELD_ROLES)
                    && !self.build.ir.library.hooks.iter().any(|(role, _)| *role == abi::Hook::GetIndex)
                    && !matches!(self.tag_of(c), Some(abi::NUM | abi::INT | abi::INT32));
                let base = if named { self.build.index_base() } else { 0 };
                let keyed = (base != 0).then(|| self.b.create_block());
                let index = self.index_of(c, keyed.unwrap_or(slow));
                let at = self.element_position(index, self.rules.index(), slow);
                let object = self.object(b, slow);
                if writes {
                    self.store_element(a, object, at, slow)?;
                } else {
                    self.with_items(a, object, at, slow, |l, items| {
                        let address = items.at(&mut l.b, at, slow);
                        l.nested_read(a, address)?;
                        l.read_slot(a, address, None, Some(slow))
                    })?;
                }
                // A failed numeric conversion may instead be an ordinary
                // named property. The key must still match in full.
                if let Some(keyed) = keyed {
                    self.or(keyed, |l| {
                        let key = borrowed::word(&mut l.b, l.base, c);
                        let fields = l.told(b, slow).fields();
                        let address = borrowed::named_index(&mut l.b, l.ctx, fields, key, base, slow);
                        l.read_slot(a, address, None, Some(slow))
                    })?;
                }
                let request = if base == 0 { imm } else { base };
                self.or(slow, |l| l.call(service, a, b, c, request))?;
            }
            Service::GetCell | Service::SetCell => {
                let slow = self.b.create_block();
                let writes = service == Service::SetCell;
                let (cell, value) = if writes { (a, b) } else { (b, a) };
                let view = self.view(cell, slow);
                let at = self.cell_at(view, slow);
                if writes { self.replace_scalar(value, at, slow); }
                // An unset-tolerant read copies HOLE for the caller's own CheckSet.
                else { self.read_slot(value, at, None, (c == 0).then_some(slow))?; }
                self.or(slow, |l| l.call(service, a, b, c, imm))?;
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// Finish the inline case and lower the other one at `slow`.
    fn or(&mut self, slow: Block, f: impl FnOnce(&mut Self) -> Result<(), String>) -> Result<(), String> {
        let done = self.b.create_block();
        self.b.jump(done, &[]);
        self.b.switch_to_block(slow);
        self.b.mark_cold();
        self.known.clear();
        f(self)?;
        self.b.jump(done, &[]);
        self.b.switch_to_block(done);
        self.known.clear();
        Ok(())
    }

    /// Continue only when `test` holds.
    fn check(&mut self, test: Value, slow: Block) {
        let next = self.b.create_block();
        self.b.brif(test, next, &[], slow, &[]);
        self.b.switch_to_block(next);
    }

    /// The address of the object in a register.
    fn object(&mut self, r: u32, slow: Block) -> Value {
        let is_object = self.has_tag(r, abi::REF);
        self.check(is_object, slow);
        self.bits(MemKind::I64, r)
    }

    /// The view of the object in a register, see [`abi::Direct`].
    fn view(&mut self, r: u32, slow: Block) -> Value {
        let object = self.object(r, slow);
        self.b.load(MemKind::I64, object, abi::VIEW_OFFSET as i32)
    }

    /// Read the element at `at` of `object` into register `value`: as `ordinary` does it with the elements that are words,
    /// and at once where those of a view are numbers.
    fn with_items(
        &mut self, value: u32, object: Value, at: Value, slow: Block, ordinary: impl FnOnce(&mut Self, borrowed::Items) -> Result<(), String>,
    ) -> Result<(), String> {
        if !self.build.packed {
            let items = self.items(object, false, slow);
            return ordinary(self, items);
        }
        let [other, words, found] = std::array::from_fn(|_| self.b.create_block());
        let [data, count] = std::array::from_fn(|_| self.b.append_block_param(found, Type::I64));
        borrowed::listed(&mut self.b, object, other);
        let own = borrowed::own_items(&mut self.b, object);
        self.b.jump(found, &[own.data, own.count]);
        self.b.switch_to_block(other);
        let view = borrowed::even_view(&mut self.b, object, slow);
        let done = self.access_packed(value, view, at, false, slow, words)?;
        self.b.switch_to_block(words);
        self.b.mark_cold();
        let shown = borrowed::shown_items(&mut self.b, view, false);
        self.b.jump(found, &[shown.data, shown.count]);
        self.b.switch_to_block(found);
        self.known.clear();
        ordinary(self, borrowed::Items { data, count })?;
        self.b.jump(done, &[]);
        self.b.switch_to_block(done);
        self.known.clear();
        Ok(())
    }

    /// See [`borrowed::items`].
    fn items(&mut self, object: Value, writes: bool, slow: Block) -> borrowed::Items {
        let lists = self.build.lists;
        borrowed::items(&mut self.b, object, writes, lists, slow)
    }

    /// [`Op::GetPrototype`]. An object or a class with a shape tells what it has for one itself.
    fn get_prototype(&mut self, dst: u32, src: u32) -> Result<(), String> {
        let protects = self.build.ir.library.hooks.iter().any(|(h, _)| *h == abi::Hook::Protect);
        if self.cold() || protects { return self.call(Service::GetPrototype, dst, src, 0, 0); }
        let [table, slow, found] = std::array::from_fn(|_| self.b.create_block());
        let proto = self.b.append_block_param(found, Type::I64);
        let object = self.object(src, slow);
        let shape = self.b.load(MemKind::I64, object, abi::RECORD_SHAPE as i32);
        let inherits = self.b.load(MemKind::I64, object, abi::RECORD_PROTO as i32);
        // That of the library and none at all are no objects.
        let none = self.b.iconst(Type::I64, abi::NO_METHODS as i64);
        let tests = [borrowed::has_fields(&mut self.b, shape), self.b.icmp(IntCC::Ugt, inherits, none)];
        let tells = self.all(&tests);
        self.b.brif(tells, found, &[inherits], table, &[]);
        self.b.switch_to_block(table);
        let (kind, wanted) = (self.b.load(MemKind::I32, object, abi::RECORD_KIND as i32), self.int(abi::KIND_TABLE));
        let is_table = self.b.icmp(IntCC::Eq, kind, wanted);
        self.b.guard(is_table, slow);
        let view = self.b.load(MemKind::I64, object, abi::VIEW_OFFSET as i32);
        let stack = self.b.load(MemKind::I64, self.ctx, 0);
        let word = borrowed::prototype(&mut self.b, stack, view);
        borrowed::require(&mut self.b, word, abi::REF, slow);
        let held = self.b.load(MemKind::I64, word, abi::BITS_OFFSET as i32);
        self.b.jump(found, &[held]);
        self.b.switch_to_block(found);
        let tag = self.int(abi::REF);
        self.retain(tag, proto);
        self.store(dst, abi::REF, MemKind::I64, proto)?;
        self.or(slow, |l| l.call(Service::GetPrototype, dst, src, 0, 0))
    }

    fn even(&mut self, view: Value, even: bool, slow: Block) {
        borrowed::even(&mut self.b, view, even, slow);
    }

    /// Word arrays and typed views share the same index policy. FROM_END
    /// takes a signed 32-bit subscript. A negative position also needs the
    /// current length, so leave it to the service.
    fn element_position(&mut self, index: Value, policy: u32, slow: Block) -> Value {
        if policy == aot_abi::FROM_END {
            let cap = self.b.iconst(Type::I64, 1 << 31);
            self.b.guard_in_bounds(index, cap, slow);
        }
        let base = self.b.iconst(Type::I64, i64::from(policy == aot_abi::ONE_BASED));
        self.b.binary(Bin::Isub, index, base)
    }

    /// The address of the element at `at` of `object`.
    fn word_element(&mut self, object: Value, at: Value, writes: bool, slow: Block) -> Value {
        let items = self.items(object, writes, slow);
        items.at(&mut self.b, at, slow)
    }

    /// Replace the element at `at` of `object`, or put one more behind the others where there is room for it.
    fn store_element(&mut self, value: u32, object: Value, at: Value, slow: Block) -> Result<(), String> {
        let [other, done] = std::array::from_fn(|_| self.b.create_block());
        let storage = borrowed::open_list(&mut self.b, object, other);
        if !self.build.lists { self.b.mark_cold(); }
        self.store_item(value, object, storage, at, slow)?;
        self.b.jump(done, &[]);
        self.b.switch_to_block(other);
        if self.build.lists && !self.build.packed { self.b.mark_cold(); }
        self.known.clear();
        let view = borrowed::even_view(&mut self.b, object, slow);
        let words = self.b.create_block();
        if self.build.packed {
            let stored = self.access_packed(value, view, at, true, slow, words)?;
            self.b.switch_to_block(stored);
            self.b.jump(done, &[]);
            self.b.switch_to_block(words);
            if self.build.lists { self.b.mark_cold(); }
        }
        self.store_shown(value, view, at, slow)?;
        self.b.jump(done, &[]);
        self.b.switch_to_block(done);
        self.known.clear();
        Ok(())
    }

    /// The same for a list that takes stores and has its elements at `storage`.
    fn store_item(&mut self, value: u32, object: Value, storage: Value, at: Value, slow: Block) -> Result<(), String> {
        let own = borrowed::own_items(&mut self.b, object);
        let extends = self.rules.has(Rules::SPARSE_LISTS) && self.rules.index() == aot_abi::ZERO_BASED
            && !self.rules.has(Rules::NIL_REMOVES) && !self.rules.has(Rules::FIELD_ROLES);
        if !extends {
            let address = own.at(&mut self.b, at, slow);
            self.replace_scalar(value, address, slow);
            return Ok(());
        }
        let [append, owned, done] = std::array::from_fn(|_| self.b.create_block());
        let address = own.at(&mut self.b, at, append);
        self.replace_scalar(value, address, owned);
        self.b.jump(done, &[]);
        self.b.switch_to_block(owned);
        self.replace_word(value, address, slow)?;
        self.b.jump(done, &[]);
        // Only a register that was replaced from has given its owner away.
        self.known.remove(&value);
        self.b.switch_to_block(append);
        let end = self.b.icmp(IntCC::Eq, at, own.count);
        self.check(end, slow);
        let room = borrowed::list_room(&mut self.b, storage);
        self.b.guard_in_bounds(own.count, room, slow);
        let tag = self.tag(value);
        let hole = self.int(abi::HOLE);
        let some = self.b.icmp(IntCC::Ne, tag, hole);
        self.check(some, slow);
        let src = borrowed::word(&mut self.b, self.base, value);
        words::append_word(&mut self.b, storage, own.count, src, tag);
        self.b.jump(done, &[]);
        self.b.switch_to_block(done);
        Ok(())
    }

    /// Replace a writable scalar of a table with this view or append in its spare capacity.
    fn store_shown(&mut self, value: u32, view: Value, at: Value, slow: Block) -> Result<(), String> {
        let field = |f: usize| f as i32;
        let writable = self.b.load(MemKind::I64U32, view, field(std::mem::offset_of!(abi::Direct, writable)));
        let inside = self.b.icmp(IntCC::Ult, at, writable);
        let (replace, append, done) = (self.b.create_block(), self.b.create_block(), self.b.create_block());
        self.b.brif(inside, replace, &[], append, &[]);
        self.b.switch_to_block(replace);
        let address = words::element_at(&mut self.b, view, at);
        self.replace_scalar(value, address, slow);
        self.b.jump(done, &[]);
        self.b.switch_to_block(append);
        let readable = self.b.load(MemKind::I64U32, view, field(std::mem::offset_of!(abi::Direct, readable)));
        let room = self.b.load(MemKind::I64U32, view, field(std::mem::offset_of!(abi::Direct, room)));
        let end = self.b.icmp(IntCC::Eq, at, readable);
        self.check(end, slow);
        let fits = self.b.icmp(IntCC::Ult, readable, room);
        self.check(fits, slow);
        let tag = self.tag(value);
        let nil = self.int(abi::NIL);
        let some = self.b.icmp(IntCC::Ne, tag, nil);
        self.check(some, slow);
        let src = borrowed::word(&mut self.b, self.base, value);
        let length = self.b.load(MemKind::I64, view, field(std::mem::offset_of!(abi::Direct, length)));
        // The equality above makes this the same index, with a visible u32 bound.
        words::append_shown(&mut self.b, view, readable, length, src, tag);
        self.b.jump(done, &[]);
        self.b.switch_to_block(done);
        Ok(())
    }

    /// A replaceable nonempty scalar.
    fn scalar(&mut self, tag: Value) -> Value {
        let (first, count) = (self.int(abi::BOOL), self.int(abi::REF - abi::BOOL));
        let from = self.b.binary(Bin::Isub, tag, first);
        self.b.icmp(IntCC::Ult, from, count)
    }

    /// Replace a present scalar in a cell or sequence with another scalar.
    fn replace_scalar(&mut self, r: u32, address: Value, slow: Block) {
        self.check_element_write(address, slow);
        self.store_plain_word(r, address, slow);
    }

    fn check_element_write(&mut self, address: Value, slow: Block) {
        // Elements require an existing scalar, excluding holes and nil.
        let there = self.b.load(MemKind::I32, address, abi::TAG_OFFSET as i32);
        let scalar = self.scalar(there);
        self.check(scalar, slow);
    }

    /// `ForInNext` from `a`. When the step is [`Intrinsic::IndexStep`] and the next element is
    /// present and no reference, the key and element are read in place.
    fn for_in_next(&mut self, a: u32, count: u32) -> Result<(), String> {
        let ask = |l: &mut Self| l.call(Service::ForInNext, a, count, 0, 0);
        if count > 2 { return ask(self); }
        let slow = self.b.create_block();
        let native = self.has_tag(a, abi::NATIVE);
        self.check(native, slow);
        let id = self.bits(MemKind::I64, a);
        let step = self.b.iconst(Type::I64, i64::from(Intrinsic::IndexStep as u32));
        let stepping = self.b.icmp(IntCC::Eq, id, step);
        self.check(stepping, slow);
        let object = self.object(a + 1, slow);
        let index = self.index_of(a + 2, slow);
        let one = self.b.iconst(Type::I64, 1);
        let next = self.b.binary(Bin::Iadd, index, one);
        let position = self.element_position(next, self.rules.index(), slow);
        let at = self.word_element(object, position, false, slow);
        let there = self.b.load(MemKind::I32, at, abi::TAG_OFFSET as i32);
        let scalar = self.scalar(there);
        self.check(scalar, slow);
        let outs: &[u32] = if count > 1 { &[a + 3, a + 4] } else { &[a + 3] };
        for &r in outs {
            let plain = self.plain(r);
            self.check(plain, slow);
        }
        let (tag, kind, key) = if self.rules.has(Rules::DOUBLE_NUMBERS) {
            (self.int(abi::NUM), MemKind::F64, self.b.convert(ConvOp::FromSint, Type::F64, next))
        } else {
            (self.int(abi::INT), MemKind::I64, next)
        };
        self.put(a + 2, tag, kind, key);
        self.put(a + 3, tag, kind, key);
        if count > 1 {
            copy_word(&mut self.b, at, 0, self.base, ((a + 4) * abi::WORD_BYTES) as i32);
        }
        self.or(slow, ask)
    }

    fn length(&mut self, a: u32, on: u32, ask: impl FnOnce(&mut Self) -> Result<(), String>) -> Result<(), String> {
        let slow = self.b.create_block();
        let object = self.object(on, slow);
        self.count_into(a, object, None, slow)?;
        self.or(slow, ask)
    }

    /// The count of the elements of `object` into `a`, as a number of the language. Control goes to `slow` when it does
    /// not tell.
    fn count_into(&mut self, a: u32, object: Value, site: Option<u32>, slow: Block) -> Result<(), String> {
        let [other, joined] = std::array::from_fn(|_| self.b.create_block());
        let n = self.b.append_block_param(joined, Type::I64);
        borrowed::listed(&mut self.b, object, other);
        if !self.build.lists { self.b.mark_cold(); }
        let own = borrowed::own_items(&mut self.b, object);
        self.b.jump(joined, &[own.count]);
        self.b.switch_to_block(other);
        let view = borrowed::even_view(&mut self.b, object, slow);
        if self.build.packed {
            let ordinary = self.b.create_block();
            self.check_packed(view, ordinary);
            // A property lookup can be shadowed on this prototype. The
            // shape and LENGTH_SLOT alone only prove the field spelling.
            if let Some(site) = site {
                let on = borrowed::told_by(&mut self.b, view);
                self.method_record(on, site, std::mem::offset_of!(abi::Method, slot), false, slow);
            }
            let (_, count, _) = self.scan_span(view, slow);
            self.b.jump(joined, &[count]);
            self.b.switch_to_block(ordinary);
        }
        let shown = direct_count(&mut self.b, view, slow);
        self.b.jump(joined, &[shown]);
        self.b.switch_to_block(joined);
        self.store_count(a, n)
    }

    /// The count is independent of the container now. Even if the destination owns that, it is released only after the
    /// load.
    fn store_count(&mut self, a: u32, n: Value) -> Result<(), String> {
        if self.rules.has(Rules::DOUBLE_NUMBERS) {
            let count = n;
            let n = self.b.convert(ConvOp::FromSint, Type::F64, n);
            if self.deliver(a, twin::Kind::Num, n, Some(count))? { return Ok(()); }
            self.store(a, abi::NUM, MemKind::F64, n)
        } else {
            if self.deliver(a, twin::Kind::Int, n, Some(n))? { return Ok(()); }
            self.store(a, abi::INT, MemKind::I64, n)
        }
    }

    /// `Next` where the iterator can be a range kept in the registers from `at`.
    fn next_of_range(&mut self, a: u32, b: u32, c: u32, at: u32) -> Result<(), String> {
        let guard = self.has_tag(b, abi::HOLE);
        let (inline, slow) = (self.b.create_block(), self.b.create_block());
        self.b.brif(guard, inline, &[], slow, &[]);
        self.b.switch_to_block(inline);
        for r in [a, c] {
            if self.known_plain(r) { continue; }
            self.vacate(r)?;
        }
        let [n, end, step] = [0, 1, 2].map(|i| self.bits(MemKind::I64, at + i));
        let zero = self.b.iconst(Type::I64, 0);
        let more = emit::within_limit(&mut self.b, step, n, end, false);
        let (int, nil, flag) = (self.int(abi::INT), self.int(abi::NIL), self.int(abi::BOOL));
        let tag = self.b.select(more, int, nil);
        let value = self.b.select(more, n, zero);
        self.put(a, tag, MemKind::I64, value);
        let bits = self.b.convert(ConvOp::Uext, Type::I64, more);
        self.put(c, flag, MemKind::I64, bits);
        let next = self.b.binary(Bin::Iadd, n, step);
        let next = self.b.select(more, next, n);
        self.b.store(MemKind::I64, self.base, next, (at * abi::WORD_BYTES + abi::BITS_OFFSET) as i32);
        self.or(slow, |l| l.next_of_items(a, b, c, at))
    }

    fn mark_items(&mut self, r: u32) {
        let marker = self.int(abi::FRAME_ITEMS);
        self.b.store(MemKind::I32, self.base, marker, (r * abi::WORD_BYTES + abi::AUX_OFFSET) as i32);
    }

    /// Match the exhausted private Next, including its cursor marker.
    /// No borrowed view may be used after the owner is released.
    fn finish_items(&mut self, dst: u32, it: u32, has: u32) -> Result<(), String> {
        let zero = self.b.iconst(Type::I64, 0);
        self.store(it, abi::NIL, MemKind::I64, zero)?;
        self.mark_items(it);
        self.store(dst, abi::NIL, MemKind::I64, zero)?;
        self.store(has, abi::BOOL, MemKind::I64, zero)
    }

    /// Record the source position, as the service does.
    fn position(&mut self, line: u32, chunk: u32) {
        let at = ((self.scratch + abi::POSITION) * abi::WORD_BYTES) as i32;
        let (line, chunk) = (self.int(line), self.b.iconst(Type::I64, i64::from(chunk)));
        self.b.store(MemKind::I32, self.base, line, at + abi::AUX_OFFSET as i32);
        self.b.store(MemKind::I64, self.base, chunk, at + abi::BITS_OFFSET as i32);
    }
    /// Whether the next line starts before anything can ask for the position that the current instruction records.
    fn unseen_line(&self) -> bool {
        let silent = |op: &&Op| matches!(op, Op::Nop | Op::Reached | Op::Line { .. }
            | Op::Const { value: Const::Nil | Const::Null | Const::Hole | Const::Bool(_) | Const::Int(_) | Const::Num(_) | Const::Int32(_) | Const::Float32(_), .. });
        self.f.code[self.pc + 1..].iter().map(|i| &i.op).take_while(silent).any(|op| matches!(op, Op::Line { .. }))
    }
    fn reach(&mut self, state: usize, pc: usize) -> Result<Block, String> {
        if let Some(o) = &mut self.overlay { return Ok(o.edge(&mut self.b, (state, pc))); }
        if pc <= self.pc && self.typed.contains(&(state, pc)) {
            let block = self.b.create_block();
            self.returns.push((block, (state, pc), self.pc));
            return Ok(block);
        }
        if self.flow.ends(state, pc) {
            return Ok(*self.ended.get_or_insert_with(|| self.b.create_block()));
        }
        if let Some(released) = self.clean.entering(self.pc, pc) {
            self.entry((state, pc))?;
            return Ok(*self.preheaders.entry(((state, pc), released)).or_insert_with(|| self.b.create_block()));
        }
        self.entry((state, pc))
    }
    fn branch(&mut self, v: Value, when: bool, target: usize) -> Result<(), String> {
        let (to, next) = (self.at(target)?, self.b.create_block());
        if when { self.b.brif(v, to, &[], next, &[]); } else { self.b.brif(v, next, &[], to, &[]); }
        self.b.switch_to_block(next);
        Ok(())
    }
    fn return_values(&mut self, a: u32, count: u32, open: u32) -> Result<bool, String> {
        if count == 2 && open == 0 {
            // One value moves to register 0, where the caller takes it.
            self.hand(0, a)?;
            self.finish_one();
            return Ok(false);
        }
        let status = self.raw(Service::Return, a, count, 0, open)?;
        self.known.clear();
        let (one, rest) = (self.returned_exit(), self.b.create_block());
        let single = self.is_status(status, aot_abi::RETURNED);
        self.b.brif(single, one, &[], rest, &[]);
        self.b.switch_to_block(rest);
        self.after(Service::Return, status)?;
        let ok = self.int(aot_abi::OK);
        self.b.ret(&[ok]);
        Ok(false)
    }

    /// Release adjacent dead temporaries together on the way into a loop.
    fn release_entering(&mut self, mut regs: &[u32]) -> Result<(), String> {
        // Use the physical tags. Facts at the loop header only hold
        // after this cleanup, including on edges from the general body.
        while let Some((&first, rest)) = regs.split_first() {
            regs = rest;
            let mut end = first + 1;
            while regs.first() == Some(&end) { end += 1; regs = &regs[1..]; }
            if unnamed_range(self.f, first, end) {
                self.discard_words(first, end)?;
            } else {
                self.clear_words(first, end)?;
            }
        }
        self.known.clear();
        Ok(())
    }

    fn finish_one(&mut self) {
        let exit = self.precise_exit().unwrap_or_else(|| self.returned_exit());
        self.b.jump(exit, &[]);
    }

    fn returned_exit(&mut self) -> Block {
        if let Some(block) = self.returned { return block; }
        let block = self.b.create_block();
        self.returned = Some(block);
        block
    }

    fn precise_exit(&mut self) -> Option<Block> {
        let f = self.f;
        if !self.uniform_rules || self.large { return None; }
        let Op::Return { values } = &f.code[self.pc].op else { return None };
        if values.open || values.regs.len() != 1 { return None; }
        // A suspended call parks and restores these same words. On normal
        // resumption deliver_pack writes only its fixed result registers,
        // already in visit(). A raised resumption enters a handler with
        // unknown owners. Leave functions with their own resume inputs and
        // open result packs on the general exit.
        if f.traits.generator || f.traits.asynchronous || f.code.iter().any(|i| i.op.open().1 || matches!(i.op,
            Op::Yield { .. } | Op::Await { .. } | Op::Delegate { .. } | Op::NextAsync { .. } | Op::CloseAsync { .. }
        )) { return None; }
        let written = self.touched.get_or_insert_with(|| ir::live::Touched::of(f)).before(self.pc)?;
        // Iterator storage belongs to its register. The remaining scratch
        // words can have been used by any operation, including a slow one.
        let mut unused = BTreeSet::new();
        for (it, &at) in &self.ranges {
            if written.binary_search(&(*it as usize)).is_err() { unused.extend(at..at + abi::ITERATOR_WORDS); }
        }
        let mut words = Vec::new();
        for r in written.into_iter().filter(|&r| r != 0) {
            let held = r != values.regs[0] && !self.clean.plain(r) && !self.owners.vacant(self.pc, r as u32);
            words.push((r as u32, held));
        }
        for r in f.regs as u32..self.scratch + abi::SCRATCH {
            if !unused.contains(&r) { words.push((r, true)); }
        }
        let plan = words::plan(&words);
        if let Some(&block) = self.cleanups.get(&plan) { return Some(block); }
        let cost = words::cost(&plan);
        if cost > EXIT_COST || self.cleanups.keys().map(|p| words::cost(p)).sum::<usize>() + cost > EXIT_BUDGET {
            return None;
        }
        let block = self.b.create_block();
        self.cleanups.insert(plan, block);
        Some(block)
    }

    fn any_counted(&mut self, regs: impl Iterator<Item = u32>) -> Value {
        words::any_counted(&mut self.b, self.base, regs)
    }

    fn clear_frame(&mut self, block: Block, plan: Option<&[words::Span]>) -> Result<(), String> {
        self.b.switch_to_block(block);
        self.known.clear();
        if let Some(plan) = plan {
            self.clear_exit(plan)?;
        } else {
            self.clear_words(1, self.scratch + abi::SCRATCH)?;
        }
        let returned = self.int(aot_abi::RETURNED);
        self.b.ret(&[returned]);
        Ok(())
    }

    /// Continue at `done` on OK, leave on SUSPENDED and fail otherwise.
    fn parked(&mut self, status: Value, done: Option<Block>) {
        let parked = self.is_status(status, aot_abi::SUSPENDED);
        let (exit, other) = (self.exit_block(), self.b.create_block());
        self.b.brif(parked, exit, &[status], other, &[]);
        self.b.switch_to_block(other);
        let fail = self.failure();
        match done {
            Some(done) => {
                let ok = self.is_status(status, aot_abi::OK);
                self.b.brif(ok, done, &[], fail, &[status]);
            }
            None => self.b.jump(fail, &[status]),
        }
        self.known.clear();
    }
    /// Call a parking service, then emit its continuation from here on.
    fn park(&mut self, service: Service, a: u32, b: u32, c: u32, done: Option<Block>) -> Result<u32, String> {
        let resume = self.b.create_block();
        self.resumes.push((resume, None));
        let id = self.resumes.len() as u32;
        let status = self.raw(service, a, b, c, id)?;
        self.parked(status, done);
        self.b.switch_to_block(resume);
        Ok(id)
    }
    /// Await the value in `src` into `dst`, parking the function when it is not ready.
    fn wait(&mut self, dst: u32, src: u32) -> Result<(), String> {
        let done = self.b.create_block();
        self.park(Service::Await, dst, src, 0, Some(done))?;
        self.call(Service::Resumed, dst, 2, 0, 0)?;
        self.b.jump(done, &[]);
        self.b.switch_to_block(done);
        Ok(())
    }

    /// Add `by` to a number that stays in its kind. Doubles, and integers that do not overflow, are done here.
    fn increment(&mut self, a: u32, x: u32, by: i32) -> Result<(), String> {
        if self.cold() { return self.call(Service::Increment, a, x, 0, by as u32); }
        let [float, wide, narrow, slow, done] = std::array::from_fn(|_| self.b.create_block());
        let plain = self.plain(a);
        self.check(plain, slow);
        let tag = self.tag(x);
        let (nums, ints, small) = (self.int(abi::NUM), self.int(abi::INT), self.int(abi::INT32));
        let (is_num, is_int, is_small) = (self.b.icmp(IntCC::Eq, tag, nums), self.b.icmp(IntCC::Eq, tag, ints), self.b.icmp(IntCC::Eq, tag, small));
        let (not_num, not_int) = (self.b.create_block(), self.b.create_block());
        self.b.brif(is_num, float, &[], not_num, &[]);
        self.b.switch_to_block(not_num);
        self.b.brif(is_int, wide, &[], not_int, &[]);
        self.b.switch_to_block(not_int);
        self.b.brif(is_small, narrow, &[], slow, &[]);

        self.b.switch_to_block(float);
        let (v, k) = (self.bits(MemKind::F64, x), self.b.f64const(ir::float_step(by)));
        let sum = self.b.binary(Bin::Fadd, v, k);
        let tag = self.int(abi::NUM);
        self.put(a, tag, MemKind::F64, sum);
        self.b.jump(done, &[]);

        self.b.switch_to_block(wide);
        let (v, k) = (self.bits(MemKind::I64, x), self.b.iconst(Type::I64, i64::from(by)));
        let (sum, overflow) = self.b.checked_binary(CheckedOp::IaddOv, v, k);
        let store = self.b.create_block();
        self.b.brif(overflow, slow, &[], store, &[]);
        self.b.switch_to_block(store);
        let tag = self.int(abi::INT);
        self.put(a, tag, MemKind::I64, sum);
        self.b.jump(done, &[]);

        self.b.switch_to_block(narrow);
        let (v, k) = (self.bits(MemKind::I64, x), self.b.iconst(Type::I64, i64::from(by)));
        let sum = self.b.binary(Bin::Iadd, v, k);
        let low = self.b.convert(ConvOp::Wrap, Type::I32, sum);
        let back = self.b.convert(ConvOp::Sext, Type::I64, low);
        let fits = self.b.icmp(IntCC::Eq, back, sum);
        let store = self.b.create_block();
        self.b.brif(fits, store, &[], slow, &[]);
        self.b.switch_to_block(store);
        let tag = self.int(abi::INT32);
        self.put(a, tag, MemKind::I64, sum);
        self.b.jump(done, &[]);

        self.b.switch_to_block(slow);
        self.known.clear();
        self.call(Service::Increment, a, x, 0, by as u32)?;
        self.b.jump(done, &[]);
        self.b.switch_to_block(done);
        self.known.clear();
        Ok(())
    }

    /// Remember how the source names what an instruction loads, for errors about calling it.
    fn spell(&mut self, op: &Op) {
        if !self.rules.has(Rules::NAMES_CALLEES) { return; }
        let named = match op {
            Op::GetGlobal { dst, name: Const::Text(name), .. } => Some((*dst, None, name)),
            Op::GetField { dst, on, name: Const::Text(name), .. } => Some((*dst, Some((*on, '.')), name)),
            Op::Method { dst, on, name: Const::Text(name) } => Some((*dst, Some((*on, ':')), name)),
            _ => None,
        };
        let spelled = named.map(|(dst, on, name)| {
            let name = String::from_utf8_lossy(name);
            let on = on.and_then(|(on, joint)| {
                let local = || self.f.locals.iter().find(|l| l.reg == on && (l.from..l.to).contains(&self.pc)).map(|l| l.name.to_string());
                self.spellings.get(&(on as u32)).cloned().or_else(local).map(|on| format!("{on}{joint}"))
            });
            (dst as u32, format!("{}{name}", on.unwrap_or_default()))
        });
        op.visit(&mut |r, writes| if writes { self.spellings.remove(&(r as u32)); });
        self.spellings.extend(spelled);
    }

    fn scalar_result(&mut self, dst: u32, result: Kind, values: &[Value]) -> Result<(), String> {
        let tag = result.tag().ok_or("a result without a tag")?;
        let (kind, bits) = match result {
            Kind::Num => (MemKind::F64, values[0]),
            Kind::Int | Kind::Big => (MemKind::I64, values[0]),
            Kind::Int32 | Kind::Bool => (MemKind::I64, self.b.convert(ConvOp::Sext, Type::I64, values[0])),
            Kind::Nil => (MemKind::I64, self.b.iconst(Type::I64, 0)),
            _ => return Err("unsupported numeric result".into()),
        };
        if self.frameless {
            let stack = self.b.load(MemKind::I64, self.ctx, 0);
            self.b.store(kind, stack, bits, std::mem::offset_of!(abi::CallStack, result) as i32);
            return Ok(());
        }
        self.store(dst, tag, kind, bits)
    }

    fn retire_inputs(&mut self, dead: &[u32]) -> Result<(), String> {
        for &r in dead {
            if !self.known_plain(r) { self.discard_words(r, r + 1)?; }
        }
        Ok(())
    }

    /// Compute guarded numeric values against the incoming frame. No
    /// projected register can be read from its stale physical slot.
    fn calculate(
        &mut self, steps: &[twin::Derived], columns: &mut Vec<Value>,
        promoted: &[(u32, Kind, Value)], slow: Block,
    ) -> Result<(), String> {
        for &step in steps {
            let value = match step {
                twin::Derived::Register(r) => match promoted.iter().find(|&&(reg, _, _)| reg == r) {
                    Some(&(_, Kind::Num, v)) => v,
                    Some(_) => return Err("unavailable numeric input".into()),
                    None => {
                        let at = borrowed::word(&mut self.b, self.base, r);
                        self.numeric_word(at, slow)
                    }
                },
                twin::Derived::Capture { index, by_value } => {
                    let word = if by_value { self.capture(index, slow) } else { self.captured_cell(index, slow) };
                    self.numeric_word(word, slow)
                }
                twin::Derived::Constant(x) => self.b.f64const(x),
                twin::Derived::Binary(op, a, b) => self.b.binary(op, columns[a], columns[b]),
            };
            columns.push(value);
        }
        Ok(())
    }

    /// Check the current library and a pure expression, or inspect the
    /// actual callable after ordinary argument evaluation. No register
    /// is written until the final guard succeeds.
    fn numeric_call(&mut self, plan: &twin::NumericCall, promoted: &[(u32, Kind, Value)]) -> Result<(), String> {
        let p = &plan.pack;
        if let Some(e) = &plan.expression {
            for step in &e.derived {
                if let twin::Derived::Register(r) = step {
                    if promoted.iter().any(|&(reg, k, _)| reg == *r && k != Kind::Num) { return Ok(()); }
                }
            }
        } else {
            let accepts = |k| k == Kind::Num || plan.dispatch == twin::Dispatch::Conversion && k == Kind::Bool;
            if plan.dispatch == twin::Dispatch::TextUnit && promoted.iter().any(|p1| Some(p1.0) == p.receiver) {
                return Ok(());
            }
            if promoted.iter().any(|&(r, k, _)| r == p.function || (!accepts(k) && plan.args.contains(&r))) {
                return Ok(());
            }
        }
        let call = if plan.dispatch == twin::Dispatch::Conversion {
            let at = self.build.call_site(self.unit, p.call);
            if at == 0 { return Ok(()); }
            Some(at - 1)
        } else { None };
        let slow = self.b.create_block();
        let output = if let Some(e) = &plan.expression {
            #[cfg(not(target_pointer_width = "64"))]
            { let _ = e; return Err("unsupported namespace check".into()); }
            #[cfg(target_pointer_width = "64")]
            {
                let Op::GetGlobal { name, .. } = &self.f.code[p.start].op else {
                    return Err("missing namespace read".into());
                };
                let name = self.build.pool.add(name);
                let site = self.build.field_site(self.unit, p.start + 1);
                self.check_library(&twin::LibraryGuard { name, fields: vec![(site, plan.id)], hooks: Vec::new() }, slow);
                let mut columns = Vec::with_capacity(e.derived.len());
                self.calculate(&e.derived, &mut columns, promoted, slow)?;
                let args: Vec<_> = e.arguments.iter().map(|&index| (columns[index], Kind::Num)).collect();
                plan.compute(&mut self.b, self.build, &mut self.refs, self.rules, &args, slow)?
            }
        } else {
            let word = borrowed::word(&mut self.b, self.base, p.function);
            let tag = borrowed::tag(&mut self.b, word);
            let id = self.bits(MemKind::I64, p.function);
            if let Some(index) = call {
                use std::mem::offset_of;
                let reference = self.int(abi::REF);
                let object = self.b.icmp(IntCC::Eq, tag, reference);
                self.check(object, slow);
                let (stack, record) = self.cache_entry::<abi::Site>(index,
                    offset_of!(abi::CallStack, site_count), offset_of!(abi::CallStack, sites), slow);
                let actual = super::native::conversion_hook(&mut self.b, stack, record, id, slow);
                let wanted = self.int(plan.id);
                let same = self.b.icmp(IntCC::Eq, actual, wanted);
                self.check(same, slow);
                let r = plan.args[0];
                let (tag, bits) = match promoted.iter().find(|&&(reg, _, _)| reg == r) {
                    Some(&(_, Kind::Bool, v)) => (self.int(abi::BOOL), self.b.convert(ConvOp::Uext, Type::I64, v)),
                    Some(&(_, Kind::Num, v)) => (self.int(abi::NUM), self.b.convert(ConvOp::Bitcast, Type::I64, v)),
                    Some(_) => unreachable!(),
                    None => (self.tag(r), self.bits(MemKind::I64, r)),
                };
                let raw = super::native::number_bits(&mut self.b, actual, tag, bits, slow);
                self.b.convert(ConvOp::Bitcast, Type::F64, raw)
            } else if plan.dispatch == twin::Dispatch::TextUnit {
                let expected = abi::NATIVE_METHOD | u64::from(plan.id);
                let current = super::native::exact_native(&mut self.b, tag, id, expected);
                self.check(current, slow);
                let key = plan.args[0];
                let pos = match promoted.iter().find(|p| p.0 == key) {
                    Some(&(_, _, value)) => self.b.index_from_f64(value, Type::I64, slow),
                    None => self.index_of(key, slow),
                };
                let receiver = borrowed::word(&mut self.b, self.base, p.receiver.ok_or("missing text receiver")?);
                let unit = super::native::checked_unit(&mut self.b, receiver, pos, self.rules, slow);
                if plan.result == Kind::Num { self.b.convert(ConvOp::FromUint, Type::F64, unit) } else { unit }
            } else {
                let current = super::native::exact_native(&mut self.b, tag, id, u64::from(plan.id));
                self.check(current, slow);
                let mut args = Vec::with_capacity(plan.args.len());
                for &r in &plan.args {
                    let value = match promoted.iter().find(|&&(reg, _, _)| reg == r) {
                        Some(&(_, _, value)) => value,
                        None => {
                            let word = borrowed::word(&mut self.b, self.base, r);
                            self.numeric_word(word, slow)
                        }
                    };
                    args.push((value, Kind::Num));
                }
                plan.compute(&mut self.b, self.build, &mut self.refs, self.rules, &args, slow)?
            }
        };
        self.scalar_result(p.result, plan.result, &[output])?;
        self.retire_inputs(&p.dead)?;
        let resume = self.at(p.next)?;
        self.b.jump(resume, &[]);
        self.b.switch_to_block(slow);
        self.known.clear();
        Ok(())
    }

    /// On success a projected call resumes past all skipped writes.
    /// On failure the original frame and current instruction are intact.
    fn projected_call(&mut self, site: &twin::Site, promoted: &[(u32, Kind, Value)]) -> Result<(), String> {
        let (function, count) = if let Some(p) = &site.pack {
            (p.function, 0)
        } else if let Op::Call { callee, args, .. } = &self.f.code[self.pc].op {
            if site.unpack.is_none() { return Err("a projected call needs a continuation".into()); }
            (*callee as u32, args.regs.len() as u32 + 1)
        } else {
            return Err("a projection without a call".into());
        };
        let slow = self.b.create_block();
        if !promoted.is_empty() {
            let receiver = match &site.pack { Some(p) => p.receiver, None => function.checked_sub(1) };
            let words: Vec<_> = promoted.iter().copied().filter(|&(r, k, _)| {
                r == function || (site.passes && receiver == Some(r))
                    || site.pack.as_ref().and_then(|p| p.method).is_some_and(|(on, _)| on == r)
                    || (self.rules.has(Rules::FIELD_ROLES) && count > 1 && r == function + 1)
                    || site.unpack.as_ref().and_then(|u| u.called).is_some_and(|read| read.on == r)
                    || typed::needs_word(r, k, &site.args, &site.inputs)
            }).collect();
            self.write_back(&words)?;
        }
        self.scalar_call(site, function, count, (slow, slow), promoted)?;
        self.b.switch_to_block(slow);
        self.known.clear();
        Ok(())
    }

    /// Lower the instruction at `pc`. Whether control continues with the next one.
    fn op(&mut self) -> Result<bool, String> {
        let f = self.f;
        let op = &f.code[self.pc].op;
        let site = match op {
            Op::Call { callee, .. } | Op::CallList { callee, .. } if self.rules.has(Rules::NAMES_CALLEES) =>
                self.spellings.get(&(*callee as u32)).cloned().map_or(0, |s| self.build.callee(&s)),
            _ => 0,
        };
        self.spell(op);
        let r = |r: &usize| *r as u32;
        let s = self.scratch;
        // A projected call starts at the first skipped input instruction.
        // Fall through here with the original frame on every failed guard.
        if self.overlay.is_none() && !self.cold() {
            if let Some(plan) = self.initializations.get(&self.pc).cloned() {
                self.initialize_fields(&plan, &[])?;
            }
            if let Some(plan) = self.numeric.get(&self.pc).cloned() {
                self.numeric_call(&plan, &[])?;
            }
            if let Some(site) = self.sites.get(&(self.unit, self.pc)) {
                if site.pack.is_some() { self.projected_call(site, &[])?; }
            }
        }
        match op {
            Op::GetPath { .. } | Op::GetHostField { .. } => return Err("a lookup that was not spelled out".into()),
            Op::Nop | Op::Reached | Op::Enter { .. } | Op::Leave => {}
            Op::Literal { .. } | Op::NewCopy { .. } | Op::DefineField { .. } => return Err("an operation that was not unfolded".into()),
            Op::Release { src } | Op::Clear { first: src, count: 1 } | Op::Const { dst: src, value: Const::Nil } => {
                let at = r(src);
                if self.ends.ends(self.pc, *src) {
                    if !self.known_plain(at) { self.discard_words(at, at + 1)?; }
                    self.known.remove(&at);
                } else {
                    self.load(at, &Const::Nil)?;
                }
            }
            Op::Const { dst, value } => self.load(r(dst), value)?,
            Op::Copy { dst, src } if self.ends.ends(self.pc, *src) => self.hand(r(dst), r(src))?,
            Op::Copy { dst, src } => self.copy(r(dst), r(src))?,
            Op::Clear { count: 0, .. } => {}
            Op::Clear { first, count } if (r(first)..r(first) + r(count)).all(|x| self.known_plain(x)) => {
                self.clear_plain(r(first)..r(first) + r(count));
            }
            Op::Clear { first, count } => {
                self.clear_words(r(first), r(first) + r(count))?;
                self.known.clear();
            }

            Op::NewCell { dst, src } => self.call(Service::NewCell, r(dst), r(src), 0, 0)?,
            Op::GetCell { dst, cell, unset } => self.access(Service::GetCell, r(dst), r(cell), u32::from(*unset), 0)?,
            Op::SetCell { cell, src } => self.access(Service::SetCell, r(cell), r(src), 0, 0)?,
            Op::GetCapture { dst, index } => self.get_capture(r(dst), r(index), false)?,
            Op::GetCapturedCell { dst, index } => self.get_capture(r(dst), r(index), true)?,
            Op::IsClosure { .. } | Op::StepsPlainly { .. } | Op::RunsBound { .. } | Op::Intact { .. } | Op::HasAccessor { .. } => {
                let (dst, found) = self.tested()?.ok_or("no test")?;
                self.store_flag(dst, found)?;
            }
            Op::CaptureOf { dst, closure, index, .. } => self.capture_of(r(dst), r(closure), r(index))?,
            Op::SetCapturedCell { index, src } => self.set_captured_cell(r(src), r(index))?,
            Op::GetStatic { dst, index, unset, .. } => self.get_static(r(dst), r(index), *unset)?,
            Op::SetStatic { index, src } => self.set_captured_cell(r(src), r(index) | ir::STATIC as u32)?,
            Op::Closure { dst, function, captures } => {
                if self.overlay.is_none() && !self.cold() {
                    if let Some(plan) = self.scans.get(&self.pc).cloned() { self.projected_scan(&plan)?; }
                }
                // A capture may name the destination, so build it aside.
                let aside = captures.contains(&Capture::Reg(*dst));
                let at = if aside { s + 1 } else { r(dst) };
                self.new_closure(at, r(function))?;
                self.fill_captures(at, captures)?;
                if aside { self.hand(r(dst), at)?; }
            }

            Op::GetGlobal { dst, name, optional } => {
                let name = self.build.pool.add(name);
                self.get_global(r(dst), u32::from(*optional), name)?;
            }
            Op::SetGlobal { name, src } => { let name = self.build.pool.add(name); self.set_global(r(src), name)?; }

            Op::Binary { dst, op, lhs, rhs, in_place } => self.arith(*op, r(dst), r(lhs), rhs, *in_place)?,
            Op::Negate { dst, src } => {
                let (a, b) = (r(dst), r(src));
                self.fast(|l| {
                    let tests = [l.has_tag(b, abi::NUM), l.plain(a)];
                    l.all(&tests)
                }, |l| {
                    let v = l.bits(MemKind::F64, b);
                    let (tag, v) = (l.int(abi::NUM), l.b.unary(UnaryOp::Fneg, v));
                    l.put(a, tag, MemKind::F64, v);
                }, |l| l.call(Service::Neg, a, b, 0, 0))?;
            }
            Op::Invert { dst, src } => self.call(Service::Invert, r(dst), r(src), 0, 0)?,
            Op::Truth { dst, src, negate } => {
                if self.cold() && self.tag_of(r(src)).is_none() {
                    self.call(Service::Test, r(dst), r(src), 0, u32::from(*negate))?;
                } else {
                    let v = self.truth(r(src))?;
                    let v = if *negate { emit::not(&mut self.b, v) } else { v };
                    self.store_flag(r(dst), v)?;
                }
            }
            Op::Compare { dst, op, lhs, rhs } => self.compare_into(r(dst), *op, r(lhs), r(rhs))?,
            Op::IsKind { dst, src, kinds, negate } => self.is_kind(r(dst), r(src), *kinds, *negate)?,
            Op::RunsNative { dst, callee, id, on } => self.runs_native(r(dst), r(callee), *id, on.as_ref().map(r))?,
            Op::Convert { dst, src, to, narrow } => if !self.convert_known(r(dst), r(src), *to)? {
                self.call(Service::Convert, r(dst), r(src), *narrow as u32, *to)?;
            },
            Op::Increment { dst, src, by } => self.increment(r(dst), r(src), *by)?,
            Op::Length { dst, src } => self.access(Service::Len, r(dst), r(src), 0, 0)?,
            Op::Concat { dst, parts } => {
                let at = first(parts);
                let take = self.ends.ends(self.pc, at as usize);
                let parts: Vec<u32> = parts.iter().map(r).collect();
                let last = at + parts.len() as u32 - 1;
                self.join_or(r(dst), &parts, true, |l| l.call(Service::Concat, r(dst), at, last, u32::from(take)))?;
            }
            Op::Format { dst, src, quoted, spec } => self.call(Service::Format, r(dst), r(src), spec.map_or(0, |r| r as u32), u32::from(*quoted))?,

            Op::GetIndex { dst, on, key } => self.access(Service::GetIndex, r(dst), r(on), r(key), 0)?,
            Op::SetIndex { on, key, src } => self.access(Service::SetIndex, r(src), r(on), r(key), 0)?,
            Op::GetField { dst, on, name, called } => {
                let slot = self.slot_of(r(on), name).filter(|_| !*called);
                let field = name;
                let name = self.build.pool.add(name);
                match slot {
                    Some((slot, ty)) => self.get_slot(r(dst), r(on), slot, ty, name)?,
                    None if *called => {
                        let site = self.build.field_site(self.unit, self.pc);
                        let (dst, on) = (r(dst), r(on));
                        let plain = !self.cold() && !self.rules.has(Rules::FIELD_ROLES);
                        let declared = |kind| super::native::declared_method(self.build.ir, kind, field).filter(|_| plain);
                        let [text, list, function] = [abi::ON_TEXT, abi::ON_LIST, abi::ON_FUNCTION].map(declared);
                        let other = |l: &mut Self| match function {
                            Some(id) => l.function_method(dst, on, site, name, id),
                            None => l.method_cached(dst, on, site, name, false),
                        };
                        let cached = |l: &mut Self| match list {
                            Some(id) => l.list_method(dst, on, id, other),
                            None => other(l),
                        };
                        if let Some(id) = text {
                            // A registered primitive method precedes extensions.
                            // The call still tests its exact current identity.
                            let other = self.b.create_block();
                            let tag = self.tag(on);
                            let aux = self.b.load(MemKind::I32, self.base, (on * abi::WORD_BYTES + abi::AUX_OFFSET) as i32);
                            let (text, _) = words::primitive_text(&mut self.b, tag, aux);
                            self.check(text, other);
                            self.check_methods(ir::Kinds::of(&[abi::ON_TEXT]), other);
                            self.native_method(dst, id)?;
                            self.or(other, cached)?;
                        } else {
                            cached(self)?;
                        }
                    }
                    None if self.rules.has(Rules::FIELD_ROLES) => {
                        let site = self.build.field_site(self.unit, self.pc);
                        self.field_kept(r(dst), r(on), site, name)?;
                    }
                    None => self.get_cached(r(dst), r(on), field, name)?,
                }
            }
            Op::SetField { on, name, src } => {
                let (slot, field) = (self.slot_of(r(on), name), name);
                let name = self.build.pool.add(name);
                match slot {
                    Some((slot, ty)) => self.set_slot(r(src), r(on), slot, ty, name)?,
                    None => self.set_cached(r(src), r(on), field, name)?,
                }
            }
            Op::Method { dst, on, name } => {
                let name = self.build.pool.add(name);
                let site = self.build.field_site(self.unit, self.pc);
                self.method_cached(r(dst), r(on), site, name, true)?;
            }
            Op::Delete { on, key, existed } => self.call(Service::Delete, r(on), r(key), r(existed), 0)?,
            Op::Contains { dst, item, on } => self.call(Service::Contains, r(dst), r(item), r(on), 0)?,
            Op::GetSlice { dst, on, range } => self.call(Service::Slice, r(dst), r(on), first(range), 0)?,
            Op::SetSlice { on, range, src } => self.call(Service::SetSlice, r(on), r(src), first(range), 0)?,
            Op::GetParent { dst, receiver, after, name } => {
                let name = self.build.pool.add(name);
                match (u16::try_from(*receiver), u16::try_from(*after), self.build.field_site(self.unit, self.pc)) {
                    (Ok(receiver), Ok(after), site) if site != 0 => {
                        self.call(Service::GetSuperAt, r(dst), u32::from(receiver) | u32::from(after) << 16, site, name)?;
                    }
                    _ => self.call(Service::GetSuper, r(dst), r(receiver), r(after), name)?,
                }
            }
            Op::Accessor { on, key, function, setter, enumerable } => {
                let flags = u32::from(*setter) | if *enumerable { 0 } else { abi::ACCESSOR_HIDDEN };
                self.call(Service::Accessor, r(on), r(key), r(function), flags)?;
            }
            Op::GetPrivate { dst, on, class, member } => {
                let key = self.build.pool.add(&member.key()) | if member.shared { abi::SHARED_MEMBER } else { 0 };
                self.call(Service::GetPrivate, r(dst), r(on), r(class), key)?;
            }
            Op::SetPrivate { on, class, member, src } => {
                let key = self.build.pool.add(&member.key()) | if member.shared { abi::SHARED_MEMBER } else { 0 };
                self.call(Service::SetPrivate, r(src), r(on), r(class), key)?;
            }
            Op::Define { on, key, src, enumerable } => self.define(r(on), r(key), r(src), *enumerable)?,

            Op::New { dst, kind: abi::OBJECT, items } => {
                self.new_record(r(dst), items)?;
                self.known.insert(r(dst), abi::REF);
            }
            Op::New { dst, kind, items } => {
                let pairs = matches!(*kind, abi::MAP | abi::OBJECT | abi::CLASS);
                if matches!(*kind, abi::LIST | abi::TUPLE) {
                    self.new_list(r(dst), *kind, items, 0)?;
                } else {
                    self.call(Service::New, r(dst), first(items), items.len() as u32 / if pairs { 2 } else { 1 }, *kind)?;
                }
                self.known.insert(r(dst), abi::REF);
            }
            Op::NewSized { dst, kind, items, keys } => {
                let room = if matches!(*kind, abi::MAP | abi::OBJECT | abi::CLASS) { *keys + self.copied_room(*dst) } else { *items };
                match *kind {
                    abi::OBJECT => self.sized_record(r(dst), room)?,
                    abi::LIST | abi::TUPLE => self.new_list(r(dst), *kind, &[], room)?,
                    _ => self.call(Service::New, r(dst), room, 0, *kind)?,
                }
            }
            Op::NewInstance { dst, proto, items } => self.new_instance(r(dst), r(proto), items)?,
            Op::NewObject { dst, kind, proto } => self.call(Service::NewObject, r(dst), r(proto), 0, *kind)?,
            Op::NewClass { dst, name, bases, .. } => {
                let name = self.build.pool.add(name);
                self.call(Service::NewClass, r(dst), first(bases), bases.len() as u32, name)?;
            }
            Op::NewFilled { dst, count, fill } => { let fill = self.build.pool.add(fill); self.call(Service::NewFilled, r(dst), r(count), 0, fill)?; }
            Op::NewRepeated { dst, kind, count, fill } => self.call(Service::NewRepeated, r(dst), r(count), r(fill), *kind)?,
            Op::Append { to, items } if items.regs.len() == 1 && !items.open && !self.cold() => self.append(r(to), first(&items.regs))?,
            Op::Append { to, items } => self.call(Service::Append, r(to), first(&items.regs), items.regs.len() as u32, u32::from(items.open))?,
            Op::Extend { to, from } => {
                let scratch = self.ranges.get(&r(from)).map_or(0, |at| at + 1);
                self.call(Service::Extend, r(to), r(from), scratch, 0)?;
            }
            Op::SetRun { on, at, items } => {
                let open = if items.open { abi::OPEN_PACK } else { 0 };
                self.call(Service::SetRun, r(on), first(&items.regs), items.regs.len() as u32, at | open)?;
            }
            Op::CopyValue { dst, src } => self.call(Service::CopyValue, r(dst), r(src), 0, 0)?,
            Op::GetPrototype { dst, src } => self.get_prototype(r(dst), r(src))?,
            Op::SetPrototype { on, proto } => self.call(Service::SetPrototype, r(on), r(proto), 0, 0)?,
            Op::InstanceOf { dst, src, class } => self.instance_of(r(dst), r(src), r(class))?,

            Op::Call { callee, receiver, args, results } => {
                let (count, open) = counted(r(callee) + 1, args);
                let want = match results { Results::To { count, .. } => *count as u32 + 1, Results::Open => 0 };
                let passes = if receiver.is_some() { abi::RECEIVER } else { 0 };
                let replaced = matches!(results, Results::To { first, count } if first == callee && *count > 0);
                let hands = self.args_end(*callee, args) && (replaced || self.ends.ends(self.pc, *callee));
                self.call_function(r(callee), count, want | passes | site << abi::SITE_SHIFT, open, hands)?;
            }
            Op::TailCall { callee, receiver, args } => {
                let (count, open) = counted(r(callee) + 1, args);
                let passes = if receiver.is_some() { abi::RECEIVER } else { 0 };
                let hands = self.args_end(*callee, args) && self.ends.ends(self.pc, *callee);
                if self.build.one_result {
                    self.call_function(r(callee), count, passes | 2, open, hands)?;
                    return self.return_values(r(callee), 2, 0);
                }
                self.call_function(r(callee), count, passes, open, hands)?;
                return self.return_values(r(callee), 0, r(callee));
            }
            Op::Expand { dst, src } => {
                self.call(Service::Expand, r(dst), r(src), 0, 0)?;
                self.known.insert(r(dst), abi::REF);
            }
            Op::CallList { callee, receiver, parts, names, .. } => {
                let flags = if receiver.is_some() { abi::RECEIVER } else { 0 } | if names.is_some() { abi::NAMED } else { 0 } | site << abi::SITE_SHIFT;
                self.call(Service::CallList, r(callee), parts.len() as u32, flags, lists(parts))?;
            }
            Op::ConstructList { class, parts, .. } => self.call(Service::ConstructList, r(class), parts.len() as u32, 0, lists(parts))?,
            // The function that gives a list of its arguments makes one.
            Op::NewList { dst, parts } => {
                self.load(r(dst), &Const::Native(Intrinsic::ListOf))?;
                self.call(Service::CallList, r(dst), parts.len() as u32, 0, lists(parts))?;
            }
            Op::InitializeList { member, object, parts, .. } => {
                self.record_rules()?;
                let name = self.build.pool.add(member);
                self.call(Service::InitializeList, r(object), parts.len() as u32, name, lists(parts))?;
            }
            Op::Construct { dst, args, .. } => self.construct(r(dst), args.len() as u32 + 1)?,
            Op::Instance { dst, init, class, asks } => self.instance(r(dst), r(init), r(class), *asks)?,
            Op::GuardInstance { dst, class, values, span, other } =>
                self.guard_instance(*dst, *class, values, *span, *other)?,
            Op::GetInherited { dst, proto, name, other } => self.get_inherited(*dst, r(proto), name, *other)?,
            Op::FindInitializer { dst, class, member, asks } => self.find_initializer(r(dst), r(class), member, *asks)?,
            Op::FindAccessor { dst, on, name, setter } => self.find_accessor(r(dst), r(on), name, *setter)?,
            Op::Initialize { ran, class, member, object, target, args } =>
                self.initialize(r(ran), (r(class), r(target)), member, r(object), args.len() as u32)?,
            Op::Return { values } => {
                let at = first(&values.regs);
                let (count, open) = counted(at, values);
                return self.return_values(at, count, open);
            }
            Op::Varargs { results } => { let (at, count) = wanted(results); self.call(Service::Varargs, at, count, 0, 0)?; }
            Op::RestList { dst, tuple } => self.call(Service::RestList, r(dst), 0, 0, u32::from(*tuple))?,
            Op::RestCount { dst } => self.rest_count(r(dst))?,
            Op::ArgCount { dst } => self.call(Service::ArgCount, r(dst), 0, 0, 0)?,
            Op::NewTarget { dst } => self.call(Service::NewTarget, r(dst), 0, 0, 0)?,
            Op::Running { dst } if self.cold() => self.call(Service::Running, r(dst), 0, 0, 0)?,
            Op::Running { dst } => {
                let at = self.running_at();
                self.read_slot(r(dst), at, None, None)?;
            }

            Op::ForPrep { at, exit } => {
                self.call(Service::ForPrep, r(at), s, 0, 0)?;
                let v = self.flag(s);
                self.branch(v, false, *exit)?;
            }
            Op::ForLoop { at, body } => self.for_loop(r(at), *body)?,
            Op::ForInPrep { at, to } => {
                self.call(Service::ForInPrep, r(at), 0, 0, 0)?;
                return self.jump(*to);
            }
            Op::ForInNext { at, count } => self.for_in_next(r(at), r(count))?,
            Op::ForInLoop { at, body } => {
                let a = r(at);
                let tag = self.tag(a + 3);
                let nil = self.int(abi::NIL);
                let more = self.b.icmp(IntCC::Ne, tag, nil);
                let (next, done) = (self.b.create_block(), self.at(self.pc + 1)?);
                self.b.brif(more, next, &[], done, &[]);
                self.b.switch_to_block(next);
                self.copy(a + 2, a + 3)?;
                return self.jump(*body);
            }
            Op::Iterate { dst, src, over } => self.access(Service::Iterate, r(dst), r(src), 0, *over as u32)?,
            Op::Next { dst, iterator, has } => self.access(Service::Next, r(dst), r(iterator), r(has), 0)?,
            Op::Unpack { first, count, src, how } => self.unpack(r(first), *count, r(src), how)?,
            Op::CloseIterator { iterator, result } => {
                let (value, called) = result.unwrap_or_default();
                self.call(Service::CloseIterator, r(iterator), r(&value), r(&called), u32::from(result.is_some()))?;
            }

            Op::Throw { value, keeps_frames } => return self.leave(Service::Throw, r(value), if *keeps_frames { abi::THROW_KEEPS_FRAMES } else { 0 }),
            Op::Fail { code } => return self.leave(Service::Fail, 0, *code),
            Op::CheckSet { src, name } => {
                let name = self.build.pool.add(name);
                let unset = self.has_tag(r(src), abi::HOLE);
                let (fails, set) = (self.b.create_block(), self.b.create_block());
                self.b.brif(unset, fails, &[], set, &[]);
                self.b.switch_to_block(fails);
                self.leave(Service::Unset, 0, name)?;
                self.b.switch_to_block(set);
            }

            Op::Yield { values, results } => {
                let at = first(&values.regs);
                let (count, open) = counted(at, values);
                self.park(Service::Yield, at, count, open, None)?;
                let (into, count) = wanted(results);
                self.call(Service::Resumed, into, count, 0, 0)?;
            }
            Op::IterateAsync { dst, src } => self.call(Service::IterateAsync, r(dst), r(src), 0, 0)?,
            Op::NextAsync { dst, iterator, has } => {
                // Phase 0 starts the step and says whether there is anything to wait for, phase 1 reads what arrived.
                self.call(Service::NextAsync, r(dst), r(iterator), r(has), 0)?;
                let more = self.flag(r(has));
                let (wait, done) = (self.b.create_block(), self.b.create_block());
                self.b.brif(more, wait, &[], done, &[]);
                self.b.switch_to_block(wait);
                self.known.clear();
                self.wait(r(dst), r(dst))?;
                self.call(Service::NextAsync, r(dst), 0, r(has), 1)?;
                self.b.jump(done, &[]);
                self.b.switch_to_block(done);
                self.known.clear();
            }
            Op::CloseAsync { iterator } => {
                let (value, called) = (s, s + 1);
                self.call(Service::CloseIterator, r(iterator), value, called, 1)?;
                let ran = self.flag(called);
                let (wait, done) = (self.b.create_block(), self.b.create_block());
                self.b.brif(ran, wait, &[], done, &[]);
                self.b.switch_to_block(wait);
                self.known.clear();
                self.wait(value, value)?;
                self.b.jump(done, &[]);
                self.b.switch_to_block(done);
                self.known.clear();
            }
            Op::Await { dst, src } => {
                let done = self.b.create_block();
                self.park(Service::Await, r(dst), r(src), 0, Some(done))?;
                self.call(Service::Resumed, r(dst), 2, 0, 0)?;
                self.b.jump(done, &[]);
                self.b.switch_to_block(done);
            }
            Op::Delegate { dst, src } => {
                let done = self.b.create_block();
                let (a, b) = (r(dst), r(src));
                let id = self.park(Service::Delegate, a, b, 0, Some(done))?;
                // Every later resumption enters the same continuation.
                let status = self.raw(Service::Delegate, a, b, 1, id)?;
                self.parked(status, Some(done));
                self.b.switch_to_block(done);
            }

            Op::Library { dst, id, args } => {
                let (dst, at, count) = (r(dst), first(args), args.len() as u32);
                if self.numeric_library(dst, *id, args)? { return Ok(true); }
                match id {
                    Intrinsic::IsList if count == 1 => self.is_list(dst, at)?,
                    Intrinsic::ToText if count == 1 => self.to_text(dst, at)?,
                    Intrinsic::TextAddend if count == 1 => self.text_addend(dst, at)?,
                    Intrinsic::TypeName if count == 1 => self.type_name(dst, at)?,
                    Intrinsic::TagOf if count == 1 => self.tag_number(dst, at)?,
                    Intrinsic::ToKey if count == 1 => self.key(dst, at)?,
                    Intrinsic::ObjectCreate if count == 1 && !self.cold() => self.inheriting(dst, at)?,
                    id if reads_text(*id) => self.read_number(dst, *id, args)?,
                    Intrinsic::HasAttribute if count == 2 => self.has_field(dst, args)?,
                    Intrinsic::Length if count == 1 && self.in_loop() =>
                        self.length(dst, at, |l| l.call(Service::Intrinsic, dst, at, 1, Intrinsic::Length as u32))?,
                    Intrinsic::CopyProperties if count == 2 => self.copy_fields(dst, at)?,
                    Intrinsic::ObjectEntries if count == 1 && steps::entry_snapshot(
                        self.f, self.build.ir, self.pc, &self.ends, &self.iterators, &self.splits,
                    ) => self.call(Service::Intrinsic, dst, at, count, abi::PRIVATE_ENTRIES)?,
                    _ => self.call(Service::Intrinsic, dst, at, count, *id as u32)?,
                }
            }
            Op::Attempt { dst, id, on, kinds, callee, args, other } => self.attempt(attempts::Attempt {
                dst: r(dst), id: *id, on: r(on), kinds: *kinds, callee: callee.as_ref().map(r), args, other: *other,
            })?,
            Op::Line { .. } if self.unseen_line() => {}
            Op::Line { line, chunk } => { let chunk = self.build.pool.add(chunk); self.position(*line, chunk); }

            Op::Typed { reg, ty, proven } => self.typed_value(r(reg), *ty, *proven)?,
            Op::UseLayout { class, layout } => {
                let fields = self.layout_fields(*layout);
                self.call(Service::UseLayout, r(class), 0, 0, fields)?;
            }

            Op::Jump { to } => return self.jump(*to),
            Op::Branch { test, when, to } => { let v = self.truth(r(test))?; self.branch(v, *when, *to)?; }
            Op::BranchNil { test, when, empty, to } => {
                let tag = self.tag(r(test));
                let v = borrowed::nil(&mut self.b, tag, *empty);
                self.branch(v, *when, *to)?;
            }
            Op::BranchCompare { op, lhs, rhs, when, to } => { let v = self.compare(*op, r(lhs), r(rhs))?; self.branch(v, *when, *to)?; }
            Op::BranchGiven { param, to } => { let missing = self.has_tag(r(param), abi::HOLE); self.branch(missing, false, *to)?; }
        }
        Ok(true)
    }

    fn jump(&mut self, to: usize) -> Result<bool, String> {
        let to = self.at(to)?;
        self.b.jump(to, &[]);
        Ok(false)
    }

    /// Call a service that raises an error.
    fn leave(&mut self, service: Service, a: u32, imm: u32) -> Result<bool, String> {
        self.call(service, a, 0, 0, imm)?;
        // Unreachable: the service never reports success.
        let (exit, status) = (self.exit_block(), self.int(aot_abi::INVALID));
        self.b.jump(exit, &[status]);
        Ok(false)
    }

    fn for_loop(&mut self, a: u32, body: usize) -> Result<(), String> {
        let (to, next) = (self.at(body)?, self.b.create_block());
        let (quick, commit, slow) = (self.b.create_block(), self.b.create_block(), self.b.create_block());
        let tests = [a, a + 1, a + 2].map(|r| self.has_tag(r, abi::NUM));
        let guard = self.all(&tests);
        self.b.brif(guard, quick, &[], slow, &[]);
        self.b.switch_to_block(quick);
        let [limit, step, index] = [a, a + 1, a + 2].map(|r| self.bits(MemKind::F64, r));
        let n = self.b.binary(Bin::Fadd, index, step);
        let within = emit::within_limit(&mut self.b, step, n, limit, true);
        self.b.brif(within, commit, &[], next, &[]);
        self.b.switch_to_block(commit);
        let tag = self.int(abi::NUM);
        self.put(a + 2, tag, MemKind::F64, n);
        self.b.jump(to, &[]);
        self.b.switch_to_block(slow);
        self.call(Service::ForLoop, a, self.scratch, 0, 0)?;
        let v = self.flag(self.scratch);
        self.b.brif(v, to, &[], next, &[]);
        self.b.switch_to_block(next);
        self.known.clear();
        Ok(())
    }
}

/// The conversions that read a number in a text, see [`Host::ReadNumber`].
fn reads_text(id: Intrinsic) -> bool { matches!(id, Intrinsic::ParseInteger | Intrinsic::ParseNumber | Intrinsic::NumberOf) }

/// Direct::count is unsigned and zero asks the service. After that
/// guard the subtraction fits in u32. Widen the decoded length to make
/// its upper bits visibly zero on the ordinary list path.
fn direct_count(b: &mut FunctionBuilder<'_>, view: Value, slow: Block) -> Value {
    let count = b.load(MemKind::I32, view, std::mem::offset_of!(abi::Direct, count) as i32);
    let zero = b.iconst(Type::I32, 0);
    let known = b.icmp(IntCC::Ne, count, zero);
    b.guard(known, slow);
    let one = b.iconst(Type::I32, 1);
    let n = b.binary(Bin::Isub, count, one);
    b.convert(ConvOp::Uext, Type::I64, n)
}

fn exhausted_items(b: &mut FunctionBuilder<'_>, view: Value, index: Value) -> Value {
    let count = b.load(MemKind::I64U32, view, std::mem::offset_of!(abi::Direct, count) as i32);
    let two = b.iconst(Type::I64, 2);
    let offset = b.binary(Bin::Isub, count, two);
    let limit = b.iconst(Type::I64, i64::from(u32::MAX - 2));
    let precise = b.icmp(IntCC::Ult, offset, limit);
    let end = b.icmp(IntCC::Ugt, index, offset);
    b.binary(Bin::Band, precise, end)
}

/// The successful receiver guard proves the word is a reference. A
/// branch to the empty arm of an optional read cannot fire on this
/// path. On a miss the original read and branch still decide.
fn following_field(f: &ir::Function, pc: usize, ends: &ir::live::Ends) -> Option<(usize, u32)> {
    let dst = match f.code[pc].op {
        Op::GetField { dst, called: false, .. } | Op::GetIndex { dst, .. } | Op::GetCapture { dst, .. } | Op::GetCapturedCell { dst, .. }
        | Op::GetStatic { dst, .. } | Op::GetGlobal { dst, .. } => dst,
        _ => return None,
    };
    let optional = matches!(f.code.get(pc + 1)?.op, Op::BranchNil { test, when: true, .. } if test == dst);
    let at = pc + usize::from(optional);
    second_field(f, at, dst as u32, ends).map(|r| (at + 1, r))
}

/// The first field of a plain read pair may remain unowned when only
/// the second read can observe it. A named temporary stays materialized.
fn second_field(f: &ir::Function, pc: usize, temp: u32, ends: &ir::live::Ends) -> Option<u32> {
    let next = pc + 1;
    let Op::GetField { dst, on, called: false, name: Const::Text(_) } = f.code.get(next)?.op else { return None };
    if on != temp as usize || next + 1 >= f.code.len() { return None; }
    if dst != on && (on < f.params || !ends.ends(next, on) || !unnamed_range(f, temp, temp + 1)) { return None; }
    Some(dst as u32)
}

/// A live private cursor is a marked REF. Test the actual word even when
/// the source type was known, since CloseIterator can replace it by NIL.
fn item_object(b: &mut FunctionBuilder<'_>, base: Value, it: u32, slow: Block) -> Value {
    let offset = it * abi::WORD_BYTES;
    let tag = b.load(MemKind::I32, base, (offset + abi::TAG_OFFSET) as i32);
    let aux = b.load(MemKind::I32, base, (offset + abi::AUX_OFFSET) as i32);
    let reference = b.iconst(Type::I32, i64::from(abi::REF));
    let marker = b.iconst(Type::I32, i64::from(abi::FRAME_ITEMS));
    let live = b.icmp(IntCC::Eq, tag, reference);
    let marked = b.icmp(IntCC::Eq, aux, marker);
    let valid = b.binary(Bin::Band, live, marked);
    b.guard(valid, slow);
    b.load(MemKind::I64, base, (offset + abi::BITS_OFFSET) as i32)
}

/// The first register of results and their number plus one, or zero for all.
fn wanted(results: &Results) -> (u32, u32) {
    match results { Results::To { first, count } => (*first as u32, *count as u32 + 1), Results::Open => (0, 0) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_both_loop_paths_and_small_bodies() {
        assert!(!share_fallback(SMALL, false));
        assert!(!share_fallback(SMALL + 1, true));
        assert!(share_fallback(SMALL + 1, false));
    }
    use lumen_codegen::{interp::{run, BufferEnv}, Signature};

    #[test]
    fn a_record_does_not_decide_whether_an_object_is_callable() {
        let scalar = ir::Kinds::of(&[abi::ON_NIL, abi::ON_TEXT, abi::ON_BIGINT, abi::ON_SYMBOL]);
        assert_eq!(table_answer(scalar), Some(false));
        assert_eq!(table_answer(scalar.others()), Some(true));
        for kind in [abi::ON_FUNCTION, abi::ON_CLASS, abi::ON_VALUE, abi::ON_OBJECT, abi::ON_OPAQUE, abi::ON_LIST] {
            assert_eq!(table_answer(ir::Kinds::of(&[kind])), None);
        }
    }

    #[test]
    fn only_unambiguous_immediates_decide_identity_against_an_unknown_word() {
        let rules = Rules::default().with(Rules::BOOL_IS_INT);
        for tag in [abi::HOLE, abi::NIL, abi::NULL, abi::NATIVE, abi::SHORT] {
            assert!(word_identity([None, Some(tag)], rules));
            assert!(word_identity([Some(tag), None], rules));
        }
        for tag in [abi::NUM, abi::INT, abi::BOOL, abi::REF, abi::TEXT] {
            assert!(!word_identity([None, Some(tag)], rules));
        }
        assert!(word_identity([Some(abi::INT), Some(abi::INT32)], rules));
        assert!(!word_identity([Some(abi::NUM); 2], rules));
    }

    #[test]
    fn borrowed_indexed_fields_skip_only_an_empty_arm_on_the_same_receiver() {
        for (tested, when, use_after) in [(2, true, false), (1, true, false), (2, false, false), (2, true, true)] {
            let mut b = ir::Builder::new("pick", 2);
            let reg = b.regs(2);
            b.emit(Op::GetIndex { dst: reg, on: 0, key: 1 });
            let empty = b.label();
            b.emit(Op::BranchNil { test: tested, when, empty: true, to: empty });
            b.get_field(reg + 1, reg, "kind");
            b.ret([if use_after { reg } else { reg + 1 }]);
            b.bind(empty);
            b.ret([reg]);
            let f = b.finish().unwrap();
            let ends = ir::live::Ends::of(&f);
            let expected = (tested == reg && when && !use_after).then_some((2, reg as u32 + 1));
            assert_eq!(following_field(&f, 0, &ends), expected);
        }
    }

    #[test]
    fn what_a_variable_holds_is_borrowed_for_the_field_read_that_follows() {
        for (read, borrows) in [
            (Op::GetCapture { dst: 1, index: 0 }, true), (Op::GetCapturedCell { dst: 1, index: 0 }, true),
            (Op::GetGlobal { dst: 1, name: Const::text("point"), optional: false }, true), (Op::Copy { dst: 1, src: 0 }, false),
        ] {
            let mut b = ir::Builder::new("read", 1);
            b.function().captures = 1;
            let reg = b.regs(2);
            b.emit(read);
            b.get_field(reg + 1, reg, "x");
            b.ret([reg + 1]);
            let f = b.finish().unwrap();
            assert_eq!(following_field(&f, 0, &ir::live::Ends::of(&f)), borrows.then_some((1, reg as u32 + 1)));
        }
    }

    #[test]
    fn nested_read_only_borrows_a_private_intermediate() {
        for (used, named, called, overwrite) in [
            (false, false, false, false), (true, false, false, false), (false, true, false, false),
            (false, false, true, false), (false, false, false, true),
        ] {
            let mut b = ir::Builder::new("chain", 1);
            let reg = b.regs(2);
            let dst = if overwrite { reg } else { reg + 1 };
            b.emit(Op::GetField { dst: reg, on: 0, name: Const::text("point"), called: false });
            b.emit(Op::GetField { dst, on: reg, name: Const::text("x"), called });
            b.ret([if used { reg } else { dst }]);
            let mut f = b.finish().unwrap();
            if named { f.locals.push(ir::Local { name: "scope".into(), reg, from: 1, to: f.code.len() }); }
            let ends = ir::live::Ends::of(&f);
            let expected = (!used && !named && !called).then_some(dst as u32);
            assert_eq!(second_field(&f, 0, reg as u32, &ends), expected);
        }
    }

    #[test]
    fn record_temporaries_leave_the_suffix_private_and_respect_the_image_limit() {
        let n = usize::from(u16::MAX);
        assert_eq!(record_area(19, 0, 1), (20, None));
        assert_eq!(record_area(19, 6, 1), (26, Some(19)));
        assert_eq!(record_area(n - 5, 4, 1), (n, Some((n - 5) as u32)));
        assert_eq!(record_area(n - 4, 4, 1), (n - 3, None));
        assert_eq!(record_area(n, 2, 0), (n, None));
    }

    #[test]
    fn word_cleanup_keeps_future_debugger_locals_even_when_free_on_entry() {
        let mut b = ir::Builder::new("scope", 1);
        let (left, named, right) = (b.reg(), b.reg(), b.reg());
        b.emit(Op::Nop);
        b.emit(Op::Nop);
        b.ret([0]);
        let mut f = b.finish().unwrap();
        f.locals.push(ir::Local { name: "later".into(), reg: named, from: 1, to: f.code.len() });
        let ends = ir::live::Ends::of(&f);
        assert!(ends.free_at(0, named));
        assert!(!ends.free_at(1, named));
        assert!(!ends.ends(0, named));
        assert!(ends.ends(0, left));
        assert!(!unnamed_range(&f, left as u32, right as u32 + 1));
        assert!(unnamed_range(&f, left as u32, named as u32));
        assert!(unnamed_range(&f, right as u32, right as u32 + 1));
    }

    #[test]
    fn list_length_decodes_the_unsigned_count_after_the_service_guard() {
        use lumen_codegen::{interp::Env, InstData};
        let mut f = Function::new("list_count", Signature::new(vec![Type::I64], vec![Type::I64]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let view = b.block_params(entry)[0];
        let slow = b.create_block();
        let n = direct_count(&mut b, view, slow);
        b.ret(&[n]);
        b.switch_to_block(slow);
        let miss = b.iconst(Type::I64, -1);
        b.ret(&[miss]);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        assert!(super::super::regions::length_loads(&f).is_empty());
        assert!(matches!(f.def_of(n), Some(InstData::Convert { op: ConvOp::Uext, .. })));
        let mut env = BufferEnv { mem: vec![0; std::mem::size_of::<abi::Direct>()] };
        for count in [0, 1, 2, 1 << 31, u32::MAX] {
            env.store(std::mem::offset_of!(abi::Direct, count) as u64, 4, u64::from(count));
            assert_eq!(run(&f, &mut env, &[0]).unwrap(), [u64::from(count).wrapping_sub(1)]);
        }
    }

    #[test]
    fn a_table_ends_where_its_view_counts_all_its_elements() {
        use lumen_codegen::interp::Env;
        use std::mem::offset_of;
        let mut f = Function::new("cursor_tests", Signature::new(vec![Type::I64, Type::I64], vec![Type::I32]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let (view, index) = (b.block_params(entry)[0], b.block_params(entry)[1]);
        let exhausted = exhausted_items(&mut b, view, index);
        b.ret(&[exhausted]);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let mut env = BufferEnv { mem: vec![0; std::mem::size_of::<abi::Direct>()] };
        let mut check = |count, index| {
            env.store(offset_of!(abi::Direct, count) as u64, 4, count);
            run(&f, &mut env, &[0, index]).unwrap()
        };
        assert_eq!([(5, 3), (5, 4), (2, 7)].map(|(count, index)| check(count, index)), [[0], [1], [1]]);
        for ambiguous in [0, 1, u64::from(u32::MAX)] { assert_eq!(check(ambiguous, u64::MAX), [0]); }
    }

    #[test]
    fn only_a_marked_live_iterator_has_an_object_to_step_through() {
        use lumen_codegen::interp::Env;
        let mut f = Function::new("item_object", Signature::new(vec![Type::I64], vec![Type::I64]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let base = b.block_params(entry)[0];
        let slow = b.create_block();
        let object = item_object(&mut b, base, 1, slow);
        b.ret(&[object]);
        b.switch_to_block(slow);
        let miss = b.iconst(Type::I64, 0);
        b.ret(&[miss]);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let mut env = BufferEnv { mem: vec![0; 128] };
        let offset = u64::from(abi::WORD_BYTES);
        for (tag, aux) in [(abi::NIL, abi::FRAME_ITEMS), (abi::REF, 0), (abi::HOLE, 0), (abi::TEXT, abi::FRAME_ITEMS)] {
            env.store(offset, 4, u64::from(tag));
            env.store(offset + 4, 4, u64::from(aux));
            env.store(offset + 8, 8, 1024);
            assert_eq!(run(&f, &mut env, &[0]).unwrap(), [0]);
        }
        env.store(offset, 4, u64::from(abi::REF));
        env.store(offset + 4, 4, u64::from(abi::FRAME_ITEMS));
        assert_eq!(run(&f, &mut env, &[0]).unwrap(), [1024]);
    }

    #[test]
    fn declared_type_names_distinguish_integer_and_number_spellings() {
        let find = |tag, entries: &[(u8, u32)]| {
            abi::declared_type_name(abi::simple_type_kind(tag)?, tag, |kind| {
                entries.iter().find(|(k, _)| *k == kind).map(|(_, n)| *n)
            })
        };
        let names = [(abi::ON_NUMBER, 4), (abi::ON_INTEGER, 5), (abi::ON_FUNCTION, 6), (abi::NAME_NATIVE, 7)];
        for tag in [abi::INT, abi::NUM, abi::INT32, abi::FLOAT32] {
            assert_eq!(find(tag, &names[..1]), Some(4));
            assert_eq!(find(tag, &names), Some(if matches!(tag, abi::INT | abi::INT32) { 5 } else { 4 }));
        }
        assert_eq!(find(abi::NATIVE, &names), Some(7));
        for tag in [abi::BIG_UINT, abi::REF, abi::TEXT] { assert_eq!(find(tag, &names), None); }
    }

    #[test]
    fn scalar_copies_preserve_aux_and_payload_in_both_directions() {
        let mut f = Function::new("words", Signature::new(vec![Type::I64, Type::I64], vec![]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let (base, at) = (b.block_params(entry)[0], b.block_params(entry)[1]);
        let stride = abi::WORD_BYTES as i32;
        copy_word(&mut b, at, 0, base, stride);
        copy_word(&mut b, base, stride, base, 2 * stride);
        b.ret(&[]);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let width = stride as usize;
        for (tag, aux, bits) in [
            (abi::SHORT, (17u32 << abi::TEXT_NAME_SHIFT) | 2, 0x2100_0000_0000_0078u64),
            (abi::NUM, 0, (-0.0_f64).to_bits()),
            (abi::NUM, 0, 0x7ff8_0000_0000_1234),
        ] {
            let mut env = BufferEnv { mem: vec![0; 4 * width] };
            let word = [tag.to_le_bytes().as_slice(), &aux.to_le_bytes(), &bits.to_le_bytes()].concat();
            env.mem[3 * width..].copy_from_slice(&word);
            run(&f, &mut env, &[0, 3 * u64::from(abi::WORD_BYTES)]).unwrap();
            assert_eq!(env.mem[..width], vec![0; width]);
            for i in 1..4 { assert_eq!(env.mem[i * width..(i + 1) * width], word); }
        }
    }

    #[test]
    fn dispatch_selects_normal_raised_and_unknown_continuations() {
        for count in [0, 1, 2, 80] {
            let mut f = Function::new("resume", Signature::new(vec![Type::I32], vec![Type::I32]));
            let mut b = FunctionBuilder::new(&mut f);
            let entry = b.create_entry_block();
            let at = b.block_params(entry)[0];
            let first = b.create_block();
            let resumes: Vec<_> = (0..count).map(|i| {
                (b.create_block(), (i % 2 == 0).then(|| b.create_block()))
            }).collect();
            dispatch(&mut b, at, first, &resumes);
            let mut results = vec![(first, 0)];
            for (i, (resume, raised)) in resumes.into_iter().enumerate() {
                let id = i as u32 + 1;
                results.push((resume, id));
                if let Some(handler) = raised { results.push((handler, id | RAISED)); }
            }
            for (block, id) in results {
                b.switch_to_block(block);
                let value = b.iconst(Type::I32, i64::from(id as i32));
                b.ret(&[value]);
            }
            b.finish();
            lumen_codegen::verify::verify(&f).unwrap();
            for id in (0..=count + 1).chain([i32::MAX as u32]) {
                for bit in [0, RAISED] {
                    let input = id | bit;
                    let want = if id <= count && (bit == 0 || id % 2 == 1) { input } else { 0 };
                    let actual = run(&f, &mut BufferEnv { mem: vec![] }, &[u64::from(input)]).unwrap();
                    assert_eq!(actual, [u64::from(want)], "count {count}, id {input}");
                }
            }
        }
    }
}
