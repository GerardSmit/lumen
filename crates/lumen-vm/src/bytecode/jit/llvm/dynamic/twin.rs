//! Numeric twins: second bodies for functions that only compute with numbers and call
//! each other. A twin keeps its values in machine registers and calls other twins
//! directly. A leaf may stage a scalar global in a register until successful
//! return. Nothing observable changes before then, so on overflow, division
//! by zero or deep recursion its caller can repeat the general body.
mod inputs;
mod kept;
mod records;
use super::body::borrowed;
mod streams;
pub(super) use records::{Argument, Derived, Pack};
pub(super) use streams::{Callback, Operation, Stream};

use super::body::typed::{writes, written, Elements, Policy, Typed, Undo};
use super::body::Plan;
use super::whole::{self, Range, Whole};
use super::big;
use super::native;
use super::program::{function_flags, Build, Refs};
use crate::aot_abi::dynamic::{self as abi, Intrinsic, Rules};
use crate::bytecode::jit::emit;
use crate::bytecode::{ArithOp, CmpOp};
use crate::ir::{self, infer, successors, Capture, Const, Flow, Function as Unit, Number, Op, Operand, Results};
use crate::ir::scalars::instances;
use lumen_codegen::{
    BinaryOp as Bin, Block, CheckedOp, ConvOp, FloatCC, FuncRef, Function, FunctionBuilder, IntCC, MemKind, Signature, Type,
    UnaryOp, Value, Variable,
};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

const TWIN: u32 = (1 << 27) + 0x40_0000;
/// Whether the local function `id` is a twin.
#[cfg(test)]
pub(crate) fn is_twin(id: u32) -> bool { (TWIN..TWIN + 0x10_0000).contains(&id) }
const FAILURES: u32 = (1 << 26) + 0x20_0000;
/// The state module of the failure counters.
const COUNTERS: u32 = 0xd1;
/// Nested direct calls before a twin gives up, which bounds its native stack.
pub(super) const DEPTH: u32 = 400;
/// Through how many different twins calls can nest before one of them looks at the depth.
const MOST_UNCOUNTED: usize = 64;
/// After repeated bailouts, wait before trying this variant again.
/// A single cold shape cannot permanently disable a shared function.
pub(super) const ATTEMPTS: u32 = 16;
const RETRY_AFTER: u32 = 64;

/// Zero is the common case. A cooling variant spends one tick, a
/// successful variant forgets prior failures. A failed trial below
/// writes its new count using the value from before the call.
pub(super) fn attempt(b: &mut FunctionBuilder<'_>, counter: Value, count: Value, slow: Block) {
    let (ready, tick) = (b.create_block(), b.create_block());
    let zero = b.iconst(Type::I32, 0);
    let warm = b.icmp(IntCC::Eq, count, zero);
    b.brif(warm, ready, &[], tick, &[]);
    b.switch_to_block(tick);
    let limit = b.iconst(Type::I32, i64::from(ATTEMPTS));
    let try_now = b.icmp(IntCC::Ult, count, limit);
    let one = b.iconst(Type::I32, 1);
    let next = b.binary(Bin::Isub, count, one);
    let reset = b.select(try_now, zero, next);
    b.store(MemKind::I32, counter, reset, 0);
    b.brif(try_now, ready, &[], slow, &[]);
    b.switch_to_block(ready);
}

pub(super) fn failed(b: &mut FunctionBuilder<'_>, counter: Value, count: Value) {
    let one = b.iconst(Type::I32, 1);
    let more = b.binary(Bin::Iadd, count, one);
    let limit = b.iconst(Type::I32, i64::from(ATTEMPTS));
    let pause = b.iconst(Type::I32, i64::from(ATTEMPTS - 1 + RETRY_AFTER));
    let last = b.icmp(IntCC::Eq, more, limit);
    let next = b.select(last, pause, more);
    b.store(MemKind::I32, counter, next, 0);
}
// Rejected root guesses consume entries too. Reserve room for calls
// discovered inside the candidate bodies even in a bundled module.
fn twin_budget(units: usize) -> usize { units.saturating_mul(2).clamp(512, 8192) }
const MAX_PER_UNIT: u8 = 6;
/// How far from an element read its first use can be.
const MOST_BETWEEN: usize = 24;
/// Through how many calls the first use of a value is looked for.
const MOST_CALLS: usize = 3;
/// The operations of a straight body, elements and calls twice, from which on its entry tries the twin.
const REPAYS: u32 = 5;
const MAX_ARGS: usize = 12;

/// What a call of `f` computes, roughly: anything that repeats or allocates counts as enough.
fn work(f: &Unit) -> u32 {
    f.code.iter().enumerate().map(|(pc, i)| match i.op {
        _ if i.op.target().is_some_and(|to| to <= pc) => REPAYS,
        Op::New { kind: abi::OBJECT, .. } => REPAYS,
        Op::GetIndex { .. } | Op::Call { .. } => 2,
        Op::Binary { .. } | Op::Compare { .. } | Op::BranchCompare { .. } | Op::Increment { .. } | Op::Negate { .. } | Op::Library { .. } => 1,
        _ => 0,
    }).sum()
}

/// Whether the general body of `f` tries its twin before it runs. It has to repay the checks: a caller that
/// knows the function has made them already, one that does not went through the entry without an activation,
/// and a short body is as fast as its twin.
pub(super) fn computes(f: &Unit) -> bool { work(f) >= REPAYS }

/// Registers at and above this number stand for what a cell made at `number - CELL` holds.
const CELL: u32 = 1 << 20;
/// Where [`Sites`] keeps the twin a function's own general body tries first. No instruction is there.
pub(super) const ENTRY: usize = usize::MAX;
/// A private SSA variable, outside the activation's register namespace.
const STAGED: u32 = u32::MAX;

/// A leaf can borrow one writable, tagged word until its successful
/// return. Global names become pool indices at the calling site.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Location<T> {
    Global(T),
    Capture(u32),
}

/// What is known about a register. A register without an entry holds any value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Kind {
    Num, Int, Int32, Big, Bool, Nil, Func(u32), Cell(usize),
    /// The function a method lookup is expected to find, which the call verifies.
    Method(u32),
    /// A record parameter or a captured cell of this exact outer call.
    Record(u32),
    /// Address of a word in a still-owned register or ordinary table.
    /// No guest value has this tag. Returning or storing it is forbidden.
    Borrowed,
    /// A borrowed callback argument used as a property key. A guarded
    /// read must establish that it is an actual named constant.
    KeyWord,
    /// As above, with each field read guarded as a double.
    NumericFields,
    /// Word of an immutable input whose length and backing are checked at entry.
    Sequence(u64),
    Outer(u32),
    /// A borrowed, validated PackedView address. It has a machine type
    /// but no result tag, so it can never escape back into the guest.
    Packed,
    /// A library lookup whose result was verified as unbound MapGet.
    MapGet,
    /// A packed view still owned by an identity map. A pure child can
    /// return this pointer to its parent, never to the ordinary frame.
    PackedHit,
    /// A captured function, whose actual unbound identity the outer call
    /// will check against a call site of the enclosing body.
    Child { unit: u32, index: u32 },
    /// A named function is a prediction even with just one static assignment.
    /// Look up the current cell at entry and guard it like a captured callee.
    Global { unit: u32, load: usize },
    /// Index in the library declarations, checked through the current global cell.
    Namespace(u32),
    /// A primitive function with an exact identity guard on the enclosing call.
    Native(u32),
    /// The answer that the library is as declared, which the enclosing call makes sure of. It is true.
    Intact,
    /// A literal key named by this unit's defining instruction.
    Name(usize),
    /// A fresh object with a fixed, numeric, unobservable layout.
    Fields { layout: u32, width: u8 },
    /// Something that is not a number.
    Object,
}

impl Kind {
    pub(super) fn borrowed(self) -> bool { matches!(self, Self::Borrowed | Self::NumericFields | Self::KeyWord | Self::Sequence(_)) }
    /// The kind that holds values of a type of the IR.
    fn of(t: ir::Type) -> Option<Self> {
        Some(match t {
            ir::Type::Num => Self::Num,
            ir::Type::Int => Self::Int,
            ir::Type::Int32 => Self::Int32,
            ir::Type::Bool => Self::Bool,
            _ => return None,
        })
    }
    /// The type of the IR for values of this kind.
    fn number(self) -> Option<ir::Type> {
        Some(match self {
            Self::Num => ir::Type::Num,
            Self::Int => ir::Type::Int,
            Self::Int32 => ir::Type::Int32,
            Self::Bool => ir::Type::Bool,
            _ => return None,
        })
    }
    pub(super) fn ty(self) -> Option<Type> {
        Some(match self {
            Self::Packed | Self::PackedHit | Self::Borrowed | Self::NumericFields | Self::KeyWord | Self::Sequence(_) => Type::I64,
            Self::Num => Type::F64,
            Self::Int | Self::Big => Type::I64,
            Self::Int32 | Self::Bool => Type::I32,
            _ => return None,
        })
    }
    pub(super) fn tag(self) -> Option<u32> {
        Some(match self {
            Self::Num => abi::NUM,
            Self::Int => abi::INT,
            Self::Big => abi::BIG_UINT,
            Self::Int32 => abi::INT32,
            Self::Bool => abi::BOOL,
            Self::Nil => abi::NIL,
            _ => return None,
        })
    }
}

pub(super) type Regs = BTreeMap<u32, Kind>;

#[derive(Clone, Debug)]
pub(super) enum Rhs { Reg(u32), Const(Const) }

/// What an instruction means to the analysis.
#[derive(Clone, Debug)]
pub(super) enum Act {
    Set(u32, Const),
    Clear { first: u32, count: u32 },
    Copy(u32, u32),
    Func(u32, u32),
    /// The function that runs.
    Itself(u32),
    Arith(ir::Arith, u32, u32, Rhs),
    Cmp(CmpOp, u32, u32, u32),
    Truth { dst: u32, src: u32, negate: bool },
    Neg(u32, u32),
    Invert(u32, u32),
    /// Increment whose width must come from the operand on this path.
    Step(u32, u32, i32),
    Index { on: u32, key: u32, value: u32, store: bool },
    /// `R(0) = R(1)` as another kind of number, with the overflow mode of the service.
    Convert(u32, u32, Kind, u32),
    /// The field `name` of `on`, and a copy of `on` in `receiver`.
    Lookup { dst: u32, on: u32, receiver: Option<u32>, name: Vec<u8> },
    Args { first: u32, count: u32 },
    /// The number of arguments after the parameters.
    Extras(u32, Kind),
    /// Whether the library is as declared, see [`Op::Intact`].
    Intact(u32),
    Global(u32, Vec<u8>),
    Upvalue(u32, u32),
    Call { at: u32, args: Vec<u32>, receiver: Option<u32>, want: u32 },
    /// A library function that registers compute for the right kinds of arguments, see [`native::computes`].
    Library { dst: u32, id: Intrinsic, args: Vec<u32> },
    /// Does what a call would, or nothing and continues at `to`, see [`Op::Attempt`]. A twin always takes that
    /// way, where it knows the call.
    Attempt { dst: u32, reads: Vec<u32>, result: Option<Kind>, to: usize },
    Goto(usize),
    If { test: u32, when: bool, to: usize },
    IfNil { test: u32, when: bool, to: usize },
    IfCmp { op: CmpOp, x: u32, y: u32, when: bool, to: usize },
    ForPrep(u32, usize),
    ForLoop(u32, usize),
    Return(Option<u32>),
    /// Leaves the function with these registers. A twin returns to the general body for it.
    Leave(Vec<u32>),
    Nop,
    /// Records the source line for error reports.
    Line,
    /// A new cell in the first register holding the value of the second.
    NewCell(u32, u32),
    SetCell(u32, u32),
    GetCell(u32, u32),
    /// Store into an upvalue from a register.
    SetUpvalue(u32, u32),
    StoreGlobal(Vec<u8>, u32),
    /// The closure in `closure` captures the cell in `from`, or the upvalue `from` (`outer`).
    Capture { closure: u32, index: u32, from: u32, outer: bool },
    /// Reads and writes these registers and can run any function of the program. The
    /// written values are of the kind `result` when it is known.
    /// When `pure`, running it again changes nothing but the written registers.
    Effect { reads: Vec<u32>, writes: Vec<u32>, result: Option<Kind>, pure: bool },
    /// Can read and write every register.
    Unknown,
}

/// A twin: the function and what is known about every argument it is called with.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    unit: u32,
    args: Vec<Option<Kind>>,
    /// Only the outer call has a tagged activation to project inputs from.
    project: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outcome { Pending, Returns(Kind), Rejected }

/// A call site that can use a twin.
#[derive(Clone, Debug)]
pub(super) struct Site {
    pub id: u32,
    /// The counter of the twin's failed calls.
    pub failures: u32,
    /// The twin always returns a result, so nothing counts its failures.
    pub sure: bool,
    /// The argument registers the twin reads, with the kind each must have.
    pub args: Vec<(u32, Kind)>,
    pub result: Kind,
    pub want: u32,
    /// The function that runs calls its own twin with its parameters, see [`ENTRY`].
    pub entry: bool,
    /// Proofs for a private scalar copy. Only its own entry can use it.
    pub instances: Option<instances::Guards>,
    /// The function the callee must be, when that is only expected.
    pub verify: Option<u32>,
    /// The actual receiver is an argument only for an unbound method body.
    pub passes: bool,
    /// Global constants and GetCalled sites with their expected intrinsic ids.
    pub library: Vec<LibraryGuard>,
    pub staged: Option<(Location<u32>, Kind)>,
    pub inputs: Vec<Input>,
    pub children: Vec<ChildGuard>,
    pub unpack: Option<records::Unpack>,
    /// Nonempty only for a fresh escaping result with immediate keys.
    pub materialize: Vec<u32>,
    pub pack: Option<records::Pack>,
}

impl Site {
    pub(super) fn tracks_failures(&self) -> bool {
        !self.sure || self.unpack.is_some() || self.instances.is_some()
    }

    /// Only a complete activation can resume in the middle of its body.
    pub(super) fn exit(&self) -> Option<instances::Exit> { self.instances.as_ref()?.exit }

    pub(super) fn receiver_columns(&self) -> &[instances::Column] {
        self.instances.as_ref().and_then(|g| g.receiver.as_ref()).map_or(&[], |r| r.columns.as_slice())
    }

    pub(super) fn continuation(&self) -> Option<usize> {
        self.unpack.as_ref().map(|u| u.next).or_else(|| self.pack.as_ref().map(|p| p.next))
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Input {
    Global { name: u32, kind: Kind },
    Field { on: u32, site: u32 },
    Length { on: u32, site: u32 },
    Capture { child: Option<u32>, index: u32, by_value: bool, kind: Kind },
}

impl Input {
    pub(super) fn kind(&self) -> Kind {
        match self { Self::Capture { kind, .. } | Self::Global { kind, .. } => *kind, _ => Kind::Num }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Source {
    Capture { parent: Option<u32>, index: u32, by_value: bool },
    Global(u32),
}

#[derive(Clone, Debug)]
pub(super) struct ChildGuard {
    pub source: Source,
    pub unit: u32,
}

#[derive(Clone, Debug)]
pub(super) struct LibraryGuard {
    pub name: u32,
    pub fields: Vec<(u32, u32)>,
    pub hooks: Vec<(u32, u32)>,
}

/// Stands for a namespace in [`LibraryGuard::name`] and in [`Reads`]: all of the library is as declared.
pub(super) const INTACT: u32 = u32::MAX;

/// None denotes calling the library object itself. Even the empty
/// property name must remain distinct from that operation.
type Reads = BTreeMap<u32, BTreeMap<(u128, Option<Vec<u8>>), (u32, usize, u32)>>;

/// (unit, load PC) to expected function. Every elided global
/// load must have a witness even if its value is unused along one path.
type Globals = BTreeMap<(u32, usize), Option<u32>>;

/// Nested numeric calls are effect-free. A leaf that commits a staged
/// scalar or packed stores is only callable by an ordinary body.
/// A caller can check all mutable
/// library reads once, including reads by recursive or nested callees.
#[derive(Default)]
struct Dependencies {
    /// The body can give up.
    fails: bool,
    logs_stores: bool,
    staged: Option<(Location<Vec<u8>>, Kind)>,
    reads: Reads,
    globals: Globals,
    inputs: Vec<inputs::Read>,
    children: Vec<inputs::Child>,
    callees: BTreeSet<usize>,
}

fn requirements(all: &[Dependencies], root: usize) -> (Reads, Globals) {
    let mut globals = Globals::new();
    let (mut work, mut seen, mut reads) = (vec![root], BTreeSet::new(), Reads::new());
    while let Some(n) = work.pop() {
        if !seen.insert(n) { continue; }
        work.extend(&all[n].callees);
        globals.extend(all[n].globals.iter().map(|(&at, &entry)| (at, entry)));
        for (&global, fields) in &all[n].reads {
            let at = reads.entry(global).or_default();
            for (name, &site) in fields { at.entry(name.clone()).or_insert(site); }
        }
    }
    (reads, globals)
}

fn passes(m: &ir::Module, caller: u32, pc: usize, target: u32) -> bool {
    m.functions[target as usize].traits.method
        && matches!(m.functions[caller as usize].code[pc].op, Op::Call { receiver: Some(_), .. })
}

/// Resolve the same transitive guards for ordinary calls and scans.
/// No library or child call can be hoisted on a spelling alone.
fn guards(
    build: &mut Build<'_>, n: usize, checks: &[Dependencies], values: &[BTreeSet<u32>],
) -> Option<(Vec<ChildGuard>, Vec<LibraryGuard>)> {
    let m = build.ir;
    let mut children: Vec<_> = checks[n].children.iter().map(|child| ChildGuard {
        source: Source::Capture {
            parent: child.parent, index: child.index,
            by_value: values[child.caller as usize].contains(&child.index),
        },
        unit: child.unit,
    }).collect();
    let (reads, globals) = requirements(checks, n);
    for ((caller, load), target) in globals {
        let unit = target?;
        let Op::GetGlobal { name, .. } = &m.functions[caller as usize].code[load].op else { return None };
        children.push(ChildGuard {
            source: Source::Global(build.pool.add(name)), unit,
        });
    }
    let library = reads.into_iter().map(|(global, entries)| {
        if global == INTACT { return LibraryGuard { name: INTACT, fields: Vec::new(), hooks: Vec::new() }; }
        let name = build.pool.add(&Const::text(&m.library.globals[global as usize].0));
        let (mut fields, mut hooks) = (Vec::new(), Vec::new());
        for ((_, key), (unit, pc, id)) in entries {
            if key.is_some() { fields.push((build.field_site(unit, pc), id)); }
            else { hooks.push((build.call_site(unit, pc), id)); }
        }
        LibraryGuard { name, fields, hooks }
    }).collect();
    Some((children, library))
}

/// What a caller of twin `n` reads and checks besides the arguments themselves.
struct Needs {
    inputs: Vec<Input>,
    children: Vec<ChildGuard>,
    library: Vec<LibraryGuard>,
    staged: Option<(Location<u32>, Kind)>,
    /// Never dereference a closure environment based on a name or an
    /// argument tag. The actual closure must certify the correct unit.
    closure: bool,
}

impl Needs {
    fn of(
        build: &mut Build<'_>, n: usize, key: &Key, from: &[u32], checks: &[Dependencies], values: &[BTreeSet<u32>],
    ) -> Option<Self> {
        let inputs: Vec<_> = checks[n].inputs.iter().map(|read| {
            read.bind(from, |pc| match &build.ir.functions[key.unit as usize].code[pc].op {
                Op::GetGlobal { name, .. } => build.pool.add(name),
                _ => build.field_site(key.unit, pc),
            })
        }).collect();
        let (children, library) = guards(build, n, checks, values)?;
        let staged = checks[n].staged.as_ref().map(|(target, k)| {
            let at = match target {
                Location::Global(name) => Location::Global(build.pool.add(&Const::Text(name.clone()))),
                Location::Capture(i) => Location::Capture(*i),
            };
            (at, *k)
        });
        let closure = checks[n].logs_stores || staged.is_some() || !children.is_empty()
            || inputs.iter().any(|i| matches!(i, Input::Capture { .. })) || key.args.iter().flatten().any(|k| k.borrowed());
        Some(Self { inputs, children, library, staged, closure })
    }
}

/// The operations of every instruction.
pub(super) type Acts = BTreeMap<usize, Vec<Act>>;
/// `(unit, pc)` to call site.
pub(super) type Sites = BTreeMap<(u32, usize), Site>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Dispatch { Function, Conversion, TextUnit }

/// A primitive call with checked inputs. Its slow edge starts before
/// argument copies or at the original namespace load.
#[derive(Clone, Debug)]
pub(super) struct NumericCall {
    pub pack: records::Pack,
    pub args: Vec<u32>,
    pub id: u32,
    pub result: Kind,
    pub dispatch: Dispatch,
    pub expression: Option<records::Expression>,
}

impl NumericCall {
    fn plans(
        a: &Analysis<'_>, u: u32, ends: &ir::live::Ends, clean: &ir::live::Clean,
    ) -> BTreeMap<usize, Self> {
        let f = a.unit(u);
        let mut plans = BTreeMap::new();
        let conversions = inputs::called(f, inputs::Origin::Global).into_iter().filter_map(|(pc, load)| {
            let Op::GetGlobal { name: Const::Text(name), .. } = &f.code[load as usize].op else { return None };
            let g = namespace(a.ir, name)?;
            let ir::Global::Callable { call: id @ (Intrinsic::NumberOf | Intrinsic::ToNumber), .. }
                = &a.ir.library.globals[g as usize].1 else { return None };
            Some((pc, (*id as u32, Dispatch::Conversion)))
        });
        for (pc, (id, dispatch)) in inputs::library_calls(a, u).into_iter().chain(conversions) {
            let Op::Call { args, .. } = &f.code[pc].op else { continue };
            let rules = a.ir.rules_at(f, pc);
            let from: Vec<_> = args.regs.iter().map(|&r| r as u32).collect();
            let result = if dispatch == Dispatch::TextUnit {
                if from.len() != 1 || rules.index() != crate::aot_abi::ZERO_BASED { continue; }
                if rules.has(Rules::DOUBLE_NUMBERS) { Kind::Num } else { Kind::Int }
            } else if dispatch == Dispatch::Conversion {
                if from.len() != 1 || !rules.has(Rules::COERCES_TO_NUMBER) || !rules.has(Rules::DOUBLE_NUMBERS)
                    || rules.has(Rules::FIELD_ROLES) { continue; }
                Kind::Num
            } else {
                let kinds = from.iter().map(|&r| (r, Kind::Num)).collect();
                let Some(k @ (Kind::Num | Kind::Bool | Kind::Int32)) = native::result(id, rules, &kinds, &from, 2) else { continue };
                k
            };
            let Some((mut pack, args)) = records::Pack::copies(a.ir, f, pc, &from, true, ends, clean) else { continue };
            if pack.capture.is_some() { continue; }
            if dispatch == Dispatch::TextUnit && (pack.nil_receiver || pack.receiver.is_none()) { continue; }
            pack.forward_result(a.ir, f, ends, clean);
            let plan = Self { pack, args, id, result, dispatch, expression: None };
            if dispatch == Dispatch::Function {
                // Keep the call-only version for a different entry edge
                // and for arguments that need ordinary evaluation.
                let mut whole = plan.clone();
                if let Some(e) = records::Expression::plan(a, u, id, &mut whole.pack, &whole.args, ends, clean) {
                    whole.expression = Some(e);
                    plans.insert(whole.pack.start, whole);
                }
            }
            plans.insert(plan.pack.start, plan);
        }
        plans
    }

    pub(super) fn compute(
        &self, b: &mut FunctionBuilder<'_>, build: &mut Build<'_>, refs: &mut Refs,
        rules: Rules, values: &[(Value, Kind)], bail: Block,
    ) -> Result<Value, String> {
        let mut vars = Vars::new();
        let mut n = Numbers { b, vars: &mut vars, whole: None, bail, rules };
        n.primitive_value(self.id, self.result, values, Some(build), refs)
    }
}

type CellSite = (u32, usize);

struct Analysis<'a> {
    ir: &'a ir::Module,
    flows: &'a [Flow],
    /// Image flags and parameter count of each function.
    facts: Vec<(u32, usize)>,
    acts: Vec<Acts>,
    /// For units with conditional stores, the instructions from which
    /// control can reach a return without executing such a store.
    returning: Vec<Vec<bool>>,
    store_args: Vec<Vec<usize>>,
    /// Indexed reads for which only a branch observes the value.
    truth_items: BTreeSet<(u32, usize)>,
    parameters: Vec<BTreeMap<u32, Kind>>,
    read: Vec<[bool; MAX_ARGS]>,
    records: Vec<BTreeMap<u32, Kind>>,
    indexed_globals: Vec<BTreeMap<Vec<u8>, usize>>,
    values: Vec<BTreeSet<u32>>,
    /// The statics that each function reads. Those are like captured cells whose numbers have [`ir::STATIC`].
    statics: Vec<BTreeSet<u32>>,
    staged: Vec<Option<(Location<Vec<u8>>, Kind)>>,
    packed: bool,
    globals: BTreeMap<Vec<u8>, u32>,
    upvalues: BTreeMap<(u32, u32), u32>,
    /// A unique observed closure is useful even for a mutable cell, but
    /// only after checking the actual callee against the retained call site.
    candidates: BTreeMap<(u32, u32), u32>,
    locals: BTreeMap<CellSite, u32>,
    // Hints for an ordinary caller. A numeric body cannot rely on its
    // arguments containing these closures without a nested call guard.
    callbacks: BTreeMap<u32, Regs>,
    /// The only function of each name.
    methods: BTreeMap<Vec<u8>, u32>,
    /// Cells that only ever hold one function.
    stable: BTreeSet<CellSite>,
    layouts: Vec<records::Layout<'a>>,
    twins: Vec<(Key, Outcome)>,
    attempts: Vec<u8>,
    limited: usize,
    index: BTreeMap<Key, usize>,
    /// Forward only the inputs of a settled child signature. Changes
    /// propagate to its callers alongside the result kind.
    environments: BTreeMap<Key, inputs::Inputs>,
    /// Which twin may call which, by their places in `twins`.
    calls: BTreeSet<(usize, usize)>,
    /// Twins that do not look at the depth: every cycle of calls passes through another one.
    uncounted: BTreeSet<usize>,
    /// Twins with a body that never gives up.
    sure: BTreeSet<usize>,
}

struct Known {
    states: BTreeMap<usize, Regs>,
    /// Exits to the unchanged caller before any visible write.
    restart: BTreeSet<usize>,
    returns: Outcome,
    inputs: inputs::Inputs,
    /// Nil paths that join a borrowed word use the module's actual nil
    /// constant. No machine null pointer represents a guest value.
    nil_words: BTreeSet<u32>,
}

impl Known {
    /// A taken short-circuit edge can skip another identical boolean
    /// test. In particular a later false edge then has a dominating
    /// checked load. Never jump over a conversion, store or a cold exit.
    fn taken(&self, unit: &Unit, test: u32, when: bool, mut to: usize) -> usize {
        // Bound compile time on long chains. A forward jump always
        // ends at an original block boundary, including the bailout.
        for _ in 0..16 {
            if self.states.get(&to).and_then(|r| r.get(&test)) != Some(&Kind::Bool) { break; }
            let Op::Branch { test: other, when: sense, to: next } = unit.code[to].op else { break };
            if other != test as usize || sense != when || next <= to { break; }
            to = next;
        }
        to
    }

    /// The actual taken edges matter for dominance. A boolean shortcut
    /// can remove the last jump into a sequence of field comparisons.
    fn taken_edges(&self, unit: &Unit) -> BTreeMap<usize, usize> {
        self.states.iter().filter_map(|(&pc, regs)| {
            let op = &unit.code[pc].op;
            let to = match op {
                Op::Branch { test, when, to } if regs.get(&(*test as u32)) == Some(&Kind::Bool) =>
                    self.taken(unit, *test as u32, *when, *to),
                _ => op.target()?,
            };
            Some((pc, to))
        }).collect()
    }
}

/// The integer that the operation `n` of an instruction makes. A check for it leaves before the instruction, so
/// nothing may have been written until then.
fn whole_made(acts: &[Act], n: usize, whole: &Whole) -> Option<(u32, Range)> {
    let made = whole::made(&acts[n], whole)?;
    let first = || acts[..n].iter().all(|act| writes(act).is_some_and(|w| w.is_empty()));
    (Range::ALL.holds(made.1) || first()).then_some(made)
}

/// The numbers before each instruction that are integers, where a loop gains from having them as such. `given` are the
/// integers that an instruction reads from elsewhere.
fn whole_numbers(
    f: &ir::Function, flow: &Known, ways: &[(usize, usize)], acts: impl Fn(usize) -> Vec<Act>, rules: impl Fn(usize) -> Rules,
    given: &BTreeMap<usize, (u32, Range)>,
) -> Option<BTreeMap<usize, Whole>> {
    let loops: Vec<(usize, usize)> = ways.iter().copied().filter(|(from, to)| to <= from).collect();
    if loops.is_empty() { return None; }
    // What a loop makes an integer in every turn was nearly always one before, unless a constant says otherwise. The
    // way there looks at it, which only one that nothing else shares can do.
    let several: BTreeSet<usize> = ways.iter().zip(ways.iter().skip(1)).filter(|(a, b)| a.0 == b.0 && a.1 != b.1).map(|(a, _)| a.0).collect();
    let shared: BTreeSet<usize> = ways.iter().filter(|(from, to)| to > from && several.contains(from)).map(|&(_, to)| to).collect();
    let heads: BTreeSet<usize> = loops.iter().map(|&(_, head)| head).collect();
    let odd = whole::odd(&f.code);
    let may = |to: usize, r: u32| !shared.contains(&to) && !odd.contains(&r) && flow.states[&to].get(&r) == Some(&Kind::Num);
    let acts: BTreeMap<usize, Vec<Act>> = flow.states.keys().map(|&pc| (pc, acts(pc))).collect();
    let made = |pc: usize, n: usize, whole: &Whole| match given.get(&pc) {
        Some(&given) if n + 1 == acts[&pc].len() => Some(given),
        _ => whole_made(&acts[&pc], n, whole),
    };
    let usual = |from: usize, to: usize| to <= from || !heads.contains(&to);
    let found = whole::solve_checking(0, ways, |from, to| to <= from, usual, may, |from, to, before| {
        let mut whole = before.clone();
        for (n, act) in acts[&from].iter().enumerate() {
            let result = made(from, n, &whole).and_then(whole::checked);
            whole.after(act, result);
            if !whole.passes(act, from + 1, to, rules(from)) { return None; }
        }
        whole.retain(|r| flow.states[&to].get(r) == Some(&Kind::Num));
        Some(whole)
    });
    let gains = |pc: usize| found.get(&pc).is_some_and(|whole| acts[&pc].iter().any(|act| match act {
        Act::Index { key, .. } => whole.contains(key),
        Act::Arith(op, _, _, y) => whole::made(act, whole).is_some()
            && (matches!(y, Rhs::Reg(_)) || !matches!(op, ir::Arith::Add | ir::Arith::Sub)),
        _ => false,
    }));
    loops.iter().any(|&(end, head)| (head..=end).any(gains)).then_some(found)
}

/// A slot guard can survive a straight run of checks within a pure
/// scalar implementation. Only a nonzero, identical site can reuse it.
/// Site sharing already requires an unchanged receiver, name and rules.
fn preserves_field(op: &Op) -> bool {
    matches!(op, Op::Const { .. } | Op::Copy { .. } | Op::GetField { called: false, .. }
        | Op::Truth { .. } | Op::Compare { .. } | Op::Branch { .. } | Op::BranchCompare { .. })
}

/// Keep what both agree on. True when something was lost.
pub(super) fn join(into: &mut Regs, from: &Regs) -> bool {
    join_inputs(into, from, None)
}

fn join_inputs(into: &mut Regs, from: &Regs, mut nil_words: Option<&mut BTreeSet<u32>>) -> bool {
    let before = into.len();
    let mut widened = false;
    into.retain(|r, k| {
        let Some(&next) = from.get(r) else { return false };
        if *k == next { return true; }
        if let Some(words) = &mut nil_words {
            if matches!((*k, next), (Kind::Nil, Kind::Borrowed) | (Kind::Borrowed, Kind::Nil)) {
                words.insert(*r);
                widened |= *k == Kind::Nil;
                *k = Kind::Borrowed;
                return true;
            }
        }
        false
    });
    widened || into.len() != before
}

pub(super) fn put(regs: &mut Regs, r: u32, k: Option<Kind>) {
    match k { Some(k) => { regs.insert(r, k); } None => { regs.remove(&r); } }
}

fn only(values: &BTreeSet<Option<u32>>) -> Option<u32> {
    if values.len() == 1 { *values.first()? } else { None }
}

pub(super) fn const_kind(value: &Const) -> Option<Kind> {
    if matches!(value, Const::Nil) { return Some(Kind::Nil); }
    if big::literal(value).is_some() { return Some(Kind::Big); }
    infer::const_type(value).and_then(Kind::of)
}

pub(super) fn rhs_kind(regs: &Regs, rhs: &Rhs) -> Option<Kind> {
    match rhs { Rhs::Reg(r) => regs.get(r).copied(), Rhs::Const(k) => const_kind(k) }
}

pub(super) fn comparable(op: CmpOp, x: Option<Kind>, y: Option<Kind>) -> bool {
    if x == Some(Kind::Big) && y == x { return true; }
    match (x.and_then(Kind::number), y.and_then(Kind::number)) {
        (Some(x), Some(y)) => infer::comparable(op, x, y),
        _ => false,
    }
}

/// Preserve Strict versus coercing equality. Their primitive numeric
/// comparison opcode alone does not distinguish them.
fn text_test(op: &Op, regs: &Regs, x: u32, y: u32) -> Option<(u32, usize)> {
    if !matches!(op, Op::Compare { op: ir::Compare::Strict, .. }
        | Op::BranchCompare { op: ir::Compare::Strict, .. }) { return None; }
    match (regs.get(&x)?, regs.get(&y)?) {
        (Kind::Borrowed | Kind::Nil, Kind::Name(pc)) => Some((x, *pc)),
        (Kind::Name(pc), Kind::Borrowed | Kind::Nil) => Some((y, *pc)),
        _ => None,
    }
}

/// A borrowed word can supply a double at the first operation requiring
/// a number. Analysis and lowering must change the very same operands.
/// No coercion runs in a twin. A missing or non-numeric word fails the
/// whole call before a result, field, or escaped address is published.
fn numeric_reads(act: &Act, regs: &mut Regs, mut load: impl FnMut(u32)) {
    let numeric = match act {
        Act::Cmp(_, _, x, y) | Act::IfCmp { x, y, .. } =>
            ![x, y].iter().any(|r| matches!(regs.get(*r), Some(Kind::Name(_)))),
        Act::Call { at, .. } => matches!(regs.get(at), Some(Kind::Native(_))),
        _ => false,
    };
    let mut require = |r: u32| {
        if regs.get(&r) == Some(&Kind::Borrowed) {
            load(r);
            regs.insert(r, Kind::Num);
        }
    };
    match act {
        Act::Arith(_, _, x, y) => {
            require(*x);
            if let Rhs::Reg(y) = y { require(*y); }
        }
        Act::Neg(_, r) | Act::Step(_, r, _) | Act::Invert(_, r) | Act::Convert(_, r, ..)
        | Act::Index { key: r, store: false, .. } => require(*r),
        Act::Cmp(_, _, x, y) | Act::IfCmp { x, y, .. } if numeric => {
            require(*x);
            require(*y);
        }
        Act::Call { args, .. } if numeric => for &r in args { require(r); },
        Act::Library { args, .. } => for &r in args { require(r); },
        _ => {}
    }
}

/// At a numeric default expression, only the taken, nonempty edge
/// needs a type guard. The fallback still runs with the original word.
fn numeric_default(f: &Unit, pc: usize, r: u32, to: usize, regs: &Regs) -> bool {
    to == pc + 2 && regs.get(&r) == Some(&Kind::Borrowed)
        && matches!(f.code.get(pc + 1).map(|i| &i.op),
            Some(Op::Const { dst, value: Const::Num(_) }) if *dst as u32 == r)
}

/// The kind a counted loop in the three registers from `a` runs on.
pub(super) fn counter_kind(regs: &Regs, a: u32) -> Option<Kind> {
    let at = |r: u32| regs.get(&r).copied().and_then(Kind::number);
    infer::counter_type([at(a), at(a + 1), at(a + 2)]).and_then(Kind::of)
}

/// Whether registers can convert between these kinds.
pub(super) fn converts(from: Kind, to: Kind) -> bool {
    match (from.number(), to.number()) {
        (Some(from), Some(to)) => infer::converts(from, to),
        _ => false,
    }
}

/// What an operation on these operands produces, when registers can compute it.
pub(super) fn arith_kind(rules: Rules, op: ir::Arith, x: Kind, y: Kind) -> Option<Kind> {
    if x == Kind::Big && y == Kind::Big {
        return (rules.has(Rules::DISTINCT_BIGINTS) && big::supported(op)).then_some(Kind::Big);
    }
    if op == ir::Arith::Pow {
        return (x == Kind::Num && y == Kind::Num && !rules.has(Rules::ZERO_DIVISION_THROWS)).then_some(Kind::Num);
    }
    let (a, b) = (x.number()?, y.number()?);
    match op.number() {
        Some(op) => infer::arith_type(rules, op, a, b),
        None => infer::bitwise_type(rules, a, b),
    }.and_then(Kind::of)
}

pub(super) fn invert_kind(rules: Rules, input: Kind) -> Option<Kind> {
    infer::invert_type(rules, input.number()?).and_then(Kind::of)
}

/// Names only nominate a library. Compiled code must validate the
/// current global and the field's observed native identity at entry.
pub(super) fn namespace(m: &ir::Module, name: &[u8]) -> Option<u32> {
    if !cfg!(target_pointer_width = "64") { return None; }
    m.library.globals.iter().position(|(n, g)| n.as_bytes() == name
        && matches!(g, ir::Global::Library(_) | ir::Global::Callable { .. })).map(|n| n as u32)
}

pub(super) fn member(m: &ir::Module, f: &Unit, pc: usize, global: u32, name: &[u8]) -> Option<Intrinsic> {
    if !matches!(f.code[pc].op, Op::GetField { called: true, .. }) || m.rules_at(f, pc).has(Rules::FIELD_ROLES) {
        return None;
    }
    let fields = match &m.library.globals[global as usize].1 {
        ir::Global::Library(fields) | ir::Global::Callable { fields, .. } => fields,
        _ => return None,
    };
    let (_, ir::Global::Value(Const::Native(id))) = fields.iter().find(|(n, _)| n.as_bytes() == name)? else { return None };
    Some(*id)
}

pub(super) fn view_length(m: &ir::Module, f: &Unit, pc: usize) -> bool {
    let Op::GetField { name: Const::Text(name), called: false, .. } = &f.code[pc].op else { return false };
    m.library.properties.iter().any(|(kind, key, id)| *kind == abi::ON_TYPED
        && key.as_bytes() == name.as_slice() && *id == Intrinsic::Length)
}

fn sequence_length(m: &ir::Module, f: &Unit, pc: usize) -> bool {
    let Op::GetField { name: Const::Text(name), called: false, .. } = &f.code[pc].op else { return false };
    let rules = m.rules_at(f, pc);
    rules.has(Rules::DOUBLE_NUMBERS) && !rules.has(Rules::FIELD_ROLES) && view_length(m, f, pc)
        && m.library.properties.iter().any(|(kind, key, id)| *kind == abi::ON_LIST
            && key.as_bytes() == name.as_slice() && *id == Intrinsic::Length)
}

impl<'a> Analysis<'a> {
    fn new(ir: &'a ir::Module, flows: &'a [Flow], types: &[infer::Types]) -> Self {
        let facts = ir.functions.iter().map(|f| (function_flags(f), f.params)).collect();
        let (parameters, read) = ir.functions.iter().map(inputs::parameters).unzip();
        let mut a = Self {
            store_args: ir.functions.iter().map(Self::store_args).collect(),
            records: ir.functions.iter().map(|f| inputs::records(ir, f)).collect(),
            indexed_globals: ir.functions.iter().map(inputs::indexed_globals).collect(),
            values: ir.functions.iter().map(inputs::values).collect(),
            statics: ir.functions.iter().map(inputs::statics).collect(),
            ir, flows, facts, acts: vec![], returning: vec![], truth_items: BTreeSet::new(), parameters, read, packed: false,
            staged: ir.functions.iter().map(|f| inputs::staged(ir, f)).collect(),
            candidates: BTreeMap::new(), locals: BTreeMap::new(), callbacks: BTreeMap::new(),
            globals: BTreeMap::new(), upvalues: BTreeMap::new(), methods: BTreeMap::new(), stable: BTreeSet::new(),
            attempts: vec![0; ir.functions.len()], limited: 0,
            layouts: vec![], twins: vec![], index: BTreeMap::new(), environments: BTreeMap::new(),
            calls: BTreeSet::new(), uncounted: BTreeSet::new(), sure: BTreeSet::new(),
        };
        a.acts = ir.functions.iter().enumerate().map(|(u, f)| {
            (0..f.code.len()).map(|pc| (pc, a.decode(f, pc, &types[u]))).collect()
        }).collect();
        a.returning = ir.functions.iter().zip(&a.acts).map(|(f, acts)| Self::before_stores(f, acts)).collect();
        // Avoid emitting view dispatch in programs without typed-array constructors.
        let names: BTreeSet<_> = a.acts.iter().flat_map(|code| code.values().flatten()).filter_map(|act| match act {
            Act::Global(_, name) | Act::Lookup { name, .. } => Some(name.as_slice()),
            _ => None,
        }).collect();
        a.packed = ir::Global::any_intrinsic(&ir.library.globals, |name, id| {
            matches!(id, Intrinsic::TypedNew | Intrinsic::TypedFrom) && names.contains(name.as_bytes())
        }) || ir.functions.iter().any(|f| f.code.iter().any(|i| matches!(i.op,
            Op::Library { id: Intrinsic::TypedNew | Intrinsic::TypedFrom, .. }
            | Op::Const { value: Const::Native(Intrinsic::TypedNew | Intrinsic::TypedFrom), .. })));
        if a.packed && ir.library.methods.iter().any(|&(on, _, id)| on == abi::ON_MAP && id == Intrinsic::MapGet) {
            for (u, f) in ir.functions.iter().enumerate() {
                inputs::maps(ir, f, &mut a.parameters[u], false);
                if f.captures != 0 || !a.statics[u].is_empty() { inputs::maps(ir, f, &mut a.records[u], true); }
            }
        }
        a
    }

    fn unit(&self, n: u32) -> &'a Unit { &self.ir.functions[n as usize] }

    /// The twin of `u` for whoever enters its general body, with the parameters it reads. Whether that
    /// body tries it itself is up to [`computes`].
    fn entry(&self, u: u32, one_result: bool, guess: Option<Kind>) -> Option<(Key, Vec<u32>)> {
        let f = self.unit(u);
        // The twin gives one value where the function may give none, which some callers can tell.
        let one = |i: &ir::Inst| match &i.op {
            Op::Return { values } => !values.open && (values.regs.len() == 1 || one_result && values.regs.is_empty()),
            _ => true,
        };
        if f.traits.variadic || f.traits.elsewhere || self.ir.init.contains(&(u as usize))
            || !f.code.iter().all(one) { return None; }
        let params: Vec<u32> = (0..f.params as u32).collect();
        let (receiver, args) = match params.split_first() {
            Some((&first, rest)) if f.traits.method => (Some(first), rest),
            _ => (None, params.as_slice()),
        };
        self.key(self.ir.function_rules(f), u, &Regs::new(), args, receiver, guess)
    }
    /// The name a lookup finds a function by.
    fn method_name(&self, u: u32) -> &[u8] {
        let name: &str = &self.unit(u).name;
        name.rsplit([':', '.']).next().unwrap_or(name).as_bytes()
    }
    fn acts_at(&self, u: u32, pc: usize) -> Vec<Act> {
        self.acts[u as usize].get(&pc).cloned().unwrap_or_default()
    }

    /// Nominate only direct argument destinations. Actual views,
    /// indices and values are proved again on the selected path.
    fn store_args(f: &Unit) -> Vec<usize> {
        if f.frame_handler.is_some() || f.traits.generator || f.traits.asynchronous { return Vec::new(); }
        let mut writes = BTreeSet::new();
        for i in &f.code {
            match i.op {
                Op::SetIndex { on, .. } if on < f.params => { writes.insert(on); }
                Op::SetIndex { .. } | Op::SetCell { .. } | Op::SetCapturedCell { .. } | Op::SetStatic { .. }
                | Op::SetGlobal { .. } | Op::Enter { .. } => return Vec::new(),
                _ => {}
            }
        }
        writes.into_iter().collect()
    }

    fn logs_stores(&self, key: &Key) -> bool {
        let writers = &self.store_args[key.unit as usize];
        self.packed && key.project && !writers.is_empty() && self.staged[key.unit as usize].is_none()
            && writers.iter().all(|&r| key.args.get(r) == Some(&Some(Kind::Packed)))
            && key.args.iter().flatten().all(|k| k.tag().is_some() || *k == Kind::Packed)
    }

    /// Compute the backwards slice of returns that can avoid every
    /// unconditional write to a cell, global or indexed container. The
    /// forward analysis must still prove every operation on that slice.
    /// A branch leaving it restarts the entire call, without executing
    /// any part of the effectful tail in the numeric body.
    fn before_stores(f: &Unit, acts: &Acts) -> Vec<bool> {
        let writes = |a: &Act| matches!(a, Act::SetCell(..) | Act::SetUpvalue(..)
            | Act::StoreGlobal(..) | Act::Index { store: true, .. });
        if f.frame_handler.is_some() || !acts.values().flatten().any(writes) { return Vec::new(); }
        let mut incoming = vec![Vec::new(); f.code.len()];
        let mut work = Vec::new();
        for (pc, inst) in f.code.iter().enumerate() {
            if acts[&pc].iter().any(writes) { continue; }
            if acts[&pc].iter().any(|a| matches!(a, Act::Return(_))) {
                work.push(pc);
                continue;
            }
            for to in successors(pc, &inst.op) {
                if let Some(preds) = incoming.get_mut(to) { preds.push(pc); }
            }
        }
        let mut allowed = vec![false; f.code.len()];
        while let Some(pc) = work.pop() {
            if !std::mem::replace(&mut allowed[pc], true) { work.extend_from_slice(&incoming[pc]); }
        }
        // A body that always writes still goes through normal rejection.
        if allowed.first() == Some(&true) { allowed } else { Vec::new() }
    }

    /// Only private iterators can store their position outside the object.
    /// A suspension moves the whole activation, scratch words included, so the
    /// operations around it only count by their operands.
    /// Inspect all original operands together. A closure may capture the
    /// previous value of its own destination before overwriting it.
    fn iterators(&self, u: u32) -> BTreeMap<usize, u32> {
        let f = self.unit(u);
        let mut made = BTreeMap::new();
        for (pc, inst) in f.code.iter().enumerate() {
            if let Op::Iterate { dst, .. } = inst.op { made.insert(pc, dst as u32); }
        }
        if made.is_empty() { return made; }
        let pads = ir::live::pads(f, &self.flows[u as usize]);
        made.retain(|&pc, r| {
            let r = *r as usize;
            let mut work: Vec<_> = successors(pc, &f.code[pc].op).collect();
            let mut seen = BTreeSet::new();
            while let Some(at) = work.pop() {
                if !seen.insert(at) { continue; }
                let Some(inst) = f.code.get(at) else { return false };
                let (mut read, mut written) = (false, false);
                inst.op.visit(&mut |reg, write| if reg == r {
                    if write { written = true; } else { read = true; }
                });
                if read {
                    match inst.op {
                        Op::Next { dst, iterator, has } if iterator == r && dst != r && has != r => {}
                        Op::CloseIterator { iterator, result: None } if iterator == r => {}
                        Op::Extend { to, from } if from == r && to != r => {}
                        Op::Release { .. } => {}
                        _ => return false,
                    }
                }
                // A failed operation may not have written its destination.
                // Enter sets its exception register only on the handler edge.
                work.extend(pads[at].iter().copied());
                if !written || matches!(inst.op, Op::Enter { .. } | Op::ForInLoop { .. }) {
                    work.extend(successors(at, &inst.op));
                }
            }
            true
        });
        made
    }

    /// What an instruction means.
    fn decode(&self, f: &Unit, pc: usize, types: &infer::Types) -> Vec<Act> {
        let op = &f.code[pc].op;
        let rules = self.ir.rules_at(f, pc);
        let text = |name: &Const| match name { Const::Text(t) => Some(t.clone()), _ => None };
        let range = |first: usize, count: usize| (first as u32..(first + count) as u32).collect::<Vec<_>>();
        // Anything else only uses its operands, but can run other functions.
        let used = || {
            let (mut reads, mut writes) = (vec![], vec![]);
            op.visit(&mut |r, written| if written { writes.push(r as u32) } else { reads.push(r as u32) });
            (reads, writes)
        };
        let effect = || { let (reads, writes) = used(); Act::Effect { reads, writes, result: None, pure: false } };
        let object = || { let (reads, writes) = used(); Act::Effect { reads, writes, result: Some(Kind::Object), pure: false } };
        vec![match op {
            Op::Nop | Op::Reached | Op::Enter { .. } | Op::Leave => Act::Nop,
            Op::Intact { dst, steps: false } => Act::Intact(*dst as u32),
            Op::Intact { .. } | Op::RunsNative { .. } | Op::IsClosure { .. } | Op::StepsPlainly { .. } | Op::RunsBound { .. } | Op::HasAccessor { .. } => {
                let (reads, writes) = used();
                Act::Effect { reads, writes, result: Some(Kind::Bool), pure: false }
            }
            // In a promoting language the loader canonicalizes a small
            // arbitrary integer to INT. Let the usual lowering keep its tag.
            Op::Const { value: Const::Big { .. }, .. } if !rules.has(Rules::DISTINCT_BIGINTS) => effect(),
            Op::Const { dst, value } => Act::Set(*dst as u32, value.clone()),
            Op::Copy { dst, src } => Act::Copy(*dst as u32, *src as u32),
            Op::Clear { first, count: 1 } | Op::Release { src: first } => Act::Set(*first as u32, Const::Nil),
            Op::Clear { first, count } => Act::Clear { first: *first as u32, count: *count as u32 },
            Op::NewCell { dst, src } => Act::NewCell(*dst as u32, *src as u32),
            Op::GetCell { dst, cell, .. } => Act::GetCell(*dst as u32, *cell as u32),
            Op::SetCell { cell, src } => Act::SetCell(*cell as u32, *src as u32),
            Op::GetCapturedCell { dst, index } => Act::Upvalue(*dst as u32, *index as u32),
            Op::SetCapturedCell { index, src } => Act::SetUpvalue(*index as u32, *src as u32),
            Op::GetStatic { dst, index, .. } => Act::Upvalue(*dst as u32, (*index | ir::STATIC) as u32),
            Op::SetStatic { index, src } => Act::SetUpvalue((*index | ir::STATIC) as u32, *src as u32),
            Op::Closure { dst, function, captures } => {
                let closure = *dst as u32;
                return std::iter::once(Act::Func(closure, *function as u32)).chain(captures.iter().enumerate().map(|(n, c)| {
                    let (from, outer) = match c { Capture::Reg(r) => (*r, false), Capture::Outer(r) => (*r, true) };
                    Act::Capture { closure, index: n as u32, from: from as u32, outer }
                })).collect();
            }
            Op::Running { dst } => Act::Itself(*dst as u32),
            Op::GetGlobal { dst, name, .. } => text(name).map_or_else(effect, |name| Act::Global(*dst as u32, name)),
            Op::SetGlobal { name, src } => text(name).map_or(Act::Unknown, |name| Act::StoreGlobal(name, *src as u32)),
            Op::Binary { dst, op, lhs, rhs, .. } => {
                let rhs = match rhs { Operand::Reg(r) => Rhs::Reg(*r as u32), Operand::Const(k) => Rhs::Const(k.clone()) };
                Act::Arith(*op, *dst as u32, *lhs as u32, rhs)
            }
            // Increment preserves the input width. Use the same addition and overflow
            // exits as Binary only when no coercion or change of width is possible.
            Op::Increment { dst, src, by } => {
                let step = match types.get(pc, *src) {
                    ir::Type::Num => Const::Num(ir::float_step(*by)),
                    ir::Type::Int => Const::Int(i64::from(*by)),
                    ir::Type::Int32 => Const::Int32(*by),
                    ir::Type::Any => return vec![Act::Step(*dst as u32, *src as u32, *by)],
                    _ => return vec![effect()],
                };
                Act::Arith(ir::Arith::Add, *dst as u32, *src as u32, Rhs::Const(step))
            }
            Op::Negate { dst, src } => Act::Neg(*dst as u32, *src as u32),
            Op::Invert { dst, src } => Act::Invert(*dst as u32, *src as u32),
            Op::GetIndex { .. } | Op::SetIndex { .. }
                if borrowed::own_index_hook(&self.ir.library, rules, matches!(op, Op::SetIndex { .. })) => effect(),
            Op::GetIndex { dst, on, key } => Act::Index { on: *on as u32, key: *key as u32, value: *dst as u32, store: false },
            Op::SetIndex { on, key, src } => Act::Index { on: *on as u32, key: *key as u32, value: *src as u32, store: true },
            Op::Truth { dst, src, negate } => Act::Truth { dst: *dst as u32, src: *src as u32, negate: *negate },
            Op::Compare { dst, op, lhs, rhs } => op.number().map_or_else(effect, |op| Act::Cmp(op, *dst as u32, *lhs as u32, *rhs as u32)),
            Op::Convert { dst, src, to, narrow } => match *to {
                abi::INT => Act::Convert(*dst as u32, *src as u32, Kind::Int, *narrow as u32),
                abi::INT32 => Act::Convert(*dst as u32, *src as u32, Kind::Int32, *narrow as u32),
                abi::NUM => Act::Convert(*dst as u32, *src as u32, Kind::Num, *narrow as u32),
                _ => effect(),
            },
            Op::GetField { dst, on, name, .. } => text(name).map_or_else(effect, |name| Act::Lookup { dst: *dst as u32, on: *on as u32, receiver: None, name }),
            // The receiver may be a hole there.
            Op::Method { .. } if rules.has(Rules::FIELD_ROLES) => effect(),
            Op::Method { dst, on, name } =>
                text(name).map_or_else(effect, |name| Act::Lookup { dst: *dst as u32, on: *on as u32, receiver: Some(*dst as u32 + 1), name }),
            Op::Concat { .. } | Op::New { .. } | Op::Literal { .. } | Op::NewSized { .. } | Op::NewObject { .. } | Op::NewInstance { .. } | Op::NewClass { .. } | Op::NewFilled { .. } | Op::NewRepeated { .. }
            | Op::RestList { .. } | Op::Iterate { .. } => object(),
            Op::Call { callee, receiver, args, results: Results::To { count, .. } } if !args.open => Act::Call {
                at: *callee as u32, args: args.regs.iter().map(|&r| r as u32).collect(), receiver: receiver.map(|r| r as u32), want: *count as u32 + 1,
            },
            Op::Return { values } if !values.open && values.regs.len() < 2 => Act::Return(values.regs.first().map(|&r| r as u32)),
            Op::Varargs { results: Results::To { first, count } } => Act::Args { first: *first as u32, count: *count as u32 },
            Op::RestCount { dst } => Act::Extras(*dst as u32, if rules.has(Rules::DOUBLE_NUMBERS) { Kind::Num } else { Kind::Int }),
            Op::Return { values } if !values.open => Act::Leave(used().0),
            Op::Throw { value, .. } => Act::Leave(vec![*value as u32]),
            Op::Fail { .. } => Act::Leave(vec![]),
            Op::Line { .. } => Act::Line,
            Op::Jump { to } => Act::Goto(*to),
            Op::Branch { test, when, to } => Act::If { test: *test as u32, when: *when, to: *to },
            Op::BranchNil { test, when, to, .. } => Act::IfNil { test: *test as u32, when: *when, to: *to },
            // A function that marks missing parameters has no twin, so only the edge matters.
            Op::BranchGiven { param, to } => Act::If { test: *param as u32, when: true, to: *to },
            Op::BranchCompare { op, lhs, rhs, when, to } =>
                op.number().map_or(Act::Unknown, |op| Act::IfCmp { op, x: *lhs as u32, y: *rhs as u32, when: *when, to: *to }),
            Op::ForPrep { at, exit } => Act::ForPrep(*at as u32, *exit),
            Op::ForLoop { at, body } => Act::ForLoop(*at as u32, *body),
            // The lowering of the first operation covers the whole instruction.
            Op::ForInPrep { at, to } => return vec![self.advance(range(*at, 3), range(*at, 3)), Act::Goto(*to)],
            Op::ForInNext { at, count } => self.advance(range(*at, 3), range(*at, 3 + count)),
            Op::ForInLoop { at, body } => return vec![
                Act::Effect { reads: range(at + 3, 1), writes: range(at + 2, 1), result: None, pure: false },
                Act::IfNil { test: *at as u32 + 3, when: false, to: *body },
            ],
            Op::Library { dst, id, args } if native::computes(*id, rules, args.len()) =>
                Act::Library { dst: *dst as u32, id: *id, args: args.iter().map(|&r| r as u32).collect() },
            Op::Library { dst, id, args } => Act::Effect {
                reads: args.iter().map(|&r| r as u32).collect(), writes: vec![*dst as u32],
                result: match id {
                    Intrinsic::Length if rules.has(Rules::DOUBLE_NUMBERS) => Some(Kind::Num),
                    Intrinsic::Length => Some(Kind::Int),
                    id if native::asks(*id) => Some(Kind::Bool),
                    _ => None,
                },
                pure: matches!(id, Intrinsic::Length | Intrinsic::IsList | Intrinsic::TagOf | Intrinsic::MapSize),
            },
            Op::GuardInstance { dst, other, .. } | Op::GetInherited { dst, other, .. } => Act::Attempt {
                dst: *dst as u32, reads: used().0, to: *other, result: None,
            },
            Op::Attempt { dst, id, other, .. } => Act::Attempt {
                dst: *dst as u32, reads: used().0, to: *other,
                result: matches!(id, Intrinsic::MapHas | Intrinsic::MapDelete | Intrinsic::TextContains
                    | Intrinsic::TextStartsWith | Intrinsic::TextEndsWith | Intrinsic::PatternTest).then_some(Kind::Bool),
            },
            Op::CallList { .. } | Op::Construct { .. } | Op::ConstructList { .. } if self.ir.suspends => Act::Unknown,
            Op::Call { .. } | Op::TailCall { .. } | Op::Return { .. } | Op::Varargs { .. } | Op::Yield { .. } | Op::Await { .. } | Op::Delegate { .. }
            | Op::IterateAsync { .. } | Op::NextAsync { .. } | Op::CloseAsync { .. } | Op::NewTarget { .. } => Act::Unknown,
            _ => effect(),
        }]
    }

    /// A generic loop can suspend in its generator.
    fn advance(&self, reads: Vec<u32>, writes: Vec<u32>) -> Act {
        if self.ir.suspends { Act::Unknown } else { Act::Effect { reads, writes, result: None, pure: false } }
    }

    /// The twin a call would use, and the registers of its arguments.
    fn key(&self, rules: Rules, callee: u32, regs: &Regs, args: &[u32], receiver: Option<u32>, guess: Option<Kind>) -> Option<(Key, Vec<u32>)> {
        let (flags, params) = self.facts[callee as usize];
        if flags & (abi::GENERATOR_BODY | abi::ASYNC_BODY | abi::COLLECT_NAMED | abi::MARKS_MISSING | abi::READS_NEW_TARGET) != 0 || self.unit(callee).only_named != 0 { return None; }
        let mut from = Vec::new();
        if flags & abi::METHOD_BODY != 0 { from.extend(receiver); }
        from.extend_from_slice(args);
        let surplus = from.len() > params && !self.unit(callee).traits.variadic;
        if from.len() > MAX_ARGS || from.len() < params || (surplus && rules.has(Rules::CHECKED_ARITY)) { return None; }
        // An unchecked fixed-arity call evaluates surplus arguments but
        // does not put them below the frame. Varargs reads must see NIL.
        if surplus { from.truncate(params); }
        let hints = &self.parameters[callee as usize];
        // A proven reference to the same function has no runtime input.
        // Keep its outer key identical to the recursive call's key.
        let environment = || (0..self.unit(callee).captures as u32).chain(self.statics[callee as usize].iter().copied())
            .any(|i| self.upvalues.get(&(callee, i)) != Some(&callee));
        let project = guess.is_some() && (!hints.is_empty() || environment() || self.staged[callee as usize].is_some()
            || !self.indexed_globals[callee as usize].is_empty());
        let known = |(i, r): (usize, &u32)| match regs.get(r) {
            // Keep the argument position for arity and rest reads. A formal
            // that no instruction reads needs neither a tag guard nor a value.
            _ if i < params && !self.read[callee as usize][i] => None,
            // A name match predicts a callable, it cannot rule out a
            // record or view. Only the outer caller can check a hint.
            None | Some(Kind::Object | Kind::Method(_)) if project && hints.contains_key(&(i as u32)) => {
                let k = hints[&(i as u32)];
                (k != Kind::Packed || self.packed).then_some(k)
            }
            Some(Kind::Cell(_) | Kind::Func(_) | Kind::Method(_) | Kind::Outer(_) | Kind::Record(_) | Kind::Sequence(_)
                | Kind::Child { .. } | Kind::Global { .. } | Kind::Namespace(_) | Kind::Native(_)
                | Kind::Name(_) | Kind::MapGet | Kind::Intact | Kind::Object) => None,
            Some(Kind::PackedHit) => Some(Kind::Packed),
            Some(&k) => Some(k),
            None if receiver == Some(*r) => None,
            None => guess,
        };
        Some((Key { unit: callee, project, args: from.iter().enumerate().map(known).collect() }, from))
    }

    /// Leaf inputs can be sorted in capture order without consulting
    /// child signatures. A closure itself is never treated as a scalar.
    fn leaf_environment(&self, unit: u32) -> u32 {
        // A writable leaf receives the guarded address separately.
        // Never prepend a stale read-only copy of that capture.
        if self.staged[unit as usize].is_some() { return 0; }
        let n = self.unit(unit).captures;
        if n > MAX_ARGS || (0..n).any(|i| self.candidates.contains_key(&(unit, i as u32))) { return 0; }
        n as u32
    }

    fn nested_key(
        &self, rules: Rules, target: Kind, regs: &Regs, args: &[u32], receiver: Option<u32>,
    ) -> Option<(Key, Vec<u32>)> {
        let (Kind::Func(unit) | Kind::Global { unit, .. } | Kind::Child { unit, .. }) = target else { return None };
        // Nested calls have no commit address. Even a captured child
        // may only borrow this word from its guarded outer caller.
        if self.staged[unit as usize].is_some() { return None; }
        let (mut key, from) = self.key(rules, unit, regs, args, receiver, None)?;
        key.project = matches!(target, Kind::Child { .. }) && (self.unit(unit).captures != 0 || !self.statics[unit as usize].is_empty());
        if self.logs_stores(&key) { return None; }
        Some((key, from))
    }

    fn demand(&mut self, key: &Key) -> Outcome {
        if let Some(&n) = self.index.get(key) { return self.twins[n].1; }
        let limit = twin_budget(self.attempts.len());
        let Some(count) = self.attempts.get_mut(key.unit as usize) else { return Outcome::Rejected };
        if self.twins.len() >= limit || *count >= MAX_PER_UNIT {
            self.limited += 1;
            return Outcome::Rejected;
        }
        *count += 1;
        self.index.insert(key.clone(), self.twins.len());
        self.twins.push((key.clone(), Outcome::Pending));
        Outcome::Pending
    }

    fn callable(&self, global: u32) -> Option<u32> {
        let ir::Global::Callable { call, .. } = &self.ir.library.globals[global as usize].1 else { return None };
        matches!(call, Intrinsic::ToBig | Intrinsic::ToNumber | Intrinsic::NumberOf).then_some(*call as u32)
    }

    fn intrinsic(&self, u: u32, pc: usize, global: u32, name: &[u8]) -> Option<u32> {
        member(self.ir, self.unit(u), pc, global, name).map(|id| id as u32)
    }

    /// Only speculative. The outer caller checks the cell and either the
    /// numeric tag, the actual record fields or a retained closure.
    fn captured_input(&self, u: u32, index: u32) -> Kind {
        if let Some((Location::Capture(i), kind)) = &self.staged[u as usize] {
            if index == *i { return *kind; }
        }
        match self.candidates.get(&(u, index)) {
            Some(&unit) => Kind::Child { unit, index },
            None => self.records[u as usize].get(&index).copied().unwrap_or(Kind::Num),
        }
    }

    fn find_truth_items(&mut self, u: u32, ends: &ir::live::Ends) {
        let f = &self.ir.functions[u as usize];
        for (pc, pair) in f.code.windows(2).enumerate() {
            let Op::GetIndex { dst, .. } = pair[0].op else { continue };
            let only_truth = match pair[1].op {
                Op::Branch { test, .. } if test == dst => ends.ends(pc + 1, dst),
                // Converting an element to a guest boolean discards the
                // original even when the result replaces its register.
                Op::Truth { dst: result, src, .. } if src == dst => result == dst || ends.ends(pc + 1, dst),
                _ => false,
            };
            if only_truth && self.ir.rules_at(f, pc) == self.ir.rules_at(f, pc + 1) {
                self.truth_items.insert((u, pc));
            }
        }
    }

    fn item_kind(&self, u: u32, pc: usize, dst: u32, regs: &Regs) -> Kind {
        if self.packed && self.truth_items.contains(&(u, pc)) { return Kind::Bool; }
        if self.numeric_item(u, pc, dst, regs) { Kind::Num } else { Kind::Borrowed }
    }

    /// Reuse the consumer's numeric requirements to nominate a read
    /// of an indexed element. A value used first as a receiver or as
    /// text still needs its whole word. The runtime guards both layouts.
    fn numeric_item(&self, u: u32, pc: usize, dst: u32, regs: &Regs) -> bool {
        self.packed && self.wants_number(u, pc + 1, dst, regs, MOST_CALLS)
    }

    /// Whether the first use of the value in register `r`, from `start` on, needs a number. Straight code that
    /// leaves the value alone or copies it can come before that. A call passes the question on to the
    /// function it is expected to reach, `calls` times at most.
    fn wants_number(&self, u: u32, start: usize, r: u32, regs: &Regs, calls: usize) -> bool {
        let mut probe = regs.clone();
        let mut held = BTreeSet::from([r]);
        probe.insert(r, Kind::Borrowed);
        for at in (start..self.unit(u).code.len()).take(MOST_BETWEEN) {
            let op = &self.unit(u).code[at].op;
            let captured = match *op { Op::GetCapture { dst, index } => Some((dst, index)), _ => op.reads_variable().map(|(dst, index, _)| (dst, index)) };
            if let Some((to, index)) = captured {
                let kind = self.captured_input(u, index as u32);
                held.remove(&(to as u32));
                put(&mut probe, to as u32, matches!(kind, Kind::Child { .. }).then_some(kind));
                if held.is_empty() { return false; }
                continue;
            }
            for act in &self.acts[u as usize][&at] {
                match act {
                    Act::Nop | Act::Line => {}
                    Act::Set(to, c) => {
                        held.remove(to);
                        put(&mut probe, *to, if matches!(c, Const::Text(_)) { Some(Kind::Name(at)) } else { const_kind(c) });
                    }
                    Act::Copy(to, from) => {
                        if held.contains(from) { held.insert(*to); } else { held.remove(to); }
                        let kind = probe.get(from).copied();
                        put(&mut probe, *to, kind);
                    }
                    Act::Call { at: callee, args, receiver, .. } if !matches!(probe.get(callee), Some(Kind::Native(_))) => {
                        let target = match probe.get(callee) {
                            Some(&(Kind::Func(n) | Kind::Method(n) | Kind::Global { unit: n, .. } | Kind::Child { unit: n, .. })) => n,
                            _ => return false,
                        };
                        if receiver.is_some_and(|on| held.contains(&on)) { return false; }
                        let first = u32::from(self.facts[target as usize].0 & abi::METHOD_BODY != 0 && receiver.is_some());
                        let passed: Vec<u32> = args.iter().zip(first..).filter(|(a, _)| held.contains(a)).map(|(_, n)| n).collect();
                        return calls > 0 && !passed.is_empty() && passed.iter().all(|&n|
                            (n as usize) < self.unit(target).params && self.wants_number(target, 0, n, &Regs::new(), calls - 1));
                    }
                    _ => {
                        let mut read = false;
                        numeric_reads(act, &mut probe, |r| read |= held.contains(&r));
                        if read || !matches!(act, Act::Arith(..) | Act::Neg(..) | Act::Step(..) | Act::Library { .. } | Act::Index { store: false, .. }) {
                            return read;
                        }
                        let Some((reads, writes)) = super::body::typed::touched(act, &probe) else { return false };
                        if reads.iter().any(|r| held.contains(r)) { return false; }
                        let number = matches!(act, Act::Arith(op, ..) if *op != ir::Arith::Add) || matches!(act, Act::Neg(..) | Act::Step(..))
                            || matches!(act, Act::Library { id, .. } if !native::asks(*id));
                        for to in writes {
                            held.remove(&to);
                            put(&mut probe, to, number.then_some(Kind::Num));
                        }
                    }
                }
                if held.is_empty() { return false; }
            }
        }
        false
    }

    /// Field and index syntax must agree. Neither a property role nor
    /// an index hook can be bypassed by a borrowed property read.
    fn named_read(&self, rules: Rules) -> bool {
        rules.has(Rules::FIELDS_ARE_KEYS) && rules.has(Rules::PROTOTYPE_FIELD)
            && !rules.has(Rules::FIELD_ROLES)
            && !self.ir.library.hooks.iter().any(|(role, _)| *role == abi::Hook::GetIndex)
    }

    /// Apply one operation to what is known. False when the path waits for another twin, Err
    /// when a twin cannot contain the operation.
    fn apply(&mut self, u: u32, pc: usize, key: Option<&Key>, act: &Act, regs: &mut Regs) -> Result<bool, ()> {
        let twin = key.is_some();
        if twin { numeric_reads(act, regs, |_| {}); }
        let project = key.is_some_and(|k| k.project);
        let staged = self.staged[u as usize].as_ref().filter(|_| project);
        let logged = key.is_some_and(|k| self.logs_stores(k));
        match act {
            Act::Set(r, Const::Text(_)) => { regs.insert(*r, Kind::Name(pc)); }
            Act::Set(r, value) => {
                let k = const_kind(value);
                if twin && k.is_none() { return Err(()); }
                put(regs, *r, k);
            }
            Act::Clear { first, count } => {
                for r in *first..first + count { regs.insert(r, Kind::Nil); }
            }
            Act::Copy(a, b) => { let k = regs.get(b).copied(); put(regs, *a, k); }
            Act::Func(a, n) => put(regs, *a, Some(Kind::Func(*n))),
            Act::Itself(a) => put(regs, *a, Some(Kind::Func(u))),
            Act::Arith(op, a, x, y) => {
                let k = match (regs.get(x), rhs_kind(regs, y)) { (Some(&x), Some(y)) => arith_kind(self.ir.rules_at(self.unit(u), pc), *op, x, y), _ => None };
                if twin && k.is_none() { return Err(()); }
                put(regs, *a, k);
            }
            Act::Cmp(op, a, x, y) => {
                let fine = comparable(*op, regs.get(x).copied(), regs.get(y).copied())
                    || twin && text_test(&self.unit(u).code[pc].op, regs, *x, *y).is_some();
                if twin && !fine { return Err(()); }
                put(regs, *a, fine.then_some(Kind::Bool));
            }
            Act::IfCmp { op, x, y, .. } =>
                if twin && !comparable(*op, regs.get(x).copied(), regs.get(y).copied())
                    && text_test(&self.unit(u).code[pc].op, regs, *x, *y).is_none() { return Err(()); },
            Act::Truth { src: test, .. } | Act::If { test, .. }
                if twin && matches!(regs.get(test), Some(Kind::PackedHit | Kind::MapGet))
                && !super::body::words::plain_table_truth(&self.ir.library, self.ir.rules_at(self.unit(u), pc)) => return Err(()),
            Act::Intact(a) => put(regs, *a, Some(if twin { Kind::Intact } else { Kind::Bool })),
            Act::Truth { dst, src, .. } => {
                if twin && matches!(regs.get(src), None | Some(Kind::Intact | Kind::Namespace(_) | Kind::Outer(_) | Kind::Record(_) | Kind::Packed | Kind::Name(_) | Kind::Fields { .. })) { return Err(()); }
                put(regs, *dst, Some(Kind::Bool));
            }
            Act::Invert(a, b) => {
                let rules = self.ir.rules_at(self.unit(u), pc);
                let k = regs.get(b).and_then(|&k| invert_kind(rules, k));
                if twin && k.is_none() { return Err(()); }
                put(regs, *a, k);
            }
            Act::Neg(a, b) | Act::Step(a, b, _) => {
                let k = regs.get(b).copied().filter(|&k| k == Kind::Num || k == Kind::Int
                    || matches!(k, Kind::Int32 | Kind::Big) && matches!(act, Act::Step(..)));
                if twin && k.is_none() { return Err(()); }
                put(regs, *a, k);
            }
            Act::If { test, .. } =>
                if twin && matches!(regs.get(test), None | Some(Kind::Namespace(_) | Kind::Outer(_) | Kind::Record(_) | Kind::Packed | Kind::Name(_) | Kind::Fields { .. })) { return Err(()); },
            // Both projections are checked REF arguments, including when
            // copied. Destructuring tests nil or null before the first read.
            // This does not imply anything about user-defined truth tests.
            Act::IfNil { test, .. } =>
                if twin && matches!(regs.get(test), None | Some(Kind::Namespace(_) | Kind::Outer(_))) { return Err(()); },
            Act::Args { first, count } => for i in 0..*count {
                let at = self.facts[u as usize].1 + i as usize;
                put(regs, first + i, key.and_then(|key| key.args.get(at).copied().unwrap_or(Some(Kind::Nil))));
            },
            Act::Extras(a, k) => put(regs, *a, Some(*k)),
            Act::Global(a, name) => {
                let target = self.globals.get(name).copied();
                let kind = if !twin {
                    target.map(Kind::Method)
                } else if let Some(&load) = self.indexed_globals[u as usize].get(name) {
                    if !project || staged.is_some() || logged { return Err(()); }
                    Some(inputs::global_sequence(load))
                } else if let Some((_, k)) = staged.filter(|(t, _)| matches!(t, Location::Global(n) if n == name)) {
                    Some(*k)
                } else if let Some(unit) = target {
                    Some(Kind::Global { unit, load: pc })
                } else {
                    Some(Kind::Namespace(namespace(self.ir, name).ok_or(())?))
                };
                put(regs, *a, kind);
            }
            Act::StoreGlobal(name, src) if staged.is_some() => {
                let (Location::Global(n), kind) = staged.unwrap() else { return Err(()) };
                if name != n || regs.get(src) != Some(kind) { return Err(()); }
            }
            Act::SetUpvalue(index, src) if staged.is_some() => {
                let (Location::Capture(i), kind) = staged.unwrap() else { return Err(()) };
                if index != i || regs.get(src) != Some(kind) { return Err(()); }
            }
            Act::Upvalue(a, n) => {
                let k = self.upvalues.get(&(u, *n)).copied();
                let found = if twin && k != Some(u) {
                    if !project { return Err(()); }
                    Some(self.captured_input(u, *n))
                } else {
                    k.map(Kind::Func).or_else(|| self.candidates.get(&(u, *n)).copied().map(Kind::Method))
                };
                put(regs, *a, found);
            }
            Act::Call { at, args, receiver, want } => {
                if !twin {
                    for r in *at..at + want.max(&2) - 1 { regs.remove(&r); }
                    return Ok(true);
                }
                let rules = self.ir.rules_at(self.unit(u), pc);
                if rules.has(Rules::FIELD_ROLES) && args.first().is_some_and(|r| {
                    regs.get(r).is_none_or(|k| k.tag().is_none())
                }) { return Err(()); }
                if regs.get(at) == Some(&Kind::MapGet) {
                    if staged.is_some() || logged { return Err(()); }
                    let ([arg], Some(on)) = (args.as_slice(), receiver) else { return Err(()) };
                    if *want != 2 || rules.has(Rules::FIELD_ROLES)
                        || regs.get(arg) != Some(&Kind::Borrowed) || regs.get(on) != Some(&Kind::Borrowed) {
                        return Err(());
                    }
                    put(regs, *at, Some(Kind::PackedHit));
                    return Ok(true);
                }
                if let Some(id) = match regs.get(at) {
                    Some(&Kind::Native(id)) => Some(id),
                    Some(&Kind::Namespace(global)) => self.callable(global),
                    _ => None,
                } {
                    let k = native::result(id, rules, regs, args, *want).ok_or(())?;
                    put(regs, *at, Some(k));
                    return Ok(true);
                }
                // Nested code could observe a write before it commits.
                if staged.is_some() || logged { return Err(()); }
                let Some(&(Kind::Func(callee) | Kind::Child { unit: callee, .. } | Kind::Global { unit: callee, .. })) = regs.get(at) else { return Err(()) };
                if *want > 2 { return Err(()); }
                if self.facts[callee as usize].0 & abi::METHOD_BODY != 0 && receiver.is_some_and(|r| {
                    regs.get(&r).is_none_or(|k| k.tag().is_none())
                }) { return Err(()); }
                let (next, _) = self.nested_key(rules, regs[at], regs, args, *receiver).ok_or(())?;
                let outcome = self.demand(&next);
                if let (Some(&from), Some(&to)) = (key.and_then(|k| self.index.get(k)), self.index.get(&next)) {
                    self.calls.insert((from, to));
                }
                match outcome {
                    Outcome::Pending => return Ok(false),
                    Outcome::Rejected => return Err(()),
                    Outcome::Returns(k) => put(regs, *at, (*want == 2).then_some(k)),
                }
            }
            Act::Library { dst, id, args } => {
                let kinds: Option<Vec<Kind>> = args.iter().map(|r| regs.get(r).copied()).collect();
                let k = kinds.and_then(|kinds| native::computed(*id, self.ir.rules_at(self.unit(u), pc), &kinds));
                if twin && k.is_none() { return Err(()); }
                put(regs, *dst, k);
            }
            Act::ForPrep(a, _) | Act::ForLoop(a, _) =>
                if twin && counter_kind(regs, *a).is_none() { return Err(()); },
            Act::Convert(a, b, to, _) => {
                let k = regs.get(b).is_some_and(|&from| converts(from, *to)).then_some(*to);
                if twin && k.is_none() { return Err(()); }
                put(regs, *a, k);
            }
            Act::Lookup { dst, on, receiver, name } => {
                if matches!(regs.get(on), Some(Kind::Sequence(_))) {
                    if !project || !sequence_length(self.ir, self.unit(u), pc) { return Err(()); }
                    put(regs, *dst, Some(Kind::Num));
                    return Ok(true);
                }
                if regs.get(on) == Some(&Kind::Packed) {
                    let f = self.unit(u);
                    let rules = self.ir.rules_at(f, pc);
                    // This projection belongs to the outermost call. The
                    // input pass checks that the parameter is never rebound.
                    if !project || f.captures != 0 || !self.statics[u as usize].is_empty() || !rules.has(Rules::DOUBLE_NUMBERS) || rules.has(Rules::FIELD_ROLES)
                    || !view_length(self.ir, f, pc) { return Err(()); }
                    put(regs, *dst, Some(Kind::Num));
                    return Ok(true);
                }
                if let Some(&Kind::Fields { layout, .. }) = regs.get(on) {
                    let f = self.unit(u);
                    self.layouts[layout as usize].field(self.ir.rules_at(f, pc), &f.code[pc].op).ok_or(())?;
                    put(regs, *dst, Some(Kind::Num));
                    return Ok(true);
                }
                if let Some(&k) = regs.get(on).filter(|k| k.borrowed()) {
                    let f = self.unit(u);
                    if let Op::GetField { called: true, name, .. } = &f.code[pc].op {
                        if !self.packed || k != Kind::Borrowed || self.ir.rules_at(f, pc).has(Rules::FIELD_ROLES)
                            || native::declared_method(self.ir, abi::ON_MAP, name) != Some(Intrinsic::MapGet) {
                            return Err(());
                        }
                        put(regs, *dst, Some(Kind::MapGet));
                        return Ok(true);
                    }
                    if !matches!(self.unit(u).code[pc].op, Op::GetField { called: false, .. })
                        || self.ir.rules_at(self.unit(u), pc).has(Rules::FIELD_ROLES) { return Err(()); }
                    put(regs, *dst, Some(if k == Kind::NumericFields { Kind::Num } else { Kind::Borrowed }));
                    return Ok(true);
                }
                if let Some(&Kind::Record(_)) = regs.get(on) {
                    if !project || !matches!(self.unit(u).code[pc].op, Op::GetField { called: false, .. })
                        || self.ir.rules_at(self.unit(u), pc).has(Rules::FIELD_ROLES) { return Err(()); }
                    put(regs, *dst, Some(Kind::Num));
                    return Ok(true);
                }
                if let Some(&Kind::Namespace(global)) = regs.get(on) {
                    let id = self.intrinsic(u, pc, global, name).ok_or(())?;
                    put(regs, *dst, Some(Kind::Native(id)));
                    return Ok(true);
                }
                // Checking the current function never proves a second
                // lookup of its name on the receiver. A getter, or argument
                // evaluation before the call, may have replaced that method.
                if twin { return Err(()); }
                put(regs, *dst, self.methods.get(name).copied().map(Kind::Method));
                if let Some(r) = receiver { regs.remove(r); }
            }
            Act::Goto(_) | Act::Return(_) | Act::Leave(_) | Act::Nop | Act::Line => {}
            Act::Attempt { dst, .. } => if !twin { regs.remove(dst); },
            Act::Effect { .. } if matches!(self.unit(u).code[pc].op, Op::CheckSet { src, .. }
                if !matches!(regs.get(&(src as u32)), None | Some(Kind::Outer(_)))) => {}
            Act::Effect { .. } if twin && matches!(self.unit(u).code[pc].op, Op::SetField { .. }) => {
                let f = self.unit(u);
                let Op::SetField { on, src, .. } = f.code[pc].op else { unreachable!() };
                let Some(&Kind::Fields { layout, .. }) = regs.get(&(on as u32)) else { return Err(()) };
                if regs.get(&(src as u32)) != Some(&Kind::Num) { return Err(()); }
                // Validate exclusivity after all incoming paths have settled.
                self.layouts[layout as usize].field(self.ir.rules_at(f, pc), &f.code[pc].op).ok_or(())?;
            }
            Act::Effect { .. } if twin && matches!(self.unit(u).code[pc].op, Op::New { .. }) => {
                if staged.is_some() || logged { return Err(()); }
                let (dst, kind) = self.literal(u, pc, regs).ok_or(())?;
                put(regs, dst, Some(kind));
            }
            Act::Effect { .. } if project => {
                let Op::GetCapture { dst, index } = self.unit(u).code[pc].op else { return Err(()) };
                if index >= self.unit(u).captures { return Err(()); }
                let index = index as u32;
                let k = if self.values[u as usize].contains(&index) {
                    self.captured_input(u, index)
                } else {
                    Kind::Outer(index)
                };
                regs.insert(dst as u32, k);
            }
            Act::GetCell(a, cell) if project => {
                let Some(&Kind::Outer(index)) = regs.get(cell) else { return Err(()) };
                put(regs, *a, Some(self.captured_input(u, index)));
            }
            Act::Index { on, key, value, store: true } if logged => {
                let rules = self.ir.rules_at(self.unit(u), pc);
                if !rules.has(Rules::DOUBLE_NUMBERS) || rules.index() != crate::aot_abi::ZERO_BASED
                    || regs.get(on) != Some(&Kind::Packed) || regs.get(value) != Some(&Kind::Num)
                    || !matches!(regs.get(key), Some(Kind::Num | Kind::Int | Kind::Int32)) { return Err(()); }
            }
            Act::Index { on, key, value, store: false } if twin && regs.get(key) == Some(&Kind::KeyWord) => {
                if regs.get(on) != Some(&Kind::Borrowed) || !self.named_read(self.ir.rules_at(self.unit(u), pc)) {
                    return Err(());
                }
                put(regs, *value, Some(Kind::Borrowed));
            }
            Act::Index { on, key, value, store: false } if twin => {
                let rules = self.ir.rules_at(self.unit(u), pc);
                if !rules.has(Rules::DOUBLE_NUMBERS) || rules.index() != crate::aot_abi::ZERO_BASED
                    || !matches!(regs.get(key), Some(Kind::Num | Kind::Int | Kind::Int32)) { return Err(()); }
                let result = match regs.get(on) {
                    Some(Kind::Packed | Kind::PackedHit | Kind::Sequence(_)) => Kind::Num,
                    Some(Kind::Borrowed) if !rules.has(Rules::FIELD_ROLES) => {
                        self.item_kind(u, pc, *value, regs)
                    }
                    _ => return Err(()),
                };
                put(regs, *value, Some(result));
            }
            _ if twin => return Err(()),
            Act::NewCell(a, b) => {
                let k = regs.get(b).copied().filter(|k| matches!(k, Kind::Func(_)));
                regs.insert(*a, Kind::Cell(pc));
                put(regs, CELL + pc as u32, k);
            }
            Act::SetCell(cell, v) => if let Some(&Kind::Cell(site)) = regs.get(cell) {
                let k = regs.get(v).copied().filter(|k| matches!(k, Kind::Func(_)));
                put(regs, CELL + site as u32, k);
            },
            Act::GetCell(a, cell) => {
                let k = match regs.get(cell) {
                    Some(&Kind::Cell(site)) if self.stable.contains(&(u, site)) => regs.get(&(CELL + site as u32)).copied(),
                    Some(&Kind::Cell(site)) => self.locals.get(&(u, site)).copied().map(Kind::Method),
                    Some(&Kind::Outer(index)) => self.candidates.get(&(u, index)).copied().map(Kind::Method),
                    _ => None,
                };
                put(regs, *a, k);
            }
            Act::Effect { writes, .. } => {
                for r in writes { regs.remove(r); }
                // Only a cell capture can supply a subsequent GetCell.
                if let Op::GetCapture { dst, index } = self.unit(u).code[pc].op {
                    if !self.values[u as usize].contains(&(index as u32)) {
                        regs.insert(dst as u32, Kind::Outer(index as u32));
                    } else if let Some(&unit) = self.candidates.get(&(u, index as u32)) {
                        regs.insert(dst as u32, Kind::Method(unit));
                    }
                }
            }
            Act::Index { value, store, .. } => if !store { regs.remove(value); },
            Act::SetUpvalue(..) | Act::StoreGlobal(..) | Act::Capture { .. } => {}
            Act::Unknown => regs.retain(|&r, _| r >= CELL),
        }
        Ok(true)
    }

    /// What is known before every reachable instruction, for a twin or for the general body.
    fn flow(&mut self, u: u32, key: Option<&Key>) -> Result<Known, ()> {
        let f = self.unit(u);
        let mut first = Regs::new();
        if let Some(key) = key {
            for (r, k) in key.args.iter().take(self.facts[u as usize].1).enumerate() { put(&mut first, r as u32, *k); }
        } else if let Some(hints) = self.callbacks.get(&u) {
            first.clone_from(hints);
        }
        let mut states = BTreeMap::from([(0usize, first)]);
        let mut nil_words = BTreeSet::new();
        let logged = key.is_some_and(|k| self.logs_stores(k));
        let mut restart = BTreeSet::new();
        let mut work = vec![0usize];
        if let (None, Some(h)) = (key, f.frame_handler) {
            states.entry(h.at).or_default().clear();
            work.push(h.at);
        }
        let mut returns = Outcome::Pending;
        let mut pending = false;
        while let Some(pc) = work.pop() {
            let mut regs = states[&pc].clone();
            let op = &f.code[pc].op;
            let mut edges: Vec<(usize, Regs)> = Vec::new();
            let mut live = true;
            for act in self.acts_at(u, pc) {
                live = self.apply(u, pc, key, &act, &mut regs).inspect_err(|()| {
                    if let Some(key) = key {
                        if std::env::var_os("LUMEN_VM_JIT_LOG").is_some() {
                            let target = match &act { Act::Call { at, .. } => regs.get(at), _ => None };
                            eprintln!("[llvm] rejected numeric call to {} {key:?} at {pc}: {act:?} target={target:?}", f.name);
                        }
                    }
                })?;
                if !live { pending = true; break; }
                match act {
                    Act::Goto(to) => { edges.push((to, regs.clone())); live = false; }
                    Act::Attempt { to, .. } => {
                        edges.push((to, regs.clone()));
                        live = key.is_none();
                    }
                    // A missing entry or any other result has already bailed.
                    // Neither path below runs the cold initializer speculatively.
                    Act::If { test, when, to } if matches!(regs.get(&test), Some(Kind::PackedHit | Kind::Intact)) => {
                        if when { edges.push((to, regs.clone())); live = false; }
                    }
                    Act::IfNil { test, when: false, to } if key.is_some() && numeric_default(f, pc, test, to, &regs) => {
                        let mut taken = regs.clone();
                        taken.insert(test, Kind::Num);
                        edges.push((to, taken));
                    }
                    Act::If { to, .. } | Act::IfNil { to, .. } | Act::IfCmp { to, .. }
                    | Act::ForPrep(_, to) | Act::ForLoop(_, to) => edges.push((to, regs.clone())),
                    Act::Return(src) => {
                        if key.is_some() {
                            let k = match src { Some(r) => regs.get(&r).copied(), None => Some(Kind::Nil) };
                            let k = k.filter(|k| k.tag().is_some() || matches!(k, Kind::Fields { .. } | Kind::PackedHit)).ok_or(())?;
                            if returns != Outcome::Pending && returns != Outcome::Returns(k) { return Err(()); }
                            returns = Outcome::Returns(k);
                        }
                        live = false;
                    }
                    Act::Leave(_) => live = false,
                    _ => {}
                }
                if !live { break; }
            }
            if live && !op.ends() { edges.push((pc + 1, regs)); }
            if key.is_none() {
                // Control that the operations do not describe starts from nothing.
                let described: BTreeSet<usize> = edges.iter().map(|e| e.0).collect();
                let handler = match op { Op::Enter { handler, .. } => Some(*handler), _ => None };
                for to in successors(pc, op).chain(handler) {
                    if !described.contains(&to) { edges.push((to, Regs::new())); }
                }
            }
            for (to, regs) in edges {
                if !logged && key.is_some_and(|k| !k.project || self.staged[u as usize].is_none())
                    && self.returning[u as usize].get(to) == Some(&false) {
                    restart.insert(to);
                    continue;
                }
                match states.get_mut(&to) {
                    None => { states.insert(to, regs); work.push(to); }
                    Some(old) => if join_inputs(old, &regs, key.map(|_| &mut nil_words)) { work.push(to); },
                }
            }
        }
        let inputs = match key {
            // A pending call can hide the witness of a later capture.
            // Validate the full set when the reachable paths are known.
            Some(key) if !pending => {
                self.private_writes(u, &states)?;
                inputs::Inputs::of(self, key, &states)?
            }
            _ => inputs::Inputs::default(),
        };
        if !nil_words.is_empty() && !pending
            && !key.is_some_and(|k| k.args.iter().flatten().any(|k| k.borrowed()))
            && !inputs.order.iter().any(|r| r.kind().borrowed()) { return Err(()); }
        Ok(Known { states, returns, inputs, nil_words, restart })
    }

    /// Find candidate globals and captured variables. Even a single named
    /// store cannot rule out replacement by a computed key or by the host.
    fn bindings(&mut self) {
        let mut stores: BTreeMap<Vec<u8>, BTreeSet<Option<u32>>> = BTreeMap::new();
        let mut cells: BTreeMap<CellSite, BTreeSet<Option<u32>>> = BTreeMap::new();
        let mut fixed: BTreeMap<u32, BTreeSet<Option<u32>>> = BTreeMap::new();
        // Which cell or outer upvalue each captured variable is.
        let mut captures: BTreeMap<(u32, u32), BTreeSet<Result<CellSite, (u32, u32)>>> = BTreeMap::new();
        let mut written: BTreeSet<(u32, u32)> = BTreeSet::new();
        let mut assignments = BTreeMap::<u32, Vec<_>>::new();
        let mut unknown_store = false;
        // Functions with a cell this analysis lost track of.
        let mut opaque: BTreeSet<u32> = BTreeSet::new();
        for u in 0..self.acts.len() as u32 {
            let Ok(flow) = self.flow(u, None) else { opaque.insert(u); continue };
            let joins: BTreeSet<usize> = self.unit(u).code.iter()
                .filter_map(|i| match i.op { Op::Enter { handler, .. } => Some(handler), _ => i.op.target() }).collect();
            // Open calls and handler entries can erase the reaching definition
            // of a local cell. Its sole construction in this register can
            // still *nominate* a target. Never restore a proof this way.
            let mut origins = BTreeMap::<u32, Option<CellSite>>::new();
            for (pc, inst) in self.unit(u).code.iter().enumerate() {
                if let Op::NewCell { dst, .. } = inst.op {
                    origins.entry(dst as u32).and_modify(|site| *site = None).or_insert(Some((u, pc)));
                }
            }
            // Registers that hold a closure nothing can have run since it was made.
            let mut fresh: BTreeSet<u32> = BTreeSet::new();
            let mut before = None;
            for (&pc, state) in &flow.states {
                let mut regs = state.clone();
                if joins.contains(&pc) || before.is_some_and(|b: usize| b + 1 != pc) { fresh.clear(); }
                before = Some(pc);
                for act in self.acts_at(u, pc) {
                    let func = |r: &u32| match regs.get(r) { Some(&Kind::Func(n)) => Some(n), _ => None };
                    match &act {
                        Act::StoreGlobal(name, v) => { stores.entry(name.clone()).or_default().insert(func(v)); }
                        Act::NewCell(_, v) if regs.get(v) == Some(&Kind::Nil) => {}
                        Act::NewCell(_, v) => { cells.entry((u, pc)).or_default().insert(func(v)); }
                        // A closure stored right where it is made cannot have run before.
                        Act::SetCell(cell, v) => match regs.get(cell) {
                            Some(&Kind::Cell(site)) => {
                                if func(v).is_none() {
                                    assignments.entry(u).or_default().push((pc, *v, (u, site)));
                                }
                                let values = cells.entry((u, site)).or_default();
                                values.insert(func(v));
                                if !fresh.contains(v) { values.insert(None); }
                            }
                            Some(&Kind::Outer(index)) => { written.insert((u, index)); }
                            // The cell may be owned by a different function.
                            // Keep predictions but require call-site guards.
                            _ => {
                                unknown_store = true;
                                if let (None, Some(&Some(site)), Some(target)) = (regs.get(cell), origins.get(cell), func(v)) {
                                    cells.entry(site).or_default().extend([None, Some(target)]);
                                }
                            }
                        },
                        Act::SetUpvalue(n, v) if *n >= ir::STATIC as u32 => { fixed.entry(*n).or_default().insert(func(v)); }
                        Act::SetUpvalue(n, _) => { written.insert((u, *n)); }
                        Act::Capture { closure, index, from, outer } => {
                            // A value captured as it is cannot change a cell of this function.
                            let by_value = func(closure)
                                .and_then(|child| self.ir.functions.get(child as usize)?.captured.get(*index as usize))
                                .is_some_and(|c| !c.cell);
                            let source = match state.get(from) {
                                _ if *outer => Some(Err((u, *from))),
                                Some(&Kind::Outer(index)) => Some(Err((u, index))),
                                Some(&Kind::Cell(site)) => Some(Ok((u, site))),
                                _ if by_value => None,
                                None => {
                                    opaque.insert(u);
                                    if let Some(child) = func(closure) { written.insert((child, *index)); }
                                    origins.get(from).copied().flatten().map(Ok)
                                }
                                _ => { opaque.insert(u); None }
                            };
                            match (func(closure), source) {
                                (Some(child), Some(source)) => { captures.entry((child, *index)).or_default().insert(source); }
                                (Some(child), None) => { written.insert((child, *index)); }
                                (None, _) if *outer => { written.insert((u, *from)); }
                                (None, _) => { opaque.insert(u); }
                            }
                        }
                        _ => {}
                    }
                    match &act {
                        Act::Func(a, _) => { fresh.insert(*a); }
                        Act::Copy(a, b) => if fresh.contains(b) { fresh.insert(*a); } else { fresh.remove(a); },
                        Act::Set(a, _) | Act::NewCell(a, _) | Act::GetCell(a, _) | Act::Upvalue(a, _) | Act::Itself(a) => { fresh.remove(a); }
                        Act::Capture { .. } | Act::SetCell(..) | Act::SetUpvalue(..) | Act::StoreGlobal(..) | Act::Nop | Act::Line => {}
                        _ => fresh.clear(),
                    }
                    let _ = self.apply(u, pc, None, &act, &mut regs);
                }
            }
        }
        let sources = |start: (u32, u32)| {
            let (mut out, mut seen, mut work) = (BTreeSet::new(), BTreeSet::new(), vec![start]);
            while let Some(at) = work.pop() {
                if !seen.insert(at) { continue; }
                for source in captures.get(&at).into_iter().flatten() {
                    match source { Ok(site) => { out.insert(*site); } Err(outer) => work.push(*outer) }
                }
            }
            (out, seen)
        };
        // For a hint alone, keep one known target even when another
        // assignment is unknown. This never contributes to a proof below.
        let candidate = |values: &BTreeSet<Option<u32>>| {
            let mut found = values.iter().flatten();
            let first = *found.next()?;
            found.next().is_none().then_some(first)
        };
        self.globals = stores.into_iter().filter_map(|(name, values)| Some((name, candidate(&values)?))).collect();
        self.locals = cells.iter().filter_map(|(&site, values)| Some((site, candidate(values)?))).collect();
        self.candidates = captures.keys().filter_map(|&at| {
            let (sites, _) = sources(at);
            let values = sites.iter().filter_map(|site| cells.get(site)).flatten().copied().collect();
            Some((at, candidate(&values)?))
        }).collect();
        for (u, reads) in self.statics.iter().enumerate() {
            for n in reads {
                if let Some(target) = fixed.get(n).and_then(candidate) { self.candidates.insert((u as u32, *n), target); }
            }
        }
        // A variable written through any closure has an unknown value.
        let poisoned: BTreeSet<CellSite> = written.iter().flat_map(|&at| sources(at).0).collect();
        self.stable = cells.iter().filter(|(site, values)| {
            !unknown_store && !poisoned.contains(site) && !opaque.contains(&site.0) && only(values).is_some()
        }).map(|(&site, _)| site).collect();
        self.upvalues = captures.keys().filter_map(|&at| {
            let (sites, through) = sources(at);
            if sites.is_empty() || !sites.is_subset(&self.stable) || !through.is_disjoint(&written) { return None; }
            let values: BTreeSet<Option<u32>> = sites.iter().flat_map(|site| cells[site].iter().copied()).collect();
            Some((at, only(&values)?))
        }).collect();

        // Keep predictions recovered across mixed control flow separate
        // from the proofs above, even if only one target was visible.
        let mut needs = Vec::new();
        let mut relevant = BTreeSet::new();
        for (u, f) in self.ir.functions.iter().enumerate().filter(|(_, f)| f.captures != 0) {
            for &index in inputs::called(f, inputs::Origin::Capture).values() {
                let key = (u as u32, index);
                if self.candidates.contains_key(&key) { continue; }
                let (sites, _) = sources(key);
                if sites.is_empty() { continue; }
                relevant.extend(sites.iter().copied());
                needs.push((key, sites));
            }
        }
        let mut proposed = BTreeMap::new();
        for (u, mut sites) in assignments {
            sites.retain(|(_, _, cell)| relevant.contains(cell));
            if !sites.is_empty() { inputs::choices(self, u, &sites, &mut proposed); }
        }
        for (key, sites) in needs {
            let mut possible = BTreeSet::new();
            for site in sites {
                possible.extend(proposed.get(&site).into_iter().flatten().copied());
                possible.extend(cells.get(&site).into_iter().flatten().flatten().copied());
            }
            if possible.len() == 1 { self.candidates.insert(key, *possible.first().unwrap()); }
        }
        inputs::captured_targets(self);
    }

    /// Settle what every twin returns, and reject those with an operation they cannot contain.
    fn solve(&mut self) {
        loop {
            let mut changed = false;
            let mut n = 0;
            while n < self.twins.len() {
                let (key, old) = self.twins[n].clone();
                if old != Outcome::Rejected {
                    let before = self.twins.len();
                    let new = match self.flow(key.unit, Some(&key)) {
                        Ok(flow) => {
                            if key.project && matches!(flow.returns, Outcome::Returns(_))
                                && self.environments.get(&key) != Some(&flow.inputs) {
                                self.environments.insert(key.clone(), flow.inputs);
                                changed = true;
                            }
                            flow.returns
                        }
                        Err(()) => Outcome::Rejected,
                    };
                    changed |= new != old || self.twins.len() != before;
                    self.twins[n].1 = new;
                }
                n += 1;
            }
            if changed { continue; }
            // What never returns a value has no twin.
            for t in &mut self.twins { if t.1 == Outcome::Pending { t.1 = Outcome::Rejected; changed = true; } }
            if !changed { return; }
        }
    }

    /// The twins that return, each after those it calls where no cycle prevents that, and the ones that have to
    /// look at the depth of the calls: one in every cycle, and one in every long chain.
    fn schedule(&self) -> (Vec<usize>, BTreeSet<usize>) {
        let mut callees = BTreeMap::<usize, Vec<usize>>::new();
        for &(from, to) in &self.calls { callees.entry(from).or_default().push(to); }
        let mut heights: Vec<Option<usize>> = vec![None; self.twins.len()];
        let mut active = vec![false; self.twins.len()];
        let (mut order, mut counted) = (Vec::new(), BTreeSet::new());
        for root in 0..self.twins.len() {
            let mut stack = vec![(root, false)];
            while let Some((n, leaving)) = stack.pop() {
                let next = callees.get(&n).map_or(&[][..], Vec::as_slice);
                if leaving {
                    let height = next.iter().filter_map(|&c| heights[c]).max().map_or(0, |h| h + 1);
                    if height % MOST_UNCOUNTED == MOST_UNCOUNTED - 1 { counted.insert(n); }
                    heights[n] = Some(height);
                    active[n] = false;
                    order.push(n);
                    continue;
                }
                if heights[n].is_some() || !matches!(self.twins[n].1, Outcome::Returns(_)) { continue; }
                active[n] = true;
                stack.push((n, true));
                // Only the callers of `n` that led here are active.
                for &c in next {
                    if active[c] { counted.insert(c); } else { stack.push((c, false)); }
                }
            }
        }
        (order, counted)
    }
}

#[cfg(test)]
pub(super) fn acts_of(m: &ir::Module, unit: usize) -> Acts {
    let flows: Vec<Flow> = m.functions.iter().map(|f| Flow::of(f).unwrap()).collect();
    let a = Analysis::new(m, &flows, &infer::module(m));
    a.acts[unit].clone()
}

/// Find and define the twins of a program. Returns the call sites that can use them, and what the
/// analysis found about each function.
pub(super) fn define(build: &mut Build<'_>) -> Result<(Sites, Vec<Plan>), String> {
    let m = build.ir;
    let units = m.functions.len();
    let flows = m.functions.iter().map(Flow::of).collect::<Result<Vec<_>, _>>()?;
    if build.opt == lumen_llvm::Optimization::Size {
        // A guarded second body and a typed fast entry both need the original
        // body on failure. Keep the ordinary native entry alone on small targets.
        let plans = flows.into_iter().zip(&m.functions).zip(&build.types).map(|((flow, f), types)| {
            let ends = ir::live::Ends::of(f);
            let clean = ir::live::Clean::of(f, types, &ends);
            Plan {
                flow, typed: None, ends, clean, iterators: BTreeMap::new(),
                streams: BTreeMap::new(), numeric: BTreeMap::new(),
            }
        }).collect();
        return Ok((Sites::new(), plans));
    }
    let mut a = Analysis::new(m, &flows, &build.types);
    let mut shared = BTreeSet::new();
    for u in 0..units as u32 {
        let name = a.method_name(u).to_vec();
        if a.methods.insert(name.clone(), u).is_some() { shared.insert(name); }
    }
    a.methods.retain(|name, _| !shared.contains(name));
    a.bindings();
    for u in 0..units {
        for &n in &a.statics[u] {
            let never_empty = build.settled.cell(u, n as usize).is_some_and(|c| !c.hole);
            if let Some(target) = build.settled.capture(u, n as usize).filter(|_| never_empty) { a.upvalues.insert((u as u32, n), target as u32); }
        }
    }
    if std::env::var_os("LUMEN_VM_JIT_LOG").is_some() {
        for (&(unit, index), target) in &a.candidates {
            eprintln!("[llvm] capture hint {unit}.{index} = {target}");
        }
    }
    inputs::forward_parameters(&mut a);
    let ends: Vec<_> = m.functions.iter().map(ir::live::Ends::of).collect();
    if a.packed {
        for (u, ends) in ends.iter().enumerate() { a.find_truth_items(u as u32, ends); }
    }
    let cleans: Vec<_> = (0..units).map(|u| ir::live::Clean::of(&m.functions[u], &build.types[u], &ends[u])).collect();
    let mut scans: Vec<_> = (0..units).map(|_| Vec::new()).collect();
    // An argument nothing is known about is expected to be the usual number.
    let guess = Some(match m.usual { Number::Double => Kind::Num, Number::Int => Kind::Int, Number::Int32 => Kind::Int32 });
    let mut wanted = Vec::new();
    for u in 0..units as u32 {
        let Ok(flow) = a.flow(u, None) else { continue };
        if a.packed || m.function_rules(&m.functions[u as usize]).has(Rules::LIVE_CALLBACK_ITEMS) {
            scans[u as usize] = streams::candidates(&mut a, u, &flow, &ends[u as usize]);
        }
        let nominations = if a.callbacks.contains_key(&u) {
            inputs::called(a.unit(u), inputs::Origin::Parameter)
        } else { BTreeMap::new() };
        let local = inputs::called(a.unit(u), inputs::Origin::Closure);
        for (&pc, state) in &flow.states {
            let mut regs = state.clone();
            for act in a.acts_at(u, pc) {
                if let Act::Call { at, args, receiver, want: want @ 1..=2 } = &act {
                    // A join or an open call can erase a parameter's
                    // prediction. Only nominate an identity-guarded site.
                    if let Some(&Kind::Method(target)) = nominations.get(&pc)
                        .and_then(|p| a.callbacks.get(&u)?.get(p)) {
                        regs.entry(*at).or_insert(Kind::Method(target));
                    }
                    // A potentially suspending operation can discard all
                    // register facts. Never recover a proven Func here.
                    if let Some(&target) = local.get(&pc) {
                        regs.entry(*at).or_insert(Kind::Method(target));
                    }
                    // The types also follow a closure out of the function that made it.
                    if let Some(target) = build.types[u as usize].callee(pc) {
                        regs.entry(*at).or_insert(Kind::Method(target as u32));
                    }
                    if let Some(&(Kind::Func(callee) | Kind::Method(callee))) = regs.get(at) {
                        let verify = matches!(regs[at], Kind::Method(_)).then_some(callee);
                        if let Some((key, from)) = a.key(m.rules_at(a.unit(u), pc), callee, &regs, args, *receiver, guess) {
                            a.demand(&key);
                            if let Some((pack, input, original)) = a.pack(u, pc, &flow, &key, &from, &ends[u as usize], &cleans[u as usize]) {
                                a.demand(&input);
                                wanted.push(((u, pc), input, original, *want, Some(callee), Some(pack)));
                            }
                            wanted.push(((u, pc), key, from, *want, verify, None));
                        }
                    }
                }
                let _ = a.apply(u, pc, None, &act, &mut regs);
            }
        }
    }
    // After the calls, whose twins come first where a limit is reached.
    let mut entries = Vec::new();
    for u in 0..units as u32 {
        let Some((key, from)) = a.entry(u, build.one_result, guess) else { continue };
        a.demand(&key);
        entries.push((u, key, from));
    }
    a.solve();
    let packed = a.packed;
    build.packed = packed;
    let typed: Vec<_> = (0..units).map(|u| {
        // Code that runs once gains only where it repeats something.
        let f = &m.functions[u];
        let repeats = || f.code.iter().enumerate().any(|(pc, i)| i.op.target().is_some_and(|to| to <= pc));
        let usual = a.facts[u].0 & (abi::GENERATOR_BODY | abi::ASYNC_BODY) == 0 && (!m.init.contains(&u) || repeats());
        let policy = Policy { rules: m.function_rules(&m.functions[u]), guess: guess?, suspends: m.suspends, packed, expects: false, converts: None, texts: false };
        usual.then(|| Typed::of(&m.functions[u], &flows[u], &a.acts[u], policy, &cleans[u], &|name| matches!(name, Const::Text(key) if m.library.properties.iter()
            .any(|(_, spelling, id)| *id == Intrinsic::Length && spelling.as_bytes() == key.as_slice())), &|pc, r| match r {
                Some(r) => build.types[u].expected(pc, r as usize),
                None => written(&m.functions[u].code[pc].op).map_or(ir::Type::Any, |r| build.types[u].expected_after(pc, r)),
            }, &|pc, on| build.types[u].elements(pc, on as usize)))?
    }).collect();
    let iterators: Vec<_> = (0..units as u32).map(|u| a.iterators(u)).collect();
    let mut bodies = Vec::new();
    let mut checks: Vec<_> = (0..a.twins.len()).map(|_| Dependencies::default()).collect();
    let (order, counted) = a.schedule();
    a.uncounted = order.iter().copied().filter(|n| !counted.contains(n)).collect();
    for n in order {
        let (key, outcome) = a.twins[n].clone();
        let Outcome::Returns(result) = outcome else { continue };
        let flow = a.flow(key.unit, Some(&key)).map_err(|()| "unstable numeric analysis")?;
        let (body, dependencies) = lower(&mut a, &key, result, &flow, Some(build))?;
        if !dependencies.fails { a.sure.insert(n); }
        checks[n] = dependencies;
        bodies.push((n as u32, body));
    }
    let numeric: Vec<_> = (0..units).map(|u| {
        NumericCall::plans(&a, u as u32, &ends[u], &cleans[u])
    }).collect();
    let (twins, index, layouts) = (a.twins, a.index, a.layouts);
    for (n, f) in &mut bodies {
        // Only ordinary bodies may call a leaf with a private undo
        // frame. Its extra parameter is absent from the external ABI.
        if !checks[*n as usize].logs_stores { build.module.declare_scalar(TWIN + *n, f)?; }
    }
    for (n, f) in &bodies {
        let logged = checks[*n as usize].logs_stores;
        let frame = if logged { Undo::BYTES } else { 0 };
        build.module.define_local(TWIN + n, f, &[], &[], frame, logged)?;
        build.module.numeric_binding(COUNTERS, *n, FAILURES + n, 0.0)?;
    }
    if std::env::var_os("LUMEN_VM_JIT_LOG").is_some() {
        eprintln!("[llvm] numeric variants {} emitted / {} considered / {} budget, {} requests over limits",
            bodies.len(), twins.len(), twin_budget(units), a.limited);
        for (n, f) in &bodies { eprintln!("[llvm] numeric twin {n} of {}: {:?}", f.name, twins[*n as usize]); }
    }
    let mut sites: Sites = wanted.into_iter().filter_map(|(at, key, from, want, verify, pack)| {
        let n = *index.get(&key)?;
        let Outcome::Returns(result) = twins[n].1 else { return None };
        if result == Kind::PackedHit { return None; }
        // Record consumers can fail after return while validating
        // further inputs. A committed leaf must never be run twice.
        if (checks[n].staged.is_some() || checks[n].logs_stores) && matches!(result, Kind::Fields { .. }) { return None; }
        let mut materialize = Vec::new();
        let unpack = if let Kind::Fields { layout, .. } = result {
            if want != 2 { return None; }
            let caller = at.0 as usize;
            let unit = &m.functions[caller];
            let layout = &layouts[layout as usize];
            let plan = records::Unpack::plan(m, unit, at.1, layout, &ends[caller], &cleans[caller]);
            if plan.is_none() {
                // A throwing allocation needs the ordinary call frame.
                if pack.is_some() { return None; }
                // A reference escapes. The pure computation may still return
                // its columns, but the caller must construct the real object.
                materialize = layout.materialize(m.rules_at(unit, at.1), |name| build.pool.add(name))?;
            }
            plan
        } else { None };
        // One successful scalar call can consume the pre-copy values
        // directly. Prepare any post-call field reads at the same time.
        // A miss restarts before any frame write.
        let caller = at.0 as usize;
        let passes = passes(m, at.0, at.1, key.unit);
        // A nil receiver can only be omitted when unused or explicitly
        // represented by the immediate kind. A borrowed input needs a word.
        let nil_allowed = !passes || matches!(key.args.first(), None | Some(None | Some(Kind::Nil)));
        let (mut pack, from) = if pack.is_none() && materialize.is_empty() && want == 2 {
            match records::Pack::copies(m, &m.functions[caller], at.1, &from, nil_allowed, &ends[caller], &cleans[caller]) {
                Some((p, original)) => (Some(p), original),
                None => (None, from),
            }
        } else { (pack, from) };
        if let Some(p) = &mut pack {
            if let Some(u) = &unpack {
                if u.called.is_some_and(|c| p.dead.contains(&c.on)) { return None; }
                p.consumed_by(u);
            } else if want == 2 && result.tag().is_some() {
                p.forward_result(m, &m.functions[caller], &ends[caller], &cleans[caller]);
            }
        }
        let mut args = Vec::new();
        for (i, (&r, &arg)) in from.iter().zip(&key.args).enumerate() {
            let Some(k) = arg else { continue };
            if i == 0 && passes && k == Kind::Nil && pack.as_ref().is_some_and(|p| p.nil_receiver) { continue; }
            if matches!(k, Kind::Fields { .. }) {
                args.extend(pack.as_ref()?.values.iter().map(|&v| (v, Kind::Num)));
            } else if k.tag().is_some() || k.borrowed() || matches!(k, Kind::Record(_) | Kind::Packed) {
                args.push((r, k));
            }
        }
        let needs = Needs::of(build, n, &key, &from, &checks, &a.values)?;
        let verify = if needs.closure || unpack.is_some() || !materialize.is_empty() || pack.is_some() { Some(key.unit) } else { verify };
        // The lookup's register is released on a hit, so no field of the result may go there.
        let looked_up = pack.as_ref().filter(|p| unpack.as_ref().is_none_or(|u| {
            !u.writes.contains_key(&p.function) && u.called.is_none_or(|c| c.dst != p.function)
        })).and_then(|p| p.looked_up(m, &m.functions[caller], &from, &ends[caller], &cleans[caller]));
        let at = pack.as_ref().map_or(at, |p| (at.0, p.start));
        let Needs { inputs, children, library, staged, .. } = needs;
        let site = Site {
            pack, materialize, id: TWIN + n as u32, failures: FAILURES + n as u32, sure: !checks[n].fails, args, result, want, entry: false,
            instances: None, verify, passes, library, inputs, children, unpack, staged,
        };
        // A receiver whose lookup no record keeps still gets the twin at the copies after it.
        let earlier = looked_up.map(|p| ((at.0, p.start), Site { pack: Some(p), ..site.clone() }));
        Some([Some((at, site)), earlier])
    }).flatten().flatten().collect();
    let mut next = twins.len() + entries.len();
    for (k, (u, key, from)) in entries.into_iter().enumerate() {
        let Some(&n) = index.get(&key) else { continue };
        let Outcome::Returns(result) = twins[n].1 else { continue };
        if result.tag().is_none() { continue; }
        let args: Vec<_> = from.iter().zip(&key.args).filter_map(|(&r, &k)| Some((r, k?)))
            .filter(|&(_, k)| k.tag().is_some() || k.borrowed() || matches!(k, Kind::Record(_) | Kind::Packed)).collect();
        let Some(Needs { inputs, children, library, staged, closure }) = Needs::of(build, n, &key, &from, &checks, &a.values) else { continue };
        // An entry counts its own failures, past the counters of the twins. A caller that just gave
        // up on the twin has counted its own.
        let slot = (twins.len() + k) as u32;
        build.module.numeric_binding(COUNTERS, slot, FAILURES + slot, 0.0)?;
        sites.insert((u, ENTRY), Site {
            pack: None, materialize: Vec::new(), id: TWIN + n as u32, failures: FAILURES + slot, sure: !checks[n].fails, args, result,
            want: 2, entry: true, instances: None, verify: closure.then_some(u), passes: false, library, inputs, children, unpack: None, staged,
        });
    }
    // Private alternatives are not callable as ordinary numeric twins.
    // Only the guarded entry below knows which class a capture holds.
    if cfg!(target_pointer_width = "64") && !cfg!(feature = "aot-observe") {
        for u in 0..units {
            if next >= 0x10_0000 || sites.contains_key(&(u as u32, ENTRY)) { continue; }
            let Some(copy) = instances::project_entry(m, u, &ends[u], &cleans[u]) else { continue };
            if copy.guards.births.iter().flat_map(|b| &b.fields).any(|&pc| build.field_site(u as u32, pc) == 0) { continue; }
            let Some((site, body)) = instance_entry(copy, next as u32, Some(build)) else { continue };
            build.module.declare_local(site.id, &body.sig)?;
            build.module.define_local(site.id, &body, &[], &[], 0, false)?;
            build.module.numeric_binding(COUNTERS, next as u32, site.failures, 0.0)?;
            sites.insert((u as u32, ENTRY), site);
            next += 1;
        }
    }
    let values = a.values;
    let plans = flows.into_iter().zip(typed).zip(iterators).zip(ends).zip(cleans).zip(scans).zip(numeric)
        .map(|((((((flow, typed), iterators), ends), clean), scans), numeric)| {
            let streams = streams::resolve(build, scans, &index, &twins, &checks, &values);
            Plan { flow, typed, iterators, ends, clean, streams, numeric }
        }).collect();
    Ok((sites, plans))
}

/// Run the ordinary numeric analysis and emitter on the scalar copy. No
/// calls, environment dependencies, staged stores or reference arguments
/// can reach it. Each used argument gets the usual exact entry tag test.
fn instance_entry(copy: instances::Projection, n: u32, build: Option<&mut Build<'_>>) -> Option<(Site, Function)> {
    let instances::Projection { code, guards, inputs } = copy;
    let flows = [Flow::of(&code.functions[0]).ok()?];
    let mut a = Analysis::new(&code, &flows, &[infer::function(&code, 0)]);
    let guess = match code.usual { Number::Double => Kind::Num, Number::Int => Kind::Int, Number::Int32 => Kind::Int32 };
    let columns = guards.receiver.as_ref().map_or(&[][..], |r| r.columns.as_slice());
    let writes = guards.outputs();
    let args = inputs.into_iter().enumerate().map(|(i, used)| {
        if i < columns.len() { Some(Kind::Num) } else { used.then_some(guess) }
    }).collect();
    let key = Key { unit: 0, args, project: false };
    let flow = a.flow(0, Some(&key)).ok()?;
    let Outcome::Returns(result) = flow.returns else { return None };
    if result.tag().is_none() || !flow.inputs.order.is_empty() { return None; }
    if guards.exit.is_some() && result != Kind::Num { return None; }
    for (&pc, regs) in &flow.states {
        if matches!(code.functions[0].code[pc].op, Op::Return { .. })
            && writes.iter().any(|r| regs.get(r) != Some(&Kind::Num)) { return None; }
    }
    // A leaf cannot recurse or call a child.
    a.index.insert(key.clone(), 0);
    a.uncounted.insert(0);
    let (body, checks) = lower_returning(&mut a, &key, result, &flow, build, &writes).ok()?;
    let args = key.args.into_iter().skip(columns.len()).enumerate().filter_map(|(i, k)| Some((i as u32, k?))).collect();
    let site = Site {
        id: TWIN + n, failures: FAILURES + n, sure: !checks.fails, args, result, want: 2, entry: true,
        instances: Some(guards), verify: None, passes: false, library: vec![], inputs: vec![], children: vec![],
        unpack: None, materialize: vec![], pack: None, staged: None,
    };
    Some((site, body))
}

/// A status, then the result when it is a number. The first parameter is the remaining depth.
pub(super) fn signature(args: impl Iterator<Item = Kind>, result: Kind) -> Signature {
    outer_signature(args, result, false)
}

pub(super) fn outer_signature(args: impl Iterator<Item = Kind>, result: Kind, stages: bool) -> Signature {
    let mut params = vec![Type::I32];
    let mut context = false;
    for k in args {
        context |= k.borrowed();
        if let Kind::Fields { width, .. } = k {
            params.resize(params.len() + usize::from(width), Type::F64);
        } else {
            params.extend(k.ty());
        }
    }
    if context { params.insert(1, Type::I64); }
    if stages { params.push(Type::I64); }
    let mut results = vec![Type::I32];
    match result {
        Kind::Fields { width, .. } => results.resize(1 + usize::from(width), Type::F64),
        _ => results.extend(result.ty()),
    }
    Signature::new(params, results)
}

pub(super) type Vars = HashMap<(u32, u8, Type), Variable>;

/// Emits operations on numbers in machine registers.
pub(super) struct Numbers<'b, 'f> {
    pub b: &'b mut FunctionBuilder<'f>,
    pub vars: &'b mut Vars,
    /// The numbers that are in registers as integers. The double of one is made where something reads it.
    pub whole: Option<Cow<'b, Whole>>,
    /// Where an operation goes that registers cannot finish.
    pub bail: Block,
    pub rules: Rules,
}

impl Numbers<'_, '_> {
    pub fn var(&mut self, r: u32, ty: Type) -> Variable { self.component_var(r, 0, ty) }

    fn is_whole(&self, r: u32) -> bool { self.whole.as_ref().is_some_and(|whole| whole.contains(&r)) }

    fn component_var(&mut self, r: u32, component: u8, ty: Type) -> Variable {
        if let Some(&v) = self.vars.get(&(r, component, ty)) { return v; }
        let v = self.b.declare_var(ty);
        self.vars.insert((r, component, ty), v);
        v
    }
    pub fn get(&mut self, r: u32, ty: Type) -> Value {
        if ty == Type::F64 && self.whole.as_ref().is_some_and(|whole| whole.contains(&r)) {
            let i = self.get(r, Type::I64);
            return self.b.convert(ConvOp::FromSint, ty, i);
        }
        let var = self.var(r, ty);
        self.b.use_var(var)
    }
    pub fn set(&mut self, r: u32, v: Value, ty: Type) {
        let var = self.var(r, ty);
        self.b.def_var(var, v);
    }
    /// The low bits of the integer in `r`, when there is one: all that an operation on words reads.
    pub fn whole_word(&mut self, r: u32) -> Option<(Value, Kind)> {
        if !self.whole.as_ref()?.contains(&r) { return None; }
        let i = self.get(r, Type::I64);
        Some((self.b.convert(ConvOp::Wrap, Type::I32, i), Kind::Int32))
    }

    /// Whether `op` holds between two registers that both hold integers.
    pub fn whole_compare(&mut self, op: CmpOp, x: u32, y: u32) -> Option<Value> {
        let whole = self.whole.as_ref()?;
        if !(whole.contains(&x) && whole.contains(&y)) { return None; }
        let [a, b] = [x, y].map(|r| self.get(r, Type::I64));
        Some(emit::compare(self.b, op, a, b))
    }

    /// The integer that an operation on integers gives, see `whole.rs`: it lies in `range`, and control goes to `other`
    /// where a double would not have it exactly. None for an operation on doubles or words.
    pub fn whole_result(&mut self, act: &Act, range: Range, other: Block) -> Option<Value> {
        let (op, x, y) = match act {
            Act::Set(..) => return Some(self.b.iconst(Type::I64, range.lo)),
            Act::Copy(_, b) => return Some(self.get(*b, Type::I64)),
            Act::Step(_, b, by) => (Bin::Iadd, *b, self.b.iconst(Type::I64, i64::from(*by))),
            Act::Arith(op, _, x, y) => {
                let op = match op {
                    ir::Arith::Add => Bin::Iadd,
                    ir::Arith::Sub => Bin::Isub,
                    ir::Arith::Mul => Bin::Imul,
                    ir::Arith::Mod => Bin::Urem,
                    _ => return None,
                };
                (op, *x, match y { Rhs::Reg(r) => self.get(*r, Type::I64), Rhs::Const(k) => self.b.iconst(Type::I64, whole::constant(k)?) })
            }
            _ => return None,
        };
        let x = self.get(x, Type::I64);
        let v = self.b.binary(op, x, y);
        let fits = match (range.lo < -whole::EXACT, range.hi > whole::EXACT) {
            (false, false) => return Some(v),
            (true, true) => emit::exact_range(self.b, v),
            (below, _) => {
                let end = self.b.iconst(Type::I64, if below { -whole::EXACT } else { whole::EXACT });
                self.b.icmp(if below { IntCC::Sge } else { IntCC::Sle }, v, end)
            }
        };
        self.b.guard(fits, other);
        Some(v)
    }

    pub fn constant(&mut self, k: &Const) -> Option<(Value, Type)> {
        Some(match *k {
            Const::Num(n) => (self.b.f64const(n), Type::F64),
            Const::Int(n) => (self.b.iconst(Type::I64, n), Type::I64),
            Const::Int32(n) => (self.b.iconst(Type::I32, i64::from(n)), Type::I32),
            Const::Bool(v) => (self.b.iconst(Type::I32, i64::from(v)), Type::I32),
            Const::Big { .. } => (self.b.iconst(Type::I64, big::literal(k)? as i64), Type::I64),
            _ => return None,
        })
    }
    pub fn zero(&mut self, ty: Type) -> Value {
        if ty == Type::F64 { self.b.f64const(0.0) } else { self.b.iconst(ty, 0) }
    }
    pub fn bail_if(&mut self, v: Value) { self.branch(v, true, self.bail); }
    pub fn branch(&mut self, v: Value, when: bool, to: Block) {
        let next = self.b.create_block();
        if when { self.b.brif(v, to, &[], next, &[]); } else { self.b.brif(v, next, &[], to, &[]); }
        self.b.seal_block(next);
        self.b.switch_to_block(next);
    }

    /// `arith` on operands of these kinds, with integers widened for a float result. `library` is the function
    /// of [`native::Pair::operator`].
    pub fn mixed(&mut self, op: ir::Arith, x: (Value, Kind), y: (Value, Kind), kind: Kind, library: Option<FuncRef>) -> Value {
        if let (ir::Arith::Pow, Some(target)) = (op, library) {
            return native::Pair::power(self.rules).call(self.b, target, x.0, y.0);
        }
        if kind == Kind::Big { return big::binary(self.b, op, x.0, y.0, false, self.bail); }
        let Some(op) = op.number() else { return self.bitwise(op, x, y, kind) };
        // The quotient of two integers is exact only when both are.
        let exact = kind == Kind::Num && x.1 == Kind::Int && y.1 == Kind::Int;
        let [x, y] = [x, y].map(|(v, from)| {
            if kind != Kind::Num || from != Kind::Int { return v; }
            if exact {
                let fits = emit::exact_range(self.b, v);
                self.branch(fits, false, self.bail);
            }
            self.b.convert(ConvOp::FromSint, Type::F64, v)
        });
        self.arith(op, x, y, kind, library)
    }

    /// Read the actual machine type before narrowing to the working width.
    /// A signed 64-bit input first rounds to double, including beyond 2^53.
    fn bit_operand(&mut self, (v, input): (Value, Kind), result: Kind) -> Value {
        if result != Kind::Num || input == Kind::Int32 { return v; }
        let x = if input == Kind::Int { self.b.convert(ConvOp::FromSint, Type::F64, v) } else { v };
        emit::to_int32(self.b, x)
    }

    fn primitive(
        &mut self, callee: u32, id: u32, regs: &Regs, args: &[u32], want: u32,
        build: Option<&mut Build<'_>>, refs: &mut Refs,
    ) -> Result<(), String> {
        let kind = native::result(id, self.rules, regs, args, want).ok_or("invalid primitive arguments")?;
        self.library(callee, id, kind, regs, args, build, refs)
    }

    /// `dst` = the library function `id` of registers of kinds it computes `kind` from.
    #[allow(clippy::too_many_arguments)]
    fn library(
        &mut self, dst: u32, id: u32, kind: Kind, regs: &Regs, args: &[u32], build: Option<&mut Build<'_>>, refs: &mut Refs,
    ) -> Result<(), String> {
        let mut values = Vec::with_capacity(args.len());
        for r in args {
            let k = *regs.get(r).ok_or("unknown primitive operand")?;
            values.push((self.get(*r, k.ty().ok_or("invalid primitive operand")?), k));
        }
        let v = self.primitive_value(id, kind, &values, build, refs)?;
        self.set(dst, v, kind.ty().ok_or("invalid primitive result")?);
        Ok(())
    }

    /// What the library function gives for arguments of kinds that [`native::computed`] knows a result for.
    pub fn primitive_value(
        &mut self, id: u32, kind: Kind, args: &[(Value, Kind)],
        build: Option<&mut Build<'_>>, refs: &mut Refs,
    ) -> Result<Value, String> {
        let id = Intrinsic::from_id(id).ok_or("unknown numeric primitive")?;
        let unary = native::unary(id, self.rules);
        let pair = native::Pair::intrinsic(id, self.rules);
        let x = args[0];
        let y = args.get(1).copied().unwrap_or(x);
        let v = match kind {
            Kind::Big if id == Intrinsic::BigAsUintN => {
                let width = big::width(self.b, x.0, self.bail);
                big::mask(self.b, width, y.0)
            }
            Kind::Big if id == Intrinsic::ToBig => big::from_number(self.b, x.0, self.bail),
            Kind::Num if matches!(id, Intrinsic::NumberOf | Intrinsic::ToNumber) =>
                if x.1 == Kind::Num { x.0 } else { self.b.convert(ConvOp::FromUint, Type::F64, x.0) },
            _ if matches!(id, Intrinsic::Min | Intrinsic::Max) => {
                let values: Vec<_> = args.iter().map(|x| x.0).collect();
                native::extremum(self.b, id, &values)
            }
            Kind::Num if id == Intrinsic::ToFloat32 => {
                let narrow = self.b.convert(ConvOp::Demote, Type::F32, x.0);
                self.b.convert(ConvOp::Promote, Type::F64, narrow)
            }
            Kind::Num if id == Intrinsic::BitCountLeadingZeros32 => {
                let bits = self.bit_operand(x, Kind::Num);
                let zeros = self.b.unary(UnaryOp::Clz, bits);
                self.b.convert(ConvOp::FromUint, Type::F64, zeros)
            }
            Kind::Num if id == Intrinsic::Hypot && args.len() != 2 => {
                let values: Vec<_> = args.iter().map(|x| x.0).collect();
                if self.rules.has(Rules::SCALED_HYPOT) { native::length(self.b, &values) } else {
                    let build = build.ok_or("numeric wrapper needs a program module")?;
                    let target = native::Pair::Hypot.import(build, self.b, refs)?;
                    let zero = self.b.f64const(0.0);
                    values.into_iter().fold(zero, |sum, v| self.b.call_fn(target, &[sum, v])[0])
                }
            }
            Kind::Int32 | Kind::Num if id == Intrinsic::MultiplyInt32 => {
                let x = self.bit_operand(x, Kind::Num);
                let y = self.bit_operand(y, Kind::Num);
                native::product(self.b, x, y, self.rules)
            }
            Kind::Bool if x.1 == Kind::Num => native::predicate(self.b, id, x.0),
            Kind::Bool => self.b.iconst(Type::I32, i64::from(id != Intrinsic::IsNan)),
            Kind::Num if pair.is_some() && args.len() == 2 => {
                let build = build.ok_or("numeric wrapper needs a program module")?;
                let pair = pair.ok_or("invalid binary wrapper")?;
                let target = pair.import(build, self.b, refs)?;
                pair.call(self.b, target, x.0, y.0)
            }
            Kind::Num if unary => match native::short(self.b, id, x.0) {
                Some(v) => v,
                None => {
                    let build = build.ok_or("numeric wrapper needs a program module")?;
                    let target = native::import_unary(build, self.b, refs, id)?;
                    native::call_unary(self.b, id, target, x.0)
                }
            },
            Kind::Num => {
                let values: Vec<_> = args.iter().map(|x| x.0).collect();
                native::floating(self.b, id, &values, self.bail)
            }
            _ => return Err("unsupported primitive result".into()),
        };
        Ok(v)
    }

    /// Keep exceptional counts and promoted results in the general body,
    /// before any destination has changed.
    fn bitwise(&mut self, op: ir::Arith, lhs: (Value, Kind), rhs: (Value, Kind), kind: Kind) -> Value {
        use ir::Arith;
        let bin = super::bits::operator(op);
        let wide = kind == Kind::Int;
        let [x, y] = [lhs, rhs].map(|operand| self.bit_operand(operand, kind));
        if wide && matches!(op, Arith::Shl | Arith::Shr | Arith::UShr) {
            // Machine shifts mask the count. The language can reverse the
            // shift, promote the result or raise outside this range.
            let ok = emit::shift_count_in_range(self.b, Type::I64, y);
            self.b.guard(ok, self.bail);
        } else if !wide && self.rules.checks_bit_rhs() {
            let zero = self.zero(Type::I32);
            let negative = self.b.icmp(IntCC::Slt, y, zero);
            self.bail_if(negative);
        }
        let result = self.b.binary(bin, x, y);
        if wide && op == Arith::Shl && (self.rules.has(Rules::CHECKED_INTEGERS) || self.rules.has(Rules::PROMOTE_INTEGERS)) {
            let original = self.b.binary(Bin::Sshr, result, y);
            let lost = self.b.icmp(IntCC::Ne, original, x);
            self.bail_if(lost);
        }
        self.bit_result(kind, result, op == Arith::UShr)
    }

    fn bit_result(&mut self, kind: Kind, result: Value, unsigned: bool) -> Value {
        if kind != Kind::Num { return result; }
        let extend = if unsigned || self.rules.has(Rules::UNSIGNED_BITS) { ConvOp::FromUint } else { ConvOp::FromSint };
        self.b.convert(extend, Type::F64, result)
    }

    pub fn invert(&mut self, src: u32, input: Kind, kind: Kind) -> Result<Value, String> {
        let value = self.get(src, input.ty().ok_or("complement without a numeric operand")?);
        Ok(self.invert_value((value, input), kind))
    }

    pub fn invert_value(&mut self, input: (Value, Kind), kind: Kind) -> Value {
        let bits = self.bit_operand(input, kind);
        let mask = self.b.iconst(if kind == Kind::Int { Type::I64 } else { Type::I32 }, -1);
        let result = self.b.binary(Bin::Bxor, bits, mask);
        self.bit_result(kind, result, false)
    }

    pub fn step(&mut self, src: u32, kind: Kind, by: i32) -> Result<Value, String> {
        let ty = kind.ty().ok_or("increment without a numeric operand")?;
        let x = self.get(src, ty);
        if kind == Kind::Big {
            let y = self.b.iconst(ty, i64::from(by.unsigned_abs()));
            let op = if by < 0 { ir::Arith::Sub } else { ir::Arith::Add };
            return Ok(big::binary(self.b, op, x, y, false, self.bail));
        }
        let y = if kind == Kind::Num { self.b.f64const(ir::float_step(by)) } else { self.b.iconst(ty, i64::from(by)) };
        Ok(self.arith(ArithOp::Add, x, y, kind, None))
    }

    pub fn arith(&mut self, op: ArithOp, x: Value, y: Value, kind: Kind, library: Option<FuncRef>) -> Value {
        let floors = self.rules.has(Rules::FLOOR_MOD);
        if kind == Kind::Num {
            if self.rules.has(Rules::ZERO_DIVISION_THROWS) && matches!(op, ArithOp::Div | ArithOp::IDiv | ArithOp::Mod) {
                let zero = self.zero(Type::F64);
                let bad = self.b.fcmp(FloatCC::Eq, y, zero);
                self.bail_if(bad);
            }
            if let Some(v) = emit::float_arith(&mut self.b, op, x, y) { return v; }
            return match op {
                ArithOp::IDiv => {
                    let q = self.b.binary(Bin::Fdiv, x, y);
                    self.b.unary(if floors { UnaryOp::Floor } else { UnaryOp::Trunc }, q)
                }
                // What the runtime computes for doubles alone.
                ArithOp::Mod if floors && self.rules.has(Rules::DOUBLE_NUMBERS) => emit::float_floor_mod(self.b, x, y),
                _ => self.float_rem(x, y, library),
            };
        }
        if let Some(checked) = emit::checked_op(op).filter(|_| kind == Kind::Int || self.rules.has(Rules::CHECKED_INTEGERS)) {
            // A product of wider numbers is the service's.
            let (v, overflow) = emit::checked(self.b, checked, x, y);
            self.bail_if(overflow);
            return v;
        }
        if let Some(wrapping) = emit::wrapping_op(op) { return self.b.binary(wrapping, x, y); }
        // A divisor of zero raises and one of minus one can overflow.
        let bad = emit::divisor_is_special(self.b, y);
        self.bail_if(bad);
        let round = if floors && op != ArithOp::Div { emit::Round::Floor } else { emit::Round::Trunc };
        emit::int_divide(self.b, x, y, op != ArithOp::Mod, round)
    }

    /// Truncating remainder accepts either sign. Floor remainder only
    /// agrees with it for a nonnegative dividend and positive divisor.
    pub fn float_rem(&mut self, x: Value, y: Value, fmod: Option<FuncRef>) -> Value {
        if self.rules.has(Rules::FLOOR_MOD) {
            let (zero, one) = (self.b.f64const(0.0), self.b.f64const(1.0));
            let sign = self.b.binary(Bin::Fcopysign, one, x);
            let tests = [self.b.fcmp(FloatCC::Gt, sign, zero), self.b.fcmp(FloatCC::Ge, y, one)];
            let fine = emit::all(self.b, &tests);
            self.branch(fine, false, self.bail);
        }
        match fmod {
            // Only a dividend that is hardly ever seen misses with a whole divisor.
            Some(fmod) if emit::whole_divisor(self.b, y).is_none() => emit::float_rem_or(self.b, x, y, fmod),
            _ => emit::float_rem_whole(self.b, x, y, self.bail),
        }
    }

    /// Start or advance the counted loop in `r`. Whether its body runs.
    pub fn counted(&mut self, r: u32, kind: Kind, prepares: bool) -> Value {
        let float = kind == Kind::Num;
        let ty = if float { Type::F64 } else { Type::I64 };
        let [limit, step, mut index] = [r, r + 1, r + 2].map(|r| self.get(r, ty));
        let up = emit::counts_up(self.b, step);
        if prepares {
            let down = emit::counts_down(self.b, step);
            let moves = self.b.binary(Bin::Bor, up, down);
            self.branch(moves, false, self.bail);
        } else {
            index = if float { self.b.binary(Bin::Fadd, index, step) } else {
                let (next, overflow) = emit::checked(self.b, CheckedOp::IaddOv, index, step);
                self.bail_if(overflow);
                next
            };
            self.set(r + 2, index, ty);
        }
        emit::before_limit(self.b, up, index, limit, true)
    }

    /// The number in `r` as another kind. `mode` is 2 to fail and 1 to saturate where it
    /// does not fit, else the low bits stay.
    pub fn convert(&mut self, r: u32, from: Kind, to: Kind, mode: u32) -> Result<Value, String> {
        let v = self.get(r, from.ty().ok_or("invalid conversion")?);
        Ok(match (from, to) {
            (Kind::Num, Kind::Num) | (Kind::Int, Kind::Int) | (Kind::Int32 | Kind::Bool, Kind::Int32) => v,
            (Kind::Int32 | Kind::Bool, Kind::Int) => self.b.convert(ConvOp::Sext, Type::I64, v),
            (_, Kind::Num) => self.b.convert(ConvOp::FromSint, Type::F64, v),
            (Kind::Num, _) => {
                // The service decides for values out of range.
                emit::float_to_int(self.b, v, to.ty().ok_or("invalid conversion")?, self.bail)
            }
            _ => {
                let low = self.b.convert(ConvOp::Wrap, Type::I32, v);
                if mode == 1 || mode == 2 {
                    let back = self.b.convert(ConvOp::Sext, Type::I64, low);
                    let lost = self.b.icmp(IntCC::Ne, back, v);
                    self.bail_if(lost);
                }
                low
            }
        })
    }

    pub fn compare(&mut self, op: CmpOp, (x, kx): (u32, Kind), (y, ky): (u32, Kind)) -> Result<Value, String> {
        let [a, b] = [(x, kx), (y, ky)].map(|(r, k)| k.ty().map(|ty| {
            let v = self.get(r, ty);
            if kx != ky && k == Kind::Int32 { self.b.convert(ConvOp::Sext, Type::I64, v) } else { v }
        }));
        let (a, b) = (a.ok_or("an invalid comparison")?, b.ok_or("an invalid comparison")?);
        if kx == Kind::Big { return Ok(big::compare(self.b, op, a, b)); }
        Ok(emit::compare(self.b, op, a, b))
    }

    fn test_word(&mut self, r: u32, kind: Kind, library: &ir::Library) -> Value {
        if !kind.borrowed() { return self.truth(r, kind); }
        let word = self.get(r, Type::I64);
        let tag = borrowed::tag(self.b, word);
        let out = self.b.create_block();
        let value = self.b.append_block_param(out, Type::I32);
        borrowed::truth(self.b, word, tag, library, self.rules, out, self.bail);
        self.b.switch_to_block(out);
        value
    }

    pub fn truth(&mut self, r: u32, kind: Kind) -> Value {
        match kind {
            Kind::Bool => self.get(r, Type::I32),
            Kind::Nil => self.b.iconst(Type::I32, 0),
            Kind::Num if self.rules.has(Rules::FALSY_ZERO) && self.whole.as_ref().is_some_and(|whole| whole.contains(&r)) => {
                let v = self.get(r, Type::I64);
                emit::int_truth(self.b, v)
            }
            Kind::Num if self.rules.has(Rules::FALSY_ZERO) => {
                let v = self.get(r, Type::F64);
                emit::float_truth(self.b, v, self.rules.has(Rules::FALSY_NAN))
            }
            Kind::Int | Kind::Int32 | Kind::Big if self.rules.has(Rules::FALSY_ZERO) => {
                let ty = if kind == Kind::Int32 { Type::I32 } else { Type::I64 };
                let v = self.get(r, ty);
                emit::int_truth(self.b, v)
            }
            _ => self.b.iconst(Type::I32, 1),
        }
    }
}

/// Use a currently validated layout when available. A cache miss can
/// still be a plain dictionary read or a proven absence. Only the host
/// can check those cases without making a guest-visible call.
fn named_word(
    l: &mut Numbers<'_, '_>, build: &mut Build<'_>, refs: &mut Refs,
    ctx: Value, on: Value, name: Value, site: Option<u32>,
) -> Result<Value, String> {
    let (probe, ready) = (l.b.create_block(), l.b.create_block());
    let result = l.b.append_block_param(ready, Type::I64);
    let at = if let Some(site) = site {
        let object = borrowed::object(l.b, on, l.bail);
        let fields = borrowed::fields(l.b, object, l.bail);
        borrowed::known_field(l.b, build, refs, ctx, fields, site, true, borrowed::Probe::Twin, probe)?
    } else {
        let object = borrowed::object(l.b, on, l.bail);
        // The same callback can see numeric keys in a dense word list.
        // Match the index policy, current tag, bounds and presence first.
        if l.rules.index() == crate::aot_abi::ZERO_BASED && l.rules.has(Rules::DOUBLE_NUMBERS) {
            let tag = borrowed::tag(l.b, name);
            let num = l.b.iconst(Type::I32, i64::from(abi::NUM));
            let numeric = l.b.icmp(IntCC::Eq, tag, num);
            let text = l.b.create_block();
            l.branch(numeric, false, text);
            let n = l.b.load(MemKind::F64, name, abi::BITS_OFFSET as i32);
            let i = super::body::typed::index_word(l.b, (n, Kind::Num), l.bail);
            let word = borrowed::items(l.b, object, false, true, l.bail).at(l.b, i, l.bail);
            borrowed::present(l.b, word, l.bail);
            l.b.jump(ready, &[word]);
            l.b.switch_to_block(text);
        }
        let fields = borrowed::told(l.b, object, l.bail).fields();
        borrowed::named_index(l.b, ctx, fields, name, build.index_base(), probe)
    };
    borrowed::present(l.b, at, probe);
    l.b.jump(ready, &[at]);
    l.b.switch_to_block(probe);
    let function = build.host(l.b, refs, super::program::Host::LookupName)?;
    let hit = l.b.call_fn(function, &[ctx, on, name])[0];
    let found = emit::int_truth(l.b, hit);
    l.b.guard(found, l.bail);
    l.b.jump(ready, &[hit]);
    l.b.switch_to_block(ready);
    Ok(result)
}

fn lower(
    a: &mut Analysis<'_>, key: &Key, result: Kind, flow: &Known, build: Option<&mut Build<'_>>,
) -> Result<(Function, Dependencies), String> {
    lower_returning(a, key, result, flow, build, &[])
}

/// The extra numeric results are visible only to a caller holding the
/// checked slots. Like the main result they are ignored on a bailout.
fn lower_returning(
    a: &mut Analysis<'_>, key: &Key, result: Kind, flow: &Known, mut build: Option<&mut Build<'_>>, writes: &[u32],
) -> Result<(Function, Dependencies), String> {
    let p = a.unit(key.unit);
    let mut ends = None;
    let mut checks = Dependencies {
        logs_stores: a.logs_stores(key),
        staged: a.staged[key.unit as usize].clone().filter(|_| key.project),
        inputs: flow.inputs.order.clone(), children: flow.inputs.children.clone(), ..Dependencies::default()
    };
    let params = a.facts[key.unit as usize].1;
    let formals = key.args.iter().flatten().copied().chain(checks.inputs.iter().map(inputs::Read::kind));
    let mut signature = outer_signature(formals, result, checks.staged.is_some());
    signature.results.extend(writes.iter().map(|_| Type::F64));
    if checks.logs_stores { signature.params.push(Type::I64); }
    let mut f = Function::new(&*p.name, signature);
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    let mut given = b.block_params(entry).to_vec().into_iter();
    let depth = given.next().ok_or("missing depth")?;
    // The caller found a number in a capture that nothing ever stores another one in.
    let settled = |build: Option<&Build<'_>>, read: &inputs::Read| match *read {
        inputs::Read::Capture { child: None, index, kind: Kind::Num, .. } =>
            match build?.settled.constant(key.unit as usize, index as usize) { Some(&Const::Num(n)) => Some(n), _ => None },
        _ => None,
    };
    let edges = flow.taken_edges(p);
    let ways: Vec<(usize, usize)> = flow.states.keys()
        .flat_map(|&pc| successors(pc, &p.code[pc].op).chain(edges.get(&pc).copied()).map(move |to| (pc, to)))
        .filter(|(_, to)| flow.states.contains_key(to)).collect();
    let kept = kept::Kept::of(p, flow, &ways, |pc, on| match build.as_deref().filter(|build| std::ptr::eq(build.ir, a.ir)) {
        Some(build) => super::body::typed::kinds_of(build.types[key.unit as usize].elements(pc, on), build.elements),
        None => super::body::typed::ANY_KIND,
    });
    let constants = flow.inputs.at.iter().filter_map(|(&pc, &(dst, input))| {
        let n = whole::constant(&Const::Num(settled(build.as_deref(), &flow.inputs.order[input])?))?;
        Some((pc, (dst, Range::new(n, n))))
    });
    let elements = kept.elements.iter().filter_map(|(&pc, held)| match p.code[pc].op {
        Op::GetIndex { dst, .. } => Some((pc, (dst as u32, super::body::typed::integers(kept.kinds[held])?))),
        _ => None,
    });
    let given_numbers: BTreeMap<usize, (u32, Range)> = constants.chain(elements).collect();
    let whole = whole_numbers(p, flow, &ways, |pc| a.acts_at(key.unit, pc), |pc| a.ir.rules_at(p, pc), &given_numbers);
    let undo = checks.logs_stores.then(|| Undo::new(&mut b, given.next_back().unwrap()));
    let ctx = if key.args.iter().flatten().any(|k| k.borrowed())
        || checks.inputs.iter().any(|read| read.kind().borrowed()) {
        Some(given.next().ok_or("missing borrowed argument context")?)
    } else { None };
    let mut fields = BTreeMap::new();
    let args: Vec<Option<(Value, Type)>> = key.args.iter().enumerate().map(|(i, k)| {
        if let Some(Kind::Fields { width, .. }) = k {
            fields.insert(i, given.by_ref().take(usize::from(*width)).collect::<Vec<_>>());
        }
        k.and_then(Kind::ty).and_then(|ty| Some((given.next()?, ty)))
    }).collect();
    let staged = checks.staged.as_ref().map(|(name, kind)| {
        let mem = if *kind == Kind::Num { MemKind::F64 } else { MemKind::I64 };
        (name, given.next_back().unwrap(), mem)
    });
    let inputs: Vec<_> = given.collect();
    // A single-predecessor fallthrough needs no block or placeholder
    // arguments. Keep the original SSA definitions visible to subsequent
    // arithmetic, including exact conversions back to the same word.
    let mut blocks = BTreeMap::from([(0usize, b.create_block())]);
    for &pc in flow.states.keys() {
        if let Some(to) = p.code[pc].op.target() {
            if flow.states.contains_key(&to) { blocks.entry(to).or_insert_with(|| b.create_block()); }
        }
    }
    let bail = b.create_block();
    for &to in &flow.restart {
        debug_assert!(!flow.states.contains_key(&to));
        blocks.insert(to, bail);
    }
    let (mut vars, mut refs) = (Vars::new(), BTreeMap::<u32, FuncRef>::new());
    let mut l = Numbers { b: &mut b, vars: &mut vars, whole: None, bail, rules: a.ir.function_rules(p) };
    if let Some((_, address, mem)) = staged {
        let v = l.b.load(mem, address, abi::BITS_OFFSET as i32);
        l.set(STAGED, v, mem.ty());
    }
    for (r, arg) in args.iter().take(params).enumerate() {
        if let Some((v, ty)) = *arg { l.set(r as u32, v, ty); }
        if let Some(parts) = fields.get(&r) { l.set_components(r as u32, parts); }
    }
    // Where an optional path returns undefined, give the join the
    // same borrowed word representation as a successful property read.
    let nil = if flow.nil_words.is_empty() { None } else {
        let context = ctx.ok_or("no frame for a borrowed nil")?;
        let index = build.as_deref_mut().map_or(0, |b| b.pool.add(&Const::Nil));
        let word = borrowed::constant_at(l.b, context, index);
        for &r in &flow.nil_words {
            if key.args.get(r as usize) == Some(&Some(Kind::Nil)) { l.set(r, word, Type::I64); }
        }
        Some(word)
    };
    // Callers that do not look at the depth still count, so it can be past its end here.
    let spent = if a.index.get(key).is_some_and(|n| a.uncounted.contains(n)) { None } else {
        let zero = l.b.iconst(Type::I32, 0);
        Some(l.b.icmp(IntCC::Sle, depth, zero))
    };
    let mut sequences = BTreeMap::new();
    for (input, read) in flow.inputs.order.iter().enumerate() {
        if matches!(read, inputs::Read::Capture { child: Some(_), .. }) { continue; }
        let Kind::Sequence(index) = read.kind() else { continue };
        let sites: BTreeSet<_> = flow.states.iter().filter_map(|(&pc, regs)| {
            let Op::GetField { on, .. } = p.code[pc].op else { return None };
            if regs.get(&(on as u32)) != Some(&Kind::Sequence(index)) { return None; }
            Some(build.as_deref_mut().map_or(0, |b| b.field_site(key.unit, pc)))
        }).collect();
        let ctx = ctx.ok_or("no frame for a sequence")?;
        let sites = sites.into_iter().collect::<Vec<_>>();
        let span = super::body::typed::Span::sequence(l.b, ctx, inputs[input], &sites, bail);
        sequences.insert(index, span);
    }
    if let Some(spent) = spent { l.bail_if(spent); }
    let mut spans = BTreeMap::new();
    for &(source, is_view) in kept.elements.values() {
        spans.entry((source, is_view)).or_insert_with(|| {
            let word = match source { kept::Source::Parameter(r) => l.get(r, Type::I64), kept::Source::Input(i) => inputs[i] };
            super::body::typed::Span::kept(l.b, word, is_view, kept.kinds[&(source, is_view)])
        });
    }
    let mut layouts = BTreeMap::new();
    for &pc in &kept.fields {
        let site = build.as_deref_mut().map_or(0, |b| b.field_site(key.unit, pc));
        let Some(ctx) = ctx.filter(|_| site != 0) else { continue };
        layouts.entry(site).or_insert_with(|| borrowed::first_layout(l.b, ctx, site));
    }
    l.b.jump(blocks[&0], &[]);
    let kind = |regs: &Regs, r: u32| regs.get(&r).copied().ok_or("an unknown value in a numeric twin");
    let mut incoming: BTreeSet<_> = edges.values().copied().collect();
    let mut previous = None;
    // Where a loop gains from integers there are two versions. The first one goes on in the second one, before the
    // instruction, when a result is no integer that a double has exactly.
    let mut refused: BTreeMap<usize, Block> = BTreeMap::new();
    // It does so on the way into a loop too, with the integers known there.
    let mut entering: Vec<(usize, Block, Whole)> = vec![];
    let mut integers = whole.is_some();
    let mut order: VecDeque<usize> = flow.states.keys().copied().collect();
    loop {
        let Some(pc) = order.pop_front() else {
            if !integers || refused.is_empty() && entering.is_empty() { break; }
            integers = false;
            let known = |pc: usize| whole.as_ref().and_then(|whole| whole.get(&pc)).cloned().unwrap_or_default();
            entering.extend(refused.iter().map(|(&pc, &block)| (pc, block, known(pc))));
            let mut reached = BTreeSet::new();
            let mut work: Vec<usize> = entering.iter().map(|e| e.0).collect();
            while let Some(pc) = work.pop() {
                if reached.insert(pc) { work.extend(ways.iter().filter(|(from, _)| *from == pc).map(|(_, to)| *to)); }
            }
            blocks.retain(|_, block| *block == bail);
            let targets = reached.iter().filter_map(|&pc| p.code[pc].op.target()).filter(|to| flow.states.contains_key(to));
            for pc in targets.chain(entering.iter().map(|e| e.0)) { blocks.entry(pc).or_insert_with(|| l.b.create_block()); }
            incoming.extend(entering.iter().map(|e| e.0));
            for (pc, block, held) in std::mem::take(&mut entering) {
                l.b.switch_to_block(block);
                l.b.mark_cold();
                let doubles: Vec<_> = held.iter().collect();
                l.whole = Some(Cow::Owned(held));
                for r in doubles {
                    let v = l.get(r, Type::F64);
                    l.set(r, v, Type::F64);
                }
                l.b.jump(blocks[&pc], &[]);
            }
            l.whole = None;
            previous = None;
            order.extend(reached);
            continue;
        };
        let into = |l: &mut Numbers<'_, '_>, entering: &mut Vec<(usize, Block, Whole)>, to: usize| {
            let Some((held, wanted)) = l.whole.as_deref().zip(whole.as_ref().and_then(|whole| whole.get(&to))) else { return };
            let unproven: Vec<(u32, Range)> = wanted.iter().filter(|r| !held.contains(r)).filter_map(|r| Some((r, wanted.get(r)?))).collect();
            if unproven.is_empty() { return; }
            let other = l.b.create_block();
            entering.push((to, other, held.clone()));
            for (r, range) in unproven {
                let v = l.get(r, Type::F64);
                let i = whole::of(l.b, v, range, other);
                l.set(r, i, Type::I64);
            }
        };
        let state = &flow.states[&pc];
        let at = |pc: usize| blocks.get(&pc).copied().ok_or("a branch leaves the numeric twin");
        if let Some(&block) = blocks.get(&pc) { l.b.switch_to_block(block); }
        if incoming.contains(&pc) || !preserves_field(&p.code[pc].op) { previous = None; }
        if integers { l.whole = Some(Cow::Owned(whole.as_ref().and_then(|whole| whole.get(&pc)).cloned().unwrap_or_default())); }
        l.b.set_source(p.code[pc].at.line, p.code[pc].at.column);
        l.rules = a.ir.rules_at(p, pc);
        let mut regs = state.clone();
        let mut live = true;
        if let Some(&(dst, input)) = flow.inputs.at.get(&pc) {
            let read = flow.inputs.order[input];
            let ty = read.kind().ty().ok_or("invalid projected input")?;
            let value = match settled(build.as_deref(), &read) { Some(n) => l.b.f64const(n), None => inputs[input] };
            l.set(dst, value, ty);
        }
        let acts = a.acts_at(key.unit, pc);
        for (n, act) in acts.iter().enumerate() {
            let made = l.whole.as_deref().and_then(|whole| match given_numbers.get(&pc) {
                Some(&given) if n + 1 == acts.len() => Some(given),
                _ => whole_made(&acts, n, whole),
            });
            let counted = made.and_then(|(_, range)| {
                let other = if Range::ALL.holds(range) { bail } else { *refused.entry(pc).or_insert_with(|| l.b.create_block()) };
                l.whole_result(act, range, other)
            });
            numeric_reads(act, &mut regs, |r| {
                let ptr = l.get(r, Type::I64);
                let number = borrowed::number(l.b, ptr, l.bail);
                l.set(r, number, Type::F64);
            });
            match act {
                Act::Step(d, ..) | Act::Arith(_, d, ..) if counted.is_some() => {
                    let v = l.b.convert(ConvOp::FromSint, Type::F64, counted.unwrap());
                    l.set(*d, v, Type::F64);
                }
                Act::Set(r, k) => if let Some((v, ty)) = l.constant(k) { l.set(*r, v, ty); },
                Act::Global(dst, name) => if let Some((_, _, mem)) = staged.filter(|(t, _, _)| matches!(t, Location::Global(n) if n == name)) {
                    let value = l.get(STAGED, mem.ty());
                    l.set(*dst, value, mem.ty());
                },
                Act::GetCell(dst, _) | Act::Upvalue(dst, _) if matches!(staged, Some((Location::Capture(_), ..))) => {
                    let (_, _, mem) = staged.unwrap();
                    let value = l.get(STAGED, mem.ty());
                    l.set(*dst, value, mem.ty());
                }
                Act::StoreGlobal(_, src) | Act::SetUpvalue(_, src) => {
                    let (_, _, mem) = staged.ok_or("a store without a guarded cell")?;
                    let value = l.get(*src, mem.ty());
                    l.set(STAGED, value, mem.ty());
                }
                Act::Effect { .. } if matches!(p.code[pc].op, Op::SetField { .. }) => {
                    let Op::SetField { on, src, .. } = p.code[pc].op else { unreachable!() };
                    let r = on as u32;
                    let Kind::Fields { layout, .. } = regs[&r] else { return Err("untracked record".into()) };
                    let col = a.layouts[layout as usize].field(l.rules, &p.code[pc].op).ok_or("unknown numeric field")?;
                    let value = l.get(src as u32, Type::F64);
                    let var = l.component_var(r, col as u8 + 1, Type::F64);
                    l.b.def_var(var, value);
                }
                Act::Effect { .. } if matches!(p.code[pc].op, Op::New { .. }) => {
                    let Op::New { dst, items, .. } = &p.code[pc].op else { unreachable!() };
                    let values: Vec<_> = items.chunks_exact(2).map(|pair| l.get(pair[1] as u32, Type::F64)).collect();
                    l.set_components(*dst as u32, &values);
                }
                Act::Copy(d, s) => if let Some(&Kind::Fields { width, .. }) = regs.get(s) {
                    let values = l.components(*s, width);
                    l.set_components(*d, &values);
                } else if let Some(ty) = regs.get(s).copied().and_then(Kind::ty) {
                    let v = l.get(*s, ty);
                    l.set(*d, v, ty);
                },
                Act::Arith(op, d, x, y) => {
                    let (kx, ky) = (kind(&regs, *x)?, rhs_kind(&regs, y).ok_or("an unknown operand")?);
                    let k = arith_kind(l.rules, *op, kx, ky).ok_or("invalid operands")?;
                    let library = op.number().and_then(|op| native::Pair::operator(op, l.rules)).filter(|_| k == Kind::Num);
                    let library = match (library, build.as_deref_mut()) {
                        (Some(pair), Some(program)) => Some(pair.import(program, l.b, &mut refs)?),
                        (Some(_), None) if *op == ir::Arith::Pow => return Err("power needs a program module".into()),
                        _ => None,
                    };
                    let words = op.number().is_none() && k == Kind::Num;
                    let mut operand = |r: u32, k: Kind| match l.whole_word(r).filter(|_| words) {
                        Some(word) => Ok(word),
                        None => Ok::<_, String>((l.get(r, k.ty().ok_or("invalid operand")?), k)),
                    };
                    let (vx, kx) = operand(*x, kx)?;
                    let (vy, ky) = match y {
                        Rhs::Reg(r) => operand(*r, ky)?,
                        Rhs::Const(c) => (l.constant(c).ok_or("invalid constant")?.0, ky),
                    };
                    let cut = if k == Kind::Big && matches!(op, ir::Arith::Add | ir::Arith::Sub | ir::Arith::Mul | ir::Arith::Shl) {
                        let ends = ends.get_or_insert_with(|| ir::live::Ends::of(p));
                        super::body::limb::Cut::find(p, ends, pc, *d as usize).filter(|cut| {
                            regs.get(&(cut.function as u32)) == Some(&Kind::Native(Intrinsic::BigAsUintN as u32))
                                && regs.get(&(cut.width as u32)) == Some(&Kind::Num)
                                && cut.inputs.iter().all(|&r| regs.get(&(r as u32)) == Some(&Kind::Big))
                        })
                    } else { None };
                    let v = if let Some(cut) = cut {
                        let bits = l.get(cut.width as u32, Type::F64);
                        big::width(l.b, bits, l.bail);
                        big::binary(l.b, *op, vx, vy, true, l.bail)
                    } else { l.mixed(*op, (vx, kx), (vy, ky), k, library) };
                    l.set(*d, v, k.ty().ok_or("invalid result")?);
                }
                Act::Cmp(_, _, x, y) | Act::IfCmp { x, y, .. }
                    if text_test(&p.code[pc].op, &regs, *x, *y).is_some() => {
                    let (r, literal) = text_test(&p.code[pc].op, &regs, *x, *y).unwrap();
                    let Op::Const { value: ref value @ Const::Text(_), .. } = p.code[literal].op else {
                        return Err("missing literal in a guarded string comparison".into());
                    };
                    let v = if regs.get(&r) == Some(&Kind::Nil) {
                        l.b.iconst(Type::I32, 0)
                    } else {
                        let constant = build.as_deref_mut().map_or(0, |b| b.pool.add(value));
                        let word = l.get(r, Type::I64);
                        let context = ctx.ok_or("no frame for borrowed text")?;
                        let inline = build.as_deref().and_then(|b| super::image::inline_text(&b.sets, value, constant));
                        borrowed::text_is(l.b, context, word, constant, inline, l.bail)
                    };
                    match act {
                        Act::Cmp(_, d, ..) => l.set(*d, v, Type::I32),
                        Act::IfCmp { when, to, .. } => l.branch(v, *when, at(*to)?),
                        _ => unreachable!(),
                    }
                }
                Act::Cmp(op, d, x, y) => {
                    let v = match l.whole_compare(*op, *x, *y) { Some(v) => v, None => l.compare(*op, (*x, kind(&regs, *x)?), (*y, kind(&regs, *y)?))? };
                    l.set(*d, v, Type::I32);
                }
                Act::IfCmp { op, x, y, when, to } => {
                    let v = match l.whole_compare(*op, *x, *y) { Some(v) => v, None => l.compare(*op, (*x, kind(&regs, *x)?), (*y, kind(&regs, *y)?))? };
                    l.branch(v, *when, at(*to)?);
                }
                Act::Truth { dst, src, negate } => {
                    let mut v = l.test_word(*src, kind(&regs, *src)?, &a.ir.library);
                    if *negate { v = l.b.unary(UnaryOp::Eqz, v); }
                    l.set(*dst, v, Type::I32);
                }
                Act::If { test, when, to } if matches!(regs.get(test), Some(Kind::PackedHit | Kind::Intact)) => {
                    if *when { l.b.jump(at(*to)?, &[]); live = false; }
                }
                Act::If { test, when, to } => {
                    let k = kind(&regs, *test)?;
                    let v = l.test_word(*test, k, &a.ir.library);
                    let dest = edges.get(&pc).copied().unwrap_or(*to);
                    l.branch(v, *when, at(dest)?);
                }
                Act::IfNil { test, when, to } => {
                    let k = kind(&regs, *test)?;
                    let v = if k.borrowed() {
                        let Op::BranchNil { empty, .. } = p.code[pc].op else { return Err("invalid nil branch on borrowed word".into()) };
                        let word = l.get(*test, Type::I64);
                        let tag = borrowed::tag(l.b, word);
                        borrowed::nil(l.b, tag, empty)
                    } else { l.b.iconst(Type::I32, i64::from(k == Kind::Nil)) };
                    if !*when && numeric_default(p, pc, *test, *to, &regs) {
                        let empty = l.b.create_block();
                        l.branch(v, true, empty);
                        let word = l.get(*test, Type::I64);
                        let number = borrowed::number(l.b, word, l.bail);
                        l.set(*test, number, Type::F64);
                        l.b.jump(at(*to)?, &[]);
                        l.b.switch_to_block(empty);
                    } else { l.branch(v, *when, at(*to)?); }
                }
                Act::Invert(d, s) => {
                    let input = kind(&regs, *s)?;
                    let k = invert_kind(l.rules, input).ok_or("invalid complement")?;
                    let v = l.invert(*s, input, k)?;
                    l.set(*d, v, k.ty().ok_or("invalid complement")?);
                }
                Act::Step(d, s, by) => {
                    let k = kind(&regs, *s)?;
                    let v = l.step(*s, k, *by)?;
                    l.set(*d, v, k.ty().ok_or("invalid increment")?);
                }
                Act::Neg(d, s) => {
                    let k = kind(&regs, *s)?;
                    let ty = k.ty().ok_or("invalid operand")?;
                    let v = l.get(*s, ty);
                    let v = if k == Kind::Num { l.b.unary(UnaryOp::Fneg, v) } else {
                        let zero = l.zero(ty);
                        l.arith(ArithOp::Sub, zero, v, k, None)
                    };
                    l.set(*d, v, ty);
                }
                Act::Convert(d, s, to, mode) => {
                    let v = l.convert(*s, kind(&regs, *s)?, *to, *mode)?;
                    l.set(*d, v, to.ty().ok_or("invalid result")?);
                }
                Act::Args { first, count } => for i in 0..*count {
                    let at = params + i as usize;
                    if let Some(&Some((v, ty))) = args.get(at) { l.set(first + i, v, ty); }
                    if let Some(parts) = fields.get(&at) { l.set_components(first + i, parts); }
                },
                Act::Extras(d, k) => {
                    // The key has every argument of the call.
                    let n = key.args.len().saturating_sub(params);
                    let v = if *k == Kind::Num { l.b.f64const(n as f64) } else { l.b.iconst(Type::I64, n as i64) };
                    l.set(*d, v, k.ty().ok_or("invalid count")?);
                }
                Act::Index { on, key: at, value, store: true } => {
                    let log = undo.ok_or("unlogged packed store")?;
                    let view = l.get(*on, Type::I64);
                    let k = if l.is_whole(*at) { Kind::Int } else { kind(&regs, *at)? };
                    let index = l.get(*at, k.ty().ok_or("invalid store index")?);
                    let n = l.get(*value, Type::F64);
                    super::body::typed::write_number(l.b, view, (index, k), n, log, l.bail);
                }
                Act::Index { on, key: at, value, store: false } if regs.get(at) == Some(&Kind::KeyWord) => {
                    let ctx = ctx.ok_or("no frame for a borrowed key")?;
                    let record = l.get(*on, Type::I64);
                    let name = l.get(*at, Type::I64);
                    let build = build.as_deref_mut().ok_or("no import for a borrowed key")?;
                    let word = named_word(&mut l, build, &mut refs, ctx, record, name, None)?;
                    l.set(*value, word, Type::I64);
                }
                Act::Index { on, key: at, value, store: false } => {
                    let view = l.get(*on, Type::I64);
                    let k = if l.is_whole(*at) { Kind::Int } else { kind(&regs, *at)? };
                    let index = l.get(*at, k.ty().ok_or("invalid numeric index")?);
                    let span = kept.elements.get(&pc).map(|held| spans[held]);
                    if let Kind::Sequence(i) = regs[on] {
                        let x = super::body::typed::borrowed_scalar(l.b, Elements::Kept(sequences[&i]), (index, k), None, l.bail);
                        l.set(*value, x, Type::F64);
                    } else if regs[on] == Kind::Borrowed {
                        let from = match span {
                            Some(span) => Elements::Kept(span),
                            None => Elements::Of(borrowed::object(l.b, view, l.bail)),
                        };
                        let result = a.item_kind(key.unit, pc, *value, &regs);
                        if matches!(result, Kind::Bool | Kind::Num) {
                            let truth = (result == Kind::Bool).then_some((&a.ir.library, l.rules));
                            let x = super::body::typed::borrowed_scalar(l.b, from, (index, k), truth, l.bail);
                            l.set(*value, x, result.ty().unwrap());
                        } else {
                            let word = match from {
                                Elements::Kept(span) => span.word(l.b, (index, k), l.bail),
                                Elements::Of(object) => {
                                    let i = super::body::typed::index_word(l.b, (index, k), l.bail);
                                    borrowed::items(l.b, object, false, true, l.bail).at(l.b, i, l.bail)
                                }
                            };
                            borrowed::present(l.b, word, l.bail);
                            l.set(*value, word, Type::I64);
                        }
                    } else {
                        let x = match span {
                            Some(span) => super::body::typed::borrowed_scalar(l.b, Elements::Kept(span), (index, k), None, l.bail),
                            None => super::body::typed::read_number(l.b, view, (index, k), l.bail),
                        };
                        l.set(*value, x, Type::F64);
                    }
                }
                Act::Lookup { on, .. } if regs.get(on) == Some(&Kind::Borrowed)
                    && matches!(p.code[pc].op, Op::GetField { called: true, .. }) => {
                    // A matching spelling only nominated this method. Verify
                    // the current receiver, prototype, tag and complete id.
                    use std::mem::offset_of;
                    let ctx = ctx.ok_or("no frame for map method lookup")?;
                    let record = l.get(*on, Type::I64);
                    let object = borrowed::object(l.b, record, l.bail);
                    let told = borrowed::told(l.b, object, l.bail);
                    let site = build.as_deref_mut().map_or(0, |b| b.field_site(key.unit, pc));
                    let method = borrowed::method_record(l.b, ctx, told, site, offset_of!(abi::Method, passes), true, l.bail);
                    let off = l.b.iconst(Type::I64, offset_of!(abi::Method, function) as i64);
                    let word = l.b.binary(Bin::Iadd, method, off);
                    borrowed::require(l.b, word, abi::NATIVE, l.bail);
                    let actual = l.b.load(MemKind::I64, word, abi::BITS_OFFSET as i32);
                    let expected = l.b.iconst(Type::I64, (Intrinsic::MapGet as u64 | abi::NATIVE_METHOD) as i64);
                    let same = l.b.icmp(IntCC::Eq, actual, expected);
                    l.b.guard(same, l.bail);
                }
                Act::Lookup { dst, on, .. } if matches!(regs.get(on), Some(Kind::Sequence(_))) => {
                    let Kind::Sequence(i) = regs[on] else { unreachable!() };
                    let n = sequences[&i].length(l.b);
                    l.set(*dst, n, Type::F64);
                }
                Act::Lookup { dst, on, .. } if regs.get(on) == Some(&Kind::Borrowed)
                    && key.args.contains(&Some(Kind::KeyWord)) && a.named_read(l.rules) => {
                    let ctx = ctx.ok_or("no frame for a borrowed field")?;
                    let Op::GetField { name, called: false, .. } = &p.code[pc].op else { return Err("invalid plain field".into()) };
                    let build = build.as_deref_mut().ok_or("no import for a borrowed field")?;
                    let record = l.get(*on, Type::I64);
                    let site = build.field_site(key.unit, pc);
                    let name = borrowed::constant_at(l.b, ctx, build.pool.add(name));
                    let word = named_word(&mut l, build, &mut refs, ctx, record, name, Some(site))?;
                    l.set(*dst, word, Type::I64);
                }
                Act::Lookup { dst, on, .. } if regs.get(on).is_some_and(|k| k.borrowed()) => {
                    let ctx = ctx.ok_or("no frame for borrowed field")?;
                    let site = build.as_deref_mut().map_or(0, |b| b.field_site(key.unit, pc));
                    let word = match previous {
                        Some((id, word)) if id == site && site != 0 => word,
                        _ => {
                            let record = l.get(*on, Type::I64);
                            let object = borrowed::object(l.b, record, l.bail);
                            let layout = layouts.get(&site).filter(|_| kept.fields.contains(&pc)).map(|&layout| {
                                let (other, done) = (l.b.create_block(), l.b.create_block());
                                let word = l.b.append_block_param(done, Type::I64);
                                let at = borrowed::field_in_layout(l.b, object, layout, other);
                                l.b.jump(done, &[at]);
                                l.b.switch_to_block(other);
                                l.b.mark_cold();
                                (done, word)
                            });
                            let fields = borrowed::fields(l.b, object, l.bail);
                            let mut word = if let Some(build) = build.as_deref_mut() {
                                borrowed::known_field(l.b, build, &mut refs, ctx, fields, site, regs[on] != Kind::NumericFields, borrowed::Probe::Twin, l.bail)?
                            } else {
                                borrowed::cached_field(l.b, ctx, fields, site, l.bail)
                            };
                            if let Some((done, found)) = layout {
                                l.b.jump(done, &[word]);
                                l.b.switch_to_block(done);
                                word = found;
                            }
                            previous = Some((site, word));
                            word
                        }
                    };
                    if regs[on] == Kind::NumericFields {
                        let number = borrowed::number(l.b, word, l.bail);
                        l.set(*dst, number, Type::F64);
                    } else {
                        borrowed::present(l.b, word, l.bail);
                        l.set(*dst, word, Type::I64);
                    }
                }
                Act::Lookup { dst, on, name, .. } => if let Some(&Kind::Fields { layout, .. }) = regs.get(on) {
                    let column = a.layouts[layout as usize].field(l.rules, &p.code[pc].op).ok_or("invalid projected field")?;
                    let v = l.component(*on, column);
                    l.set(*dst, v, Type::F64);
                } else if let Some(&Kind::Namespace(global)) = regs.get(on) {
                    let id = a.intrinsic(key.unit, pc, global, name).ok_or("invalid library lookup")?;
                    checks.reads.entry(global).or_default().entry((l.rules.0, Some(name.clone()))).or_insert((key.unit, pc, id));
                },
                Act::Call { at, args, want, .. } if matches!(regs.get(at), Some(Kind::Namespace(_))) => {
                    let Kind::Namespace(global) = regs[at] else { unreachable!() };
                    let id = a.callable(global).ok_or("invalid callable library")?;
                    checks.reads.entry(global).or_default().entry((l.rules.0, None)).or_insert((key.unit, pc, id));
                    l.primitive(*at, id, &regs, args, *want, build.as_deref_mut(), &mut refs)?;
                }
                Act::Call { at, args, receiver: Some(on), .. } if regs.get(at) == Some(&Kind::MapGet) => {
                    let ctx = ctx.ok_or("no context for map lookup")?;
                    let map = l.get(*on, Type::I64);
                    let key = l.get(args[0], Type::I64);
                    let probe = build.as_deref_mut().ok_or("no map lookup import")?
                        .host(l.b, &mut refs, super::program::Host::LookupIdentity)?;
                    let hit = l.b.call_fn(probe, &[ctx, map, key])[0];
                    let found = emit::int_truth(l.b, hit);
                    l.b.guard(found, l.bail);
                    let view = borrowed::view(l.b, hit, l.bail);
                    borrowed::check_packed(l.b, view, l.bail);
                    l.set(*at, view, Type::I64);
                }
                Act::Call { at, args, want, .. } if matches!(regs.get(at), Some(Kind::Native(_))) => {
                    let Kind::Native(id) = regs[at] else { unreachable!() };
                    l.primitive(*at, id, &regs, args, *want, build.as_deref_mut(), &mut refs)?;
                }
                Act::Library { dst, id, args } => {
                    let kinds = args.iter().map(|r| kind(&regs, *r)).collect::<Result<Vec<_>, _>>()?;
                    let k = native::computed(*id, l.rules, &kinds).ok_or("invalid library arguments")?;
                    l.library(*dst, *id as u32, k, &regs, args, build.as_deref_mut(), &mut refs)?;
                }
                Act::Call { at: callee, args, receiver, want } => {
                    let callee_kind = kind(&regs, *callee)?;
                    if let Kind::Global { unit, load } = callee_kind {
                        checks.globals.insert((key.unit, load), Some(unit));
                    }
                    let (next, from) = a.nested_key(l.rules, callee_kind, &regs, args, *receiver).ok_or("an invalid direct call")?;
                    let extra = match callee_kind {
                        Kind::Child { index, .. } if next.project =>
                            flow.inputs.forwarded.get(&index).ok_or("missing child inputs")?.clone(),
                        _ => 0..0,
                    };
                    let forwarded = &flow.inputs.order[extra.clone()];
                    let n = a.index[&next];
                    checks.callees.insert(n);
                    let Outcome::Returns(result) = a.twins[n].1 else { return Err("a rejected callee".into()) };
                    let id = TWIN + n as u32;
                    let target = match refs.get(&id) {
                        Some(&f) => f,
                        None => {
                            let params = next.args.iter().flatten().copied().chain(forwarded.iter().map(inputs::Read::kind));
                            let f = l.b.func.import_function(self::signature(params, result), id);
                            refs.insert(id, f);
                            f
                        }
                    };
                    let one = l.b.iconst(Type::I32, 1);
                    let mut values = vec![l.b.binary(Bin::Isub, depth, one)];
                    if next.args.iter().flatten().any(|k| k.borrowed())
                        || forwarded.iter().any(|read| read.kind().borrowed()) {
                        values.push(ctx.ok_or("no owner for borrowed argument")?);
                    }
                    for (&r, k) in from.iter().zip(&next.args) {
                        if let Some(Kind::Fields { width, .. }) = k { values.extend(l.components(r, *width)); }
                        else if let Some(ty) = k.and_then(Kind::ty) { values.push(l.get(r, ty)); }
                    }
                    values.extend_from_slice(&inputs[extra]);
                    let out = l.b.call_fn(target, &values);
                    if !a.sure.contains(&n) { l.bail_if(out[0]); }
                    if *want == 2 {
                        if matches!(result, Kind::Fields { .. }) { l.set_components(*callee, &out[1..]); }
                        else if let Some(ty) = result.ty() { l.set(*callee, out[1], ty); }
                    }
                }
                Act::ForPrep(r, to) | Act::ForLoop(r, to) => {
                    let prepares = matches!(act, Act::ForPrep(..));
                    let within = l.counted(*r, counter_kind(&regs, *r).ok_or("an invalid loop")?, prepares);
                    l.branch(within, !prepares, at(*to)?);
                }
                Act::Goto(to) | Act::Attempt { to, .. } => {
                    into(&mut l, &mut entering, *to);
                    l.b.jump(at(*to)?, &[]);
                    live = false;
                }
                Act::Leave(_) => { l.b.jump(bail, &[]); live = false; }
                Act::Return(src) => {
                    if let Some((_, address, mem)) = staged {
                        let value = l.get(STAGED, mem.ty());
                        l.b.store(mem, address, value, abi::BITS_OFFSET as i32);
                    }
                    let ok = l.b.iconst(Type::I32, 0);
                    let mut values = vec![ok];
                    if let Some(r) = src {
                        if let Kind::Fields { width, .. } = result { values.extend(l.components(*r, width)); }
                        else if let Some(ty) = result.ty() { values.push(l.get(*r, ty)); }
                    }
                    for &r in writes { values.push(l.get(r, Type::F64)); }
                    l.b.ret(&values);
                    live = false;
                }
                _ => {}
            }
            if !live { break; }
            if a.apply(key.unit, pc, Some(key), act, &mut regs) != Ok(true) { return Err("inconsistent numeric analysis".into()); }
            if let Some(whole) = &mut l.whole {
                whole.to_mut().after(act, None);
                if let Some((d, range)) = made.filter(|(d, _)| regs.get(d) == Some(&Kind::Num)).and_then(whole::checked) {
                    let i = match counted {
                        Some(i) => i,
                        None => { let v = l.get(d, Type::F64); emit::converted_word(l.b, v) }
                    };
                    l.set(d, i, Type::I64);
                    if let Some(whole) = &mut l.whole { whole.to_mut().insert(d, range); }
                }
            }
            if let Some(word) = nil {
                for &r in &flow.nil_words {
                    if regs.get(&r) == Some(&Kind::Nil) { l.set(r, word, Type::I64); }
                }
            }
            if let Act::Intact(_) = act { checks.reads.entry(INTACT).or_default(); }
            if let Act::Global(dst, _) = act {
                match regs.get(dst) {
                    Some(&Kind::Namespace(global)) => { checks.reads.entry(global).or_default(); }
                    Some(Kind::Global { .. }) => { checks.globals.entry((key.unit, pc)).or_default(); }
                    _ => {}
                }
            }
        }
        if !live { previous = None; }
        if live {
            if let Some(&next) = blocks.get(&(pc + 1)) {
                into(&mut l, &mut entering, pc + 1);
                l.b.jump(next, &[]);
            }
            else if !flow.states.contains_key(&(pc + 1)) { return Err("a fallthrough leaves the numeric twin".into()); }
        }
    }
    l.b.switch_to_block(bail);
    if let Some(log) = undo { log.restore(l.b); }
    let failed = l.b.iconst(Type::I32, 1);
    let mut defaults = vec![failed];
    for ty in l.b.func.sig.results[1..].to_vec() { defaults.push(l.zero(ty)); }
    l.b.ret(&defaults);
    b.finish();
    checks.fails = f.layout.iter().any(|&from| f.successors(from).any(|to| to == bail));
    Ok((f, checks))
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_codegen::interp::{run, BufferEnv};

    #[test]
    fn sharing_a_layout_does_not_make_two_private_instances_identical() {
        for ambiguous in [false, true] {
            let mut b = ir::Builder::new("identity", 2);
            let (left, right, alias, test, init, x) = (b.reg(), b.reg(), b.reg(), b.reg(), b.reg(), b.reg());
            let (slow, joined) = (b.label(), b.label());
            b.constant(x, Const::Num(7.0));
            for dst in [left, right] {
                b.emit(Op::Instance { dst, init, class: 0, asks: false });
                b.branch_nil(init, true, slow);
                b.emit(Op::IsClosure { dst: test, src: init, function: 1 });
                b.branch(test, false, slow);
                b.set_field(dst, "x", x);
            }
            b.copy(alias, left);
            if ambiguous {
                b.branch(1, true, joined);
                b.copy(alias, right);
            }
            b.bind(joined);
            b.emit(Op::BranchCompare { op: ir::Compare::Same, lhs: left, rhs: alias, when: false, to: slow });
            b.emit(Op::Compare { dst: test, op: ir::Compare::Strict, lhs: alias, rhs: right });
            b.branch(test, true, slow);
            b.get_field(x, left, "x");
            b.ret([x]);
            b.bind(slow);
            b.fail(0);
            let mut ctor = ir::Builder::new("init", 2);
            ctor.function().traits.method = true;
            ctor.ret(ir::Args::none());
            let m = ir::Module {
                functions: vec![b.finish().unwrap(), ctor.finish().unwrap()],
                rules: Rules::DOUBLE_NUMBERS.with(Rules::FIELDS_ARE_KEYS), ..Default::default()
            };
            let copy = instances::project_entry(&m, 0, &ir::live::Ends::of(&m.functions[0]), &Default::default());
            if ambiguous {
                assert!(copy.is_none());
            } else {
                let copy = copy.unwrap();
                assert_eq!(copy.guards.births.len(), 1);
                let (_, body) = instance_entry(copy, 0, None).unwrap();
                lumen_codegen::verify::verify(&body).unwrap();
                assert_eq!(run(&body, &mut BufferEnv { mem: vec![] }, &[1]).unwrap(), [0, 7.0_f64.to_bits()]);
            }
        }
    }

    #[test]
    fn a_last_use_gets_the_current_fields_in_construction_order() {
        for use_at in 0..4 {
            let mut b = ir::Builder::new("sometimes", 3);
            b.function().captures = 1;
            let (class, p, init, test, x, y) = (b.reg(), b.reg(), b.reg(), b.reg(), b.reg(), b.reg());
            let (slow, show) = (b.label(), b.label());
            b.emit(Op::GetCapture { dst: class, index: 0 });
            b.constant(x, Const::Num(0.0));
            b.constant(y, Const::Num(10.0));
            b.emit(Op::Instance { dst: p, init, class, asks: false });
            b.branch_nil(init, true, slow);
            b.emit(Op::IsClosure { dst: test, src: init, function: 1 });
            b.branch(test, false, slow);
            b.set_field(p, "y", y);
            b.set_field(p, "x", x);
            let head = b.here();
            b.get_field(x, p, "x");
            b.emit(Op::Increment { dst: x, src: x, by: 1 });
            b.set_field(p, "x", x);
            b.emit(Op::BranchCompare { op: ir::Compare::Lt, lhs: x, rhs: 0, when: true, to: head });
            b.branch(2, true, show);
            b.ret([x]);
            b.bind(show);
            match use_at {
                0 => b.ret([p]),
                1 => b.emit(Op::Throw { value: p, keeps_frames: false }),
                _ => {
                    // The second argument would also have to be restored.
                    let args = if use_at == 2 { ir::Args::one(p) } else { ir::Args::from([p, x]) };
                    b.emit(Op::Call { callee: 1, receiver: None, args, results: ir::Results::one(x) });
                    b.ret([x]);
                }
            }
            b.bind(slow);
            b.fail(0);
            let mut ctor = ir::Builder::new("init", 3);
            ctor.function().traits.method = true;
            ctor.ret(ir::Args::none());
            let m = ir::Module {
                functions: vec![b.finish().unwrap(), ctor.finish().unwrap()],
                rules: Rules::DOUBLE_NUMBERS.with(Rules::FIELDS_ARE_KEYS).with(Rules::FALSY_ZERO), ..Default::default()
            };
            let copy = instances::project_entry(&m, 0, &ir::live::Ends::of(&m.functions[0]), &Default::default()).unwrap();
            let (mut site, body) = instance_entry(copy, 0, None).unwrap();
            lumen_codegen::verify::verify(&body).unwrap();
            assert_eq!(site.args, [(0, Kind::Num), (2, Kind::Num)]);
            assert!(site.tracks_failures());
            site.sure = true;
            assert!(site.tracks_failures(), "the guard and late take can still miss");
            let call = |keep: f64| run(&body, &mut BufferEnv { mem: vec![] }, &[1, 4.0_f64.to_bits(), keep.to_bits()]).unwrap();
            if use_at == 3 {
                assert!(site.exit().is_none());
                assert_eq!(call(1.0)[0], 1);
            } else {
                let e = site.exit().unwrap();
                assert_eq!((e.layout, e.object), (0, p));
                assert!(matches!(m.functions[0].code[e.pc].op, Op::Return { .. } | Op::Throw { .. } | Op::Call { .. }));
                assert_eq!(call(0.0), [0, 4.0_f64.to_bits(), 0, 0, 0]);
                let one = 1.0_f64.to_bits();
                assert_eq!(call(1.0), [0, one, one, 10.0_f64.to_bits(), 4.0_f64.to_bits()]);
            }
        }
    }

    #[test]
    fn a_method_constructing_the_next_receiver_must_capture_the_guarded_class() {
        for (held, cell) in [(false, false), (false, true), (true, true)] {
            let mut b = ir::Builder::new("advance", 1);
            b.function().captures = 1;
            let (p, class, init, test, x, method) = (b.reg(), b.reg(), b.reg(), b.reg(), b.reg(), b.reg());
            let (done, slow) = (b.label(), b.label());
            let make = |b: &mut ir::Builder| {
                b.emit(Op::Instance { dst: p, init, class, asks: false });
                b.branch_nil(init, true, slow);
                b.emit(Op::IsClosure { dst: test, src: init, function: 1 });
                b.branch(test, false, slow);
                b.set_field(p, "x", x);
            };
            b.constant(x, Const::Num(0.0));
            b.emit(Op::GetCapture { dst: class, index: 0 });
            make(&mut b);
            let head = b.here();
            b.get_field(x, p, "x");
            b.emit(Op::BranchCompare { op: ir::Compare::Lt, lhs: x, rhs: 0, when: false, to: done });
            b.emit(Op::GetField { dst: method, on: p, name: Const::text("next"), called: true });
            b.emit(Op::IsClosure { dst: test, src: method, function: 2 });
            b.branch(test, false, slow);
            b.emit(Op::CaptureOf { dst: class, closure: method, function: 2, index: 0, cell: held });
            if cell { b.emit(Op::GetCell { dst: class, cell: class, unset: true }); }
            b.emit(Op::CheckSet { src: class, name: Const::text("target") });
            b.emit(Op::Increment { dst: x, src: x, by: 1 });
            make(&mut b);
            b.jump(head);
            b.bind(done);
            b.ret([x]);
            b.bind(slow);
            b.emit(Op::Fail { code: 0 });
            let mut ctor = ir::Builder::new("init", 2);
            ctor.function().traits.method = true;
            ctor.ret(ir::Args::none());
            let mut next = ir::Builder::new("next", 1);
            next.function().traits.method = true;
            next.function().captures = 1;
            next.ret([0]);
            let mut m = ir::Module {
                functions: vec![b.finish().unwrap(), ctor.finish().unwrap(), next.finish().unwrap()],
                rules: Rules::DOUBLE_NUMBERS.with(Rules::FIELDS_ARE_KEYS), ..Default::default()
            };
            let project = |m: &ir::Module| instances::project_entry(m, 0, &ir::live::Ends::of(&m.functions[0]), &Default::default());
            let copy = project(&m).unwrap();
            assert_eq!((copy.guards.births.len(), copy.guards.members.len()), (1, 1));
            assert_eq!(copy.guards.members[0].class, Some(instances::CapturedClass { layout: 0, index: 0, cell }));
            let (_, f) = instance_entry(copy, 0, None).unwrap();
            lumen_codegen::verify::verify(&f).unwrap();
            assert_eq!(run(&f, &mut BufferEnv { mem: vec![] }, &[1, 5.0_f64.to_bits()]).unwrap(), [0, 5.0_f64.to_bits()]);

            m.functions[2].captures = 0;
            assert!(project(&m).is_none());
            m.functions[2].captures = 1;
            let guard = m.functions[0].code.iter_mut().find(|i| matches!(i.op, Op::IsClosure { function: 2, .. })).unwrap();
            guard.op = Op::Const { dst: test, value: Const::Bool(true) };
            assert!(project(&m).is_none());
        }
    }

    #[test]
    fn a_borrowed_receiver_returns_its_store_only_after_the_loop_succeeds() {
        for method in [false, true] {
            let mut b = ir::Builder::new("total", 3);
            let (i, sum, test, x, y, value, callee) = (b.reg(), b.reg(), b.reg(), b.reg(), b.reg(), b.reg(), b.reg());
            let (done, fallback, inline) = (b.label(), b.label(), b.label());
            b.constant(i, Const::Num(0.0));
            b.constant(sum, Const::Num(0.0));
            let head = b.here();
            b.emit(Op::BranchCompare { op: ir::Compare::Lt, lhs: i, rhs: 1, when: false, to: done });
            b.set_field(0, "x", i);
            b.emit(Op::BranchCompare { op: ir::Compare::Eq, lhs: i, rhs: 2, when: true, to: fallback });
            if method {
                b.emit(Op::GetField { dst: callee, on: 0, name: Const::text("value"), called: true });
                b.emit(Op::IsClosure { dst: test, src: callee, function: 1 });
            } else {
                b.emit(Op::HasAccessor { dst: test, on: 0, name: Const::text("value"), setter: false, function: 1 });
            }
            b.branch(test, true, inline);
            b.bind(fallback);
            b.emit(Op::Throw { value: 0, keeps_frames: false });
            b.bind(inline);
            b.get_field(x, 0, "x");
            b.get_field(y, 0, "y");
            b.binary(value, ir::Arith::Add, x, y);
            b.binary(sum, ir::Arith::Add, sum, value);
            b.emit(Op::Increment { dst: i, src: i, by: 1 });
            b.jump(head);
            b.bind(done);
            b.ret([sum]);
            let mut g = ir::Builder::new("value", 1);
            g.function().traits.method = true;
            g.ret([0]);
            let mut m = ir::Module {
                functions: vec![b.finish().unwrap(), g.finish().unwrap()],
                rules: Rules::DOUBLE_NUMBERS.with(Rules::FIELDS_ARE_KEYS), ..Default::default()
            };
            let project = |m: &ir::Module| instances::project_entry(m, 0, &ir::live::Ends::of(&m.functions[0]), &Default::default());
            let copy = project(&m).unwrap();
            assert_eq!(copy.guards.members.len(), 1);
            let (site, f) = instance_entry(copy, 0, None).unwrap();
            assert_eq!(site.args, [(1, Kind::Num), (2, Kind::Num)]);
            assert_eq!(site.receiver_columns().iter().map(|c| c.written).collect::<Vec<_>>(), [true, false]);
            lumen_codegen::verify::verify(&f).unwrap();
            let call = |n: f64, stop: f64| run(&f, &mut BufferEnv { mem: vec![] },
                &[1, 17.0_f64.to_bits(), 3.0_f64.to_bits(), n.to_bits(), stop.to_bits()]).unwrap();
            assert_eq!(call(0.0, -1.0), [0, 0, 17.0_f64.to_bits()]);
            assert_eq!(call(4.0, -1.0), [0, 18.0_f64.to_bits(), 3.0_f64.to_bits()]);
            assert_eq!(call(4.0, 2.0), [1, 0, 0]);

            let store = m.functions[0].code.iter_mut().find(|i| matches!(i.op, Op::SetField { .. })).unwrap();
            store.op = Op::SetField { on: 1, name: Const::text("x"), src: i };
            assert!(project(&m).is_none());
        }
    }

    #[test]
    fn two_guarded_classes_share_field_registers_until_an_escape() {
        let mut b = ir::Builder::new("accumulate", 2);
        b.function().captures = 2;
        let (p, class, init, test, x, y, sum, one) = (b.reg(), b.reg(), b.reg(), b.reg(), b.reg(), b.reg(), b.reg(), b.reg());
        let (zero, two) = (b.reg(), b.reg());
        let (other, joined, slow, inline, escape) = (b.label(), b.label(), b.label(), b.label(), b.label());
        b.constant(one, Const::Num(1.0));
        b.constant(zero, Const::Num(0.0));
        b.constant(two, Const::Num(2.0));
        b.branch(0, false, other);
        for index in 0..2 {
            if index == 1 { b.bind(other); }
            b.emit(Op::GetCapture { dst: class, index });
            b.emit(Op::Instance { dst: p, init, class, asks: false });
            b.branch_nil(init, true, slow);
            b.emit(Op::IsClosure { dst: test, src: init, function: 1 });
            b.branch(test, false, slow);
            b.set_field(p, "left", zero);
            b.set_field(p, "right", if index == 0 { one } else { two });
            b.jump(joined);
        }
        b.bind(joined);
        let head = b.here();
        b.emit(Op::HasAccessor { dst: test, on: p, name: Const::text("value"), setter: false, function: 2 });
        b.branch(test, true, inline);
        b.bind(slow);
        b.emit(Op::Fail { code: 0 });
        b.bind(inline);
        b.get_field(x, p, "left");
        b.get_field(y, p, "right");
        b.binary(sum, ir::Arith::Add, x, y);
        b.set_field(p, "left", sum);
        b.emit(Op::BranchCompare { op: ir::Compare::Lt, lhs: sum, rhs: 1, when: true, to: head });
        b.emit(Op::BranchCompare { op: ir::Compare::Lt, lhs: 1, rhs: one, when: true, to: escape });
        b.ret([sum]);
        b.bind(escape);
        b.ret([p]);
        let mut ctor = ir::Builder::new("constructor", 3);
        ctor.function().traits.method = true;
        ctor.ret(ir::Args::none());
        let mut getter = ir::Builder::new("value", 1);
        getter.function().traits.method = true;
        getter.ret([0]);
        let mut m = ir::Module {
            functions: vec![b.finish().unwrap(), ctor.finish().unwrap(), getter.finish().unwrap()],
            rules: Rules::DOUBLE_NUMBERS.with(Rules::FIELDS_ARE_KEYS).with(Rules::FALSY_ZERO), ..Default::default()
        };
        let project = |m: &ir::Module| instances::project_entry(m, 0, &ir::live::Ends::of(&m.functions[0]), &Default::default());
        let copy = project(&m).unwrap();
        assert_eq!((copy.guards.births.len(), copy.guards.members.len()), (2, 2));
        assert!(copy.code.functions[0].code.iter().all(|i| !matches!(i.op,
            Op::Instance { .. } | Op::NewObject { .. } | Op::GetField { .. } | Op::SetField { .. } | Op::HasAccessor { .. })));
        let (_, f) = instance_entry(copy, 0, None).unwrap();
        lumen_codegen::verify::verify(&f).unwrap();
        let call = |which: f64, n: f64| run(&f, &mut BufferEnv { mem: vec![] }, &[1, which.to_bits(), n.to_bits()]).unwrap();
        assert_eq!(call(1.0, 5.0), [0, 5.0_f64.to_bits()]);
        assert_eq!(call(0.0, 5.0), [0, 6.0_f64.to_bits()]);
        assert_eq!(call(1.0, 0.0)[0], 1);

        let original = &mut m.functions[0];
        original.locals.push(ir::Local { name: "visible".into(), reg: p, from: 0, to: original.code.len() });
        assert!(project(&m).is_none());
        m.functions[0].locals.clear();
        let at = m.functions[0].code.iter().position(|i| matches!(i.op, Op::HasAccessor { .. })).unwrap();
        m.functions[0].code[at].op = Op::SetGlobal { name: Const::text("visible"), src: p };
        assert!(project(&m).is_none());
    }

    #[test]
    fn a_class_shares_the_layout_of_another_construction_only_with_the_same_parent() {
        for same in [true, false] {
            let mut b = ir::Builder::new("sum", 1);
            b.function().captures = 1;
            let (p, class, init, test, parent, base, x, sum) = (b.reg(), b.reg(), b.reg(), b.reg(), b.reg(), b.reg(), b.reg(), b.reg());
            let slow = b.label();
            b.constant(sum, Const::Num(0.0));
            for turn in 0..2 {
                b.emit(Op::GetCapture { dst: class, index: 0 });
                b.constant(x, Const::Num(f64::from(turn + 1)));
                b.emit(Op::Instance { dst: p, init, class, asks: true });
                b.emit(Op::IsClosure { dst: test, src: init, function: 1 });
                b.branch(test, false, slow);
                b.emit(Op::GetPrototype { dst: parent, src: class });
                b.emit(Op::FindInitializer { class: parent, member: Const::text("init"), dst: base, asks: false });
                b.emit(Op::IsClosure { dst: test, src: base, function: if same { 2 } else { 2 + turn as usize } });
                b.branch(test, false, slow);
                b.set_field(p, "left", x);
                b.set_field(p, "right", 0);
                b.get_field(x, p, "left");
                b.binary(sum, ir::Arith::Add, sum, x);
                b.get_field(x, p, "right");
                b.binary(sum, ir::Arith::Add, sum, x);
            }
            b.ret([sum]);
            b.bind(slow);
            b.fail(0);
            let mut method = ir::Builder::new("init", 2);
            method.function().traits.method = true;
            method.ret(ir::Args::none());
            let method = method.finish().unwrap();
            let m = ir::Module {
                functions: vec![b.finish().unwrap(), method.clone(), method.clone(), method],
                rules: Rules::DOUBLE_NUMBERS.with(Rules::FIELDS_ARE_KEYS), ..Default::default()
            };
            let copy = instances::project_entry(&m, 0, &ir::live::Ends::of(&m.functions[0]), &Default::default()).unwrap();
            let parents: Vec<_> = copy.guards.births.iter().map(|b| b.parents[0].function).collect();
            assert_eq!(parents, if same { vec![2] } else { vec![2, 3] });
            let (_, body) = instance_entry(copy, 0, None).unwrap();
            lumen_codegen::verify::verify(&body).unwrap();
            assert_eq!(run(&body, &mut BufferEnv { mem: vec![] }, &[1, 5.0_f64.to_bits()]).unwrap(), [0, 13.0_f64.to_bits()]);
        }
    }

    #[test]
    fn every_cycle_and_long_chain_of_twins_looks_at_the_depth() {
        let mut b = ir::Builder::new("any", 0);
        b.ret(ir::Args::none());
        let m = ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], ..Default::default() };
        let flows = [Flow::of(&m.functions[0]).unwrap()];
        let schedule = |count: usize, rejected: &[usize], calls: Vec<(usize, usize)>| {
            let mut a = Analysis::new(&m, &flows, &infer::module(&m));
            a.twins = (0..count).map(|n| {
                let outcome = if rejected.contains(&n) { Outcome::Rejected } else { Outcome::Returns(Kind::Num) };
                (Key { unit: 0, args: vec![None; n], project: false }, outcome)
            }).collect();
            a.calls = calls.into_iter().collect();
            a.schedule()
        };
        let (order, counted) = schedule(5, &[4], vec![(0, 1), (0, 2), (1, 2), (3, 0), (3, 4)]);
        assert_eq!(order, [2, 1, 0, 3]);
        assert!(counted.is_empty());
        assert_eq!(schedule(1, &[], vec![(0, 0)]).1, BTreeSet::from([0]));
        // Without the counted ones no cycle is left.
        let calls = vec![(0, 1), (1, 2), (2, 0), (2, 3), (3, 1)];
        let (order, counted) = schedule(4, &[], calls.clone());
        assert_eq!(order.len(), 4);
        let mut left: Vec<_> = calls.into_iter().filter(|(a, b)| !counted.contains(a) && !counted.contains(b)).collect();
        while let Some(at) = left.iter().position(|&(_, to)| !left.iter().any(|&(from, _)| from == to)) { left.remove(at); }
        assert!(left.is_empty());
        let count = 2 * MOST_UNCOUNTED + 1;
        let (_, counted) = schedule(count, &[], (1..count).map(|n| (n - 1, n)).collect());
        assert_eq!(counted.len(), 2);
    }

    #[test]
    fn only_a_twin_that_cannot_give_up_is_sure() {
        for (kind, checked, fails) in [(Kind::Num, false, false), (Kind::Int, true, true)] {
            let mut b = ir::Builder::new("sum", 2);
            let out = b.reg();
            b.binary(out, ir::Arith::Add, 0usize, 1usize);
            b.ret([out]);
            let mut m = ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], ..Default::default() };
            if checked { m.rules = m.rules.with(Rules::CHECKED_INTEGERS); }
            let flows = [Flow::of(&m.functions[0]).unwrap()];
            let mut a = Analysis::new(&m, &flows, &infer::module(&m));
            let key = Key { project: false, unit: 0, args: vec![Some(kind); 2] };
            let flow = a.flow(0, Some(&key)).unwrap();
            // A twin that looks at the depth can always give up.
            assert!(lower(&mut a, &key, kind, &flow, None).unwrap().1.fails);
            a.index.insert(key.clone(), 0);
            a.uncounted.insert(0);
            let (body, checks) = lower(&mut a, &key, kind, &flow, None).unwrap();
            assert_eq!(checks.fails, fails);
            lumen_codegen::verify::verify(&body).unwrap();
            let args = if kind == Kind::Num { [1.5_f64.to_bits(), 2.0_f64.to_bits()] } else { [3, 4] };
            let sum = if kind == Kind::Num { 3.5_f64.to_bits() } else { 7 };
            assert_eq!(run(&body, &mut BufferEnv { mem: vec![] }, &[0, args[0], args[1]]).unwrap(), [0, sum]);
        }
    }

    #[test]
    fn a_body_that_gives_one_value_has_a_twin_for_whoever_enters_it() {
        let build = |repeats: bool, gives: bool, method: bool| {
            let mut b = ir::Builder::new("entered", 2);
            let done = b.label();
            let head = b.here();
            b.branch(1, false, done);
            if repeats { b.jump(head); }
            b.bind(done);
            if gives { b.ret([0]); } else { b.ret(ir::Args::none()); }
            b.function().traits.method = method;
            b.finish().unwrap()
        };
        let entry = |f: ir::Function, init: Vec<usize>, one: bool| {
            let m = ir::Module { init, functions: vec![f], ..Default::default() };
            let flows = [Flow::of(&m.functions[0]).unwrap()];
            let a = Analysis::new(&m, &flows, &infer::module(&m));
            a.entry(0, one, Some(Kind::Num))
        };
        let (key, from) = entry(build(true, true, false), vec![], false).unwrap();
        assert_eq!((key.args, from), (vec![Some(Kind::Num); 2], vec![0, 1]));
        // Nothing is guessed about a receiver, and it keeps its place.
        let (key, from) = entry(build(true, true, true), vec![], false).unwrap();
        assert_eq!((key.args, from), (vec![None, Some(Kind::Num)], vec![0, 1]));
        assert!(entry(build(false, true, false), vec![], false).is_some());
        assert!(entry(build(true, true, false), vec![0], false).is_none());
        assert!(entry(build(true, false, false), vec![], false).is_none());
        assert!(entry(build(true, false, false), vec![], true).is_some());
        let mut variadic = build(true, true, false);
        variadic.traits.variadic = true;
        assert!(entry(variadic, vec![], false).is_none());
    }

    #[test]
    fn forwarded_text_units_require_an_unambiguous_method_and_receiver() {
        for (declared, receives, shadow) in [
            (true, true, false), (false, true, false), (true, false, false), (true, true, true),
        ] {
            let mut b = ir::Builder::new("pick", 2);
            let name = b.reg();
            let at = b.regs(3);
            b.emit(Op::GetField { dst: name, on: 0, name: Const::text("unit"), called: true });
            b.copy(at, 0);
            b.copy(at + 1, name);
            b.copy(at + 2, 1);
            b.emit(Op::Call {
                callee: at + 1, receiver: receives.then_some(at),
                args: ir::Args::one(at + 2), results: ir::Results::one(at + 1),
            });
            b.ret([at + 1]);
            let rules = Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::UTF16, abi::NumberFormat::Shortest)
                .with(Rules::DOUBLE_NUMBERS);
            let mut m = ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], rules, ..Default::default() };
            let method = (abi::ON_TEXT, "unit".into(), Intrinsic::TextUnitAt);
            if declared { m.library.methods.push(method.clone()); }
            if shadow { m.library.properties.push(method); }
            let caller = &m.functions[0];
            let flows = [Flow::of(caller).unwrap()];
            let types = infer::module(&m);
            let a = Analysis::new(&m, &flows, &types);
            let ends = ir::live::Ends::of(caller);
            let clean = ir::live::Clean::of(caller, &types[0], &ends);
            let plans = NumericCall::plans(&a, 0, &ends, &clean);
            if !declared || !receives || shadow { assert!(plans.is_empty()); continue; }
            let plan = &plans[&1];
            assert_eq!(plan.dispatch, Dispatch::TextUnit);
            assert_eq!(plan.pack.receiver, Some(0));
            assert_eq!(plan.args, [1]);
            assert_eq!(plan.result, Kind::Num);
        }
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn copied_object_conversions_need_a_compatible_hook_and_one_argument() {
        for (hook, eligible, extra) in [
            (Intrinsic::NumberOf, true, false), (Intrinsic::ToNumber, true, false),
            (Intrinsic::NumberOf, false, false), (Intrinsic::NumberOf, true, true),
            (Intrinsic::MultiplyInt32, true, false),
        ] {
            let mut b = ir::Builder::new("convert", 2);
            let callable = b.reg();
            let f = b.regs(3);
            b.get_global(callable, "coerce");
            b.copy(f, callable);
            b.copy(f + 1, 0);
            if extra { b.copy(f + 2, 1); b.call(f, f, [f + 1, f + 2]); }
            else { b.call(f, f, [f + 1]); }
            b.ret([f]);
            let mut rules = Rules::DOUBLE_NUMBERS;
            if eligible { rules = rules.with(Rules::COERCES_TO_NUMBER); }
            let mut m = ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], rules, ..Default::default() };
            m.library.globals.push(("coerce".into(), ir::Global::Callable {
                call: hook, construct: None, fields: Vec::new(),
            }));
            let flows = [Flow::of(&m.functions[0]).unwrap()];
            let types = infer::module(&m);
            let a = Analysis::new(&m, &flows, &types);
            let caller = &m.functions[0];
            let ends = ir::live::Ends::of(caller);
            let clean = ir::live::Clean::of(caller, &types[0], &ends);
            let plans = NumericCall::plans(&a, 0, &ends, &clean);
            if eligible && !extra && hook != Intrinsic::MultiplyInt32 {
                let plan = &plans[&1];
                assert_eq!(plan.dispatch, Dispatch::Conversion);
                assert_eq!(plan.args, [0]);
                assert_eq!(plan.id, hook as u32);
            } else {
                assert!(plans.is_empty());
            }
        }
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn namespace_expression_keeps_live_owners_and_rejects_effects() {
        for (used, property, alias, throws) in [
            (false, false, false, false), (true, false, false, false),
            (false, true, false, false), (false, false, true, false), (false, false, false, true),
        ] {
            let mut b = ir::Builder::new("combine", 1);
            let ns = b.reg();
            let callable = b.reg();
            let x = b.reg();
            let y = b.reg();
            let f = b.regs(3);
            b.get_global(ns, "lib");
            b.emit(Op::GetField { dst: callable, on: ns, name: Const::text("mix"), called: true });
            b.constant(x, Const::Num(2.));
            if property { b.get_field(y, 0, "data"); }
            else { b.binary(y, ir::Arith::Div, if alias { callable } else { 0 }, x); }
            b.copy(f, callable);
            b.copy(f + 1, y);
            b.copy(f + 2, x);
            b.call(f, f, [f + 1, f + 2]);
            b.ret([if used { ns } else { f }]);
            let mut rules = Rules::DOUBLE_NUMBERS;
            if throws { rules = rules.with(Rules::ZERO_DIVISION_THROWS); }
            let mut m = ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], rules, ..Default::default() };
            let v = ir::Global::Value(Const::Native(Intrinsic::MultiplyInt32));
            m.library.globals.push(("lib".into(), ir::Global::Library(vec![("mix".into(), v)])));
            let flows = [Flow::of(&m.functions[0]).unwrap()];
            let types = infer::module(&m);
            let a = Analysis::new(&m, &flows, &types);
            let caller = &m.functions[0];
            let ends = ir::live::Ends::of(caller);
            let clean = ir::live::Clean::of(caller, &types[0], &ends);
            let plans = NumericCall::plans(&a, 0, &ends, &clean);
            assert!(plans[&4].expression.is_none());
            if used || property || alias || throws { assert!(!plans.contains_key(&0)); continue; }
            let e = plans[&0].expression.as_ref().unwrap();
            assert!(matches!(e.derived.as_slice(), [Derived::Constant(_), Derived::Register(0), Derived::Binary(_, 1, 0)]));
            assert_eq!(e.arguments, [2, 0]);
        }
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn copied_namespace_values_only_nominate_declared_numeric_calls() {
        for (declared, method, live) in [(true, true, false), (false, true, false), (true, false, false), (true, true, true)] {
            let mut b = ir::Builder::new("combine", 2);
            let ns = b.reg();
            let callable = b.reg();
            let f = b.regs(3);
            b.get_global(ns, "numbers");
            b.emit(Op::GetField { dst: callable, on: ns, name: Const::text("join"), called: method });
            b.copy(f, callable);
            b.copy(f + 1, 1);
            b.copy(f + 2, 0);
            b.call(f, f, [f + 1, f + 2]);
            b.copy(ns, f);
            b.ret([if live { f } else { ns }]);
            let mut m = ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], rules: Rules::DOUBLE_NUMBERS, ..Default::default() };
            if declared {
                let v = ir::Global::Value(Const::Native(Intrinsic::MultiplyInt32));
                m.library.globals.push(("numbers".into(), ir::Global::Library(vec![("join".into(), v)])));
            }
            let flows = [Flow::of(&m.functions[0]).unwrap()];
            let types = infer::module(&m);
            let a = Analysis::new(&m, &flows, &types);
            let caller = &m.functions[0];
            let ends = ir::live::Ends::of(caller);
            let clean = ir::live::Clean::of(caller, &types[0], &ends);
            let plans = NumericCall::plans(&a, 0, &ends, &clean);
            if !declared || !method { assert!(plans.is_empty()); continue; }
            let plan = &plans[&2];
            assert_eq!(plan.args, [1, 0]);
            assert_eq!(plan.id, Intrinsic::MultiplyInt32 as u32);
            assert_eq!(plan.pack.function, callable as u32);
            assert_eq!(plan.pack.next, if live { 6 } else { 7 });
        }
    }

    #[test]
    fn a_library_that_is_as_declared_leaves_only_the_short_way() {
        let program = |other: bool| {
            let mut b = ir::Builder::new("half", 1);
            let (kept, on, f, out) = (b.reg(), b.reg(), b.reg(), b.reg());
            let (known, done) = (b.label(), b.label());
            b.emit(Op::Intact { dst: kept, steps: false });
            b.branch(kept, !other, known);
            // No such body can do this.
            b.get_global(on, "bag");
            b.emit(Op::GetField { dst: f, on, name: Const::text("fold"), called: true });
            b.call(out, f, [0]);
            b.jump(done);
            b.bind(known);
            b.library(out, Intrinsic::Floor, [0]);
            b.bind(done);
            b.ret([out]);
            ir::Module { rules: Rules::DOUBLE_NUMBERS, init: vec![0], functions: vec![b.finish().unwrap()], ..Default::default() }
        };
        let key = Key { project: false, unit: 0, args: vec![Some(Kind::Num)] };
        let m = program(false);
        let flows = [Flow::of(&m.functions[0]).unwrap()];
        let mut a = Analysis::new(&m, &flows, &infer::module(&m));
        let flow = a.flow(0, Some(&key)).unwrap();
        assert_eq!(flow.returns, Outcome::Returns(Kind::Num));
        let (body, checks) = lower(&mut a, &key, Kind::Num, &flow, None).unwrap();
        lumen_codegen::verify::verify(&body).unwrap();
        // Whoever calls it makes sure of the answer, also for those it calls.
        assert_eq!(checks.reads.keys().copied().collect::<Vec<_>>(), [INTACT]);
        let above = Dependencies { callees: BTreeSet::from([1]), ..Default::default() };
        assert!(requirements(&[above, checks], 0).0.contains_key(&INTACT));
        // Where the answer yes leads to the lookups there is none.
        let m = program(true);
        let flows = [Flow::of(&m.functions[0]).unwrap()];
        let mut a = Analysis::new(&m, &flows, &infer::module(&m));
        assert!(a.flow(0, Some(&key)).is_err());
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn library_calls_use_declared_id_and_deduplicate_reads() {
        // The name is deliberately unrelated to that of the function it stands for.
        let mut b = ir::Builder::new("combine", 2);
        let object = b.reg();
        let f = b.regs(3);
        for src in [0, f] {
            b.copy(f + 1, src);
            b.copy(f + 2, 1);
            b.get_global(object, "bag");
            b.emit(Op::GetField { dst: f, on: object, name: Const::text("fold"), called: true });
            b.call(f, f, [f + 1, f + 2]);
        }
        b.ret([f]);
        let mut m = ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], ..Default::default() };
        let product = Intrinsic::MultiplyInt32;
        m.library.globals.push(("bag".into(), ir::Global::Library(vec![("fold".into(), ir::Global::Value(Const::Native(product)))])));
        let flows = [Flow::of(&m.functions[0]).unwrap()];
        let mut a = Analysis::new(&m, &flows, &infer::module(&m));
        let key = Key { project: false, unit: 0, args: vec![Some(Kind::Num), Some(Kind::Num)] };
        let flow = a.flow(0, Some(&key)).unwrap();
        assert_eq!(flow.returns, Outcome::Returns(Kind::Int32));
        let (body, checks) = lower(&mut a, &key, Kind::Int32, &flow, None).unwrap();
        assert_eq!(checks.reads.len(), 1);
        assert_eq!(checks.reads[&0].len(), 1);
        assert_eq!(checks.reads[&0][&(m.rules.0, Some(b"fold".to_vec()))], (0, 3, product as u32));
        lumen_codegen::verify::verify(&body).unwrap();
        let values = [10, (-2.5_f64).to_bits(), 4294967299.0_f64.to_bits()];
        assert_eq!(run(&body, &mut BufferEnv { mem: vec![] }, &values).unwrap(), [0, u64::from((-18_i32) as u32)]);
        let invalid = Key { project: false, unit: 0, args: vec![Some(Kind::Bool), Some(Kind::Num)] };
        assert!(a.flow(0, Some(&invalid)).is_err());
        let Op::GetField { called, .. } = &mut m.functions[0].code[3].op else { panic!() };
        *called = false;
        let mut a = Analysis::new(&m, &flows, &infer::module(&m));
        assert!(a.flow(0, Some(&key)).is_err());
    }

    #[test]
    fn a_sequence_uses_the_current_backing_and_the_actual_length_binding() {
        use lumen_codegen::interp::Env;
        for (static_slot, global) in [(false, false), (true, false), (false, true)] {
            let mut b = ir::Builder::new("pick", 1);
            let (on, alias, len, x) = (b.reg(), b.reg(), b.reg(), b.reg());
            if global {
                b.get_global(on, "items");
            } else if static_slot {
                b.emit(Op::GetStatic { dst: on, index: 0, unset: true, once: true });
            } else {
                b.function().captures = 1;
                b.function().captured.push(ir::Captured { name: "items".into(), cell: false });
                b.emit(Op::GetCapture { dst: on, index: 0 });
            }
            if global { b.get_global(alias, "items"); } else { b.copy(alias, on); }
            b.get_field(len, on, "size");
            b.emit(Op::GetIndex { dst: x, on: alias, key: 0 });
            b.binary(x, ir::Arith::Add, x, len);
            b.ret([x]);
            let mut m = ir::Module {
                rules: Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::BYTES, abi::NumberFormat::Plain).with(Rules::DOUBLE_NUMBERS),
                init: vec![0], functions: vec![b.finish().unwrap()], ..Default::default()
            };
            if static_slot { m.statics = 1; }
            for kind in [abi::ON_LIST, abi::ON_TYPED] { m.library.properties.push((kind, "size".into(), Intrinsic::Length)); }
            let flows = [Flow::of(&m.functions[0]).unwrap()];
            let mut a = Analysis::new(&m, &flows, &infer::module(&m));
            let key = Key { unit: 0, project: true, args: vec![Some(Kind::Num)] };
            let flow = a.flow(0, Some(&key)).unwrap();
            let index = if static_slot { ir::STATIC as u32 } else { 0 };
            if global {
                assert_eq!(flow.inputs.order, [inputs::Read::Global { pc: 1 }]);
                assert_eq!(flow.inputs.at[&0].1, flow.inputs.at[&1].1);
            } else {
                assert_eq!(flow.inputs.order[0].kind(), Kind::Sequence(u64::from(index)));
            }
            let (f, _) = lower(&mut a, &key, Kind::Num, &flow, None).unwrap();
            lumen_codegen::verify::verify(&f).unwrap();
            let mut env = BufferEnv { mem: vec![0; 1024] };
            let args = [2, 0, 0.0_f64.to_bits(), 64];
            env.store(64, 4, u64::from(abi::REF));
            env.store(64 + u64::from(abi::BITS_OFFSET), 8, 128);
            env.store(128 + u64::from(abi::RECORD_SHAPE), 8, abi::PLAIN_LIST);
            let items = 128 + u64::from(abi::LIST_ITEMS);
            for (data, n, value) in [(640, 1, 41.5_f64), (768, 2, -3.0)] {
                env.store(items, 8, data);
                env.store(items + abi::LIST_LENGTH_OFFSET as u64, 8, n);
                env.store(data, 4, u64::from(abi::NUM));
                env.store(data + u64::from(abi::BITS_OFFSET), 8, value.to_bits());
                assert_eq!(run(&f, &mut env, &args).unwrap(), [0, (value + n as f64).to_bits()]);
                env.store(data, 4, u64::from(abi::HOLE));
                assert_eq!(run(&f, &mut env, &args).unwrap()[0], 1);
            }
            m.library.properties.pop();
            assert!(!matches!(inputs::records(&m, &m.functions[0]).get(&index), Some(Kind::Sequence(_))));
        }
    }

    #[test]
    fn immutable_captures_project_the_current_value_without_dereferencing_it() {
        let mut b = ir::Builder::new("offset", 1);
        b.function().captures = 1;
        b.function().captured.push(ir::Captured { name: "offset".into(), cell: false });
        let shift = b.reg();
        b.emit(Op::GetCapture { dst: shift, index: 0 });
        b.binary(shift, ir::Arith::Add, 0usize, shift);
        b.ret([shift]);
        let m = ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], ..Default::default() };
        let flows = [Flow::of(&m.functions[0]).unwrap()];
        let mut a = Analysis::new(&m, &flows, &infer::module(&m));
        let key = Key { unit: 0, project: true, args: vec![Some(Kind::Num)] };
        let flow = a.flow(0, Some(&key)).unwrap();
        assert_eq!(flow.returns, Outcome::Returns(Kind::Num));
        assert_eq!(flow.inputs.order, [
            inputs::Read::Capture { child: None, index: 0, by_value: true, kind: Kind::Num },
        ]);
        let (f, _) = lower(&mut a, &key, Kind::Num, &flow, None).unwrap();
        lumen_codegen::verify::verify(&f).unwrap();
        for n in [-4.25_f64, 18.0] {
            let args = [2, 3.0_f64.to_bits(), n.to_bits()];
            assert_eq!(run(&f, &mut BufferEnv { mem: vec![] }, &args).unwrap(), [0, (3.0 + n).to_bits()]);
        }
    }

    #[test]
    fn short_circuits_thread_equal_boolean_tests_without_skipping_alternatives() {
        for when in [false, true] {
            let mut b = ir::Builder::new("combine", 3);
            let one = b.label();
            let two = b.label();
            let done = b.label();
            b.branch(0, when, one);
            b.copy(0, 1);
            b.bind(one);
            b.branch(0, when, two);
            b.copy(0, 2);
            b.bind(two);
            b.branch(0, !when, done);
            b.copy(0, 0);
            b.bind(done);
            b.ret([0]);
            let m = ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], ..Default::default() };
            let f = &m.functions[0];
            let flows = [Flow::of(f).unwrap()];
            let mut a = Analysis::new(&m, &flows, &infer::module(&m));
            let key = Key { unit: 0, project: true, args: vec![Some(Kind::Bool); 3] };
            let mut flow = a.flow(0, Some(&key)).unwrap();
            assert_eq!(flow.taken(f, 0, when, 2), 4);
            let edges = flow.taken_edges(f);
            assert_eq!(edges[&0], 4);
            assert!(!edges.values().any(|&to| to == 2));
            assert!(edges.values().any(|&to| to == 4));
            assert_eq!(flow.taken(f, 1, when, 2), 2);
            assert_eq!(flow.taken(f, 0, !when, 2), 2);
            let (compiled, _) = lower(&mut a, &key, Kind::Bool, &flow, None).unwrap();
            lumen_codegen::verify::verify(&compiled).unwrap();
            for bits in 0..8 {
                let v = [bits & 1, bits >> 1 & 1, bits >> 2 & 1];
                let expected = v.into_iter().find(|&x| x == u64::from(when)).unwrap_or(v[2]);
                let got = run(&compiled, &mut BufferEnv { mem: vec![] }, &[4, v[0], v[1], v[2]]).unwrap();
                assert_eq!(got, [0, expected]);
            }
            flow.states.remove(&2);
            flow.restart.insert(2);
            assert_eq!(flow.taken(f, 0, when, 2), 2);
            assert_eq!(flow.taken_edges(f)[&0], 2);
        }
    }

    #[test]
    fn field_guards_do_not_survive_an_effect_or_a_method_lookup() {
        let field = |called| Op::GetField { dst: 1, on: 0, name: Const::text("key"), called };
        assert!(preserves_field(&field(false)));
        assert!(!preserves_field(&field(true)));
        assert!(!preserves_field(&Op::SetField { on: 0, name: Const::text("key"), src: 2 }));
        assert!(!preserves_field(&Op::SetIndex { on: 1, key: 0, src: 2 }));
        assert!(!preserves_field(&Op::Release { src: 0 }));
    }

    #[test]
    fn captured_accumulator_commits_after_guards_and_reloads_both_forms() {
        let mut b = ir::Builder::new("accumulate", 2);
        b.function().captures = 1;
        let (r, cell) = (b.reg(), b.reg());
        let again = b.label();
        b.emit(Op::GetCapturedCell { dst: r, index: 0 });
        b.branch(0, false, again);
        b.binary(r, ir::Arith::Add, r, 1_usize);
        b.emit(Op::SetCapturedCell { index: 0, src: r });
        b.bind(again);
        b.emit(Op::GetCapture { dst: cell, index: 0 });
        b.emit(Op::GetCell { dst: r, cell, unset: true });
        b.check_set(r, "amount");
        b.binary(r, ir::Arith::Add, r, 1_usize);
        b.emit(Op::SetCapturedCell { index: 0, src: r });
        b.emit(Op::GetCapturedCell { dst: r, index: 0 });
        b.ret([r]);
        let m = ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], ..Default::default() };
        let flows = [Flow::of(&m.functions[0]).unwrap()];
        let mut a = Analysis::new(&m, &flows, &infer::module(&m));
        let key = Key { project: true, unit: 0, args: vec![Some(Kind::Bool), Some(Kind::Num)] };
        let flow = a.flow(0, Some(&key)).unwrap();
        assert_eq!(flow.returns, Outcome::Returns(Kind::Num));
        assert_eq!(a.leaf_environment(0), 0);
        assert!(flow.inputs.order.is_empty());
        assert!(flow.restart.is_empty());
        let (body, checks) = lower(&mut a, &key, Kind::Num, &flow, None).unwrap();
        assert_eq!(checks.staged, Some((Location::Capture(0), Kind::Num)));
        lumen_codegen::verify::verify(&body).unwrap();
        for (take, result) in [(1, 4.5_f64), (0, 3.25)] {
            let at = 16 + abi::BITS_OFFSET as usize;
            let mut env = BufferEnv { mem: vec![0; at + 8] };
            env.mem[at..].copy_from_slice(&2_f64.to_le_bytes());
            assert_eq!(run(&body, &mut env, &[5, take, 1.25_f64.to_bits(), 16]).unwrap(), [0, result.to_bits()]);
            assert_eq!(env.mem[at..], result.to_le_bytes());
        }
        let target = Kind::Child { unit: 0, index: 0 };
        assert!(a.nested_key(m.rules, target, &Regs::new(), &[0, 1], None).is_none());
        let mut aliases = m.functions[0].clone();
        aliases.captures = 2;
        assert!(inputs::staged(&m, &aliases).is_none());
    }

    #[test]
    fn direct_projection_excludes_slots_used_as_cells() {
        let mut b = ir::Builder::new("mixed", 0);
        b.function().captures = 3;
        let r = b.reg();
        for index in 0..3 {
            b.function().captured.push(ir::Captured { name: "parameter".into(), cell: index == 1 });
            b.emit(Op::GetCapture { dst: r, index });
        }
        b.emit(Op::GetCapturedCell { dst: r, index: 0 });
        b.ret([r]);
        let f = b.finish().unwrap();
        assert_eq!(inputs::values(&f), BTreeSet::from([2]));
    }

    #[test]
    fn projections_follow_copies_and_reuse_checked_scalar_inputs() {
        let mut b = ir::Builder::new("affine", 1);
        b.function().captures = 1;
        let (p, x, y, factor) = (b.reg(), b.reg(), b.reg(), b.reg());
        b.copy(p, 0);
        b.get_field(x, p, "alpha");
        b.emit(Op::GetCapture { dst: factor, index: 0 });
        b.emit(Op::GetCell { dst: factor, cell: factor, unset: true });
        b.check_set(factor, "gain");
        b.binary(x, ir::Arith::Mul, x, factor);
        b.get_field(y, 0, "beta");
        b.binary(x, ir::Arith::Add, x, y);
        b.get_field(y, p, "alpha");
        b.binary(x, ir::Arith::Sub, x, y);
        b.emit(Op::GetCapturedCell { dst: factor, index: 0 });
        b.binary(x, ir::Arith::Sub, x, factor);
        b.ret([x]);
        let m = ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], ..Default::default() };
        let flows = [Flow::of(&m.functions[0]).unwrap()];
        let mut a = Analysis::new(&m, &flows, &infer::module(&m));
        let (key, from) = a.key(m.rules, 0, &Regs::new(), &[19], None, Some(Kind::Num)).unwrap();
        assert_eq!(key.args, [Some(Kind::Record(0))]);
        let flow = a.flow(0, Some(&key)).unwrap();
        let (f, checks) = lower(&mut a, &key, Kind::Num, &flow, None).unwrap();
        assert_eq!(checks.inputs, [
            inputs::Read::Field { arg: 0, pc: 1 }, inputs::Read::Capture { by_value: false, child: None, index: 0, kind: Kind::Num }, inputs::Read::Field { arg: 0, pc: 6 },
        ]);
        assert!(matches!(checks.inputs[0].bind(&from, |pc| pc as u32 + 1), Input::Field { on: 19, site: 2 }));
        lumen_codegen::verify::verify(&f).unwrap();
        let args = [2, 3.0_f64.to_bits(), 17.0_f64.to_bits(), 5.0_f64.to_bits()];
        assert_eq!(run(&f, &mut BufferEnv { mem: vec![] }, &args).unwrap(), [0, 36.0_f64.to_bits()]);
        let nested = Key { project: false, ..key };
        assert!(a.flow(0, Some(&nested)).is_err());
    }

    #[test]
    fn record_projection_proves_a_copied_destructuring_input_is_not_nullish() {
        for nil_only in [true, false] {
            let mut b = ir::Builder::new("decode", 1);
            let p = b.reg();
            b.copy(p, 0);
            let present = b.label();
            b.emit(Op::BranchNil { test: p, when: false, empty: !nil_only, to: present });
            b.emit(Op::Fail { code: 5 });
            b.bind(present);
            b.get_field(p, p, "value");
            b.ret([p]);
            let m = ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], ..Default::default() };
            let flows = [Flow::of(&m.functions[0]).unwrap()];
            let mut a = Analysis::new(&m, &flows, &infer::module(&m));
            let (mut key, _) = a.key(m.rules, 0, &Regs::new(), &[19], None, Some(Kind::Num)).unwrap();
            assert_eq!(key.args, [Some(Kind::Record(0))]);
            let flow = a.flow(0, Some(&key)).unwrap();
            let (f, checks) = lower(&mut a, &key, Kind::Num, &flow, None).unwrap();
            assert_eq!(checks.inputs, [inputs::Read::Field { arg: 0, pc: 3 }]);
            lumen_codegen::verify::verify(&f).unwrap();
            let bits = (-0.0_f64).to_bits();
            assert_eq!(run(&f, &mut BufferEnv { mem: vec![] }, &[2, bits]).unwrap(), [0, bits]);
            let mut regs = Regs::from([(0, Kind::Record(0))]);
            assert!(a.apply(0, 1, Some(&key), &Act::If { test: 0, when: false, to: 3 }, &mut regs).is_err());
            key.args[0] = None;
            assert!(a.flow(0, Some(&key)).is_err());
        }
    }

    #[test]
    fn projections_cannot_replace_method_lookups_or_arbitrary_records() {
        for called in [true, false] {
            let mut b = ir::Builder::new("update", 1);
            let dst = b.reg();
            b.emit(Op::GetField { dst, on: 0, name: Const::text("update"), called });
            b.ret([dst]);
            let mut m = ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], ..Default::default() };
            if !called { m.rules = m.rules.with(Rules::FIELD_ROLES); }
            let flows = [Flow::of(&m.functions[0]).unwrap()];
            let mut a = Analysis::new(&m, &flows, &infer::module(&m));
            for arg in [Kind::Record(0), Kind::Object, Kind::Num] {
                let key = Key { project: true, unit: 0, args: vec![Some(arg)] };
                assert!(a.flow(0, Some(&key)).is_err());
            }
        }
    }

    #[test]
    fn typed_map_reads_need_the_declared_method_and_a_guarded_result() {
        let mut b = ir::Builder::new("cached", 2);
        let recv = b.regs(3);
        let found = b.label();
        b.emit(Op::GetField { dst: recv + 1, on: 0, name: Const::text("obtain"), called: true });
        b.copy(recv, 0);
        b.copy(recv + 2, 1);
        b.emit(Op::Call {
            callee: recv + 1, receiver: Some(recv), args: ir::Args::one(recv + 2),
            results: Results::To { first: recv + 1, count: 1 },
        });
        b.branch(recv + 1, true, found);
        b.constant(recv + 1, Const::Native(Intrinsic::TypedNew));
        b.ret([recv + 1]);
        b.bind(found);
        b.ret([recv + 1]);
        let mut m = ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], ..Default::default() };
        let flows = [Flow::of(&m.functions[0]).unwrap()];
        let method = (abi::ON_MAP, "obtain".to_string(), Intrinsic::MapGet);
        m.library.methods.push(method.clone());
        let k = Key { unit: 0, project: true, args: vec![Some(Kind::Borrowed), Some(Kind::Borrowed)] };
        let mut a = Analysis::new(&m, &flows, &infer::module(&m));
        assert_eq!(a.parameters[0], BTreeMap::from([(0, Kind::Borrowed), (1, Kind::Borrowed)]));
        let flow = a.flow(0, Some(&k)).unwrap();
        assert_eq!(flow.returns, Outcome::Returns(Kind::PackedHit));
        assert!(!flow.states.contains_key(&5));
        assert_eq!(Kind::PackedHit.tag(), None);
        let mut other = k.clone();
        other.args[1] = Some(Kind::Num);
        assert!(a.flow(0, Some(&other)).is_err());

        m.library.properties.push(method);
        let mut a = Analysis::new(&m, &flows, &infer::module(&m));
        assert!(a.flow(0, Some(&k)).is_err());
        m.library.properties.clear();
        m.library.methods[0].2 = Intrinsic::MapHas;
        let mut a = Analysis::new(&m, &flows, &infer::module(&m));
        assert!(a.flow(0, Some(&k)).is_err());
    }

    #[test]
    fn large_modules_leave_room_for_later_requests_and_bound_each_function() {
        assert_eq!(twin_budget(usize::MAX), 8192);
        let mut f = ir::Builder::new("id", 1);
        f.ret([0]);
        let m = ir::Module { functions: vec![f.finish().unwrap(); 530], ..Default::default() };
        let flows: Vec<_> = m.functions.iter().map(|f| Flow::of(f).unwrap()).collect();
        let mut a = Analysis::new(&m, &flows, &infer::module(&m));
        let key = |unit, args| Key { unit, args, project: false };
        for u in 0..530 {
            assert!(matches!(a.demand(&key(u, vec![Some(Kind::Num)])), Outcome::Pending));
        }
        for kind in [None, Some(Kind::Int), Some(Kind::Bool), Some(Kind::Borrowed), Some(Kind::Nil)] {
            assert!(matches!(a.demand(&key(529, vec![kind])), Outcome::Pending));
        }
        assert!(matches!(a.demand(&key(529, vec![Some(Kind::Packed)])), Outcome::Rejected));
        assert!(matches!(a.demand(&key(529, vec![Some(Kind::Num)])), Outcome::Pending));
        assert!(matches!(a.demand(&key(528, vec![Some(Kind::Packed)])), Outcome::Pending));
        assert_eq!(a.limited, 1);
    }

    #[test]
    fn a_variant_recovers_from_a_run_of_failed_guards() {
        let mut f = Function::new("retry", Signature::new(vec![Type::I64, Type::I32], vec![Type::I32]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let (p, miss) = (b.block_params(entry)[0], b.block_params(entry)[1]);
        let (cold, fail, done) = (b.create_block(), b.create_block(), b.create_block());
        let count = b.load(MemKind::I32, p, 0);
        attempt(&mut b, p, count, cold);
        b.brif(miss, fail, &[], done, &[]);
        b.switch_to_block(fail);
        failed(&mut b, p, count);
        b.jump(done, &[]);
        b.switch_to_block(cold);
        let skipped = b.iconst(Type::I32, 0);
        b.ret(&[skipped]);
        b.switch_to_block(done);
        let taken = b.iconst(Type::I32, 1);
        b.ret(&[taken]);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let mut env = BufferEnv { mem: vec![0; 8] };
        for _ in 0..ATTEMPTS { assert_eq!(run(&f, &mut env, &[0, 1]).unwrap(), [1]); }
        for _ in 0..RETRY_AFTER { assert_eq!(run(&f, &mut env, &[0, 0]).unwrap(), [0]); }
        assert_eq!(run(&f, &mut env, &[0, 0]).unwrap(), [1]);
        assert_eq!(env.mem, vec![0; 8]);
    }

    #[test]
    fn branch_only_index_projection_requires_the_last_use_on_both_edges() {
        for keep in [false, true] {
            let mut b = ir::Builder::new("test", 2);
            let dst = b.reg();
            b.emit(Op::GetIndex { dst, on: 0, key: 1 });
            let yes = b.label();
            b.branch(dst, true, yes);
            b.ret([1]);
            b.bind(yes);
            b.ret([if keep { dst } else { 1 }]);
            let m = ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], ..Default::default() };
            let flows = [Flow::of(&m.functions[0]).unwrap()];
            let mut a = Analysis::new(&m, &flows, &infer::module(&m));
            a.packed = true;
            a.find_truth_items(0, &ir::live::Ends::of(&m.functions[0]));
            let expected = if keep { Kind::Borrowed } else { Kind::Bool };
            assert_eq!(a.item_kind(0, 0, dst as u32, &Regs::new()), expected);
        }
    }

    #[test]
    fn only_a_consumed_indexed_value_can_be_replaced_by_its_truth() {
        for (in_place, live) in [(true, true), (false, true), (false, false)] {
            let mut b = ir::Builder::new("truth", 2);
            let dst = b.reg();
            let out = if in_place { dst } else { b.reg() };
            b.emit(Op::GetIndex { dst, on: 0, key: 1 });
            b.emit(Op::Truth { dst: out, src: dst, negate: true });
            b.ret([if live { dst } else { out }]);
            let m = ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], ..Default::default() };
            let flows = [Flow::of(&m.functions[0]).unwrap()];
            let mut a = Analysis::new(&m, &flows, &infer::module(&m));
            a.packed = true;
            a.find_truth_items(0, &ir::live::Ends::of(&m.functions[0]));
            let expected = if live && !in_place { Kind::Borrowed } else { Kind::Bool };
            assert_eq!(a.item_kind(0, 0, dst as u32, &Regs::new()), expected);
        }
    }

    #[test]
    fn an_element_that_is_passed_on_is_what_the_callee_first_needs() {
        for counts in [true, false] {
            // `f(0, 1, 2) = g(0[1], 0[2])`, where `g` computes with both or reads a field of the second.
            let mut f = ir::Builder::new("passes", 4);
            let (x, y) = (f.reg(), f.reg());
            let at = f.regs(3);
            f.emit(Op::GetIndex { dst: x, on: 0, key: 1 });
            f.emit(Op::GetIndex { dst: y, on: 0, key: 2 });
            f.copy(at, 3);
            f.copy(at + 1, x);
            f.copy(at + 2, y);
            f.call(at, at, [at + 1, at + 2]);
            f.ret([at]);
            let mut g = ir::Builder::new("takes", 2);
            let out = g.reg();
            if counts { g.binary(out, ir::Arith::Mul, 0, 1); } else { g.get_field(out, 1, "x"); }
            g.ret([out]);
            let m = ir::Module { init: vec![0], functions: vec![f.finish().unwrap(), g.finish().unwrap()], ..Default::default() };
            let flows = [Flow::of(&m.functions[0]).unwrap(), Flow::of(&m.functions[1]).unwrap()];
            let mut a = Analysis::new(&m, &flows, &infer::module(&m));
            let known = Regs::from([(3, Kind::Func(1))]);
            assert!(!a.numeric_item(0, 0, x as u32, &known), "no program without such arrays needs the guess");
            a.packed = true;
            assert_eq!(a.numeric_item(0, 0, x as u32, &known), counts);
            assert_eq!(a.numeric_item(0, 1, y as u32, &known), counts);
            assert!(!a.numeric_item(0, 0, x as u32, &Regs::new()), "an unknown callee");
        }
    }

    #[test]
    fn conditional_store_restarts_before_the_write_on_either_edge() {
        for taken in [false, true] {
            let mut b = ir::Builder::new("conditional", 3);
            let edge = b.label();
            b.branch(0, true, edge);
            if taken { b.ret([2]); b.bind(edge); }
            b.emit(Op::SetIndex { on: 1, key: 2, src: 2 });
            if !taken { b.bind(edge); }
            b.ret([2]);
            let m = ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], ..Default::default() };
            let flows = [Flow::of(&m.functions[0]).unwrap()];
            let mut a = Analysis::new(&m, &flows, &infer::module(&m));
            let key = Key { unit: 0, project: false, args: vec![Some(Kind::Bool), None, Some(Kind::Num)] };
            let ordinary = a.flow(0, None).unwrap();
            assert!(ordinary.restart.is_empty());
            let flow = a.flow(0, Some(&key)).unwrap();
            assert_eq!(flow.returns, Outcome::Returns(Kind::Num));
            assert_eq!(flow.restart.len(), 1);
            let pc = *flow.restart.first().unwrap();
            assert!(ordinary.states.contains_key(&pc));
            assert!(!flow.states.contains_key(&pc));
            let (f, _) = lower(&mut a, &key, Kind::Num, &flow, None).unwrap();
            lumen_codegen::verify::verify(&f).unwrap();
            let bits = (-0.0f64).to_bits();
            let mut env = BufferEnv { mem: vec![] };
            assert_eq!(run(&f, &mut env, &[1, u64::from(taken), bits]).unwrap()[0], 1);
            assert_eq!(run(&f, &mut env, &[1, u64::from(!taken), bits]).unwrap(), [0, bits]);
        }
    }

    #[test]
    fn a_checked_packed_writer_can_only_commit_at_an_outer_numeric_call() {
        let mut b = ir::Builder::new("bump", 3);
        let value = b.reg();
        b.emit(Op::GetIndex { dst: value, on: 0, key: 1 });
        b.binary(value, ir::Arith::Add, value, 2usize);
        b.emit(Op::SetIndex { on: 0, key: 1, src: value });
        b.emit(Op::GetIndex { dst: value, on: 0, key: 1 });
        b.ret([value]);
        let mut m = ir::Module {
            rules: Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::BYTES, abi::NumberFormat::Plain)
                .with(Rules::DOUBLE_NUMBERS).with(Rules::PROTOTYPE_FIELD),
            init: vec![0], functions: vec![b.finish().unwrap()], ..Default::default()
        };
        let key = Key { unit: 0, project: true, args: vec![Some(Kind::Packed), Some(Kind::Num), Some(Kind::Num)] };
        for hooked in [false, true] {
            if hooked { m.library.hooks.push((abi::Hook::SetIndex, "write".into())); }
            let flows = [Flow::of(&m.functions[0]).unwrap()];
            let mut a = Analysis::new(&m, &flows, &infer::module(&m));
            a.packed = true;
            let flow = a.flow(0, Some(&key));
            if hooked { assert!(flow.is_err()); continue; }
            let flow = flow.unwrap();
            assert!(flow.restart.is_empty());
            let (f, checks) = lower(&mut a, &key, Kind::Num, &flow, None).unwrap();
            assert!(checks.logs_stores);
            assert_eq!(f.sig.params.len(), 5);
            lumen_codegen::verify::verify(&f).unwrap();
            let inner = Key { project: false, ..key.clone() };
            assert!(a.flow(0, Some(&inner)).is_err());
        }
    }

    #[test]
    fn read_only_view_parameters_do_not_escape_or_specialize_stores() {
        let mut b = ir::Builder::new("pick", 2);
        let (source, result) = (b.reg(), b.reg());
        b.copy(source, 0);
        b.emit(Op::GetIndex { dst: result, on: source, key: 1 });
        b.ret([result]);
        let mut m = ir::Module {
            rules: Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::BYTES, abi::NumberFormat::Plain).with(Rules::DOUBLE_NUMBERS),
            init: vec![0], functions: vec![b.finish().unwrap()], ..Default::default()
        };
        let flows = [Flow::of(&m.functions[0]).unwrap()];
        let mut a = Analysis::new(&m, &flows, &infer::module(&m));
        assert_eq!(a.parameters[0].get(&0), Some(&Kind::Packed));
        let predict = |a: &Analysis<'_>| a.key(m.rules, 0, &Regs::new(), &[7, 8], None, Some(Kind::Num)).unwrap().0;
        assert_eq!(predict(&a).args, [None, Some(Kind::Num)]);
        a.packed = true;
        let key = predict(&a);
        assert_eq!(key.args, [Some(Kind::Packed), Some(Kind::Num)]);
        let flow = a.flow(0, Some(&key)).unwrap();
        assert_eq!(flow.returns, Outcome::Returns(Kind::Num));
        let (body, _) = lower(&mut a, &key, Kind::Num, &flow, None).unwrap();
        lumen_codegen::verify::verify(&body).unwrap();
        assert!(Kind::Packed.tag().is_none());
        for op in [Op::SetIndex { on: source, key: 1, src: 1 }, Op::Copy { dst: result, src: source }] {
            m.functions[0].code[1].op = op;
            let flows = [Flow::of(&m.functions[0]).unwrap()];
            let mut a = Analysis::new(&m, &flows, &infer::module(&m));
            assert!(a.flow(0, Some(&key)).is_err());
        }
    }

    #[test]
    fn named_keys_require_plain_field_rules_and_cannot_escape_as_pointers() {
        let mut b = ir::Builder::new("total", 2);
        let (r, out) = (b.reg(), b.reg());
        b.emit(Op::GetIndex { dst: r, on: 0, key: 1 });
        b.binary(out, ir::Arith::Add, r, r);
        b.ret([out]);
        let base = Rules::FIELDS_ARE_KEYS.with(Rules::PROTOTYPE_FIELD);
        let mut m = ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], rules: base, ..Default::default() };
        let key = Key { project: true, unit: 0, args: vec![Some(Kind::Borrowed), Some(Kind::KeyWord)] };
        for (rules, allowed) in [(base, true), (base.with(Rules::FIELD_ROLES), false),
            (Rules::PROTOTYPE_FIELD, false), (Rules::FIELDS_ARE_KEYS, false)] {
            m.rules = rules;
            let flows = [Flow::of(&m.functions[0]).unwrap()];
            let mut a = Analysis::new(&m, &flows, &infer::module(&m));
            let flow = a.flow(0, Some(&key));
            assert_eq!(flow.is_ok(), allowed);
            if let Ok(flow) = flow {
                assert_eq!(flow.states[&1][&(r as u32)], Kind::Borrowed);
                assert_eq!(flow.returns, Outcome::Returns(Kind::Num));
            }
        }
        m.rules = base;
        m.library.hooks.push((abi::Hook::GetIndex, "access".into()));
        let flows = [Flow::of(&m.functions[0]).unwrap()];
        let mut a = Analysis::new(&m, &flows, &infer::module(&m));
        assert!(a.flow(0, Some(&key)).is_err());
        assert_eq!(Kind::KeyWord.tag(), None);
    }

    #[test]
    fn borrowed_reads_follow_nested_containers_but_cannot_escape_or_mutate() {
        let mut b = ir::Builder::new("occupied", 2);
        let (source, item, value, literal, result) = (b.reg(), b.reg(), b.reg(), b.reg(), b.reg());
        b.get_field(source, 0, "rows");
        b.emit(Op::GetIndex { dst: item, on: source, key: 1 });
        b.get_field(value, item, "state");
        b.constant(literal, Const::text("open"));
        b.emit(Op::Compare { dst: result, op: ir::Compare::Strict, lhs: literal, rhs: value });
        b.ret([result]);
        let mut m = ir::Module {
            rules: Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::BYTES, abi::NumberFormat::Plain).with(Rules::DOUBLE_NUMBERS),
            init: vec![0], functions: vec![b.finish().unwrap()], ..Default::default()
        };
        let flows = [Flow::of(&m.functions[0]).unwrap()];
        let mut a = Analysis::new(&m, &flows, &infer::module(&m));
        let (key, _) = a.key(m.rules, 0, &Regs::new(), &[7, 8], None, Some(Kind::Num)).unwrap();
        assert_eq!(key.args, [Some(Kind::Borrowed), Some(Kind::Num)]);
        let predicted = Regs::from([(7, Kind::Method(0))]);
        let outer = a.key(m.rules, 0, &predicted, &[7, 8], None, Some(Kind::Num)).unwrap().0;
        assert_eq!(outer, key);
        let nested = a.key(m.rules, 0, &predicted, &[7, 8], None, None).unwrap().0;
        assert_eq!(nested.args[0], None);
        let flow = a.flow(0, Some(&key)).unwrap();
        assert_eq!(flow.returns, Outcome::Returns(Kind::Bool));
        let (body, _) = lower(&mut a, &key, Kind::Bool, &flow, None).unwrap();
        lumen_codegen::verify::verify(&body).unwrap();
        assert!(Kind::Borrowed.tag().is_none() && Kind::NumericFields.tag().is_none());
        // An own hook on rows can return a different record even when
        // the dense element exists. Never compare the unhooked state.
        let mut hooked = m.clone();
        hooked.library.hooks.push((abi::Hook::GetIndex, "read".into()));
        let plain = hooked.rules.with(Rules::FIELDS_ARE_KEYS);
        for (rules, expected) in [(plain, true), (plain.with(Rules::PROTOTYPE_FIELD), false)] {
            hooked.rules = rules;
            let flows = [Flow::of(&hooked.functions[0]).unwrap()];
            let mut a = Analysis::new(&hooked, &flows, &infer::module(&hooked));
            assert_eq!(a.flow(0, Some(&key)).is_ok(), expected);
        }
        for op in [
            Op::Compare { dst: result, op: ir::Compare::Eq, lhs: value, rhs: literal },
            Op::Copy { dst: result, src: value },
            Op::SetIndex { on: source, key: 1, src: value },
            Op::GetField { dst: result, on: item, name: Const::text("run"), called: true },
        ] {
            m.functions[0].code[4].op = op;
            let flows = [Flow::of(&m.functions[0]).unwrap()];
            let mut a = Analysis::new(&m, &flows, &infer::module(&m));
            assert!(a.flow(0, Some(&key)).is_err());
        }
    }

    #[test]
    fn a_borrowed_numeric_operand_is_loaded_only_after_a_current_tag_guard() {
        let mut b = ir::Builder::new("combine", 1);
        let x = b.reg();
        b.binary(x, ir::Arith::Add, 0, 0usize);
        b.ret([x]);
        let m = ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], ..Default::default() };
        let flows = [Flow::of(&m.functions[0]).unwrap()];
        let mut a = Analysis::new(&m, &flows, &infer::module(&m));
        let key = Key { project: true, unit: 0, args: vec![Some(Kind::Borrowed)] };
        let flow = a.flow(0, Some(&key)).unwrap();
        assert_eq!(flow.returns, Outcome::Returns(Kind::Num));
        assert_eq!(flow.states[&0][&0], Kind::Borrowed);
        assert_eq!(flow.states[&1][&0], Kind::Num);
        let (f, _) = lower(&mut a, &key, Kind::Num, &flow, None).unwrap();
        lumen_codegen::verify::verify(&f).unwrap();
        let mut env = BufferEnv { mem: vec![0; abi::WORD_BYTES as usize] };
        let (t, p) = (abi::TAG_OFFSET as usize, abi::BITS_OFFSET as usize);
        for tag in [abi::NUM, abi::INT, abi::REF, abi::HOLE, abi::SHORT, abi::BOOL, abi::NUM] {
            for n in [-0.0f64, -1.25, 4.5] {
                env.mem[t..t + 4].copy_from_slice(&tag.to_le_bytes());
                env.mem[p..p + 8].copy_from_slice(&n.to_bits().to_le_bytes());
                let result = run(&f, &mut env, &[3, 0, 0]).unwrap();
                if tag == abi::NUM { assert_eq!(result, [0, (n + n).to_bits()]); }
                else { assert_ne!(result[0], 0); }
            }
        }
    }

    #[test]
    fn captured_paths_read_numbers_after_nested_and_conditional_properties() {
        let mut b = ir::Builder::new("shade", 1);
        b.function().captures = 1;
        let (root, child, value, condition) = (b.reg(), b.reg(), b.reg(), b.reg());
        let off = b.label();
        b.emit(Op::GetCapturedCell { dst: root, index: 0 });
        b.get_field(condition, root, "enabled");
        b.emit(Op::Branch { test: condition, when: false, to: off });
        b.get_field(child, root, "colors");
        b.get_field(value, child, "red");
        b.binary(value, ir::Arith::Mul, value, 0usize);
        b.ret([value]);
        b.bind(off);
        b.ret([0]);
        let m = ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], ..Default::default() };
        let flows = [Flow::of(&m.functions[0]).unwrap()];
        let mut a = Analysis::new(&m, &flows, &infer::module(&m));
        let key = Key { project: true, unit: 0, args: vec![Some(Kind::Num)] };
        let flow = a.flow(0, Some(&key)).unwrap();
        assert_eq!(flow.inputs.order, [inputs::Read::Capture { by_value: false, child: None, index: 0, kind: Kind::Borrowed }]);
        assert_eq!(flow.returns, Outcome::Returns(Kind::Num));
        let (body, _) = lower(&mut a, &key, Kind::Num, &flow, None).unwrap();
        lumen_codegen::verify::verify(&body).unwrap();
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn numeric_defaults_guard_the_nonempty_edge_and_keep_null_distinct() {
        for empty in [true, false] {
            let mut b = ir::Builder::new("default", 1);
            let take = b.label();
            b.emit(Op::BranchNil { test: 0, when: false, empty, to: take });
            b.constant(0, Const::Num(-4.25));
            b.bind(take);
            b.ret([0]);
            let m = ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], ..Default::default() };
            let flows = [Flow::of(&m.functions[0]).unwrap()];
            let mut a = Analysis::new(&m, &flows, &infer::module(&m));
            let key = Key { project: true, unit: 0, args: vec![Some(Kind::Borrowed)] };
            let flow = a.flow(0, Some(&key)).unwrap();
            assert_eq!(flow.states[&1][&0], Kind::Borrowed);
            assert_eq!(flow.states[&2][&0], Kind::Num);
            let (f, _) = lower(&mut a, &key, Kind::Num, &flow, None).unwrap();
            lumen_codegen::verify::verify(&f).unwrap();
            let mut env = BufferEnv { mem: vec![0; abi::WORD_BYTES as usize] };
            let bits = (-0.0f64).to_bits();
            let (t, p) = (abi::TAG_OFFSET as usize, abi::BITS_OFFSET as usize);
            env.mem[p..p + 8].copy_from_slice(&bits.to_le_bytes());
            for tag in [abi::NIL, abi::NULL, abi::NUM, abi::BOOL, abi::REF] {
                env.mem[t..t + 4].copy_from_slice(&tag.to_le_bytes());
                let result = run(&f, &mut env, &[5, 0, 0]).unwrap();
                match tag {
                    abi::NUM => assert_eq!(result, [0, bits]),
                    abi::NIL => assert_eq!(result, [0, (-4.25f64).to_bits()]),
                    abi::NULL if empty => assert_eq!(result, [0, (-4.25f64).to_bits()]),
                    _ => assert_ne!(result[0], 0),
                }
            }
        }
    }

    #[test]
    fn optional_words_select_real_nil_storage_on_both_branch_orders() {
        use lumen_codegen::interp::Env;
        for first in [false, true] {
            let mut b = ir::Builder::new("conditional", 2);
            let r = b.reg();
            let (second, joined) = (b.label(), b.label());
            b.branch(0, false, second);
            if first { b.constant(r, Const::Nil); } else { b.copy(r, 1); }
            b.jump(joined);
            b.bind(second);
            if first { b.copy(r, 1); } else { b.constant(r, Const::Nil); }
            b.bind(joined);
            b.emit(Op::Truth { dst: r, src: r, negate: false });
            b.ret([r]);
            let m = ir::Module { init: vec![0], functions: vec![b.finish().unwrap()],
                rules: Rules::FALSY_ZERO, ..Default::default() };
            let flows = [Flow::of(&m.functions[0]).unwrap()];
            let mut a = Analysis::new(&m, &flows, &infer::module(&m));
            let key = Key { project: true, unit: 0, args: vec![Some(Kind::Bool), Some(Kind::Borrowed)] };
            let flow = a.flow(0, Some(&key)).unwrap();
            assert_eq!(flow.nil_words, BTreeSet::from([r as u32]));
            let (f, _) = lower(&mut a, &key, Kind::Bool, &flow, None).unwrap();
            lumen_codegen::verify::verify(&f).unwrap();
            let mut env = BufferEnv { mem: vec![0; 1024] };
            env.store(0, 8, 64);
            env.store(64 + std::mem::offset_of!(abi::CallStack, constants) as u64, 8, 512);
            env.store(512 + u64::from(abi::TAG_OFFSET), 4, u64::from(abi::NIL));
            env.store(640 + u64::from(abi::TAG_OFFSET), 4, u64::from(abi::NUM));
            env.store(640 + u64::from(abi::BITS_OFFSET), 8, 8.0f64.to_bits());
            for take in [false, true] {
                assert_eq!(run(&f, &mut env, &[5, 0, u64::from(take), 640]).unwrap(), vec![0, u64::from(take != first)]);
            }
        }
        let mut a = Regs::from([(0, Kind::Nil)]);
        assert!(join(&mut a, &Regs::from([(0, Kind::Borrowed)])));
        assert!(a.is_empty(), "ordinary and loop joins must stay conservative");
    }

    #[test]
    fn borrowed_word_tests_use_the_dynamic_tag_and_null_rule() {
        for empty in [true, false] {
            let mut b = ir::Builder::new("present", 1);
            let result = b.reg();
            let missing = b.label();
            b.emit(Op::BranchNil { test: 0, when: true, empty, to: missing });
            b.emit(Op::Truth { dst: result, src: 0, negate: false });
            b.ret([result]);
            b.bind(missing);
            b.constant(result, Const::Bool(true));
            b.ret([result]);
            let m = ir::Module { init: vec![0], functions: vec![b.finish().unwrap()],
                rules: Rules::FALSY_ZERO, ..Default::default() };
            let flows = [Flow::of(&m.functions[0]).unwrap()];
            let mut a = Analysis::new(&m, &flows, &infer::module(&m));
            let key = Key { project: true, unit: 0, args: vec![Some(Kind::Borrowed)] };
            let flow = a.flow(0, Some(&key)).unwrap();
            let (f, _) = lower(&mut a, &key, Kind::Bool, &flow, None).unwrap();
            lumen_codegen::verify::verify(&f).unwrap();
            for (tag, bits, value) in [
                (abi::NIL, 0u64, true), (abi::NULL, 0, empty), (abi::BOOL, 0, false),
                (abi::NUM, (-0.0f64).to_bits(), false), (abi::NUM, 1f64.to_bits(), true),
            ] {
                let mut env = BufferEnv { mem: vec![0; abi::WORD_BYTES as usize] };
                let (t, p) = (abi::TAG_OFFSET as usize, abi::BITS_OFFSET as usize);
                env.mem[t..t + 4].copy_from_slice(&tag.to_le_bytes());
                env.mem[p..p + 8].copy_from_slice(&bits.to_le_bytes());
                assert_eq!(run(&f, &mut env, &[3, 0, 0]).unwrap(), [0, u64::from(value)]);
            }
        }
    }

    #[test]
    fn an_unused_formal_does_not_restrict_a_numeric_entry() {
        let mut b = ir::Builder::new("combine", 3);
        let result = b.reg();
        b.binary(result, ir::Arith::Add, 0, 2);
        b.ret([result]);
        let m = ir::Module { functions: vec![b.finish().unwrap()], rules: Rules::DOUBLE_NUMBERS, ..Default::default() };
        let flows = [Flow::of(&m.functions[0]).unwrap()];
        let mut a = Analysis::new(&m, &flows, &infer::module(&m));
        let (key, from) = a.entry(0, true, Some(Kind::Num)).unwrap();
        assert_eq!(key.args, [Some(Kind::Num), None, Some(Kind::Num)]);
        assert_eq!(from, [0, 1, 2]);
        for ignored in [Kind::Bool, Kind::Packed, Kind::Nil] {
            let regs = Regs::from([(1, ignored)]);
            assert_eq!(a.key(m.rules, 0, &regs, &from, None, Some(Kind::Num)).unwrap().0, key);
        }
        let flow = a.flow(0, Some(&key)).unwrap();
        let (f, _) = lower(&mut a, &key, Kind::Num, &flow, None).unwrap();
        lumen_codegen::verify::verify(&f).unwrap();
        assert_eq!(f.sig.params, [Type::I32, Type::F64, Type::F64]);
        let mut env = BufferEnv { mem: vec![] };
        assert_eq!(run(&f, &mut env, &[5, 1.0_f64.to_bits(), 2.5_f64.to_bits()]).unwrap(), [0, 3.5_f64.to_bits()]);
    }

    #[test]
    fn identity_audit_only_variadic_entries_forward_surplus_arguments() {
        for variadic in [false, true] {
            let mut b = ir::Builder::new("extras", 2);
            b.function().traits.method = true;
            b.function().traits.variadic = variadic;
            let extra = b.reg();
            b.emit(Op::Varargs { results: Results::one(extra) });
            b.ret([extra]);
            let m = ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], ..Default::default() };
            let flows = [Flow::of(&m.functions[0]).unwrap()];
            let mut a = Analysis::new(&m, &flows, &infer::module(&m));
            let args = Regs::from([(1, Kind::Nil), (3, Kind::Num), (4, Kind::Num)]);
            let entry = |a: &Analysis<'_>, rules| a.key(rules, 0, &args, &[3, 4], Some(1), Some(Kind::Num));
            assert_eq!(entry(&a, Rules::CHECKED_ARITY).is_some(), variadic);
            let (key, from) = entry(&a, Rules::default()).unwrap();
            assert_eq!(from, if variadic { vec![1, 3, 4] } else { vec![1, 3] });
            let expected = if variadic { Kind::Num } else { Kind::Nil };
            assert_eq!(a.flow(0, Some(&key)).unwrap().states[&1][&(extra as u32)], expected);
        }
    }

    #[test]
    fn identity_audit_view_predicates_may_read_the_hidden_index() {
        for variadic in [false, true] {
            let mut outer = ir::Builder::new("scan", 1);
            let method = outer.regs(2);
            outer.emit(Op::GetField { dst: method, on: 0, name: Const::text("choose"), called: true });
            outer.emit(Op::Closure { dst: method + 1, function: 1, captures: vec![] });
            outer.emit(Op::Call { callee: method, receiver: Some(0), args: [method + 1].into(), results: Results::one(method) });
            outer.ret([method]);
            let mut test = ir::Builder::new("predicate", 1);
            test.function().traits.variadic = variadic;
            let index = test.reg();
            test.emit(Op::Varargs { results: Results::one(index) });
            test.emit(Op::Truth { dst: index, src: index, negate: false });
            test.ret([index]);
            let mut m = ir::Module {
                init: vec![0], functions: vec![outer.finish().unwrap(), test.finish().unwrap()],
                rules: Rules::DOUBLE_NUMBERS.with(Rules::FALSY_ZERO), ..Default::default()
            };
            m.library.methods.push((abi::ON_TYPED, "choose".into(), Intrinsic::ListSome));
            let flows: Vec<_> = m.functions.iter().map(|f| Flow::of(f).unwrap()).collect();
            let mut a = Analysis::new(&m, &flows, &infer::module(&m));
            let flow = a.flow(0, None).unwrap();
            let ends = ir::live::Ends::of(&m.functions[0]);
            assert_eq!(streams::candidates(&mut a, 0, &flow, &ends).len(), usize::from(!variadic));
        }
    }

    #[test]
    fn copied_closure_across_construction_is_only_a_local_prediction() {
        let mut b = ir::Builder::new("loop", 1);
        let (closure, object, f) = (b.reg(), b.reg(), b.regs(2));
        b.emit(Op::Closure { dst: closure, function: 1, captures: vec![] });
        b.emit(Op::Construct { dst: object, class: 0, args: vec![] });
        b.copy(f, closure);
        b.constant(f + 1, Const::Num(2.0));
        b.call(f, f, [f + 1]);
        b.copy(closure, 0);
        b.copy(f, closure);
        b.call(f, f, [f + 1]);
        b.ret([f]);
        let caller = b.finish().unwrap();
        let hints = inputs::called(&caller, inputs::Origin::Closure);
        let parameter = inputs::called(&caller, inputs::Origin::Parameter);
        assert_eq!(hints.values().copied().collect::<Vec<_>>(), [1]);
        assert_eq!(parameter.values().copied().collect::<Vec<_>>(), [0]);
        assert!(hints.keys().all(|pc| !parameter.contains_key(pc)));
    }

    #[test]
    fn forwarded_callbacks_are_hints_only_and_conflicting_targets_are_ignored() {
        for conflict in [false, true] {
            let mut root = ir::Builder::new("root", 0);
            let f = root.regs(2);
            for leaf in [3, if conflict { 4 } else { 3 }] {
                root.emit(Op::Closure { dst: f, function: 1, captures: vec![] });
                root.emit(Op::Closure { dst: f + 1, function: leaf, captures: vec![] });
                root.call(f, f, [f + 1]);
            }
            root.ret([f]);
            let mut relay = ir::Builder::new("through", 1);
            let g = relay.regs(2);
            relay.emit(Op::Closure { dst: g, function: 2, captures: vec![] });
            relay.copy(g + 1, 0);
            relay.call(g, g, [g + 1]);
            relay.ret([g]);
            let mut use_it = ir::Builder::new("use", 1);
            let h = use_it.regs(2);
            use_it.copy(h, 0);
            use_it.constant(h + 1, Const::Num(2.0));
            use_it.call(h, h, [h + 1]);
            use_it.ret([h]);
            let mut functions = vec![root.finish().unwrap(), relay.finish().unwrap(), use_it.finish().unwrap()];
            for val in [2.5, 3.5] {
                let mut leaf = ir::Builder::new("callback", 0);
                let r = leaf.reg();
                leaf.constant(r, Const::Num(val));
                leaf.ret([r]);
                functions.push(leaf.finish().unwrap());
            }
            let m = ir::Module { init: vec![0], functions, ..Default::default() };
            let flows: Vec<_> = m.functions.iter().map(|f| Flow::of(f).unwrap()).collect();
            let mut a = Analysis::new(&m, &flows, &infer::module(&m));
            inputs::forward_parameters(&mut a);
            let flow = a.flow(2, None).unwrap();
            let at = &flow.states[&2];
            assert_eq!(at.get(&(h as u32)).copied(), (!conflict).then_some(Kind::Method(3)));
            // A twin cannot silently use a caller's prediction as proof.
            let key = Key { unit: 2, args: vec![None], project: false };
            assert!(a.flow(2, Some(&key)).is_err());
        }
    }

    #[test]
    fn caller_forwards_a_checked_view_and_the_childs_scalar_environment_once() {
        let mut caller = ir::Builder::new("combine", 2);
        caller.function().captures = 1;
        let f = caller.regs(3);
        let sum = caller.reg();
        for i in 0..2 {
            caller.emit(Op::GetCapturedCell { dst: f, index: 0 });
            caller.copy(f + 1, 1);
            caller.copy(f + 2, 0);
            caller.call(f, f, [f + 1, f + 2]);
            if i == 0 { caller.copy(sum, f); } else { caller.binary(sum, ir::Arith::Add, sum, f); }
        }
        caller.ret([sum]);
        let mut leaf = ir::Builder::new("sample", 2);
        leaf.function().captures = 2;
        let (factor, bias, value) = (leaf.reg(), leaf.reg(), leaf.reg());
        leaf.emit(Op::GetCapturedCell { dst: bias, index: 1 });
        leaf.emit(Op::GetCapturedCell { dst: factor, index: 0 });
        leaf.emit(Op::GetIndex { dst: value, on: 0, key: 1 });
        leaf.binary(value, ir::Arith::Mul, value, factor);
        leaf.binary(value, ir::Arith::Add, value, bias);
        leaf.ret([value]);
        let m = ir::Module {
            rules: Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::BYTES, abi::NumberFormat::Plain).with(Rules::DOUBLE_NUMBERS),
            init: vec![0], functions: vec![caller.finish().unwrap(), leaf.finish().unwrap()], ..Default::default()
        };
        let flows = m.functions.iter().map(Flow::of).collect::<Result<Vec<_>, _>>().unwrap();
        let mut a = Analysis::new(&m, &flows, &infer::module(&m));
        a.packed = true;
        a.candidates.insert((0, 0), 1);
        assert!(a.parameters[0].is_empty());
        inputs::forward_parameters(&mut a);
        assert_eq!(a.parameters[0], BTreeMap::from([(1, Kind::Packed)]));
        let (key, _) = a.key(m.rules, 0, &Regs::new(), &[19, 20], None, Some(Kind::Num)).unwrap();
        a.demand(&key);
        a.solve();
        let flow = a.flow(0, Some(&key)).unwrap();
        assert_eq!(flow.returns, Outcome::Returns(Kind::Num));
        assert_eq!(flow.inputs.children, [inputs::Child { parent: None, index: 0, caller: 0, unit: 1 }]);
        assert_eq!(flow.inputs.forwarded[&0], 0..2);
        let (body, checks) = lower(&mut a, &key, Kind::Num, &flow, None).unwrap();
        assert_eq!(checks.inputs, [
            inputs::Read::Capture { by_value: false, child: Some(0), index: 0, kind: Kind::Num }, inputs::Read::Capture { by_value: false, child: Some(0), index: 1, kind: Kind::Num }
        ]);
        assert_eq!(checks.callees.len(), 1);
        lumen_codegen::verify::verify(&body).unwrap();
        let (child, _) = a.twins[*checks.callees.first().unwrap()].clone();
        let flow = a.flow(1, Some(&child)).unwrap();
        assert_eq!(flow.inputs.order, [inputs::Read::Capture { by_value: false, child: None, index: 0, kind: Kind::Num }, inputs::Read::Capture { by_value: false, child: None, index: 1, kind: Kind::Num }]);
        let (leaf, _) = lower(&mut a, &child, Kind::Num, &flow, None).unwrap();
        lumen_codegen::verify::verify(&leaf).unwrap();
        assert_eq!(a.leaf_environment(1), 2);
        a.candidates.insert((1, 1), 0);
        assert_eq!(a.leaf_environment(1), 0);
    }

    #[test]
    fn nested_guards_check_the_right_owner_before_borrowing_a_grandchild() {
        // An intermediate closure adds its own bias and invokes a second
        // closure. Both environments use index zero for a different value.
        let wrap = |name, bias| {
            let mut b = ir::Builder::new(name, 1);
            b.function().captures = if bias { 2 } else { 1 };
            let f = b.regs(2);
            b.emit(Op::GetCapturedCell { dst: f, index: usize::from(bias) });
            b.copy(f + 1, 0);
            b.call(f, f, [f + 1]);
            if bias {
                b.emit(Op::GetCapturedCell { dst: f + 1, index: 0 });
                b.binary(f, ir::Arith::Add, f, f + 1);
            }
            b.ret([f]);
            b.finish().unwrap()
        };
        let mut leaf = ir::Builder::new("scale", 1);
        leaf.function().captures = 1;
        let r = leaf.reg();
        leaf.emit(Op::GetCapturedCell { dst: r, index: 0 });
        leaf.get_field(r, r, "value");
        leaf.binary(r, ir::Arith::Mul, r, 0usize);
        leaf.ret([r]);
        let m = ir::Module {
            init: vec![0], functions: vec![wrap("outer", false), wrap("middle", true), leaf.finish().unwrap()],
            ..Default::default()
        };
        let flows = m.functions.iter().map(Flow::of).collect::<Result<Vec<_>, _>>().unwrap();
        let mut a = Analysis::new(&m, &flows, &infer::module(&m));
        a.candidates.extend([((0, 0), 1), ((1, 1), 2)]);
        let key = Key { unit: 0, project: true, args: vec![Some(Kind::Num)] };
        a.demand(&key);
        a.solve();
        let flow = a.flow(0, Some(&key)).unwrap();
        assert_eq!(flow.returns, Outcome::Returns(Kind::Num));
        assert_eq!(flow.inputs.children, [
            inputs::Child { parent: None, index: 0, caller: 0, unit: 1 },
            inputs::Child { parent: Some(0), index: 1, caller: 1, unit: 2 },
        ]);
        assert_eq!(flow.inputs.order, [
            inputs::Read::Capture { by_value: false, child: Some(0), index: 0, kind: Kind::Num },
            inputs::Read::Capture { by_value: false, child: Some(1), index: 0, kind: Kind::NumericFields },
        ]);
        assert_eq!(flow.inputs.forwarded[&0], 0..2);
        for (next, outcome) in a.twins.clone() {
            assert_eq!(outcome, Outcome::Returns(Kind::Num));
            let flow = a.flow(next.unit, Some(&next)).unwrap();
            let (f, _) = lower(&mut a, &next, Kind::Num, &flow, None).unwrap();
            lumen_codegen::verify::verify(&f).unwrap();
            assert_eq!(f.sig.params[1], Type::I64);
        }
    }

    #[test]
    fn captured_call_chains_have_a_total_guard_limit() {
        let mut units = Vec::new();
        for n in 0..=MAX_ARGS + 1 {
            let mut b = ir::Builder::new("forward", 1);
            if n == MAX_ARGS + 1 {
                b.ret([0]);
            } else {
                b.function().captures = 1;
                let f = b.regs(2);
                b.emit(Op::GetCapturedCell { dst: f, index: 0 });
                b.copy(f + 1, 0);
                b.call(f, f, [f + 1]);
                b.ret([f]);
            }
            units.push(b.finish().unwrap());
        }
        let m = ir::Module { init: vec![0], functions: units, ..Default::default() };
        let flows = m.functions.iter().map(Flow::of).collect::<Result<Vec<_>, _>>().unwrap();
        let mut a = Analysis::new(&m, &flows, &infer::module(&m));
        for n in 0..=MAX_ARGS as u32 { a.candidates.insert((n, 0), n + 1); }
        let key = Key { unit: 0, project: true, args: vec![Some(Kind::Num)] };
        a.demand(&key);
        a.solve();
        assert_eq!(a.twins[0].1, Outcome::Rejected);
        assert_eq!(a.twins[1].1, Outcome::Returns(Kind::Num));
        assert_eq!(a.environments[&a.twins[1].0].children.len(), MAX_ARGS);
    }

    #[test]
    fn captured_numeric_fields_forward_the_live_owner_and_child_context() {
        let mut caller = ir::Builder::new("combine", 1);
        caller.function().captures = 1;
        let method = caller.regs(2);
        caller.emit(Op::GetCapturedCell { dst: method, index: 0 });
        caller.copy(method + 1, 0);
        caller.call(method, method, [method + 1]);
        caller.ret([method]);
        let mut leaf = ir::Builder::new("scale", 1);
        leaf.function().captures = 2;
        let (point, alias, scale, result) = (leaf.reg(), leaf.reg(), leaf.reg(), leaf.reg());
        leaf.emit(Op::GetCapturedCell { dst: point, index: 1 });
        leaf.copy(alias, point);
        leaf.get_field(result, alias, "left");
        leaf.binary(result, ir::Arith::Add, result, 0usize);
        leaf.emit(Op::GetCapturedCell { dst: scale, index: 0 });
        leaf.binary(result, ir::Arith::Mul, result, scale);
        leaf.ret([result]);
        let m = ir::Module { init: vec![0], functions: vec![caller.finish().unwrap(), leaf.finish().unwrap()], ..Default::default() };
        let flows = m.functions.iter().map(Flow::of).collect::<Result<Vec<_>, _>>().unwrap();
        let mut a = Analysis::new(&m, &flows, &infer::module(&m));
        a.candidates.insert((0, 0), 1);
        let key = Key { unit: 0, project: true, args: vec![Some(Kind::Num)] };
        a.demand(&key);
        a.solve();
        let flow = a.flow(0, Some(&key)).unwrap();
        assert_eq!(flow.returns, Outcome::Returns(Kind::Num));
        assert_eq!(flow.inputs.order, [
            inputs::Read::Capture { by_value: false, child: Some(0), index: 0, kind: Kind::Num },
            inputs::Read::Capture { by_value: false, child: Some(0), index: 1, kind: Kind::NumericFields },
        ]);
        let (body, checks) = lower(&mut a, &key, Kind::Num, &flow, None).unwrap();
        lumen_codegen::verify::verify(&body).unwrap();
        let (child, _) = a.twins[*checks.callees.first().unwrap()].clone();
        let flow = a.flow(1, Some(&child)).unwrap();
        let (leaf, _) = lower(&mut a, &child, Kind::Num, &flow, None).unwrap();
        lumen_codegen::verify::verify(&leaf).unwrap();
        assert_eq!(leaf.sig.params, [Type::I32, Type::I64, Type::F64, Type::F64, Type::I64]);
    }

    #[test]
    fn named_functions_require_the_current_cell_and_an_expected_unit() {
        let mut caller = ir::Builder::new("apply", 1);
        let value = caller.reg();
        caller.get_global(value, "slot");
        caller.call(value, value, [0]);
        caller.ret([value]);
        let mut child = ir::Builder::new("id", 1);
        child.ret([0]);
        let m = ir::Module {
            init: vec![0], functions: vec![caller.finish().unwrap(), child.finish().unwrap()], ..Default::default()
        };
        let flows = m.functions.iter().map(Flow::of).collect::<Result<Vec<_>, _>>().unwrap();
        let mut a = Analysis::new(&m, &flows, &infer::module(&m));
        a.globals.insert(b"slot".to_vec(), 1);
        let ordinary = a.flow(0, None).unwrap();
        assert_eq!(ordinary.states[&1].get(&(value as u32)), Some(&Kind::Method(1)));
        let key = Key { project: false, unit: 0, args: vec![Some(Kind::Num)] };
        a.demand(&key);
        a.solve();
        let flow = a.flow(0, Some(&key)).unwrap();
        assert_eq!(flow.returns, Outcome::Returns(Kind::Num));
        let (_, checks) = lower(&mut a, &key, Kind::Num, &flow, None).unwrap();
        assert_eq!(checks.globals[&(0, 0)], Some(1));
    }

    #[test]
    fn recursive_library_dependencies_include_every_member_once() {
        let mut deps = [Dependencies::default(), Dependencies::default(), Dependencies::default()];
        for (i, dep) in deps.iter_mut().enumerate() {
            dep.callees.insert((i + 1) % 3);
            dep.reads.entry(0).or_default().insert((0, Some(b"x".to_vec())), (i as u32, 3, 10));
        }
        deps[1].reads.entry(0).or_default().insert((0, Some(b"y".to_vec())), (1, 8, 11));
        deps[2].reads.entry(1).or_default();
        deps[2].reads.entry(0).or_default().insert((1, Some(b"x".to_vec())), (2, 4, 10));
        deps[1].globals.insert((3, 5), Some(8));
        deps[2].globals.insert((8, 7), None);
        let (all, globals) = requirements(&deps, 0);
        assert_eq!(globals[&(3, 5)], Some(8));
        assert_eq!(globals[&(8, 7)], None);
        assert_eq!(all.len(), 2);
        assert_eq!(all[&0].len(), 3);
        assert_eq!(all[&0][&(0, Some(b"x".to_vec()))], (0, 3, 10));
        assert_eq!(all[&0][&(0, Some(b"y".to_vec()))], (1, 8, 11));
        assert!(all[&1].is_empty());
    }

    #[test]
    fn private_iterator_cannot_escape_through_an_overlapping_capture() {
        for capture in [false, true] {
            let mut caller = ir::Builder::new("loop", 1);
            let it = caller.reg();
            caller.emit(Op::Iterate { dst: it, src: 0, over: ir::Over::Values });
            let src = if capture { it } else { 0 };
            caller.emit(Op::Closure { dst: it, function: 1, captures: vec![Capture::Reg(src)] });
            caller.ret([it]);
            let mut inner = ir::Builder::new("escape", 0);
            inner.function().captures = 1;
            let v = inner.reg();
            inner.emit(Op::GetCapture { dst: v, index: 0 });
            inner.ret([v]);
            let m = ir::Module { init: vec![0], functions: vec![caller.finish().unwrap(), inner.finish().unwrap()], ..Default::default() };
            let flows = m.functions.iter().map(Flow::of).collect::<Result<Vec<_>, _>>().unwrap();
            let a = Analysis::new(&m, &flows, &infer::module(&m));
            assert_eq!(a.iterators(0).contains_key(&0), !capture);
        }
    }

    #[test]
    fn a_suspension_keeps_an_iterator_private_unless_it_takes_the_iterator() {
        for delegates in [false, true] {
            let mut b = ir::Builder::new("steps", 1);
            b.function().traits.generator = true;
            let (it, v, has, got) = (b.reg(), b.reg(), b.reg(), b.reg());
            let end = b.label();
            b.emit(Op::Iterate { dst: it, src: 0, over: ir::Over::Values });
            let head = b.here();
            b.emit(Op::Next { dst: v, iterator: it, has });
            b.branch(has, false, end);
            b.emit(if delegates { Op::Delegate { dst: got, src: it } } else { Op::Yield { values: ir::Args::one(v), results: Results::one(got) } });
            b.jump(head);
            b.bind(end);
            b.ret([v]);
            let m = ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], suspends: true, ..Default::default() };
            let flows = [Flow::of(&m.functions[0]).unwrap()];
            let a = Analysis::new(&m, &flows, &infer::module(&m));
            assert_eq!(a.iterators(0).contains_key(&0), !delegates);
        }
    }

    #[test]
    fn a_numeric_call_knows_how_many_arguments_it_has_after_the_parameters() {
        let mut b = ir::Builder::new("extras", 1);
        b.function().traits.variadic = true;
        let n = b.reg();
        b.emit(Op::RestCount { dst: n });
        b.ret([n]);
        let m = ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], rules: Rules::DOUBLE_NUMBERS, ..Default::default() };
        let flows = [Flow::of(&m.functions[0]).unwrap()];
        let mut a = Analysis::new(&m, &flows, &infer::module(&m));
        for given in 1..4usize {
            let key = Key { unit: 0, args: vec![Some(Kind::Num); given], project: false };
            let flow = a.flow(0, Some(&key)).unwrap();
            let (f, _) = lower(&mut a, &key, Kind::Num, &flow, None).unwrap();
            lumen_codegen::verify::verify(&f).unwrap();
            let mut env = BufferEnv { mem: vec![] };
            let args = vec![3; 1 + given];
            assert_eq!(run(&f, &mut env, &args).unwrap(), [0, ((given - 1) as f64).to_bits()]);
        }
    }

    #[test]
    fn a_set_cell_through_a_copied_capture_poisons_the_sibling_target() {
        let mut root = ir::Builder::new("owner", 0);
        let (f, cell, r, w) = (root.reg(), root.reg(), root.reg(), root.reg());
        root.emit(Op::Closure { dst: f, function: 1, captures: vec![] });
        root.emit(Op::NewCell { dst: cell, src: f });
        root.emit(Op::Closure { dst: r, function: 2, captures: vec![Capture::Reg(cell)] });
        root.emit(Op::Closure { dst: w, function: 3, captures: vec![Capture::Reg(cell)] });
        root.ret([r, w]);
        let mut identity = ir::Builder::new("id", 1);
        identity.ret([0]);
        let mut reader = ir::Builder::new("read", 0);
        reader.function().captures = 1;
        let result = reader.reg();
        reader.emit(Op::GetCapturedCell { dst: result, index: 0 });
        reader.ret([result]);
        let mut writer = ir::Builder::new("write", 1);
        writer.function().captures = 1;
        let (source, alias) = (writer.reg(), writer.reg());
        writer.emit(Op::GetCapture { dst: source, index: 0 });
        writer.copy(alias, source);
        writer.emit(Op::SetCell { cell: alias, src: 0 });
        writer.ret([0]);
        let m = ir::Module {
            init: vec![0],
            functions: vec![root.finish().unwrap(), identity.finish().unwrap(), reader.finish().unwrap(), writer.finish().unwrap()],
            ..Default::default()
        };
        let flows = m.functions.iter().map(Flow::of).collect::<Result<Vec<_>, _>>().unwrap();
        let mut a = Analysis::new(&m, &flows, &infer::module(&m));
        a.bindings();
        assert_eq!(a.candidates.get(&(2, 0)), Some(&1));
        assert!(!a.stable.contains(&(0, 1)));
        assert!(!a.upvalues.contains_key(&(2, 0)));
        assert_eq!(a.flow(2, None).unwrap().states[&1][&(result as u32)], Kind::Method(1));
    }

    #[test]
    fn only_a_proven_self_capture_reuses_the_unprojected_recursive_key() {
        let mut b = ir::Builder::new("loop_back", 1);
        b.function().captures = 1;
        let f = b.reg();
        b.emit(Op::GetCapturedCell { dst: f, index: 0 });
        b.ret([0]);
        let m = ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], ..Default::default() };
        let flows = [Flow::of(&m.functions[0]).unwrap()];
        let mut a = Analysis::new(&m, &flows, &infer::module(&m));
        let regs = Regs::from([(1, Kind::Num)]);
        let call = |a: &Analysis<'_>, guess| a.key(m.rules, 0, &regs, &[1], None, guess).unwrap().0;
        a.candidates.insert((0, 0), 0);
        assert!(call(&a, Some(Kind::Num)).project);
        a.upvalues.insert((0, 0), 0);
        assert_eq!(call(&a, Some(Kind::Num)), call(&a, None));
    }

    #[test]
    fn a_mixed_assignment_can_nominate_but_not_prove_a_captured_callee() {
        for other in [None, Some(3)] {
            let mut root = ir::Builder::new("factory", 1);
            let (value, cell, outer) = (root.reg(), root.reg(), root.reg());
            let (alternate, join) = (root.label(), root.label());
            root.constant(value, Const::Nil);
            root.emit(Op::NewCell { dst: cell, src: value });
            root.branch(0, false, alternate);
            root.emit(Op::Closure { dst: value, function: 1, captures: vec![] });
            root.jump(join);
            root.bind(alternate);
            if let Some(function) = other {
                root.emit(Op::Closure { dst: value, function, captures: vec![] });
            } else {
                root.copy(value, 0);
            }
            root.bind(join);
            root.emit(Op::SetCell { cell, src: value });
            root.emit(Op::Closure { dst: outer, function: 2, captures: vec![Capture::Reg(cell)] });
            root.ret([outer]);
            let mut leaf = ir::Builder::new("leaf", 1);
            leaf.ret([0]);
            let mut caller = ir::Builder::new("use", 1);
            caller.function().captures = 1;
            let f = caller.regs(2);
            caller.emit(Op::GetCapturedCell { dst: f, index: 0 });
            caller.copy(f + 1, 0);
            caller.call(f, f, [f + 1]);
            caller.ret([f]);
            let mut second = ir::Builder::new("leaf", 1);
            second.ret([0]);
            let functions = vec![root.finish().unwrap(), leaf.finish().unwrap(),
                caller.finish().unwrap(), second.finish().unwrap()];
            let m = ir::Module { init: vec![0], functions, ..Default::default() };
            let flows: Vec<_> = m.functions.iter().map(|f| Flow::of(f).unwrap()).collect();
            let mut a = Analysis::new(&m, &flows, &infer::module(&m));
            a.bindings();
            assert!(a.upvalues.is_empty());
            assert!(a.stable.is_empty());
            assert_eq!(a.candidates.get(&(2, 0)).copied(), other.is_none().then_some(1));
            let flow = a.flow(2, None).unwrap();
            assert_eq!(flow.states[&2].get(&(f as u32)).copied(), other.is_none().then_some(Kind::Method(1)));
        }
    }

    #[test]
    fn exported_function_names_nominate_only_consistent_call_targets() {
        for conflict in [false, true] {
            let mut root = ir::Builder::new("export", 0);
            let (name, value, object) = (root.reg(), root.reg(), root.reg());
            root.constant(name, Const::text("public"));
            root.emit(Op::Closure { dst: value, function: 1, captures: vec![] });
            root.emit(Op::New { dst: object, kind: abi::OBJECT, items: vec![name, value] });
            if conflict {
                root.emit(Op::Closure { dst: value, function: 2, captures: vec![] });
            }
            root.set_field(object, "public", value);
            root.ret([object]);
            let mut functions = vec![root.finish().unwrap()];
            for val in [2.0, 3.0] {
                let mut leaf = ir::Builder::new("private", 0);
                let r = leaf.reg();
                leaf.constant(r, Const::Num(val));
                leaf.ret([r]);
                functions.push(leaf.finish().unwrap());
            }
            let m = ir::Module { init: vec![0], functions, ..Default::default() };
            let flows: Vec<_> = m.functions.iter().map(|f| Flow::of(f).unwrap()).collect();
            let mut a = Analysis::new(&m, &flows, &infer::module(&m));
            inputs::forward_parameters(&mut a);
            assert_eq!(a.methods.get(b"public".as_slice()).copied(), (!conflict).then_some(1));
        }
    }

    #[test]
    fn lost_cell_register_can_only_nominate_a_verified_callee() {
        for (lose_before_write, reuse) in [(true, false), (false, false), (true, true)] {
            let mut root = ir::Builder::new("factory", 1);
            let (value, cell, outer) = (root.reg(), root.reg(), root.reg());
            root.constant(value, Const::Nil);
            root.emit(Op::NewCell { dst: cell, src: value });
            if reuse { root.emit(Op::NewCell { dst: cell, src: value }); }
            // May be a different cell altogether. Losing its origin either
            // before the store or before capture forbids an unchecked read.
            if lose_before_write { root.copy(cell, 0); }
            root.emit(Op::Closure { dst: value, function: 1, captures: vec![] });
            root.emit(Op::SetCell { cell, src: value });
            if !lose_before_write { root.copy(cell, 0); }
            root.emit(Op::Closure { dst: outer, function: 2, captures: vec![Capture::Reg(cell)] });
            root.ret([outer]);
            let mut leaf = ir::Builder::new("leaf", 1);
            leaf.ret([0]);
            let mut caller = ir::Builder::new("use", 1);
            caller.function().captures = 1;
            let f = caller.regs(2);
            caller.emit(Op::GetCapturedCell { dst: f, index: 0 });
            caller.copy(f + 1, 0);
            caller.call(f, f, [f + 1]);
            caller.ret([f]);
            let functions = vec![root.finish().unwrap(), leaf.finish().unwrap(), caller.finish().unwrap()];
            let m = ir::Module { init: vec![0], functions, ..Default::default() };
            let flows: Vec<_> = m.functions.iter().map(|f| Flow::of(f).unwrap()).collect();
            let mut a = Analysis::new(&m, &flows, &infer::module(&m));
            a.bindings();
            assert!(a.upvalues.is_empty());
            let flow = a.flow(2, None).unwrap();
            let hint = flow.states[&2].get(&(f as u32)).copied();
            assert_eq!(hint, (!reuse).then_some(Kind::Method(1)));
        }
    }

    #[test]
    fn captured_cell_candidate_always_requires_verification() {
        let mut root = ir::Builder::new("root", 0);
        let (value, cell, outer) = (root.reg(), root.reg(), root.reg());
        root.constant(value, Const::Hole);
        root.emit(Op::NewCell { dst: cell, src: value });
        root.emit(Op::Closure { dst: value, function: 1, captures: vec![] });
        root.emit(Op::SetCell { cell, src: value });
        root.emit(Op::Closure { dst: outer, function: 2, captures: vec![Capture::Reg(cell)] });
        root.constant(value, Const::Nil);
        root.emit(Op::SetCell { cell, src: value });
        root.ret([outer]);
        let mut leaf = ir::Builder::new("arbitrary", 1);
        leaf.ret([0]);
        let mut caller = ir::Builder::new("using", 1);
        caller.function().captures = 1;
        let f = caller.regs(2);
        caller.emit(Op::GetCapture { dst: f, index: 0 });
        caller.emit(Op::GetCell { dst: f, cell: f, unset: true });
        caller.check_set(f, "different");
        caller.copy(f + 1, 0);
        caller.call(f, f, [f + 1]);
        caller.ret([f]);
        let m = ir::Module { init: vec![0], functions: vec![root.finish().unwrap(), leaf.finish().unwrap(), caller.finish().unwrap()], ..Default::default() };
        let flows: Vec<_> = m.functions.iter().map(|f| Flow::of(f).unwrap()).collect();
        let mut a = Analysis::new(&m, &flows, &infer::module(&m));
        a.bindings();
        assert!(!a.upvalues.contains_key(&(2, 0)));
        assert_eq!(a.flow(2, None).unwrap().states[&4][&(f as u32)], Kind::Method(1));
        let key = Key { project: false, unit: 2, args: vec![Some(Kind::Num)] };
        assert!(a.flow(2, Some(&key)).is_err());
        let guarded = Key { project: true, ..key };
        a.demand(&guarded);
        a.solve();
        let flow = a.flow(2, Some(&guarded)).unwrap();
        assert_eq!(flow.returns, Outcome::Returns(Kind::Num));
        assert_eq!(flow.inputs.children, [inputs::Child { parent: None, index: 0, caller: 2, unit: 1 }]);
        assert!(flow.inputs.order.is_empty());
        let (body, checks) = lower(&mut a, &guarded, Kind::Num, &flow, None).unwrap();
        lumen_codegen::verify::verify(&body).unwrap();
        assert_eq!(checks.children, [inputs::Child { parent: None, index: 0, caller: 2, unit: 1 }]);
        assert_eq!(checks.callees.len(), 1);
    }

    #[test]
    fn a_captured_target_cannot_be_assumed_truthy_without_a_guard() {
        let mut b = ir::Builder::new("presence", 0);
        b.function().captures = 1;
        let f = b.reg();
        b.emit(Op::GetCapturedCell { dst: f, index: 0 });
        b.emit(Op::Truth { dst: f, src: f, negate: false });
        b.ret([f]);
        let m = ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], ..Default::default() };
        let flows = [Flow::of(&m.functions[0]).unwrap()];
        let mut a = Analysis::new(&m, &flows, &infer::module(&m));
        a.candidates.insert((0, 0), 0);
        let key = Key { unit: 0, project: true, args: vec![] };
        assert!(a.flow(0, Some(&key)).is_err());
    }

    #[test]
    fn numeric_twins_clear_a_range_without_losing_observable_nil() {
        let mut b = ir::Builder::new("clear", 0);
        let (first, answer, done) = (b.regs(2), b.reg(), b.label());
        b.constant(first, Const::Int(12));
        b.constant(first + 1, Const::Num(2.5));
        b.constant(answer, Const::Int(42));
        b.emit(Op::Clear { first, count: 2 });
        b.branch_nil(first + 1, true, done);
        b.constant(answer, Const::Int(-1));
        b.bind(done);
        b.ret([answer]);
        let m = ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], ..Default::default() };
        let f = &m.functions[0];
        let ends = ir::live::Ends::of(f);
        assert!(ends.ends(3, first));
        assert!(!ends.ends(3, first + 1));
        let flows = [Flow::of(f).unwrap()];
        let mut analysis = Analysis::new(&m, &flows, &infer::module(&m));
        let key = Key { project: false, unit: 0, args: vec![] };
        let flow = analysis.flow(0, Some(&key)).unwrap();
        let twin = lower(&mut analysis, &key, Kind::Int, &flow, None).unwrap().0;
        lumen_codegen::verify::verify(&twin).unwrap();
        assert_eq!(run(&twin, &mut BufferEnv { mem: vec![] }, &[1]).unwrap(), [0, 42]);
    }

    #[test]
    fn staged_integer_commits_once_after_all_guards_pass() {
        let mut b = ir::Builder::new("accumulate", 1);
        let value = b.reg();
        b.get_global(value, "total");
        b.binary(value, ir::Arith::Add, value, 0_usize);
        b.set_global("total", value);
        b.get_global(value, "total");
        b.binary(value, ir::Arith::Add, value, Const::Big { negative: false, magnitude: vec![3] });
        b.ret([value]);
        let m = ir::Module {
            init: vec![0], functions: vec![b.finish().unwrap()], rules: Rules::DISTINCT_BIGINTS, ..Default::default()
        };
        let flows = [Flow::of(&m.functions[0]).unwrap()];
        let mut a = Analysis::new(&m, &flows, &infer::module(&m));
        let key = Key { project: true, unit: 0, args: vec![Some(Kind::Big)] };
        let flow = a.flow(0, Some(&key)).unwrap();
        assert_eq!(flow.returns, Outcome::Returns(Kind::Big));
        let (body, checks) = lower(&mut a, &key, Kind::Big, &flow, None).unwrap();
        assert_eq!(checks.staged, Some((Location::Global(b"total".to_vec()), Kind::Big)));
        lumen_codegen::verify::verify(&body).unwrap();
        for (start, result, after) in [(7_u64, [0, 11], 8), (u64::MAX - 1, [1, 0], u64::MAX - 1), (u64::MAX, [1, 0], u64::MAX)] {
            let at = 16 + abi::BITS_OFFSET as usize;
            let mut env = BufferEnv { mem: vec![0; at + 8] };
            env.mem[at..].copy_from_slice(&start.to_le_bytes());
            assert_eq!(run(&body, &mut env, &[5, 1, 16]).unwrap(), result);
            assert_eq!(env.mem[at..], after.to_le_bytes());
        }
        let nested = Key { project: false, ..key };
        assert!(a.flow(0, Some(&nested)).is_err());
    }

    #[test]
    fn increment_keeps_numeric_loop_counters_in_registers() {
        // The twin returns a status and the result bits. Checked underflow must
        // give up before returning a wrapped value to the caller.
        for (start, end, step, kind, expected) in [
            (Const::Num(7.5), Const::Num(0.0), Const::Num(2.0), Kind::Num, [0, (-0.5_f64).to_bits()]),
            (Const::Int(7), Const::Int(0), Const::Int(2), Kind::Int, [0, u64::MAX]),
            (Const::Int32(7), Const::Int32(0), Const::Int32(2), Kind::Int32, [0, u64::from(u32::MAX)]),
            (Const::Int(i64::MIN), Const::Int(i64::MAX), Const::Int(2), Kind::Int, [1, 0]),
            (Const::Int32(i32::MIN), Const::Int32(i32::MAX), Const::Int32(2), Kind::Int32, [1, 0]),
        ] {
            let mut b = ir::Builder::new("count_down", 0);
            let (i, limit) = (b.reg(), b.reg());
            b.constant(i, start);
            b.constant(limit, end);
            let to = b.here();
            b.binary(i, ir::Arith::Sub, i, step);
            b.emit(Op::BranchCompare { op: ir::Compare::Gt, lhs: i, rhs: limit, when: true, to });
            b.ret([i]);
            let mut m = ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], ..Default::default() };
            m.rules = m.rules.with(Rules::CHECKED_INTEGERS);
            m.prepare().unwrap();
            let f = &m.functions[0];
            let at = f.code.iter().position(|i| matches!(i.op, Op::Increment { by: -2, .. })).unwrap();
            let flows = [Flow::of(f).unwrap()];
            let mut analysis = Analysis::new(&m, &flows, &infer::module(&m));
            let key = Key { project: false, unit: 0, args: vec![] };
            let flow = analysis.flow(0, Some(&key)).unwrap();
            assert_eq!(flow.states[&at][&(i as u32)], kind);
            assert_eq!(flow.returns, Outcome::Returns(kind));
            let twin = lower(&mut analysis, &key, kind, &flow, None).unwrap().0;
            lumen_codegen::verify::verify(&twin).unwrap();
            assert_eq!(run(&twin, &mut BufferEnv { mem: vec![] }, &[1]).unwrap(), expected);
        }
    }

    /// `sum += i * 3` for `i` below the argument, or `sum += items[i]`.
    fn adds_in_a_loop(sum: f64, items: bool) -> ir::Module {
        let mut b = ir::Builder::new("adds", 1);
        let (s, i, x, on) = (b.reg(), b.reg(), b.reg(), b.reg());
        b.constant(s, Const::Num(sum));
        b.constant(i, Const::Num(0.0));
        let (top, end) = (b.here(), b.label());
        b.emit(Op::BranchCompare { op: ir::Compare::Lt, lhs: i, rhs: 0, when: false, to: end });
        if items {
            b.function().captures = 1;
            b.function().captured.push(ir::Captured { name: "items".into(), cell: false });
            b.emit(Op::GetCapture { dst: on, index: 0 });
            b.emit(Op::GetIndex { dst: x, on, key: i });
        } else {
            b.binary(x, ir::Arith::Mul, i, Const::Num(3.0));
        }
        b.binary(s, ir::Arith::Add, s, x);
        b.emit(Op::Increment { dst: i, src: i, by: 1 });
        b.jump(top);
        b.bind(end);
        b.ret([s]);
        let rules = Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::BYTES, abi::NumberFormat::Plain).with(Rules::DOUBLE_NUMBERS);
        ir::Module { rules, init: vec![0], functions: vec![b.finish().unwrap()], ..Default::default() }
    }

    #[test]
    fn a_loop_adds_integers_and_goes_on_with_doubles_where_a_sum_is_none_that_they_all_have() {
        let limit = whole::EXACT as f64;
        for start in [0.0, -7.0, 0.5, limit - 40.0, limit, -limit] {
            let m = adds_in_a_loop(start, false);
            let flows = [Flow::of(&m.functions[0]).unwrap()];
            let mut a = Analysis::new(&m, &flows, &infer::module(&m));
            let key = Key { unit: 0, project: false, args: vec![Some(Kind::Num)] };
            let flow = a.flow(0, Some(&key)).unwrap();
            let (f, _) = lower(&mut a, &key, Kind::Num, &flow, None).unwrap();
            lumen_codegen::verify::verify(&f).unwrap();
            let ops = |op: Bin| f.insts.iter().filter(|i| matches!(i, lumen_codegen::InstData::Binary { op: o, .. } if *o == op)).count();
            assert!(ops(Bin::Imul) > 0 && ops(Bin::Fadd) > 0);
            for n in [0.0, 1.0, 2.5, 9.0, 40.0] {
                let mut sum = start;
                let mut i = 0.0;
                while i < n { sum += i * 3.0; i += 1.0; }
                assert_eq!(run(&f, &mut BufferEnv { mem: vec![] }, &[1, f64::to_bits(n)]).unwrap(), [0, sum.to_bits()], "{start} {n}");
            }
        }
    }

    #[test]
    fn a_container_that_a_loop_reads_from_is_looked_at_once() {
        let m = adds_in_a_loop(0.0, true);
        let flows = [Flow::of(&m.functions[0]).unwrap()];
        let mut a = Analysis::new(&m, &flows, &infer::module(&m));
        let key = Key { unit: 0, project: true, args: vec![Some(Kind::Num)] };
        let flow = a.flow(0, Some(&key)).unwrap();
        let read = m.functions[0].code.iter().position(|i| matches!(i.op, Op::GetIndex { .. })).unwrap();
        let ways: Vec<_> = (0..m.functions[0].code.len()).flat_map(|pc| successors(pc, &m.functions[0].code[pc].op).map(move |to| (pc, to))).collect();
        let held = (kept::Source::Input(0), flow.states[&read][&(on_of(&m, read))] == Kind::Packed);
        let found = kept::Kept::of(&m.functions[0], &flow, &ways, |_, _| 5);
        assert_eq!(found.elements, BTreeMap::from([(read, held)]));
        assert_eq!(found.kinds, BTreeMap::from([(held, 5)]));
        // A single access outside of a loop is as good as it was.
        assert!(kept::Kept::of(&m.functions[0], &flow, &[], |_, _| 5).elements.is_empty());
    }

    fn on_of(m: &ir::Module, pc: usize) -> u32 {
        match m.functions[0].code[pc].op { Op::GetIndex { on, .. } => on as u32, _ => unreachable!() }
    }

    #[test]
    fn straight_line_twins_do_not_hide_word_round_trips_behind_block_parameters() {
        let mut b = ir::Builder::new("unsigned", 1);
        let (temp, key, alias) = (b.reg(), b.reg(), b.reg());
        b.constant(key, Const::Num(0.0));
        b.binary(temp, ir::Arith::UShr, 0, key);
        for _ in 0..6 {
            b.copy(alias, temp);
            b.binary(temp, ir::Arith::Or, alias, ir::Operand::Const(Const::Num(0.0)));
        }
        b.ret([temp]);
        let m = ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], rules: Rules::COERCES_TO_NUMBER, ..Default::default() };
        let flows = [Flow::of(&m.functions[0]).unwrap()];
        let mut a = Analysis::new(&m, &flows, &infer::module(&m));
        let key = Key { project: false, unit: 0, args: vec![Some(Kind::Num)] };
        let flow = a.flow(0, Some(&key)).unwrap();
        let f = lower(&mut a, &key, Kind::Num, &flow, None).unwrap().0;
        lumen_codegen::verify::verify(&f).unwrap();
        let wraps = f.insts.iter().filter(|i| matches!(i,
            lumen_codegen::InstData::Convert { op: ConvOp::ToInt32Modulo, .. })).count();
        assert_eq!(wraps, 1);
        for (x, expected) in [(0.0f64, 0.0f64), (-1.75, -1.0), (4294967299.25, 3.0),
                (f64::INFINITY, 0.0), (f64::NAN, 0.0)] {
            let got = run(&f, &mut BufferEnv { mem: vec![] }, &[2, x.to_bits()]).unwrap();
            assert_eq!(got, [0, expected.to_bits()]);
        }
    }

    #[test]
    fn signed_whole_remainder_preserves_negative_zero_and_floor_policy() {
        let trunc = Rules::DOUBLE_NUMBERS;
        for (rules, x, y, expected) in [
            (trunc, -6.0_f64, 3.0_f64, Some(-0.0_f64)),
            (trunc, -0.0, -3.0, Some(-0.0)),
            (trunc, -7.0, -3.0, Some(-1.0)),
            (trunc, 7.0, -3.0, Some(1.0)),
            (trunc, 7.25, 3.0, Some(1.25)),
            (trunc, 7.0, f64::NAN, None),
            (trunc, 7.0, 0.0, None),
            (Rules::FLOOR_MOD, -7.0, 3.0, None),
            (Rules::FLOOR_MOD, 7.0, -3.0, None),
            (Rules::FLOOR_MOD, 7.0, 3.0, Some(1.0)),
            (trunc.with(Rules::FLOOR_MOD), -7.0, 3.0, Some(2.0)),
        ] {
            let mut b = ir::Builder::new("remainder", 2);
            b.binary(0, ir::Arith::Mod, 0, 1usize);
            b.ret([0]);
            let m = ir::Module { rules, init: vec![0], functions: vec![b.finish().unwrap()], ..Default::default() };
            let flows = [Flow::of(&m.functions[0]).unwrap()];
            let mut a = Analysis::new(&m, &flows, &infer::module(&m));
            let key = Key { project: false, unit: 0, args: vec![Some(Kind::Num); 2] };
            let flow = a.flow(0, Some(&key)).unwrap();
            let f = lower(&mut a, &key, Kind::Num, &flow, None).unwrap().0;
            lumen_codegen::verify::verify(&f).unwrap();
            let args = [1, x.to_bits(), y.to_bits()];
            let result = run(&f, &mut BufferEnv { mem: vec![] }, &args).unwrap();
            assert_eq!(result, expected.map_or([1, 0], |v| [0, v.to_bits()]), "{x} % {y}");
        }
    }

    #[test]
    fn bitwise_twins_keep_width_signedness_and_reject_unrepresentable_results() {
        let coerces = Rules::COERCES_TO_NUMBER;
        let checked = Rules::CHECKED_INTEGERS;
        let bits = f64::to_bits;
        for (rules, kind, op, x, y, expected) in [
            (coerces, Kind::Num, ir::Arith::And, bits(-1.5), bits(4294967299.75), [0, bits(3.0)]),
            (coerces, Kind::Num, ir::Arith::Xor, bits(f64::NAN), bits(4.0), [0, bits(4.0)]),
            (coerces, Kind::Num, ir::Arith::Or, bits(f64::INFINITY), bits(-1.0), [0, bits(-1.0)]),
            (coerces, Kind::Num, ir::Arith::UShr, bits(-1.0), bits(32.0), [0, bits(4294967295.0)]),
            (coerces, Kind::Num, ir::Arith::Shl, bits(1.0), bits(-1.0), [0, bits(-2147483648.0)]),
            (Rules::UNSIGNED_BITS, Kind::Num, ir::Arith::Shr, bits(-8.0), bits(2.0), [0, bits(4294967294.0)]),
            (checked, Kind::Int, ir::Arith::Or, 4, u64::MAX, [0, u64::MAX]),
            (checked, Kind::Int, ir::Arith::Shr, u64::MAX, 63, [0, u64::MAX]),
            (checked, Kind::Int, ir::Arith::Shr, 8, 64, [1, 0]),
            (checked, Kind::Int, ir::Arith::Shl, 1, 63, [1, 0]),
            (Rules::PROMOTE_INTEGERS, Kind::Int, ir::Arith::Shl, 2, 62, [1, 0]),
            (checked, Kind::Int32, ir::Arith::UShr, u32::MAX as u64, 1, [0, i32::MAX as u64]),
            (checked, Kind::Int32, ir::Arith::Shl, 1, u32::MAX as u64, [1, 0]),
        ] {
            let mut b = ir::Builder::new("bits", 2);
            let dst = b.reg();
            b.binary(dst, op, 0, 1usize);
            b.ret([dst]);
            let m = ir::Module { rules, init: vec![0], functions: vec![b.finish().unwrap()], ..Default::default() };
            let flows = [Flow::of(&m.functions[0]).unwrap()];
            let mut a = Analysis::new(&m, &flows, &infer::module(&m));
            let key = Key { project: false, unit: 0, args: vec![Some(kind); 2] };
            let flow = a.flow(0, Some(&key)).unwrap();
            let f = lower(&mut a, &key, kind, &flow, None).unwrap().0;
            lumen_codegen::verify::verify(&f).unwrap();
            let result = run(&f, &mut BufferEnv { mem: vec![] }, &[1, x, y]).unwrap();
            assert_eq!(result, expected, "{kind:?} {op:?}");
        }
        assert_eq!(arith_kind(Rules::default(), ir::Arith::And, Kind::Num, Kind::Num), None);
        assert_eq!(arith_kind(coerces, ir::Arith::Xor, Kind::Bool, Kind::Bool), None);
        assert_eq!(arith_kind(coerces, ir::Arith::Or, Kind::Int, Kind::Int32), Some(Kind::Num));
        assert_eq!(arith_kind(Rules::default(), ir::Arith::Or, Kind::Int, Kind::Int32), None);
    }

    #[test]
    fn bitwise_twins_use_each_operand_width_before_writing_an_aliased_double() {
        let coerces = Rules::COERCES_TO_NUMBER;
        let bits = f64::to_bits;
        let negative = u64::from(u32::MAX);
        for (rules, op, left, right, x, y, expected) in [
            (coerces, ir::Arith::UShr, Kind::Int32, Kind::Int32, negative, 0, [0, bits(4294967295.0)]),
            (coerces, ir::Arith::Or, Kind::Int32, Kind::Int, negative, 0, [0, bits(-1.0)]),
            (coerces, ir::Arith::Xor, Kind::Int, Kind::Int32, 9_007_199_254_740_993, 3, [0, bits(3.0)]),
            (coerces, ir::Arith::Shl, Kind::Int, Kind::Int, 1, 32, [0, bits(1.0)]),
            (coerces, ir::Arith::UShr, Kind::Int32, Kind::Num, negative, bits(0.0), [0, bits(4294967295.0)]),
            (coerces, ir::Arith::Shr, Kind::Num, Kind::Int32, bits(-8.1), 2, [0, bits(-2.0)]),
            (Rules::UNSIGNED_BITS, ir::Arith::Or, Kind::Int32, Kind::Int, negative, 0, [0, bits(4294967295.0)]),
            (coerces.with(Rules::MATH_DOMAIN_ERRORS), ir::Arith::Or, Kind::Int32, Kind::Num, 1, bits(4294967295.0), [1, 0]),
        ] {
            let mut b = ir::Builder::new("mixed bits", 2);
            b.binary(0, op, 0, 1usize);
            b.ret([0]);
            let m = ir::Module { rules, init: vec![0], functions: vec![b.finish().unwrap()], ..Default::default() };
            let flows = [Flow::of(&m.functions[0]).unwrap()];
            let mut a = Analysis::new(&m, &flows, &infer::module(&m));
            let key = Key { project: false, unit: 0, args: vec![Some(left), Some(right)] };
            let flow = a.flow(0, Some(&key)).unwrap();
            assert_eq!(flow.returns, Outcome::Returns(Kind::Num));
            let f = lower(&mut a, &key, Kind::Num, &flow, None).unwrap().0;
            lumen_codegen::verify::verify(&f).unwrap();
            assert_eq!(run(&f, &mut BufferEnv { mem: vec![] }, &[1, x, y]).unwrap(), expected);
        }
    }

    #[test]
    fn complement_preserves_the_numeric_representation_and_sign() {
        let bits = f64::to_bits;
        for (rules, kind, input, expected) in [
            (Rules::COERCES_TO_NUMBER, Kind::Num, bits(0.0), bits(-1.0)),
            (Rules::COERCES_TO_NUMBER, Kind::Int32, 0, bits(-1.0)),
            (Rules::COERCES_TO_NUMBER, Kind::Int, 9_007_199_254_740_993, bits(-1.0)),
            (Rules::UNSIGNED_BITS, Kind::Int32, 0, u64::from(u32::MAX)),
            (Rules::UNSIGNED_BITS, Kind::Num, bits(0.0), bits(4294967295.0)),
            (Rules::COERCES_TO_NUMBER, Kind::Num, bits(f64::INFINITY), bits(-1.0)),
            (Rules::CHECKED_INTEGERS, Kind::Int, 1, u64::MAX - 1),
            (Rules::CHECKED_INTEGERS, Kind::Int32, 1, u64::from(u32::MAX - 1)),
        ] {
            let mut b = ir::Builder::new("invert", 1);
            b.emit(Op::Invert { dst: 0, src: 0 });
            b.ret([0]);
            let m = ir::Module { rules, init: vec![0], functions: vec![b.finish().unwrap()], ..Default::default() };
            let flows = [Flow::of(&m.functions[0]).unwrap()];
            let mut a = Analysis::new(&m, &flows, &infer::module(&m));
            let key = Key { project: false, unit: 0, args: vec![Some(kind)] };
            let flow = a.flow(0, Some(&key)).unwrap();
            let result = if rules.has(Rules::COERCES_TO_NUMBER) { Kind::Num } else { kind };
            assert_eq!(flow.returns, Outcome::Returns(result));
            let f = lower(&mut a, &key, result, &flow, None).unwrap().0;
            lumen_codegen::verify::verify(&f).unwrap();
            assert_eq!(run(&f, &mut BufferEnv { mem: vec![] }, &[1, input]).unwrap(), [0, expected]);
        }
        assert_eq!(invert_kind(Rules::default(), Kind::Num), None);
    }

    #[test]
    fn increment_specializes_only_when_the_twin_knows_the_operand_width() {
        let mut b = ir::Builder::new("next", 1);
        let dst = b.reg();
        b.emit(Op::Increment { dst, src: 0, by: -3 });
        b.ret([dst]);
        let m = ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], ..Default::default() };
        let flows = [Flow::of(&m.functions[0]).unwrap()];
        let mut analysis = Analysis::new(&m, &flows, &infer::module(&m));
        assert!(matches!(analysis.acts[0][&0].as_slice(), [Act::Step(..)]));
        for arg in [None, Some(Kind::Bool), Some(Kind::Nil)] {
            assert!(analysis.flow(0, Some(&Key { project: false, unit: 0, args: vec![arg] })).is_err());
        }
        for (kind, input, result) in [
            (Kind::Num, 1.5_f64.to_bits(), (-1.5_f64).to_bits()),
            (Kind::Int, 1, (-2_i64) as u64),
            (Kind::Int32, 1, u64::from((-2_i32) as u32)),
        ] {
            let key = Key { project: false, unit: 0, args: vec![Some(kind)] };
            let flow = analysis.flow(0, Some(&key)).unwrap();
            let f = lower(&mut analysis, &key, kind, &flow, None).unwrap().0;
            lumen_codegen::verify::verify(&f).unwrap();
            assert_eq!(run(&f, &mut BufferEnv { mem: vec![] }, &[1, input]).unwrap(), [0, result]);
        }
    }

    #[test]
    fn increment_keeps_coercion_and_single_precision_in_the_general_body() {
        for ty in [ir::Type::Text, ir::Type::Bool, ir::Type::Float32] {
            let mut b = ir::Builder::new("next", 1);
            b.function().param_types = vec![ty];
            b.emit(Op::Increment { dst: 1, src: 0, by: 1 });
            b.ret([1]);
            let m = ir::Module { init: vec![0], functions: vec![b.finish().unwrap()], ..Default::default() };
            let flows = [Flow::of(&m.functions[0]).unwrap()];
            let analysis = Analysis::new(&m, &flows, &infer::module(&m));
            assert!(matches!(analysis.acts[0][&0].as_slice(), [Act::Effect { .. }]), "{ty:?}");
        }
    }
}
