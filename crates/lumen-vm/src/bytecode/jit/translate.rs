//! Bytecode → `lumen-codegen` IR for one prototype (see the contract in the module above).

use lumen_codegen::{
    AliasClass, AliasSet, BinaryOp, CallEffects, Block, CheckedOp, ConvOp, FloatCC, FuncRef, Function, FunctionBuilder, IntCC, Lane,
    MemFlags, MemKind, Signature, Type, UnaryOp, Value as V, Variable, VectorOp,
};

use super::analyze::{self, Analysis, Assume, Kind, RegSet};
use super::helpers::{self, arith_index};
use super::layout::{layout, Layout};
use super::trace::{Action, Region};
use super::frozen::{Captured, Frozen, Text, Unit};
use super::profile::Samples;
use super::{
    off, ExtJit, FloatMod, I32Op, Int32Op, IntDivSpec, IntRound, JitSpec, Switch, Truth, CLOSURE_CLASS, EXIT_DONE, EXIT_POLL, EXIT_SKIP, EXIT_SUSPEND, EXIT_YIELD, STATUS_LEFT, STATUS_SUSPEND,
};
use crate::bytecode::insn::Insn;
use crate::bytecode::debug::attn;
use crate::bytecode::op::{ArithOp, CmpOp, Op, CMP_NEGATE, NIL_NULL};
use crate::bytecode::{Lang, Proto};
use crate::exec::native::{HANDLE_AS_I64, PTR, PTR_MEM, U32_AS_PTR};
use crate::kind::Kinds;
use crate::bytecode::ticks::PERIOD;
use crate::exec::tier::{exit, SAFEPOINT_BUDGET, EXIT_ENTRY_FAIL, EXIT_RESUME, EXIT_RETURN, EXIT_THROW};
use crate::value::{VmValue, VALUE_LAYOUT};
use std::rc::Rc;

use super::emit;
pub(super) use super::emit::{fcc, icc};
mod facts;
mod known;
pub(super) use facts::{plain_regs, written};
mod inline;
pub(super) use inline::{nests, Misses, MAX_WORDS};
mod late;
mod math;
pub(super) use math::math_inline;
mod memory;
mod params;
mod raw;
mod record;
mod scalar;
pub(super) use scalar::{int_binary, narrow64};
mod splice;
pub(super) use splice::splices;
mod table;

const VS: i32 = VALUE_LAYOUT.size as i32;
const PAYLOAD: i32 = VALUE_LAYOUT.payload_offset as i32;

/// Returns of at most this many values with a frame of at most `MAX_FAST_CLEAR` registers to release
/// finish inline when the caller wants exactly those values.
const MAX_FAST_RETS: usize = 3;
/// About how many IR instructions a code word becomes.
pub(super) const INSTS_PER_WORD: usize = 36;
const MAX_FAST_CLEAR: usize = 64;

/// What a compile starts from (see [`Assume`]).
pub(crate) struct Hints {
    pub regs: Vec<analyze::Held>,
    pub header: Option<usize>,
    pub widen_pcs: Vec<u32>,
    /// Pcs that speculate on integers (see `ProtoJit::int_pcs`).
    pub int_pcs: Vec<u32>,
    /// Pcs whose integers compute as numbers (see `ProtoJit::num_pcs`).
    pub num_pcs: Vec<u32>,
    pub num_regs: [u64; 4],
    pub widen_regs: [u64; 4],
    pub widen_params: [u64; 4],
    /// See `ProtoJit::hole_regs`.
    pub hole_regs: [u64; 4],
    /// Pcs that kept leaving native code where nothing can be widened (see
    /// `ProtoJit::exit_pcs`): loops containing one get no entry.
    pub exit_pcs: Vec<u32>,
    /// Exits whose slow paths keep doing what the code did not expect (`ProtoJit::loose_pcs`).
    pub loose_pcs: Vec<u32>,
    /// A failed guard of an evaluated stretch leaves to the interpreter, and so do slow paths in
    /// loops, but for those of `slow_pcs`.
    pub leave: bool,
    /// See `ProtoJit::slow_pcs`.
    pub slow_pcs: Vec<u32>,
    /// All slow paths are compiled, not only those.
    pub slow_all: bool,
    /// Leave native code where a way starts that was never taken, except for these
    /// (`ProtoJit::taken_pcs`). `None`: compile them all.
    pub taken_pcs: Option<Vec<u32>>,
    /// Leave native code at loops that never ran, too, and make no entries for them.
    pub idle_loops: bool,
    /// The only call there was is at this pc: what it cannot reach any more is left to the interpreter.
    pub onward: Option<u32>,
    /// No other call than the one that goes on was seen: the code tells when it is called.
    pub first: bool,
    /// Loops inside of one with an entry get none of their own, except for these
    /// (`ProtoJit::inner_pcs`). `None`: they all do.
    pub inner_pcs: Option<Vec<u32>>,
    /// [`plain_regs`].
    pub plain: Vec<bool>,
    /// The arguments of the calls that the code is entered on words for, of a function that makes lists of them.
    pub given: super::PerCount,
    /// How often code that is entered on words took too much of the stack: each time it evaluates half as much of
    /// what it calls in place.
    pub large: u8,
    /// One-based version of a speculative packed entry on a worker.
    /// Zero for foreground or requested native code.
    pub background_version: u32,
    /// Guard operands of unknown kinds as numbers (off for prototypes asked to run natively,
    /// which take the generic path instead and stay native).
    pub speculate: bool,
    /// `Lang::jit_call_epoch` (0: none).
    pub call_epoch: usize,
    /// Code for an AOT image: no address of the prototype, its caches or this process is
    /// embedded; each is a symbol (`symbol_addr` of an import id [`Rest::syms`] names), and
    /// nothing is inlined from feedback.
    pub aot: bool,
    /// Every loop turn and call counts, as there is a budget of them ([`Lang::tick_budget`]).
    pub metered: bool,
    /// The variables at fixed addresses, by the pc of the instruction that copies them.
    pub slots: Vec<(usize, super::FixedSlot)>,
}

/// What an import id of an AOT compile ([`Hints::aot`]) names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sym {
    /// A helper function or static data of this binary, at this address in the compiling process.
    Code(usize),
    /// The prototype.
    Proto,
    /// `Lang::jit_call_epoch`.
    Epoch,
    /// The inline cache cells of slot `n`.
    Ic(u32),
    /// The ways of call site `n` (`CallCell`s the loader allocates).
    Site(u32),
}

/// The entries of a function that [`Cut::apply`] takes away: the ways `slots` of the dispatch at the
/// end of `at` go to `nope`, which fails the entry.
#[derive(Clone)]
pub(crate) struct Cut {
    at: Block,
    nope: Block,
    slots: Vec<usize>,
}

impl Rest {
    /// What there is to know of the function after [`Cut::apply`].
    pub fn leave_out_inner(&mut self) {
        for h in &mut self.osr {
            if self.inner.contains(h) {
                *h = u32::MAX;
            }
        }
        self.loops.retain(|(h, _)| !self.inner.contains(h));
    }
}

impl Cut {
    pub fn apply(&self, func: &mut Function) {
        let dispatch = func.terminator(self.at).expect("the entry dispatch");
        if let lumen_codegen::InstData::BrTable { targets, .. } = &mut func.insts[dispatch.index()] {
            for &k in &self.slots {
                targets[k].block = self.nope;
            }
        }
    }
}

/// Everything of a compile but the IR.
#[derive(Clone)]
pub(crate) struct Rest {
    /// Helper addresses by import id.
    pub externs: Vec<u64>,
    /// With [`Hints::aot`]: what each import id names.
    pub syms: Vec<Sym>,
    /// Call sites (`Sym::Site`).
    pub sites: u32,
    pub osr: Vec<u32>,
    pub trace: bool,
    /// `(header, last backedge)` of the loops with an entry.
    pub loops: Vec<(u32, u32)>,
    /// `(exit pc, read pc)` of the exits after typed reads that got no number, sorted.
    pub read_guards: Vec<(u32, u32, u32)>,
    pub guarded: Vec<u32>,
    /// `Native::fact_exits`.
    pub fact_exits: Vec<u32>,
    /// `Native::untaken`.
    pub untaken: Vec<u32>,
    /// `Native::only`.
    pub only: bool,
    /// `Native::steady`.
    pub steady: Vec<usize>,
    /// `Native::idle`.
    pub idle: Vec<u32>,
    /// `Native::inner`.
    pub inner: Vec<u32>,
    /// How the function leaves their entries out.
    pub cut: Option<Cut>,
    /// `Native::left`.
    pub left: Vec<u32>,
    /// `Native::misses`.
    pub misses: Rc<Misses>,
    /// The constant to make 1 in the copy of the IR for quickly compiled code.
    pub counts: Option<usize>,
    /// `Native::onward`.
    pub onward: bool,
    /// `ProtoJit::catches`.
    pub catches: bool,
    pub entries: Vec<Vec<(u8, Kind)>>,
    /// The call-site caches (`CallCell`s) the code addresses.
    pub cells: Rc<dyn std::any::Any>,
}

/// Where a boxed value is copied from.
#[derive(Clone, Copy)]
enum Src {
    Reg(usize),
    Const(usize),
    Upval(usize),
    /// The function of the frame, which is right below register 0 where the frame has none of the
    /// arguments there.
    Running,
    /// At a pointer plus an offset (a cell's value).
    Mem(V, i32),
}

struct Tr<'a, 'f, L: Lang> {
    /// The instruction at hand is what a failed guard goes on in: small matters more than fast.
    brief: bool,
    p: &'a Frozen<L>,
    spec: JitSpec,
    an: Analysis,
    widen: Vec<u32>,
    ints: Vec<u32>,
    nums: Vec<u32>,
    fb: FunctionBuilder<'f>,
    frame: V,
    consts: V,
    upvals: V,
    /// The thread of the frame's `Ctx`.
    th: V,
    /// The language (`Ctx::lang`).
    lang: V,
    /// Loop turns left before the next periodic safepoint (`Lang::SAFEPOINTS`).
    budget: Option<Variable>,
    /// See [`Hints::metered`]. The thread counts the turns then, not `budget`.
    metered: bool,
    /// Nonzero in quickly compiled code, which counts what it runs ([`Rest::counts`]).
    counted: Option<V>,
    lay: Layout,
    slots: Variable,
    /// Per register, a variable for each unboxed kind it takes (`[Num, Int, Bool]`).
    vars: Vec<[Option<Variable>; 3]>,
    /// The instruction being translated and its registers' kinds before it.
    cur: usize,
    /// What is known of the boxed registers, and what was known on the ways to each leader
    /// translated so far (never of one that a later instruction continues at).
    facts: facts::Facts,
    /// The registers that never hold a counted handle (empty: not known).
    plain: Vec<bool>,
    incoming: Vec<Option<Box<facts::Facts>>>,
    back: Vec<bool>,
    /// The instruction being translated brought `facts` up to date itself.
    keep_tags: bool,
    /// Registers whose slots hold nothing to release before the current instruction (see
    /// `Analysis::dirty`), until the instruction first releases one of them.
    clean: RegSet,
    fixed: Vec<(usize, super::FixedSlot)>,
    kv: Vec<Kind>,
    blocks: Vec<Option<Block>>,
    /// Exit blocks by the unboxed registers they write back.
    tails: Vec<(Vec<(u8, Kind)>, Block)>,
    /// Shared helper-status exits by the same signature: they take the status and the exit pc
    /// and pick the exit kind once for every call site.
    status_tails: Vec<(Vec<(u8, Kind)>, Block)>,
    externs: Vec<u64>,
    funcs: Vec<(usize, FuncRef)>,
    guarded: Vec<u32>,
    read_guards: Vec<(u32, u32, u32)>,
    fact_exits: Vec<u32>,
    untaken: Vec<u32>,
    /// [`Hints::slow_pcs`].
    slow_pcs: Vec<u32>,
    slow_all: bool,
    /// The block the current instruction starts in.
    start: Option<Block>,
    /// The thread has the running frame from its entry on (see [`Tr::told`]).
    told: bool,
    /// The frame says how many handlers there were at entry ([`super::Tail::hands`]).
    hands: bool,
    /// The loops native code is entered at, which the interpreter comes back to: header and last
    /// backedge.
    entered: Vec<(u32, u32)>,
    /// [`Rest::inner`] and [`Rest::cut`].
    inner: Vec<u32>,
    cut: Option<Cut>,
    /// [`Hints::taken_pcs`].
    taken: Option<Vec<u32>>,
    /// The loops left to the interpreter as they never ran.
    idle: Vec<u32>,
    /// There is no code for the start ([`Hints::onward`]).
    onward: bool,
    /// See [`Hints::first`].
    first: bool,
    /// `Native::left`, unless the code has another way on where guards fail.
    left: Option<Vec<u32>>,
    loose: Vec<u32>,
    /// The destination of the typed read being lowered (written boxed, then unboxed).
    typed: Option<(usize, Block)>,
    /// Dynamic record probes are sizeable. When a backedge triggered compilation,
    /// keep the cold setup and epilogue on the normal subscript helper.
    record_indices: std::ops::Range<usize>,
    speculate: bool,
    cells: Vec<Box<[super::CallCell<L>; super::CALL_WAYS]>>,
    /// The functions run in place of a call.
    inlined: Vec<*const Frozen<L>>,
    /// The code words of all of them, also of those given up again.
    placed: usize,
    /// Values whose addresses the code compares, and constants of functions run in place.
    pins: Vec<Rc<dyn std::any::Any>>,
    consts_used: Vec<Const<L>>,
    /// The addresses of the variables [`Lang::JIT_GLOBAL_GET`] and [`Lang::JIT_GLOBAL_SET`] gave.
    globals: Vec<i64>,
    /// Commit guards whose addresses the inlined calls embed.
    inline_checks: Vec<Box<inline::Check<L>>>,
    call_epoch: usize,
    aot: bool,
    /// What the emitters know of the language, while code for this process is built.
    host: Option<&'a L::JitView>,
    /// What the only closure of the prototype at hand captured.
    only: Option<&'a Captured<L>>,
    unit: &'a Unit<L>,
    syms: Vec<Sym>,
    /// While a spliced callee's body is translated (see `splice`): the caller's frame and the
    /// byte offset of the callee's registers in the caller's.
    outer: Option<(V, i64)>,
    /// Where that body's code leaves with its exit word, in place of returning it.
    ret_to: Option<Block>,
    /// The code words of the functions spliced in.
    spliced: usize,
    /// Why a spliced body could not be translated.
    failed: Option<String>,
    /// Bit `r`: register `r`'s slot holds an uncounted copy of a value its source keeps alive
    /// (see [`Tr::borrow_at`]). Only instruction `borrow_end` reads it, and it overwrites it or
    /// is the last to need it.
    borrowed: u64,
    borrow_end: usize,
    /// The register the current instruction writes such a copy into.
    borrow_def: Option<usize>,
    /// The word being stored is owned already.
    own_word: bool,
    /// What conditions tell of words ([`Tr::tells`]).
    proofs: lumen_common::fasthash::FastMap<u32, known::Proof>,
    /// What evaluates runs of the function's instructions on values (see `inline::stretch`).
    stretch: inline::Stretching,
    on_words: inline::OnWords,
}

/// The analysis of `p` under `h` (`whole`: for code that has all the entries), and the sorted pcs it widens, runs on integers and runs on
/// numbers.
#[allow(clippy::type_complexity)]
pub(super) fn assumed<L: Lang>(
    p: &Frozen<L>,
    spec: &JitSpec,
    h: &Hints,
    window: Option<analyze::Window>,
    whole: bool,
) -> Result<(Analysis, Vec<u32>, Vec<u32>, Vec<u32>), String> {
    let mut widen = h.widen_pcs.clone();
    widen.sort_unstable();
    let mut ints = h.int_pcs.clone();
    ints.extend(analyze::int_seeds::<L>(p, spec, &h.regs));
    ints.sort_unstable();
    ints.dedup();
    let mut nums = h.num_pcs.clone();
    nums.sort_unstable();
    let assume = Assume {
        regs: &h.regs,
        header: h.header,
        widen_pcs: &mut widen,
        int_pcs: &ints,
        num_pcs: &nums,
        num_regs: RegSet::from_bits(h.num_regs),
        widen_regs: RegSet::from_bits(h.widen_regs),
        widen_params: RegSet::from_bits(h.widen_params),
        hole_regs: RegSet::from_bits(h.hole_regs),
        speculate: h.speculate,
        aot: h.aot,
        resumes: !h.aot && whole,
        window,
    };
    inline::forget_ways();
    let an = analyze::analyze(p, spec, assume)?;
    Ok((an, widen, ints, nums))
}

/// Per register, a variable for each unboxed kind `an` gives it.
fn declare_vars(fb: &mut FunctionBuilder<'_>, an: &Analysis, spec: &JitSpec, n: usize) -> Vec<[Option<Variable>; 3]> {
    (0..n)
        .map(|r| {
            let mut v = [None; 3];
            for (i, ty) in [Type::F64, Type::I64, Type::I32].into_iter().enumerate() {
                // An integer that is a number also has a number variable, for the instructions
                // that read it as one.
                if an.var_kinds[i].contains(r) || (i == 0 && spec.num_ints && an.var_kinds[1].contains(r)) {
                    v[i] = Some(fb.declare_var(ty));
                }
            }
            v
        })
        .collect()
}

/// Code for an image, of a function that is given alone.
pub(super) fn build<L: Lang>(unit: &Unit<L>, h: &Hints) -> Result<(Function, Rest), String> {
    let mut built = build_region(unit, h, None)?;
    built.classes.apply(&mut built.func);
    Ok((built.func, built.rest))
}

/// A function and what is to be known of it.
pub(super) struct Built<L: Lang> {
    /// Before [`Classes::apply`], whose inputs come with it.
    pub func: Function,
    pub classes: Classes,
    pub rest: Rest,
    pub uses: Uses<L>,
}

/// A constant of a function run in place, and where the code finds it.
struct Const<L: Lang> {
    of: *const Frozen<L>,
    k: usize,
    at: Rc<std::cell::Cell<L::Value>>,
}

/// What the code of a function uses of the functions it was built with.
pub(super) struct Uses<L: Lang> {
    sites: Vec<Box<[super::CallCell<L>; super::CALL_WAYS]>>,
    inlined: Vec<*const Frozen<L>>,
    consts: Vec<Const<L>>,
    pins: Vec<Rc<dyn std::any::Any>>,
    checks: Vec<Box<inline::Check<L>>>,
}

impl<L: Lang> Uses<L> {
    /// What the code has to keep ([`Rest::cells`]), on the thread of the functions.
    ///
    /// # Safety
    /// It is of the function built from `unit`.
    pub unsafe fn keep(mut self, unit: &Unit<L>) -> Rc<dyn std::any::Any> {
        self.pins.extend(unit.own.clone().map(|own| own as Rc<dyn std::any::Any>));
        for c in self.consts {
            c.at.set((&(*c.of).consts)[c.k].clone());
            self.pins.push(c.at);
        }
        // Held weakly, so that the addresses the code compares stay theirs.
        let inlined: Vec<_> = self.inlined.iter().map(|f| Rc::downgrade((**f).keep())).collect();
        self.checks.iter_mut().for_each(|c| c.keep());
        Rc::new(super::caches::Kept { sites: self.sites, givens: unit.rest(), _rest: Box::new((inlined, self.pins, self.checks)) })
    }
}

/// What [`Classes::apply`] needs of the frame layout, to give a built function's memory accesses
/// their alias classes wherever it is compiled.
pub(super) struct Classes {
    jf_interp: i32,
    ctx_th: i32,
    /// Addresses known while compiling, and which of the fields below they are of.
    known: Vec<(i64, usize)>,
    /// The class of what is found by name.
    globals: AliasClass,
}

impl Classes {
    pub(super) fn apply(&self, func: &mut Function) {
        classify(func, self);
    }
}

/// The turns that are left when a loop polls, which one inside of another only does when there are none.
const INNER_BUDGET: i64 = 8 * SAFEPOINT_BUDGET;
/// Turns of its loops after which a function entered on words polls. It is left when there is something to do:
/// the interpreter runs the rest.
const WORDS_BUDGET: i64 = 64 * SAFEPOINT_BUDGET;

/// The first function of `unit`.
pub(super) fn build_region<L: Lang>(unit: &Unit<L>, h: &Hints, region: Option<&Region>) -> Result<Built<L>, String> {
    let mut func = Function::reusing(format!("vm:{}", &*unit.root().name), Signature::own(vec![PTR], vec![Type::I64]));
    let (rest, classes, uses) = fill_region(&mut func, unit, h, region, false)?;
    Ok(Built { func, classes, rest, uses })
}

/// Code that enters a function of `count` parameters on words that are in memory ([`super::words::Given`]).
pub(super) fn enter_given(count: usize) -> Function {
    let mut func = Function::new("enter on words", Signature::own(vec![PTR; 3], vec![Type::I64]));
    let mut fb = FunctionBuilder::new(&mut func);
    let start = fb.create_entry_block();
    let [frame, entry, given] = fb.block_params(start)[..] else { unreachable!("three parameters") };
    let mut params = vec![frame];
    params.extend((0..2 + count).map(|k| fb.load(MemKind::I64, given, 8 * k as i32)));
    let sig = fb.func.import_signature(inline::signature(count));
    let w = fb.call_indirect(sig, entry, &params)[0];
    fb.ret(&[w]);
    fb.finish();
    func
}

/// The first function of `unit`, for its code that is entered on words.
pub(super) fn build_words<L: Lang>(unit: &Unit<L>, h: &Hints) -> Result<Built<L>, String> {
    let p = unit.root();
    let mut func = Function::reusing(format!("vm:{} on words", &*p.name), inline::signature(h.given.unwrap_or(p.nparams) as usize));
    let (rest, classes, uses) = fill_region(&mut func, unit, h, None, true)?;
    Ok(Built { func, classes, rest, uses })
}

fn fill_region<L: Lang>(
    func: &mut Function, unit: &Unit<L>, h: &Hints, region: Option<&Region>, on_words: bool,
) -> Result<(Rest, Classes, Uses<L>), String> {
    let p = unit.root();
    let spec = L::JIT.ok_or("no JIT spec")?;
    if L::HAS_INT && spec.int_tag.is_none() {
        return Err("no integer tag".into());
    }
    if p.max_stack > 256 {
        return Err(format!("{} registers", p.max_stack));
    }
    let h_exit_pcs = h.exit_pcs.clone();
    let inner_pcs = h.inner_pcs.clone();
    let (an, widen, ints, nums) = assumed(p, &spec, h, late::window(p.whole(), h.aot || on_words), region.is_none() && !on_words)?;
    // Numbers get the usual one where they become words.
    func.any_nan = true;
    func.top = L::JIT_ELEM.and_then(|e| e.words.layout.top());
    // Reserve for an ordinary body. Large prototypes often compile only a region
    // and can grow the vectors as instructions are actually emitted.
    func.reserve((p.code.len() * INSTS_PER_WORD).min(1 << 12));
    let mut fb = FunctionBuilder::new(func);
    let entry = fb.create_entry_block();
    fb.forward_blocks();
    let params = fb.block_params(entry).to_vec();
    let frame = params[0];
    // The JIT frame and its interpreter context are always valid while the code runs.
    let ro = MemFlags::new(AliasClass::FRAME).readonly().notrap();
    let lay = layout::<L>();
    let (consts, upvals) = if on_words {
        let consts = fb.iconst(PTR, p.consts.as_ptr() as i64);
        (consts, consts)
    } else if L::JIT_LATE.is_some() {
        let captured = MemFlags::new(CLOSURE_CLASS).readonly().stable();
        let closure = fb.load_with(PTR_MEM, frame, off::CLOSURE, ro);
        let consts = if h.aot {
            let rc = fb.load_with(PTR_MEM, closure, lay.cl_proto, CLOSURE_PROTO);
            fb.load_with(PTR_MEM, rc, lay.rc_value + lay.p_dconsts, ro)
        } else {
            fb.iconst(PTR, p.consts.as_ptr() as i64)
        };
        (consts, fb.load_with(PTR_MEM, closure, lay.cl_upvals, captured))
    } else {
        (fb.load_with(PTR_MEM, frame, off::CONSTS, ro), fb.load_with(PTR_MEM, frame, off::UPVALS, ro))
    };
    let interp = fb.load_with(PTR_MEM, frame, lay.jf_interp, ro);
    let th = fb.load_with(PTR_MEM, interp, lay.ctx_th, ro);
    let lang = fb.load_with(PTR_MEM, interp, lay.ctx_lang, ro);
    let slots = fb.declare_var(PTR);
    let counted = (!h.aot && region.is_none() && !on_words).then(|| fb.iconst_unique(Type::I32, 0));
    let counts = counted.map(|_| fb.func.insts.len() - 1);
    let metered = L::SAFEPOINTS && h.metered;
    if metered {
        // The thread's attention word: the timer of the budget adds to it.
        fb.written_meanwhile(AliasClass::BOXES);
    }
    let budget = (L::SAFEPOINTS && !metered).then(|| {
        let v = fb.declare_var(Type::I64);
        let full = fb.iconst(Type::I64, INNER_BUDGET + if on_words { WORDS_BUDGET } else { SAFEPOINT_BUDGET });
        fb.def_var(v, full);
        v
    });
    let n = p.max_stack as usize;
    let vars = declare_vars(&mut fb, &an, &spec, n);
    let nblocks = an.insns.len();
    let back = Tr::back_targets(p, &an);
    let mut tr = Tr {
        p,
        spec,
        an,
        widen,
        ints: ints.clone(),
        nums,
        fb,
        frame,
        consts,
        upvals,
        th,
        budget,
        metered,
        counted,
        lang,
        lay,
        slots,
        vars,
        cur: 0,
        facts: facts::Facts::new(n),
        plain: h.plain.clone(),
        incoming: vec![None; nblocks],
        back,
        keep_tags: false,
        brief: false,
        clean: RegSet::default(),
        fixed: h.slots.clone(),
        kv: vec![Kind::Boxed; n],
        blocks: vec![None; nblocks],
        tails: Vec::new(),
        status_tails: Vec::new(),
        externs: Vec::new(),
        funcs: Vec::new(),
        guarded: Vec::new(),
        read_guards: Vec::new(),
        fact_exits: Vec::new(),
        untaken: Vec::new(),
        slow_pcs: {
            let slow = p.insns().filter(|(pc, i)| p.jit.often_slow(pc + i.len as usize - 1)).map(|(pc, _)| pc as u32);
            h.slow_pcs.iter().copied().chain(slow).collect()
        },
        slow_all: h.slow_all,
        start: None,
        told: false,
        hands: false,
        entered: Vec::new(),
        inner: Vec::new(),
        cut: None,
        taken: h.taken_pcs.clone().filter(|_| region.is_none()),
        idle: Vec::new(),
        onward: false,
        first: h.first,
        left: h.leave.then(Vec::new),
        loose: h.loose_pcs.clone(),
        stretch: inline::Stretching::new(p),
        typed: None,
        record_indices: 0..p.code.len(),
        speculate: h.speculate,
        cells: Vec::new(),
        inlined: Vec::new(),
        placed: 0,
        pins: Vec::new(),
        globals: Vec::new(),
        consts_used: Vec::new(),
        host: (!h.aot).then_some(&unit.view),
        only: unit.root().captured(),
        unit,
        inline_checks: Vec::new(),
        call_epoch: h.call_epoch,
        aot: h.aot,
        syms: Vec::new(),
        outer: None,
        ret_to: None,
        spliced: 0,
        failed: None,
        borrowed: 0,
        borrow_end: 0,
        borrow_def: None,
        own_word: false,
        proofs: Default::default(),
        on_words: inline::OnWords::new(on_words, h.background_version),
    };
    if on_words {
        let none = tr.ptrc(0);
        tr.fb.def_var(tr.slots, none);
    } else {
        tr.reload();
    }
    tr.stretch.room >>= h.large;
    let misses = tr.stretch.misses();
    misses.of.set(p.at() as usize);
    misses.on_words.set(on_words);
    misses.given.set(h.given);
    // A loop that leaves native code on every iteration (a generator's `yield`) would pay an
    // entry and an exit per iteration: it gets no entry and stays interpreted when resumed.
    // So does a loop whose code kept leaving it at a pc that nothing can widen.
    let mut loops: Vec<(u32, u32)> = Vec::new();
    let mut inner = Vec::new();
    let (osr, entries) = if on_words {
        (Vec::new(), vec![Vec::new()])
    } else if let Some(region) = region {
        // This payload has a single OSR entry. Use the original header index
        // for dataflow facts and guard bounds, but publish it as entry 1.
        let h = region.header;
        let e = tr.an.headers.binary_search_by_key(&h, |l| l.pc).map_err(|_| "missing trace header")? + 1;
        loops.push((h as u32, region.back as u32));
        (vec![h as u32], vec![Vec::new(), tr.entry_at(e, h)])
    } else {
        let onward = h.onward.map_or(0, |pc| tr.outermost(pc as usize));
        tr.onward = onward != 0;
        if h.idle_loops {
            tr.idle = tr.an.headers.iter().filter(|l| l.pc < onward || l.idle && h.header != Some(l.pc)).map(|l| l.pc as u32).collect();
        }
        let osr: Vec<u32> = tr
            .an
            .headers
            .iter()
            .map(|header| {
                let (h, back) = (header.pc, header.back);
                if header.exits || tr.idle.contains(&(h as u32)) || h_exit_pcs.iter().any(|&x| (h..=back).contains(&(x as usize))) {
                    return u32::MAX;
                }
                let within = loops.iter().any(|&(lo, hi)| (lo as usize..=hi as usize).contains(&h));
                if within && inner_pcs.as_ref().is_some_and(|pcs| !pcs.contains(&(h as u32))) {
                    inner.push(h as u32);
                }
                loops.push((h as u32, back as u32));
                h as u32
            })
            .collect();
        let osr: Vec<u32> = osr.into_iter().chain(tr.an.resumes.iter().map(|&pc| pc as u32)).collect();
        let enter: Vec<bool> = osr.iter().map(|&h| h != u32::MAX).collect();
        tr.inner = inner;
        let entries = tr.entries(&enter);
        (osr, entries)
    };
    tr.entered = loops.clone();
    if L::JIT_RECORD_INDEX.is_some() && h.header.is_some() {
        // Use the span of all loops with native entries. Calls that reach
        // the entry threshold independently can specialize the whole body.
        if let Some((lo, hi)) = loops.iter().copied().reduce(|(lo, hi), (a, b)| (lo.min(a), hi.max(b))) {
            tr.record_indices = lo as usize..hi as usize + 1;
        }
    }
    if on_words {
        tr.body_on_words(&params[1..])?;
    } else {
        tr.body(region)?;
    }
    if let Some(e) = tr.failed.take() {
        return Err(e);
    }
    tr.finish_tail();
    let Tr {
        externs,
        mut guarded,
        mut read_guards,
        mut fact_exits,
        mut untaken,
        idle,
        inner,
        cut,
        left,
        lay,
        fb,
        cells,
        inlined,
        pins,
        consts_used,
        inline_checks,
        syms,
        stretch,
        onward,
        hands,
        globals,
        ..
    } = tr;
    if let Some(b) = fb.late_branch() {
        return Err(format!("a branch to {b} behind it"));
    }
    let mut steady: Vec<usize> = Vec::new();
    for (i, data) in fb.func.insts.iter().enumerate() {
        if let lumen_codegen::InstData::Load { addr, .. } = *data {
            if fb.func.mem_flags(lumen_codegen::Inst(i as u32)).class == super::STEADY_CLASS {
                steady.extend(fb.func.const_bits(addr).map(|at| at as usize));
            }
        }
    }
    fb.finish();
    steady.sort_unstable();
    steady.dedup();
    stretch.misses().work.set(super::WARM_WORK);
    let consts = (p.consts.as_ptr() as i64, 1);
    let known = globals.into_iter().map(|at| (at, 6)).chain((!p.consts.is_empty()).then_some(consts)).collect();
    let classes = Classes { jf_interp: lay.jf_interp, ctx_th: lay.ctx_th, known, globals: L::JIT_GLOBAL_CLASS };
    guarded.sort_unstable();
    guarded.dedup();
    read_guards.sort_unstable();
    read_guards.dedup();
    fact_exits.sort_unstable();
    fact_exits.dedup();
    untaken.sort_unstable();
    let mut left = left.unwrap_or_default();
    left.sort_unstable();
    Ok((
        Rest {
            externs,
            syms,
            sites: cells.len() as u32,
            trace: region.is_some(),
            osr,
            loops,
            guarded,
            read_guards,
            fact_exits,
            untaken,
            only: p.captured().is_some(),
            steady,
            idle,
            inner,
            cut,
            left,
            misses: stretch.misses(),
            counts,
            onward,
            catches: hands,
            entries,
            cells: Rc::new(()),
        },
        classes,
        Uses {
            sites: cells,
            inlined,
            consts: consts_used,
            pins,
            checks: inline_checks,
        },
    ))
}

/// Reference counts of shared handles.
const RC_CLASS: AliasClass = AliasClass(6);

/// The thread.
const THREAD_CLASS: AliasClass = AliasClass(13);
/// The registers.
const SLOTS_CLASS: AliasClass = AliasClass(10);
/// The interpreter's state, through the frame's interpreter pointer.
const INTERP_CLASS: AliasClass = AliasClass(9);
/// The caches of the unit's call sites ([`super::CallCell`]) and the epoch they are compared with:
/// native code never stores to them, a helper that may takes no narrower effects than all.
const SITE_CLASS: AliasClass = AliasClass(15);
const SITE: MemFlags = MemFlags { class: SITE_CLASS, notrap: true, ..MemFlags::DEFAULT };
/// What the way that holds the callee keeps of it, by a pointer that may be null.
const SITE_WORDS: MemFlags = MemFlags { class: SITE_CLASS, stable: lumen_codegen::ir::Stable::Yes, ..MemFlags::DEFAULT };
/// The prototype of a closure, which stays the same while the closure lives.
const CLOSURE_PROTO: MemFlags = MemFlags { class: SITE_CLASS, readonly: true, stable: lumen_codegen::ir::Stable::Yes, ..MemFlags::DEFAULT };

/// The entries of the thread's handler stack.
const HANDLERS_CLASS: AliasClass = AliasClass(14);

/// Registers whose old values a loop releases inline at one place, at most.
const MOST_COUNTED: usize = 6;

/// What the running frame's record says of its base and handlers never changes while it runs.
const OWN_FRAME: MemFlags = MemFlags { class: AliasClass::HEAP, readonly: true, notrap: true, ..MemFlags::DEFAULT };

/// Alias classes by address origin: the unit's registers, constants and upvalues, its context
/// and thread, everything else object memory (see `exec::mem_class`).
fn classify(func: &mut Function, c: &Classes) {
    use crate::exec::mem_class::{Field, Origins};
    let field = |offset, class| Field { offset, class, notrap: true, stable: false, readonly: false };
    let fields = [
        field(off::SLOTS, SLOTS_CLASS),
        Field { readonly: true, ..field(off::CONSTS, AliasClass(5)) },
        Field { readonly: true, ..field(off::UPVALS, AliasClass(12)) },
        field(c.jf_interp, INTERP_CLASS),
        field(i32::MIN, THREAD_CLASS),
        // The captured values of a callee, once its prototype was checked.
        Field { offset: i32::MIN, class: AliasClass(12), notrap: false, stable: true, readonly: true },
        Field { offset: i32::MIN, class: c.globals, notrap: false, stable: true, readonly: false },
    ];
    crate::exec::mem_class::classify_with_writebacks(
        func,
        &Origins {
            header: AliasClass::FRAME,
            fields: &fields,
            derived: &[(3, c.ctx_th, 4)],
            marked: &[(CLOSURE_CLASS, 5)],
            inward: 0,
            known: &c.known,
        },
        &[AliasClass::FRAME, SLOTS_CLASS, THREAD_CLASS],
    );
    // A register is a tag over a payload.
    func.set_cell(SLOTS_CLASS, VS as u8);
}

impl<L: Lang> Tr<'_, '_, L> {
    /// The offset of a `bool`'s byte in the language's values.
    const BOOL: i32 = <L::Value as VmValue>::BOOL_OFFSET as i32;

    // ---- constants, memory --------------------------------------------------------------

    /// `at` is the address of a variable found by name.
    fn global_at(&mut self, at: V) {
        self.globals.extend(self.fb.func.const_bits(at).map(|at| at as i64));
    }

    fn i32c(&mut self, v: i64) -> V {
        self.fb.iconst(Type::I32, v)
    }
    fn i64c(&mut self, v: i64) -> V {
        self.fb.iconst(Type::I64, v)
    }
    fn slots(&mut self) -> V {
        self.fb.use_var(self.slots)
    }
    fn reload(&mut self) {
        let flags = MemFlags::new(AliasClass::FRAME);
        let s = match self.outer {
            None => self.fb.load_with(PTR_MEM, self.frame, off::SLOTS, flags),
            // A spliced callee's registers are a window of the caller's: addressed through the
            // caller's frame, so that both reach them as one kind of memory.
            Some((frame, win)) => {
                let own = self.fb.load(PTR_MEM, self.frame, self.lay.jf_slots);
                let w = self.ptrc(win);
                let base = self.fb.binary(BinaryOp::Isub, own, w);
                self.fb.store_with(PTR_MEM, frame, base, off::SLOTS, flags);
                let s = self.fb.load_with(PTR_MEM, frame, off::SLOTS, flags);
                self.fb.binary(BinaryOp::Iadd, s, w)
            }
        };
        self.fb.def_var(self.slots, s);
    }
    /// Leave the code with exit word `w`.
    fn ret_word(&mut self, w: V) {
        match self.ret_to {
            Some(b) => self.fb.jump(b, &[w]),
            None => self.fb.ret(&[w]),
        }
    }
    fn roff(r: usize) -> i32 {
        r as i32 * VS
    }
    fn src_addr(&mut self, s: Src) -> (V, i32) {
        match s {
            Src::Reg(r) => (self.slots(), Self::roff(r)),
            Src::Const(k) => (self.consts, k as i32 * VS),
            Src::Upval(u) => (self.upvals, u as i32 * VS),
            Src::Running => (self.slots(), -VS),
            Src::Mem(p, o) => (p, o),
        }
    }
    fn tag_at(&mut self, s: Src) -> V {
        if let (Src::Reg(r), true) = (s, L::JIT_FACTS) {
            if let Some(tag) = self.facts.tags[r] {
                return self.i32c(tag as i64);
            }
        }
        let (b, o) = self.src_addr(s);
        self.fb.load(MemKind::I32U8, b, o)
    }
    fn tag(&mut self, r: usize) -> V {
        self.tag_at(Src::Reg(r))
    }
    fn payload_f64(&mut self, r: usize) -> V {
        let s = self.slots();
        self.fb.load(MemKind::F64, s, Self::roff(r) + PAYLOAD)
    }
    fn store_tag(&mut self, r: usize, tag: u8) {
        let s = self.slots();
        if tag == <L::Value as VmValue>::BOOL_TAG && Self::BOOL < PAYLOAD {
            let t = self.i32c(tag as i64);
            self.fb.store(MemKind::I32U8, s, t, Self::roff(r));
            return;
        }
        // The whole first word (only a boolean keeps anything past the tag there): a later
        // load of the word then forwards from this store instead of waiting for it.
        let t = self.i64c(tag as i64);
        self.fb.store(MemKind::I64, s, t, Self::roff(r));
    }
    /// Write boolean `v` (0 or 1, `I32`) as the slot's value, its tag included.
    fn bool_word(&mut self, r: usize, v: V) {
        let s = self.slots();
        let tag = <L::Value as VmValue>::BOOL_TAG;
        if Self::BOOL < PAYLOAD {
            let w = self.fb.convert(ConvOp::Uext, Type::I64, v);
            let sh = self.i64c(Self::BOOL as i64 * 8);
            let w = self.fb.binary(BinaryOp::Ishl, w, sh);
            let t = self.i64c(tag as i64);
            let w = self.fb.binary(BinaryOp::Bor, w, t);
            self.fb.store(MemKind::I64, s, w, Self::roff(r));
        } else {
            self.fb.store(MemKind::I32U8, s, v, Self::roff(r) + Self::BOOL);
            self.store_tag(r, tag);
        }
    }
    fn raw_num(&mut self, r: usize, v: V) {
        let s = self.slots();
        self.fb.store(MemKind::F64, s, v, Self::roff(r) + PAYLOAD);
        let tag = self.spec.num_tag;
        self.store_tag(r, tag);
    }
    fn payload_i64(&mut self, r: usize) -> V {
        let s = self.slots();
        self.fb.load(MemKind::I64, s, Self::roff(r) + PAYLOAD)
    }
    /// The tag a slot holding an integer has.
    fn int_tag(&self) -> u8 {
        if self.spec.num_ints {
            return self.spec.num_tag;
        }
        self.spec.int_tag.expect("int tag")
    }
    fn raw_int(&mut self, r: usize, v: V) {
        if self.spec.num_ints {
            let f = self.fb.convert(ConvOp::FromSint, Type::F64, v);
            return self.raw_num(r, f);
        }
        let s = self.slots();
        self.fb.store(MemKind::I64, s, v, Self::roff(r) + PAYLOAD);
        let tag = self.int_tag();
        self.store_tag(r, tag);
    }
    fn raw_bool(&mut self, r: usize, v: V) {
        self.bool_word(r, v);
    }
    fn is_tag(&mut self, tag: V, want: u8) -> V {
        let w = self.i32c(want as i64);
        self.fb.icmp(IntCC::Eq, tag, w)
    }
    /// Whether bit `tag` of `mask` is set.
    fn in_mask(&mut self, mask: u64, tag: V) -> V {
        if let Some(all) = L::JIT_FIELD.and_then(|f| f.words.layout.tags()) {
            // One compare for all tags, all but one, one, those below another or from one on.
            let (inside, outside) = (mask & all, all & !mask);
            let by = |cc: IntCC, k: u32| Some((cc, k));
            let test = match (inside, outside) {
                (0, _) => return self.i32c(0),
                (_, 0) => return self.i32c(1),
                (i, _) if i.is_power_of_two() => by(IntCC::Eq, i.trailing_zeros()),
                (_, o) if o.is_power_of_two() => by(IntCC::Ne, o.trailing_zeros()),
                (i, o) if o.ilog2() < i.trailing_zeros() => by(IntCC::Uge, i.trailing_zeros()),
                (i, o) if i.ilog2() < o.trailing_zeros() => by(IntCC::Ult, o.trailing_zeros()),
                _ => None,
            };
            if let Some((cc, k)) = test {
                let k = self.i32c(k.into());
                return self.fb.icmp(cc, tag, k);
            }
        }
        // The lowest tags, or one tag: a compare.
        if mask != 0 && mask & (mask + 1) == 0 {
            let k = self.i32c(mask.trailing_ones() as i64);
            return self.fb.icmp(IntCC::Ult, tag, k);
        }
        if mask.count_ones() == 1 {
            let k = self.i32c(mask.trailing_zeros() as i64);
            return self.fb.icmp(IntCC::Eq, tag, k);
        }
        if let Ok(mask) = u32::try_from(mask) {
            // Every tag of the language is below 32.
            if L::JIT_FIELD.is_some_and(|f| f.words.layout.by_tag.len() <= 32) {
                let (m, one) = (self.i32c(i64::from(mask as i32)), self.i32c(1));
                let sh = self.fb.binary(BinaryOp::Ushr, m, tag);
                return self.fb.binary(BinaryOp::Band, sh, one);
            }
        }
        let t = self.fb.convert(ConvOp::Uext, Type::I64, tag);
        let m = self.i64c(mask as i64);
        let sh = self.fb.binary(BinaryOp::Ushr, m, t);
        let one = self.i64c(1);
        let bit = self.fb.binary(BinaryOp::Band, sh, one);
        let zero = self.i64c(0);
        self.fb.icmp(IntCC::Ne, bit, zero)
    }

    // ---- helpers ------------------------------------------------------------------------

    fn helper(&mut self, addr: usize, params: &[Type], ret: Option<Type>) -> FuncRef {
        if let Some(&(_, f)) = self.funcs.iter().find(|(a, _)| *a == addr) {
            return f;
        }
        let id = self.externs.len() as u32;
        self.externs.push(addr as u64);
        if self.aot {
            self.syms.push(Sym::Code(addr));
        }
        let sig = Signature::new(params.to_vec(), ret.into_iter().collect());
        let f = self.fb.func.import_function(sig, id);
        self.funcs.push((addr, f));
        f
    }
    /// `helper(frame, pc[, x]) -> u32`, reloading the slots after it.
    fn call_pc(&mut self, addr: usize, pc: usize, extra: Option<u32>) -> V {
        let pcv = self.i32c(pc as i64);
        let r = if let Some(x) = extra {
            let xv = self.i32c(x as i64);
            let f = self.helper(addr, &[PTR, Type::I32, Type::I32], Some(Type::I32));
            self.fb.call_fn(f, &[self.frame, pcv, xv])[0]
        } else {
            let f = self.helper(addr, &[PTR, Type::I32], Some(Type::I32));
            self.fb.call_fn(f, &[self.frame, pcv])[0]
        };
        self.reload();
        r
    }

    // ---- exits --------------------------------------------------------------------------

    /// The exit block writing back the unboxed registers `sig`.
    fn exit_tail(&mut self, sig: Vec<(u8, Kind)>) -> Block {
        if let Some((_, b)) = self.tails.iter().find(|(s, _)| *s == sig) {
            return *b;
        }
        let b = self.fb.create_block();
        self.fb.append_block_param(b, Type::I64);
        self.tails.push((sig, b));
        b
    }
    /// Exit at `pc`: the current instruction's, or the next one's after it completed.
    fn exit(&mut self, pc: usize, kind: u64) {
        let here = self.an.insns[self.cur].0;
        if self.borrowed != 0 {
            // After the instruction completed, the register it wrote holds its own value.
            let mut m = self.borrowed;
            if pc != here {
                let (_, insn) = self.an.insns[self.cur];
                if let Some(d) = insn.op().and_then(|op| dest_of(op, &insn)).filter(|&d| d < 64) {
                    m &= !(1u64 << d);
                }
            }
            self.promote(m);
        }
        let (tail, word) = self.exit_edge(pc, kind);
        self.fb.jump(tail, &[word]);
    }
    /// Where [`Tr::exit`] goes, no borrowed copy being left, and the word it takes there.
    fn exit_edge(&mut self, pc: usize, kind: u64) -> (Block, V) {
        let here = self.an.insns[self.cur].0;
        let sig = if pc == here { self.an.sig_in(self.cur) } else { self.an.sig_after(self.cur, pc) };
        (self.exit_tail(sig), self.i64c(exit(pc, kind) as i64))
    }
    /// Leave the slow path of the instruction at `pc` that starts here, where nothing of it has
    /// run, to the interpreter if it is in a loop: without a way back from it, what the loop reads
    /// stays the same. Whether that was done.
    fn skip(&mut self, pc: usize) -> bool {
        let skips = self.an.insns[self.cur].0 == pc && !self.stretch.on && self.leaves_here();
        if skips {
            self.exit(pc, EXIT_SKIP);
        }
        skips
    }
    /// Whether the code leaves at this slow path of the current instruction: in a loop, unless it
    /// was found to do so too often. (A stretch leaves by its failed guards.)
    fn leaves_here(&self) -> bool {
        let pc = self.an.insns[self.cur].0;
        let b = self.fb.current_block();
        let apart = b != self.start && b.is_some_and(|b| self.fb.func.blocks[b.index()].cold);
        let may = L::CALL_FEEDBACK && !self.aot && self.left.is_some() && self.outer.is_none();
        let looped = |l: &analyze::LoopHeader| (l.pc..=l.back).contains(&pc);
        apart && may && (self.stretch.on || !self.slow_all && !self.slow_pcs.contains(&(pc as u32))) && self.an.headers.iter().any(looped)
    }
    /// The shared status exit writing back the unboxed registers `sig`.
    fn status_tail(&mut self, sig: Vec<(u8, Kind)>) -> Block {
        if let Some((_, b)) = self.status_tails.iter().find(|(s, _)| *s == sig) {
            return *b;
        }
        let b = self.fb.create_block();
        self.fb.append_block_param(b, Type::I32);
        self.fb.append_block_param(b, Type::I64);
        self.status_tails.push((sig, b));
        b
    }
    /// The exit blocks: write their registers back, return the word.
    fn finish_tail(&mut self) {
        for (sig, t) in std::mem::take(&mut self.status_tails) {
            self.fb.switch_to_block(t);
            self.fb.mark_cold();
            let st = self.fb.block_params(t)[0];
            let at = self.fb.block_params(t)[1];
            let one = self.i32c(1);
            let thrown = self.fb.icmp(IntCC::Eq, st, one);
            let tk = self.i64c(EXIT_THROW as i64);
            let rk = self.i64c(EXIT_RESUME as i64);
            let kind = self.fb.select(thrown, tk, rk);
            let three = self.i32c(STATUS_SUSPEND as i64);
            let suspended = self.fb.icmp(IntCC::Eq, st, three);
            let sk = self.i64c(EXIT_SUSPEND as i64);
            let kind = self.fb.select(suspended, sk, kind);
            let w = self.fb.binary(BinaryOp::Bor, at, kind);
            let tail = self.exit_tail(sig);
            self.fb.jump(tail, &[w]);
        }
        for (sig, t) in std::mem::take(&mut self.tails) {
            self.fb.switch_to_block(t);
            self.fb.mark_cold();
            let w = self.fb.block_params(t)[0];
            for (r, k) in sig {
                self.sync_as(r as usize, k);
            }
            self.ret_word(w);
        }
    }
    /// Continue only when `ok`; else exit to the interpreter at `pc` (a speculation guard).
    fn deopt_unless(&mut self, ok: V, pc: usize) {
        let cont = self.fb.create_block();
        if self.borrowed == 0 {
            let (tail, word) = self.exit_edge(pc, EXIT_RESUME);
            self.fb.brif(ok, cont, &[], tail, &[word]);
            self.guarded.push(pc as u32);
            self.fb.switch_to_block(cont);
            return;
        }
        let bad = self.fb.create_block();
        self.fb.brif(ok, cont, &[], bad, &[]);
        self.fb.switch_to_block(bad);
        self.fb.mark_cold();
        self.exit(pc, EXIT_RESUME);
        self.guarded.push(pc as u32);
        self.fb.switch_to_block(cont);
    }
    /// Whether `op` into its own left operand (`R(a) = R(a) +/- R(c) / K(c)` on unboxed integers)
    /// can restore that operand from the result: `Some(true)` for an add.
    fn undoable(&self, op: Op, a: usize, b: usize, c: usize) -> Option<bool> {
        let add = match op {
            Op::Add | Op::AddK => true,
            Op::Sub | Op::SubK => false,
            _ => return None,
        };
        let unboxed = a == b && self.kind(b) == Kind::Int && self.def_kind(a) == Kind::Int;
        (unboxed && (analyze::is_k(op) || c != b)).then_some(add)
    }
    /// [`Self::deopt_unless`] for `z = R(r) +/- y` (`add`: a sum) that overwrites `R(r)`: the exit
    /// recomputes the old `R(r)` from `z` on the cold path, so the old value is dead once the
    /// operation has run and `z` can take its register.
    fn deopt_unless_undo(&mut self, ok: V, pc: usize, r: usize, z: V, y: V, add: bool) {
        let cont = self.fb.create_block();
        let bad = self.fb.create_block();
        self.fb.brif(ok, cont, &[], bad, &[]);
        self.fb.switch_to_block(bad);
        self.fb.mark_cold();
        if let Some(var) = self.var(r) {
            let old = self.fb.binary(if add { BinaryOp::Isub } else { BinaryOp::Iadd }, z, y);
            self.fb.def_var(var, old);
        }
        self.exit(pc, EXIT_RESUME);
        self.guarded.push(pc as u32);
        self.fb.switch_to_block(cont);
    }
    /// A helper status: continue on `STATUS_OK`, throw on `STATUS_THROW`, resume otherwise.
    fn status(&mut self, st: V, pc: usize) {
        let zero = self.i32c(0);
        let ok = self.fb.icmp(IntCC::Eq, st, zero);
        let cont = self.fb.create_block();
        let bad = self.fb.create_block();
        self.fb.brif(ok, cont, &[], bad, &[]);
        self.fb.switch_to_block(bad);
        self.fb.mark_cold();
        self.promote(self.borrowed);
        let sig = self.an.sig_in(self.cur);
        let tail = self.status_tail(sig);
        let at = self.i64c(exit(pc, EXIT_RESUME) as i64);
        self.fb.jump(tail, &[st, at]);
        self.fb.switch_to_block(cont);
    }
    /// Throw when `st == 2` (the condition helpers).
    fn throw_if_two(&mut self, st: V, pc: usize) {
        let two = self.i32c(2);
        let thrown = self.fb.icmp(IntCC::Eq, st, two);
        let cont = self.fb.create_block();
        let bad = self.fb.create_block();
        self.fb.brif(thrown, bad, &[], cont, &[]);
        self.fb.switch_to_block(bad);
        self.fb.mark_cold();
        self.exit(pc, EXIT_THROW);
        self.fb.switch_to_block(cont);
    }

    // ---- registers ----------------------------------------------------------------------

    /// The kind of register `r` before the current instruction.
    fn kind(&self, r: usize) -> Kind {
        self.kv[r]
    }
    fn n(&self) -> usize {
        self.vars.len()
    }
    fn var_of(&self, r: usize, k: Kind) -> Option<Variable> {
        let i = match k {
            Kind::Num => 0,
            Kind::Int => 1,
            Kind::Bool => 2,
            _ => return None,
        };
        self.vars[r][i]
    }
    /// The variable holding register `r` before the current instruction, if unboxed.
    fn var(&self, r: usize) -> Option<Variable> {
        self.var_of(r, self.kv[r])
    }
    /// The kind the current instruction writes register `r` as.
    fn def_kind(&self, r: usize) -> Kind {
        self.an.kind_def(self.cur, r)
    }
    /// Define unboxed register `r` of kind `k`: a slot that may still own a value releases it
    /// first (the slot of a live unboxed register stays trivial).
    fn def_unboxed(&mut self, r: usize, k: Kind, v: V) -> Result<(), String> {
        let var = self.var_of(r, k).ok_or_else(|| format!("register {r}: no {k:?} variable"))?;
        if self.an.dirty[self.cur].contains(r) {
            self.drop_reg(r);
            let nil = self.spec.nil_tag;
            self.store_tag(r, nil);
        }
        self.fb.def_var(var, v);
        Ok(())
    }
    fn begin(&mut self, k: usize) {
        self.cur = k;
        self.clean = if L::JIT_FACTS && !self.aot && self.outer.is_none() {
            RegSet::all(self.n()).minus(&self.an.dirty[k])
        } else {
            RegSet::default()
        };
        self.an.kinds_in(k, &mut self.kv);
    }
    fn widened(&self, pc: usize) -> bool {
        self.widen.binary_search(&(pc as u32)).is_ok()
    }
    /// Whether the index register `r` of the numeric `for` at `pc` holds an integer: unboxed,
    /// or boxed and guarded (integer feedback).
    fn int_index(&self, r: usize, pc: usize) -> bool {
        self.kind(r) == Kind::Int || (self.kind(r) == Kind::Boxed && self.int_fb(pc))
    }
    /// Whether `pc` speculates on integers (`Hints::int_pcs`).
    fn int_fb(&self, pc: usize) -> bool {
        self.ints.binary_search(&(pc as u32)).is_ok()
    }
    /// Write an unboxed register to its slot (which holds a trivially droppable value).
    fn sync(&mut self, r: usize) {
        // The kind it has, not the one this instruction reads it as (`ints_as_nums`): the
        // conversion of an integer belongs where it is written back, off the hot path.
        let k = self.an.kind_in(self.cur, r);
        self.sync_as(r, k);
    }
    fn sync_as(&mut self, r: usize, k: Kind) {
        let Some(var) = self.var_of(r, k) else { return };
        let v = self.fb.use_var(var);
        match k {
            Kind::Num => self.raw_num(r, v),
            Kind::Int => self.raw_int(r, v),
            _ => self.raw_bool(r, v),
        }
    }
    fn sync_set(&mut self, s: &RegSet) {
        for r in 0..self.n() {
            if s.contains(r) {
                self.sync(r);
            }
        }
    }
    /// [`Tr::sync`] of the registers from `a` on.
    fn sync_from(&mut self, a: usize) {
        for r in a..self.n() {
            self.sync(r);
        }
    }
    /// Unboxed integer register `r` (variable `var`): the value the analysis knows it holds,
    /// else the variable.
    pub(super) fn int_val(&mut self, r: usize, var: Variable) -> V {
        match self.an.int_const(self.cur, r) {
            Some(k) => self.i64c(k),
            None => self.fb.use_var(var),
        }
    }
    /// A numeric operand: the unboxed value (an integer converted), or a boxed slot guarded to
    /// hold a number.
    fn num_in(&mut self, r: usize, pc: usize) -> V {
        match self.var(r) {
            Some(var) if self.kind(r) == Kind::Int => {
                let i = self.int_val(r, var);
                self.fb.convert(ConvOp::FromSint, Type::F64, i)
            }
            Some(_) if self.kind(r) == Kind::Bool => {
                let never = self.i32c(0);
                self.deopt_unless(never, pc);
                self.fb.f64const(0.0)
            }
            Some(var) => self.fb.use_var(var),
            None => {
                let t = self.tag(r);
                let ok = self.is_tag(t, self.spec.num_tag);
                self.deopt_unless(ok, pc);
                self.payload_f64(r)
            }
        }
    }
    /// An integer operand: the unboxed value, or a boxed slot guarded to hold an integer.
    fn int_in(&mut self, r: usize, pc: usize) -> V {
        match self.var(r) {
            Some(var) => self.int_val(r, var),
            None => {
                let t = self.tag(r);
                let ok = self.is_tag(t, self.int_tag());
                self.deopt_unless(ok, pc);
                self.payload_i64(r)
            }
        }
    }
    fn store_int(&mut self, r: usize, v: V) -> Result<(), String> {
        self.store_as(r, Kind::Int, v)
    }
    /// Store unboxed value `v` of kind `k` into register `r`.
    fn store_kind(&mut self, r: usize, k: Kind, v: V) -> Result<(), String> {
        self.store_as(r, k, v)
    }
    fn store_num(&mut self, r: usize, v: V) -> Result<(), String> {
        self.store_as(r, Kind::Num, v)
    }
    fn store_bool(&mut self, r: usize, v: V) -> Result<(), String> {
        self.store_as(r, Kind::Bool, v)
    }
    fn store_as(&mut self, r: usize, k: Kind, v: V) -> Result<(), String> {
        match self.def_kind(r) {
            Kind::Boxed => {
                self.drop_reg(r);
                match k {
                    Kind::Num => self.raw_num(r, v),
                    Kind::Int => self.raw_int(r, v),
                    _ => self.raw_bool(r, v),
                }
                Ok(())
            }
            d if d == k => self.def_unboxed(r, k, v),
            Kind::Num if k == Kind::Int && self.spec.num_ints => {
                let f = self.fb.convert(ConvOp::FromSint, Type::F64, v);
                self.def_unboxed(r, Kind::Num, f)
            }
            d => Err(format!("register {r}: a {k:?} into {d:?}")),
        }
    }
    fn boxed(&self, r: usize) -> Result<(), String> {
        if self.typed.is_some_and(|(t, _)| t == r) {
            return Ok(());
        }
        match self.def_kind(r) {
            Kind::Boxed => Ok(()),
            _ => Err(format!("register {r}: a boxed value into an unboxed register")),
        }
    }

    /// Add one reference to the handle at `base + o` (an rc tag's payload).
    fn rc_inc(&mut self, base: V, o: i32) {
        let ptr = self.fb.load(PTR_MEM, base, o + PAYLOAD);
        self.rc_inc_ptr(ptr);
    }

    /// Add one reference to the counted handle `ptr`.
    fn rc_inc_ptr(&mut self, ptr: V) {
        let rc = self.spec.rc.expect("rc spec");
        let (mk, ty) = if rc.wide { (MemKind::I64, Type::I64) } else { (MemKind::I32, Type::I32) };
        let n = self.fb.load_with(mk, ptr, rc.offset, MemFlags::new(RC_CLASS));
        let n1 = if rc.sticky && !rc.wide {
            let most = self.fb.iconst(ty, -1);
            let counts = self.fb.icmp(IntCC::Ne, n, most);
            self.fb.binary(BinaryOp::Iadd, n, counts)
        } else {
            let one = self.fb.iconst(ty, 1);
            let n1 = self.fb.binary(BinaryOp::Iadd, n, one);
            if rc.sticky {
                let zero = self.fb.iconst(ty, 0);
                let wrapped = self.fb.icmp(IntCC::Eq, n1, zero);
                self.fb.select(wrapped, n, n1)
            } else {
                n1
            }
        };
        self.fb.store_with(mk, ptr, n1, rc.offset, MemFlags::new(RC_CLASS));
    }

    /// Whether a release here runs often enough to count down inline: in a loop.
    fn counts_inline(&self) -> bool {
        let pc = self.an.insns[self.cur].0;
        !self.spec.rc.is_some_and(|rc| rc.quiet) || self.an.headers.iter().any(|l| (l.pc..=l.back).contains(&pc))
    }

    /// Release the value a boxed register holds before it is overwritten with raw stores:
    /// nothing for a trivial tag, an inline decrement of a shared handle in a loop, else a helper.
    fn drop_reg(&mut self, r: usize) {
        self.drop_slot(r as i32);
    }

    /// [`Tr::drop_reg`] for slot `idx` of the frame (signed: -1 is the callee slot).
    fn drop_slot(&mut self, idx: i32) {
        let inline = idx < 0 || self.counts_inline();
        self.release_slot(idx, inline);
    }

    /// [`Tr::drop_slot`], which counts down `inline` or calls for that.
    fn release_slot(&mut self, idx: i32, inline: bool) {
        if usize::try_from(idx).is_ok_and(|r| self.plain.get(r) == Some(&true) || (r < 64 && self.borrowed >> r & 1 != 0)) {
            return;
        }
        let known = usize::try_from(idx).ok().and_then(|r| self.facts.tags.get(r).copied().flatten()).filter(|_| L::JIT_FACTS);
        if known.is_some_and(|t| t < 64 && self.spec.trivial >> t & 1 != 0) {
            return;
        }
        if usize::try_from(idx).is_ok_and(|r| self.take_clean(r)) {
            return;
        }
        let s = self.slots();
        let t = match known {
            Some(t) => self.i32c(t as i64),
            None => self.fb.load(MemKind::I32U8, s, idx * VS),
        };
        let triv = self.in_mask(self.spec.trivial, t);
        let cont = self.fb.create_block();
        let not_triv = self.fb.create_block();
        let call = self.fb.create_block();
        let handle = |tags: u64| known.is_some_and(|t| t < 64 && tags >> t & 1 != 0);
        let inline = inline || self.spec.rc.is_some_and(|rc| handle(rc.tags));
        self.fb.brif(triv, cont, &[], if inline { not_triv } else { call }, &[]);
        if inline {
            self.fb.switch_to_block(not_triv);
        }
        // On wasm the rare drop helper is cheaper than duplicating a full reference-counting
        // slow path at every scalar write, unless the slot is known to hold a handle.
        if !inline {
        } else if let Some(rc) = self.spec.rc.filter(|rc| !cfg!(target_family = "wasm") || handle(rc.tags)) {
            let is_rc = self.in_mask(rc.tags, t);
            let rcb = self.fb.create_block();
            let dec = self.fb.create_block();
            self.fb.brif(is_rc, rcb, &[], call, &[]);
            self.fb.switch_to_block(rcb);
            let s = self.slots();
            let ptr = self.fb.load(PTR_MEM, s, idx * VS + PAYLOAD);
            let (mk, ty) = if rc.wide { (MemKind::I64, Type::I64) } else { (MemKind::I32, Type::I32) };
            let n = self.fb.load_with(mk, ptr, rc.offset, MemFlags::new(RC_CLASS));
            let one = self.fb.iconst(ty, 1);
            let last = if rc.sticky {
                // Not the last reference and not stuck: 2 <= n < max, one unsigned compare.
                let two = self.fb.iconst(ty, 2);
                let m = self.fb.binary(BinaryOp::Isub, n, two);
                let span = self.fb.iconst(ty, -3);
                self.fb.icmp(IntCC::Uge, m, span)
            } else {
                self.fb.icmp(IntCC::Ule, n, one)
            };
            self.fb.brif(last, call, &[], dec, &[]);
            self.fb.switch_to_block(dec);
            let n1 = self.fb.binary(BinaryOp::Isub, n, one);
            self.fb.store_with(mk, ptr, n1, rc.offset, MemFlags::new(RC_CLASS));
            self.fb.jump(cont, &[]);
        } else {
            self.fb.jump(call, &[]);
        }
        self.fb.switch_to_block(call);
        self.fb.mark_cold();
        // The slot is empty while a drop that may look at it runs, which cannot reenter the VM or
        // move the stack.
        let s = self.slots();
        let w0 = self.fb.load(MemKind::I64, s, idx * VS);
        let w1 = self.fb.load(MemKind::I64, s, idx * VS + PAYLOAD);
        if !self.spec.rc.is_some_and(|rc| rc.quiet) {
            let nil = self.i64c(self.spec.nil_tag as i64);
            self.fb.store(MemKind::I64, s, nil, idx * VS);
        }
        self.drop_words(w0, w1);
        self.fb.jump(cont, &[]);
        self.fb.switch_to_block(cont);
    }

    /// Drop the value whose two words `w0` and `w1` are, moved out of the memory it was in.
    fn drop_words(&mut self, w0: V, w1: V) {
        let f = self.helper(helpers::h_drop_words::<L> as helpers::HDropWords as usize, &[Type::I64, Type::I64], None);
        let effects = self.drops();
        self.fb.call_fn_with(f, &[w0, w1], effects);
    }

    /// What a call that drops a value held in none of the function's own memory does.
    fn drops(&self) -> CallEffects {
        if !self.spec.rc.is_some_and(|rc| rc.quiet) {
            return CallEffects::CLOBBERS_ALL;
        }
        let reads = AliasSet::ALL.without(SLOTS_CLASS).without(AliasClass::FRAME).without(AliasClass::STACK);
        CallEffects { reads, writes: AliasSet::of(RC_CLASS), at: None, early: false }
    }

    /// Release what the slots of `regs` hold and make them nil, one helper call per 64
    /// registers (an entry runs once per resume: no inline release per register).
    fn drop_slots_at_entry(&mut self, regs: &[usize]) {
        self.call_drop_mask(regs);
        let nil = self.spec.nil_tag;
        for &r in regs {
            self.store_tag(r, nil);
        }
    }

    /// One `h_drop_mask` call per 64 registers of `regs`.
    fn call_drop_mask(&mut self, regs: &[usize]) {
        self.call_with_masks(helpers::h_drop_mask::<L>, regs, true);
    }

    /// One call of `helper` per 64 registers of `regs`; `nils`: it leaves them nil.
    fn call_with_masks(&mut self, helper: helpers::HDropMask<L>, regs: &[usize], nils: bool) {
        let f = self.helper(helper as usize, &[PTR, Type::I32, Type::I64], None);
        let drops = self.drops();
        let (reads, writes) = (drops.reads.with(SLOTS_CLASS), if nils { drops.writes.with(SLOTS_CLASS) } else { drops.writes });
        let words = regs.iter().max().map_or(0, |m| m / 64 + 1);
        for w in 0..words {
            let mask = regs.iter().filter(|&&r| r / 64 == w).fold(0u64, |m, &r| m | 1u64 << (r % 64));
            if mask != 0 {
                let (lo, hi) = (mask.trailing_zeros(), mask.ilog2());
                let at = lumen_codegen::ArgWrite {
                    arg: 0, class: SLOTS_CLASS, offset: Self::roff(w * 64 + lo as usize), bytes: (hi - lo + 1) * VS as u32,
                };
                let effects = CallEffects { reads, writes, at: if nils { Some(at) } else { drops.at }, ..drops };
                let (slots, base, bits) = (self.slots(), self.i32c((w * 64) as i64), self.i64c(mask as i64));
                self.fb.call_fn_with(f, &[slots, base, bits], effects);
            }
        }
    }

    /// Whether `R(r)` still holds what it held before the current instruction and that has
    /// nothing to release; it may hold anything once released here.
    fn take_clean(&mut self, r: usize) -> bool {
        let c = self.clean.contains(r);
        self.clean.remove(r);
        c
    }

    /// Release what the registers `regs` hold (and make them nil when `nil`): inline for one or
    /// two, else one test of all their tags against the trivial ones and a single masked helper
    /// call when any holds a counted value.
    fn drop_regs(&mut self, regs: &[usize], nil: bool) {
        let nil_tag = self.spec.nil_tag;
        let held: Vec<usize> = regs.iter().copied().filter(|&r| !L::JIT_FACTS || !self.known_trivial(r)).collect();
        let held: Vec<usize> = held.into_iter().filter(|&r| !self.take_clean(r)).collect();
        if held.len() < regs.len() {
            self.drop_regs(&held, false);
            if nil {
                for &r in regs {
                    self.store_tag(r, nil_tag);
                }
            }
            return;
        }
        if regs.len() < 2 || (regs.len() < 3 && self.counts_inline()) {
            for &r in regs {
                self.drop_reg(r);
                if nil {
                    self.store_tag(r, nil_tag);
                }
            }
            return;
        }
        self.release_overwritten(regs);
        if nil {
            for &r in regs {
                self.store_tag(r, nil_tag);
            }
        }
    }

    /// One tag test for a nonempty register set. If the trivial tags are the lowest, each tag plus
    /// what they lack to a power of two has a bit from there on when it is another, which their
    /// bitwise OR keeps.
    fn any_counted(&mut self, regs: &[usize]) -> V {
        let mask = self.spec.trivial;
        let limit = mask.trailing_ones();
        if mask.count_ones() == limit && limit != 0 {
            let slots = self.slots();
            let full = limit.next_power_of_two();
            let lack = self.i32c(i64::from(full - limit));
            let mut tags = None;
            for &r in regs {
                let mut t = self.fb.load(MemKind::I32U8, slots, Self::roff(r));
                if full != limit && regs.len() > 1 {
                    t = self.fb.binary(BinaryOp::Iadd, t, lack);
                }
                tags = Some(match tags {
                    Some(tags) => self.fb.binary(BinaryOp::Bor, tags, t),
                    None => t,
                });
            }
            let tags = tags.expect("registers");
            let bound = self.i32c(i64::from(if regs.len() > 1 { full } else { limit }));
            return self.fb.icmp(IntCC::Uge, tags, bound);
        }
        let s = self.slots();
        let one = self.i64c(1);
        let mut seen: Option<V> = None;
        for &r in regs {
            let t = self.fb.load(MemKind::I32U8, s, Self::roff(r));
            let t = self.fb.convert(ConvOp::Uext, Type::I64, t);
            let bit = self.fb.binary(BinaryOp::Ishl, one, t);
            seen = Some(match seen {
                Some(acc) => self.fb.binary(BinaryOp::Bor, acc, bit),
                None => bit,
            });
        }
        let counted = self.i64c(!self.spec.trivial as i64);
        let hit = self.fb.binary(BinaryOp::Band, seen.expect("registers"), counted);
        let zero = self.i64c(0);
        self.fb.icmp(IntCC::Ne, hit, zero)
    }

    /// Release what `regs` hold, which are written next. In a loop that is often what the iteration
    /// before left there: it is counted down inline.
    fn release_overwritten(&mut self, regs: &[usize]) {
        if !self.spec.rc.is_some_and(|rc| rc.quiet) {
            return self.release_counted(regs);
        }
        let any = self.any_counted(regs);
        let some = self.fb.create_block();
        let cont = self.fb.create_block();
        self.fb.brif(any, some, &[], cont, &[]);
        self.fb.switch_to_block(some);
        if regs.len() <= MOST_COUNTED && self.counts_inline() {
            regs.iter().for_each(|&r| self.drop_reg(r));
        } else {
            self.fb.mark_cold();
            self.call_with_masks(helpers::h_release_mask::<L>, regs, false);
        }
        self.fb.jump(cont, &[]);
        self.fb.switch_to_block(cont);
    }

    /// The cold helper drops the selected slots and leaves them nil. If all
    /// the tags were already trivial the hot path need not write anything.
    fn release_counted(&mut self, regs: &[usize]) {
        let any = self.any_counted(regs);
        let call = self.fb.create_block();
        let cont = self.fb.create_block();
        self.fb.brif(any, call, &[], cont, &[]);
        self.fb.switch_to_block(call);
        self.fb.mark_cold();
        self.call_drop_mask(regs);
        self.fb.jump(cont, &[]);
        self.fb.switch_to_block(cont);
    }

    /// A callee shares the caller's stack. Even a register whose every
    /// write is scalar can start out owning a reference left by a wider
    /// call window. Establish the plain-register invariant before the
    /// first raw overwrite, including on entry from an interpreted loop.
    fn check_plain_entry(&mut self, live: RegSet, fail: Block) {
        let (inputs, scratch): (Vec<_>, Vec<_>) = self.plain.iter().enumerate()
            .filter_map(|(r, &plain)| plain.then_some(r))
            .partition(|&r| live.contains(r));
        if !inputs.is_empty() {
            // An unexpected live handle belongs to the interpreter. It is
            // never safe to drop it merely because the register is plain.
            let bad = self.any_counted(&inputs);
            let cont = self.fb.create_block();
            self.fb.brif(bad, fail, &[], cont, &[]);
            self.fb.switch_to_block(cont);
        }
        if !scratch.is_empty() {
            self.release_counted(&scratch);
        }
    }

    fn known_trivial(&self, reg: usize) -> bool {
        self.plain.get(reg) == Some(&true) || self.facts.tags[reg].is_some_and(|tag| tag < 64 && self.spec.trivial & (1 << tag) != 0)
    }

    /// The source is either trivial or has already had its reference count incremented.
    fn copy_boxed(&mut self, dst: usize, src: Src) {
        self.drop_reg(dst);
        let (b, o) = self.src_addr(src);
        let w0 = self.fb.load(MemKind::I64, b, o);
        let w1 = self.fb.load(MemKind::I64, b, o + 8);
        let s = self.slots();
        self.fb.store(MemKind::I64, s, w0, Self::roff(dst));
        self.fb.store(MemKind::I64, s, w1, Self::roff(dst) + 8);
    }

    /// Count the borrowed copies of the registers in `m` (bit `r`), so that their slots own
    /// them: before code outside this function's sees the frame.
    fn promote(&mut self, m: u64) {
        let Some(rc) = self.spec.rc else { return };
        let mut m = m;
        while m != 0 {
            let r = m.trailing_zeros() as usize;
            m &= m - 1;
            let t = self.tag(r);
            let is_rc = self.in_mask(rc.tags, t);
            let inc = self.fb.create_block();
            let cont = self.fb.create_block();
            self.fb.brif(is_rc, inc, &[], cont, &[]);
            self.fb.switch_to_block(inc);
            let s = self.slots();
            self.rc_inc(s, Self::roff(r));
            self.fb.jump(cont, &[]);
            self.fb.switch_to_block(cont);
        }
    }

    /// Whether boxed `R(r)`, read by the instruction at `pc`, is dead after it (and owns its
    /// value): the instruction may take that value over.
    fn dies_here(&self, pc: usize, r: usize) -> bool {
        let k = self.cur;
        !self.an.global
            && !L::JIT_FRAME_VISIBLE
            && self.spec.rc.is_some()
            && (r >= 64 || self.borrowed >> r & 1 == 0)
            && self.fixed_slot(pc).is_none()
            && self.an.insns.get(k + 1).is_some()
            && !self.an.live_in[k + 1].contains(r)
    }

    /// Whether the instruction `insn` at index `k` may write an uncounted copy into its
    /// register, and the later instruction that ends the loan: it reads a value its source
    /// keeps alive (the closure's upvalues, or a cell those or another register hold), and that
    /// instruction, in the same block, reads the copy's value out of the register and overwrites
    /// it or is the last to need it, so no other code sees it. Every path that leaves the code or
    /// calls a helper before then counts it first.
    fn borrow_at(&self, k: usize, insn: &Insn, region: Option<&Region>) -> Option<(usize, usize)> {
        if self.aot || self.outer.is_some() || L::JIT_FRAME_VISIBLE || self.spec.rc.is_none() || insn.is_ext() {
            return None;
        }
        let (op, a, b) = (insn.op()?, insn.a(), insn.b());
        if a >= 64 || self.plain.get(a) == Some(&true) || self.fixed_slot(self.an.insns[k].0).is_some() {
            return None;
        }
        match op {
            Op::GetUpval => {}
            Op::Running if !self.p.vararg => {}
            Op::GetUpvalCell if self.spec.cell.is_some_and(|c| c.packed.is_some()) => {}
            // A cell read into its own register releases the cell: only when the slot holds a
            // borrowed copy of it.
            Op::GetCell
                if self.spec.cell.is_some_and(|c| c.packed.is_some())
                    && (a != b || self.borrowed >> a & 1 != 0) => {}
            _ => return None,
        }
        // Arithmetic on unboxed numbers in between releases nothing a closure holds.
        for next in k + 1..k + 8 {
            let &(npc, ni) = self.an.insns.get(next)?;
            // A loop over the same sequence as the last one counts nothing.
            if op == Op::GetUpval && !self.an.leader[next] && L::JIT_SEQUENCE.and_then(|s| (s.start)(&ni)).is_some_and(|(to, from)| from as usize == a && to as usize != a) {
                let last = !self.an.global && self.an.live_in.get(next + 1).is_some_and(|live| !live.contains(a));
                let here = self.an.reachable[next] && region.is_none_or(|r| r.actions[npc] == Action::Emit);
                return (last && here).then_some((a, next));
            }
            if self.an.leader[next]
                || !self.an.reachable[next]
                || ni.is_ext()
                || region.is_some_and(|r| r.actions[npc] != Action::Emit)
            {
                return None;
            }
            let nop = ni.op()?;
            if matches!(nop, Op::GetIndex | Op::GetField | Op::GetCell) && ni.a() == a && ni.b() == a {
                return Some((a, next));
            }
            if nop == Op::SetIndex && ni.b() == a && ni.a() != a && ni.c() != a {
                let last = !self.an.global && self.an.live_in.get(next + 1).is_some_and(|live| !live.contains(a));
                let elem = L::JIT_TABLE.is_none() && L::JIT_ELEM.is_some_and(|e| e.set_num.is_some());
                return (last && elem).then_some((a, next));
            }
            if op == Op::GetCell || !self.on_numbers(next, nop, &ni, a) {
                return None;
            }
        }
        None
    }

    /// Whether instruction `k` computes an unboxed number from unboxed numbers, `R(but)` none of
    /// them.
    fn on_numbers(&self, k: usize, op: Op, i: &Insn, but: usize) -> bool {
        let num = |r: usize| r != but && self.an.kind_in(k, r) == Kind::Num;
        let reads = match op {
            Op::Add | Op::Sub | Op::Mul | Op::Div => num(i.b()) && num(i.c()),
            Op::AddK | Op::SubK | Op::MulK | Op::DivK | Op::Neg | Op::Move => num(i.b()),
            Op::LoadInt => true,
            _ => false,
        };
        reads && i.a() != but && self.an.kind_def(k, i.a()) == Kind::Num
    }

    /// [`Tr::move_boxed`] of an uncounted copy (see [`Tr::borrow_at`]): values neither trivial
    /// nor counted exit at `pc`.
    fn borrow_boxed(&mut self, dst: usize, src: Src, pc: usize) {
        let rc = self.spec.rc.expect("rc spec");
        let t = self.tag_at(src);
        let ok = self.in_mask(self.spec.trivial | rc.tags, t);
        let copy = self.fb.create_block();
        let slow = self.fb.create_block();
        self.fb.brif(ok, copy, &[], slow, &[]);
        self.fb.switch_to_block(slow);
        self.fb.mark_cold();
        self.exit(pc, EXIT_RESUME);
        self.fb.switch_to_block(copy);
        self.copy_boxed(dst, src);
    }

    /// Copy the value at `src` into boxed register `dst` (a clone): inline for trivial values
    /// and shared handles, else `fallback` (a helper running the op at `pc`).
    fn move_boxed(&mut self, dst: usize, src: Src, pc: usize, fallback: Fallback) {
        if let Src::Reg(s) = src {
            if s == dst {
                return;
            }
        }
        let known = match src {
            Src::Const(k) if !self.aot => Some(std::ptr::from_ref(&self.p.consts[k])),
            Src::Upval(k) => self.only.map(|c| std::ptr::from_ref(&c.values[k])),
            _ => None,
        };
        if let (Some(value), Some(rc)) = (known, self.spec.rc) {
            // SAFETY: immutable value, VmValue tag at byte zero. Known
            // counted constants (including functions) need no type dispatch.
            let tag = unsafe { *value.cast::<u8>() };
            if self.spec.trivial >> (tag & 63) & 1 != 0 && tag < 64 {
                self.copy_boxed(dst, src);
                return;
            }
            if tag < 64 && rc.tags & (1 << tag) != 0 {
                let (b, off) = self.src_addr(src);
                self.rc_inc(b, off);
                self.copy_boxed(dst, src);
                return;
            }
        }
        let t = self.tag_at(src);
        let triv = self.in_mask(self.spec.trivial, t);
        let copy = self.fb.create_block();
        let other = self.fb.create_block();
        let cont = self.fb.create_block();
        let slow = self.fb.create_block();
        self.fb.brif(triv, copy, &[], other, &[]);
        self.fb.switch_to_block(other);
        if self.spec.rc.is_some() {
            let rc = self.spec.rc.unwrap();
            let is_rc = self.in_mask(rc.tags, t);
            let inc = self.fb.create_block();
            self.fb.brif(is_rc, inc, &[], slow, &[]);
            self.fb.switch_to_block(inc);
            let (b, o) = self.src_addr(src);
            self.rc_inc(b, o);
            self.fb.jump(copy, &[]);
        } else {
            self.fb.jump(slow, &[]);
        }
        self.fb.switch_to_block(copy);
        self.copy_boxed(dst, src);
        self.fb.jump(cont, &[]);
        self.fb.switch_to_block(slow);
        self.fb.mark_cold();
        let st = match fallback {
            Fallback::Op => self.call_pc(helpers::h_op::<L> as helpers::H1<L> as usize, pc, None),
            Fallback::Move(d, s) => {
                let f = self.helper(helpers::h_move::<L> as helpers::H2<L> as usize, &[PTR, Type::I32, Type::I32], Some(Type::I32));
                let dv = self.i32c(d as i64);
                let sv = self.i32c(s as i64);
                let r = self.fb.call_fn(f, &[self.frame, dv, sv])[0];
                self.reload();
                r
            }
        };
        let _ = st;
        self.fb.jump(cont, &[]);
        self.fb.switch_to_block(cont);
    }

    /// `IterNext a, b, c` of a sequence stepped by index: the element the language's element read
    /// finds, inline; the op's helper otherwise.
    fn sequence_step(&mut self, pc: usize, insn: &Insn) -> Result<(), String> {
        if !self.aot && self.p.jit.steps_resume(pc) {
            return self.generic_with(pc, insn, Op::IterNext, helpers::h_next_slow::<L, true> as helpers::H1<L> as usize);
        }
        let (seq, elem) = (L::JIT_SEQUENCE.ok_or("no sequence spec")?, L::JIT_ELEM.ok_or("no elem spec")?);
        let (a, b, c) = (insn.a(), insn.b(), insn.c());
        let position = b + 1;
        for r in [a, position, c] {
            self.boxed(r)?;
        }
        let slow = self.fb.create_block();
        let done = self.fb.create_block();
        // SAFETY: a `VmValue` starts with its tag.
        let default_nil = unsafe { *std::ptr::from_ref(&L::Value::default()).cast::<u8>() } == self.spec.nil_tag;
        let branch = self.branch_reads(c);
        let tv = branch.map(|_| self.fb.append_block_param(done, Type::I32));
        let next = seq.next.filter(|_| !self.aot && default_nil);
        // The leaf checks the actual cursor. Only ordinary numeric positions
        // can use the indexed load before it.
        let seen = &self.p.jit;
        if next.is_some() && (seen.steps_entries(pc).is_some() || seen.steps_placed(pc).is_some() || seen.steps_text(pc) || seen.steps_asked(pc)) {
            self.fb.jump(slow, &[]);
            self.fb.switch_to_block(slow);
        } else {
            self.index_step(insn, (&seq, &elem), default_nil, slow, done, tv.is_some())?;
            self.fb.switch_to_block(slow);
            self.fb.mark_cold();
        }
        if let Some(next) = next {
            let f = self.helper(next as usize, &[PTR, PTR, PTR], Some(Type::I32));
            let (at, to) = (self.slot_addr(b), self.slot_addr(a));
            let r = self.fb.call_fn(f, &[self.lang, at, to])[0];
            let (one, two) = (self.i32c(1), self.i32c(2));
            let stepped = self.fb.icmp(IntCC::Ule, r, one);
            let (put, other) = (self.fb.create_block(), self.fb.create_block());
            self.fb.brif(stepped, put, &[], other, &[]);
            self.fb.switch_to_block(put);
            self.store_bool(c, r)?;
            self.fb.jump(done, &[r][..usize::from(tv.is_some())]);
            self.fb.switch_to_block(other);
            let (asked, helped) = (self.fb.create_block(), self.fb.create_block());
            let helps = self.fb.icmp(IntCC::Eq, r, two);
            self.fb.brif(helps, helped, &[], asked, &[]);
            self.fb.switch_to_block(asked);
            self.drop_regs(&[c], true);
            let no = self.i32c(0);
            self.fb.jump(done, &[no][..usize::from(tv.is_some())]);
            self.fb.switch_to_block(helped);
            self.fb.mark_cold();
        }
        // Only the leaf's 2 edge reaches this helper when the leaf was emitted.
        let helper = match next {
            Some(_) => helpers::h_next_slow::<L, false> as helpers::H1<L> as usize,
            None => op_helper::<L>(Op::IterNext),
        };
        self.generic_with(pc, insn, Op::IterNext, helper)?;
        self.join_result(done, branch.zip(tv).map(|(at, tv)| (c, at, tv)));
        Ok(())
    }

    /// The step `insn` by index, to `done`, with whether there was an element if `tells`; to `slow`
    /// when it takes something else.
    fn index_step(
        &mut self, insn: &Insn, (seq, elem): (&super::SequenceSpec<L>, &super::ElemSpec), default_nil: bool, slow: Block, done: Block, tells: bool,
    ) -> Result<(), String> {
        let (a, b, c) = (insn.a(), insn.b(), insn.c());
        let position = b + 1;
        let t = self.tag(position);
        let ok = self.is_tag(t, self.spec.num_tag);
        self.guard_or(ok, slow);
        let s = self.slots();
        let index = self.fb.load(MemKind::F64, s, Self::roff(position) + PAYLOAD);
        let on = self.slot_addr(b);
        let get = if self.aot { elem.get } else { elem.get_native.unwrap_or(elem.get) };
        let len = if self.aot { seq.len } else { seq.len_native };
        let (w, end) = if !default_nil {
            (get(&mut self.fb, on, index, slow), None)
        } else {
            let (met, past, other) = (self.fb.create_block(), self.fb.create_block(), self.fb.create_block());
            let word = self.fb.append_block_param(met, Type::I64);
            let w = (seq.at)(&mut self.fb, on, index, past, other);
            self.fb.jump(met, &[w]);
            // One that keeps its elements another way.
            self.fb.switch_to_block(other);
            self.fb.mark_cold();
            let n = len(&mut self.fb, on, slow);
            let more = self.fb.fcmp(FloatCC::Lt, index, n);
            self.guard_or(more, slow);
            let w = get(&mut self.fb, on, index, slow);
            self.fb.jump(met, &[w]);
            self.fb.switch_to_block(past);
            let n = len(&mut self.fb, on, slow);
            let over = self.fb.fcmp(FloatCC::Ge, index, n);
            self.guard_or(over, slow);
            let end = self.fb.create_block();
            self.fb.jump(end, &[]);
            self.fb.switch_to_block(met);
            (word, Some(end))
        };
        let stored = self.fb.create_block();
        self.word_to(a, w, elem.words, slow, stored)?;
        self.fb.switch_to_block(stored);
        let one = self.fb.f64const(1.0);
        let next = self.fb.binary(BinaryOp::Fadd, index, one);
        let s = self.slots();
        self.fb.store(MemKind::F64, s, next, Self::roff(position) + PAYLOAD);
        let yes = self.i32c(1);
        self.store_bool(c, yes)?;
        self.fb.jump(done, &[yes][..usize::from(tells)]);
        if let Some(end) = end {
            self.fb.switch_to_block(end);
            self.drop_regs(&[a], true);
            let (yes, no) = (self.i32c(1), self.i32c(0));
            self.store_bool(position, yes)?;
            self.store_bool(c, no)?;
            self.fb.jump(done, &[no][..usize::from(tells)]);
        }
        Ok(())
    }

    /// Join the fallback with a fast path that already wrote its result.
    /// A fallback can instead leave native code permanently at this op.
    /// A cell store of a number into a packed cell ([`CellSpec::packed`]).
    fn cell_num_set_inlines(&self, insn: &Insn) -> bool {
        let value = if insn.op() == Some(Op::SetCell) { insn.b() } else { insn.a() };
        !self.aot && self.spec.cell.is_some_and(|c| c.packed.is_some()) && matches!(self.kind(value), Kind::Num | Kind::Int | Kind::Boxed)
            && (insn.op() != Some(Op::SetCell) || self.kind(insn.a()) == Kind::Boxed)
    }

    /// `SetUpvalCell` / `SetCell` of a number over a cell holding no handle: the word written in
    /// place; anything else through the op's helper.
    fn cell_num_set(&mut self, pc: usize, insn: &Insn) -> Result<(), String> {
        let cell = self.spec.cell.ok_or("no cell spec")?;
        let words = cell.packed.ok_or("no packed cell")?;
        let (src, value) = if insn.op() == Some(Op::SetCell) {
            (Src::Reg(insn.a()), insn.b())
        } else {
            (Src::Upval(insn.b()), insn.a())
        };
        let slow = self.fb.create_block();
        let join = self.fb.create_block();
        let n = self.num_or(value, slow);
        let t = self.tag_at(src);
        let is_cell = self.is_tag(t, cell.tag);
        self.guard_or(is_cell, slow);
        let (base, o) = self.src_addr(src);
        let ptr = self.fb.load(PTR_MEM, base, o + PAYLOAD);
        if let Some(kind) = cell.kind {
            let (at, byte) = kind();
            let k = self.fb.load_with(MemKind::I32U8, ptr, at, MemFlags::new(cell.kind_class).stable());
            let ok = self.is_tag(k, byte);
            self.guard_or(ok, slow);
        }
        let lay = words.layout;
        let off = (cell.offset)();
        let value = MemFlags::new(cell.class).stable();
        let old = self.fb.load_with(MemKind::I64, ptr, off, value);
        let plain = self.word_holds_no_handle(lay, old);
        self.guard_or(plain, slow);
        let known = match src {
            Src::Upval(k) => self.only.and_then(|c| *c.words.get(k)?),
            _ => None,
        };
        self.guard_unrelied(ptr, known, slow);
        let w = self.num_word_of(lay, n);
        self.fb.store_with(MemKind::I64, ptr, w, off, value.writeback());
        self.fb.jump(join, &[]);
        self.fb.switch_to_block(slow);
        self.fb.mark_cold();
        self.generic_join(pc, insn, join)
    }

    /// Guard that nobody takes the value of the cell at `ptr` for given; `word`: that of the cell, if known.
    fn guard_unrelied(&mut self, ptr: V, word: Option<u64>, bail: Block) {
        let Some(at) = self.spec.cell.and_then(|c| c.relied) else { return };
        if word.is_some_and(|w| self.unit.varies(w)) {
            return;
        }
        let class = self.spec.cell.map_or(AliasClass::HEAP, |c| c.kind_class);
        let bits = self.fb.load_with(MemKind::I32U16, ptr, at(), MemFlags::new(class).stable());
        let zero = self.i32c(0);
        let free = self.fb.icmp(IntCC::Eq, bits, zero);
        self.guard_or(free, bail);
    }

    /// Whether word `w` (encoding `lay`) holds a counted handle, when the words of all the tags that do
    /// tell them and only take a count to copy.
    fn word_holds_handle(&mut self, lay: crate::value::PackLayoutInfo, w: V) -> Option<V> {
        let handles = self.inline_handles_of(lay);
        if self.is_plain(&lay, w) {
            return Some(self.i32c(0));
        }
        if let Some(is) = self.among(&lay, w, handles) {
            return Some(is);
        }
        let all = lay.tags()?;
        if handles == 0 || all & !(self.spec.trivial | handles) != 0 {
            return None;
        }
        if let Some(from) = lay.from(all & !self.spec.trivial) {
            let from = self.i64c(from as i64);
            return Some(self.fb.icmp(IntCC::Uge, w, from));
        }
        let step = lay.payload_mask.wrapping_add(1);
        let mut heads: Vec<u64> = lay.by_tag.iter().enumerate().take(64).filter(|(t, _)| handles >> t & 1 != 0).map(|(_, &w)| w).collect();
        heads.sort_unstable();
        let mut ranges: Vec<(u64, u64)> = Vec::new();
        for w in heads {
            match ranges.last_mut() {
                Some((_, last)) if last.wrapping_add(step) == w => *last = w,
                _ => ranges.push((w, w)),
            }
        }
        let mut any = None;
        for (first, last) in ranges.into_iter().rev() {
            let is = if first == last {
                let npm = self.i64c(!lay.payload_mask as i64);
                let hi = self.fb.binary(BinaryOp::Band, w, npm);
                let c = self.i64c(first as i64);
                self.fb.icmp(IntCC::Eq, hi, c)
            } else {
                let from = self.i64c(first as i64);
                let past = self.fb.binary(BinaryOp::Isub, w, from);
                let len = self.i64c((last - first).wrapping_add(step) as i64);
                self.fb.icmp(IntCC::Ult, past, len)
            };
            any = Some(match any {
                Some(any) => self.fb.binary(BinaryOp::Bor, any, is),
                None => is,
            });
        }
        any
    }

    /// Whether word `w` (encoding `lay`) is a number or a value of a tag that holds no handle.
    fn word_holds_no_handle(&mut self, lay: crate::value::PackLayoutInfo, w: V) -> V {
        if let Some(is) = self.among(&lay, w, self.spec.trivial | 1 << lay.num_tag) {
            return is;
        }
        if let Some(from) = lay.tags().and_then(|all| lay.from(all & !self.spec.trivial)) {
            let (from, hole) = (self.i64c(from as i64), self.i64c(lay.hole as i64));
            let below = self.fb.icmp(IntCC::Ult, w, from);
            let some = self.fb.icmp(IntCC::Ne, w, hole);
            return self.fb.binary(BinaryOp::Band, below, some);
        }
        let mut ok = self.word_is_num(lay, w);
        let npm = self.i64c(!lay.payload_mask as i64);
        let hi = self.fb.binary(BinaryOp::Band, w, npm);
        for (t, &bw) in lay.by_tag.iter().enumerate().take(64) {
            let unique = lay.by_tag.iter().filter(|&&x| x == bw).count() == 1;
            if t as u8 == lay.num_tag || bw == lay.hole || !unique || self.spec.trivial >> t & 1 == 0 {
                continue;
            }
            let c = self.i64c(bw as i64);
            let eq = self.fb.icmp(IntCC::Eq, hi, c);
            ok = self.fb.binary(BinaryOp::Bor, ok, eq);
        }
        ok
    }

    fn generic_join(&mut self, pc: usize, insn: &Insn, join: Block) -> Result<(), String> {
        self.generic(pc, insn)?;
        self.join_result(join, None);
        Ok(())
    }

    /// Store boolean `z` as the whole result of the current instruction, `r`.
    fn bool_result(&mut self, r: usize, z: V) -> Result<(), String> {
        let boxed = self.def_kind(r) == Kind::Boxed;
        self.store_bool(r, z)?;
        if boxed && L::JIT_FACTS {
            self.forget_writes(self.cur);
            self.facts.tags[r] = Some(<L::Value as VmValue>::BOOL_TAG);
            self.facts.truth = Some((r, z));
            self.keep_tags = true;
        }
        Ok(())
    }

    /// Mark the current block as the head of the loop `self.an.headers[h]` when it runs few iterations each
    /// time, or many.
    fn mark_trips(&mut self, h: usize) {
        if !L::BRANCH_FEEDBACK || self.aot {
            return;
        }
        let (head, back) = (self.an.headers[h].pc, self.an.headers[h].back);
        let body = &self.an.insns[self.an.at[head] as usize..=self.an.at[back] as usize];
        if let Some((_, trips)) = self.p.jit.few_trips(body) {
            crate::bytecode::jit::log_with(|| format!("{}: loop at {head} runs {trips} times each", self.p.name));
            self.fb.mark_few_trips(trips);
        } else if self.p.jit.many_trips(body) {
            self.fb.mark_many_trips();
        }
    }

    /// The pc of the next instruction when it is a branch on the truth of `r` in the same
    /// block, so the truth of a value just computed can go to it directly.
    fn branch_reads(&self, r: usize) -> Option<usize> {
        let k = self.cur + 1;
        let (pc, i) = *self.an.insns.get(k)?;
        (L::JIT_FACTS && !self.an.leader[k] && matches!(i.op(), Some(Op::JumpIf | Op::JumpIfNot)) && i.a() == r).then_some(pc)
    }

    /// Join the helper with the fast paths. Where a branch at `at` tests result `r`, all
    /// paths pass its truth to the block parameter `tv` which the branch then reads.
    fn join_result(&mut self, join: Block, branch: Option<(usize, usize, V)>) {
        if !self.fb.is_filled() {
            if let Some((r, at, _)) = branch {
                self.facts.forget(r);
                let t = self.truth(r, at);
                self.fb.jump(join, &[t]);
            } else {
                self.fb.jump(join, &[]);
            }
        }
        self.fb.switch_to_block(join);
        if let Some((r, _, tv)) = branch {
            self.forget_writes(self.cur);
            self.facts.truth = Some((r, tv));
            self.keep_tags = true;
        }
    }

    /// Run the op at `pc` through `h_op` (its operands synced first).
    fn generic(&mut self, pc: usize, insn: &Insn) -> Result<(), String> {
        let op = insn.op().ok_or("extension op")?;
        self.generic_with(pc, insn, op, op_helper::<L>(op))
    }

    fn generic_with(&mut self, pc: usize, insn: &Insn, op: Op, helper: usize) -> Result<(), String> {
        if self.skip(pc) {
            return Ok(());
        }
        if !L::jit_helper(op) {
            self.exit(pc, EXIT_RESUME);
            return Ok(());
        }
        let borrowed = std::mem::take(&mut self.borrowed);
        self.promote(borrowed);
        let done = self.generic_helper(pc, insn, op, helper);
        if borrowed != 0 && self.cur >= self.borrow_end && !self.fb.is_filled() {
            let r = borrowed.trailing_zeros() as usize;
            if !self.an.defs[self.cur].contains(r) {
                self.drop_reg(r);
            }
        }
        self.borrowed = borrowed;
        done
    }

    fn generic_helper(&mut self, pc: usize, insn: &Insn, op: Op, helper: usize) -> Result<(), String> {
        if let Some(d) = dest_of(op, insn) {
            self.boxed(d)?;
            if op == Op::Method {
                self.boxed(d + 1)?;
            }
            if op == Op::IterNext {
                self.boxed(insn.b() + 1)?;
                self.boxed(insn.c())?;
            }
        }
        let n = self.n();
        let join = match fast_hook::<L>(op) {
            Some(h) => {
                let operands = analyze::op_uses(self.p, insn, n);
                self.sync_set(&operands);
                let miss = self.call_pc(h, pc, None);
                let join = self.fb.create_block();
                let slow = self.fb.create_block();
                self.fb.brif(miss, slow, &[], join, &[]);
                self.fb.switch_to_block(slow);
                self.fb.mark_cold();
                Some(join)
            }
            None => None,
        };
        let used = uses_of::<L>(self.p, insn, n);
        self.sync_set(&used);
        let st = self.call_pc(helper, pc, None);
        self.status(st, pc);
        if let Some(join) = join {
            self.fb.jump(join, &[]);
            self.fb.switch_to_block(join);
        }
        Ok(())
    }

    /// The closure of the function whose handle word is `word` and the way of a new call-site
    /// cache that binds it (null once the site has stopped binding): from the site's first way, else
    /// from `bind`, which gets the site's ways, finds or binds the function value and returns its
    /// closure (null: not one native code enters, to `slow`). `call` is the instruction whose call
    /// it is, and its prototype.
    ///
    /// In a loop the code leaves once the way is bound: what the loop reads of the ways stays the
    /// same then.
    fn bound_way(&mut self, word: V, slow: Block, call: (*const Proto<L>, usize), bind: impl FnOnce(&mut Self, V) -> V) -> (V, V) {
        let c = super::CallCell::<L>::site();
        let site = c.as_ptr() as i64;
        self.cells.push(c);
        let site_n = self.cells.len() as u32 - 1;
        let (c_key, c_closure, c_epoch) = (self.lay.c_key, self.lay.c_closure, self.lay.c_epoch);
        let now = (self.call_epoch != 0).then(|| {
            let ea = self.sym(Sym::Epoch, self.call_epoch as i64);
            self.fb.load_with(MemKind::I32, ea, 0, SITE)
        });
        let have = self.fb.create_block();
        let cl = self.fb.append_block_param(have, PTR);
        let cell = self.fb.append_block_param(have, PTR);
        let sitep = self.sym(Sym::Site(site_n), site);
        let key = self.fb.load_with(MemKind::I64, sitep, c_key, SITE);
        let mut hit = self.fb.icmp(IntCC::Eq, word, key);
        if let Some(now) = now {
            let then = self.fb.load_with(MemKind::I32, sitep, c_epoch, SITE);
            let same = self.fb.icmp(IntCC::Eq, now, then);
            hit = self.fb.binary(BinaryOp::Band, hit, same);
        }
        let (cached, next) = (self.fb.create_block(), self.fb.create_block());
        self.fb.brif(hit, cached, &[], next, &[]);
        self.fb.switch_to_block(cached);
        let c = self.fb.load_with(PTR_MEM, sitep, c_closure, SITE);
        self.fb.jump(have, &[c, sitep]);
        self.fb.switch_to_block(next);
        self.fb.mark_cold();
        if self.leaves_here() {
            let f = self.helper(helpers::h_bind_early::<L> as helpers::HBindEarly<L> as usize, &[PTR, PTR, Type::I64, PTR, Type::I32], None);
            let (p, pcv) = (self.ptrc(call.0 as i64), self.i32c(call.1 as i64));
            self.fb.call_fn_with(f, &[self.frame, sitep, word, p, pcv], CallEffects::CLOBBERS_ALL.early());
            if self.stretch.on {
                self.fb.jump(slow, &[]);
            } else {
                self.skip(self.an.insns[self.cur].0);
            }
            self.fb.switch_to_block(have);
            return (cl, cell);
        }
        let c = bind(self, sitep);
        let z = self.ptrc(0);
        let some = self.fb.icmp(IntCC::Ne, c, z);
        let bound_b = self.fb.create_block();
        self.fb.brif(some, bound_b, &[], slow, &[]);
        self.fb.switch_to_block(bound_b);
        let bound = self.fb.load(PTR_MEM, self.frame, off::SCRATCH);
        self.fb.jump(have, &[c, bound]);
        self.fb.switch_to_block(have);
        (cl, cell)
    }

    /// The address of this function's VM frame, the thread's innermost.
    pub(super) fn own_frame(&mut self) -> V {
        self.told();
        let (t_fptr, t_flen, fs) = (self.lay.t_fptr, self.lay.t_flen, self.lay.frame_size);
        let fptr = self.fb.load(PTR_MEM, self.th, t_fptr);
        let flen = self.fb.load(PTR_MEM, self.th, t_flen);
        let fsz = self.ptrc(fs as i64);
        let off = self.fb.binary(BinaryOp::Imul, flen, fsz);
        let end = self.fb.binary(BinaryOp::Iadd, fptr, off);
        self.fb.binary(BinaryOp::Isub, end, fsz)
    }

    /// The length of the thread's handler stack with `n` handlers of the own frame on it.
    fn handlers_after(&mut self, n: u32) -> V {
        let own = if self.hands {
            self.fb.load(PTR_MEM, self.frame, off::HANDS)
        } else {
            let fr = self.own_frame();
            self.fb.load_with(U32_AS_PTR, fr, self.lay.f_handlers, OWN_FRAME)
        };
        let n = self.ptrc(n as i64);
        self.fb.binary(BinaryOp::Iadd, own, n)
    }

    /// Truthiness of register `r` as I32 0 / 1.
    fn truth(&mut self, r: usize, pc: usize) -> V {
        if let (None, true, Some((t, v))) = (self.var(r), L::JIT_FACTS, self.facts.truth) {
            if t == r {
                return v;
            }
        }
        match (self.var(r), self.kind(r)) {
            (Some(v), Kind::Bool) => return self.fb.use_var(v),
            (Some(v), Kind::Int) => {
                let x = self.int_val(r, v);
                return self.int_truth(x);
            }
            (Some(v), _) => {
                let x = self.fb.use_var(v);
                if let Some(t) = self.num_truth(x) {
                    return t;
                }
                self.sync(r);
                let st = self.call_pc(helpers::h_truthy::<L> as helpers::H2<L> as usize, pc, Some(r as u32));
                self.throw_if_two(st, pc);
                return st;
            }
            _ => {}
        }
        let spec = self.spec;
        let mut tmask = 0u64;
        let mut fmask = 0u64;
        for (t, rule) in spec.truth.iter().enumerate().take(64) {
            match rule {
                Truth::True => tmask |= 1 << t,
                Truth::False => fmask |= 1 << t,
                _ => {}
            }
        }
        let bool_tag = <L::Value as VmValue>::BOOL_TAG;
        let join = self.fb.create_block();
        let res = self.fb.append_block_param(join, Type::I32);
        let t = self.tag(r);
        if spec.truth_of(bool_tag) == Truth::Bool {
            let is_b = self.is_tag(t, bool_tag);
            let bb = self.fb.create_block();
            let next = self.fb.create_block();
            self.fb.brif(is_b, bb, &[], next, &[]);
            self.fb.switch_to_block(bb);
            let s = self.slots();
            let byte = self.fb.load(MemKind::I32U8, s, Self::roff(r) + Self::BOOL);
            self.fb.jump(join, &[byte]);
            self.fb.switch_to_block(next);
        }
        for (mask, val) in [(tmask, 1), (fmask, 0)] {
            if mask != 0 {
                let hit = self.in_mask(mask, t);
                let next = self.fb.create_block();
                let v = self.i32c(val);
                self.fb.brif(hit, join, &[v], next, &[]);
                self.fb.switch_to_block(next);
            }
        }
        let s = self.slots();
        self.handle_truth(t, s, Self::roff(r), join);
        if matches!(spec.truth_of(spec.num_tag), Truth::Nonzero | Truth::NonzeroNotNan) {
            let is_n = self.is_tag(t, spec.num_tag);
            let nb = self.fb.create_block();
            let next = self.fb.create_block();
            self.fb.brif(is_n, nb, &[], next, &[]);
            self.fb.switch_to_block(nb);
            let x = self.payload_f64(r);
            let v = self.num_truth(x).expect("numeric truth");
            self.fb.jump(join, &[v]);
            self.fb.switch_to_block(next);
        }
        if let Some(it) = spec.int_tag.filter(|&t| spec.truth_of(t) == Truth::Nonzero) {
            let is_i = self.is_tag(t, it);
            let ib = self.fb.create_block();
            let next = self.fb.create_block();
            self.fb.brif(is_i, ib, &[], next, &[]);
            self.fb.switch_to_block(ib);
            let x = self.payload_i64(r);
            let v = self.int_truth(x);
            self.fb.jump(join, &[v]);
            self.fb.switch_to_block(next);
        }
        if let Some(it) = L::JIT_I32 {
            let is_i = self.is_tag(t, it);
            let ib = self.fb.create_block();
            let next = self.fb.create_block();
            self.fb.brif(is_i, ib, &[], next, &[]);
            self.fb.switch_to_block(ib);
            let x = self.payload_i32(r);
            let v = emit::int_truth(&mut self.fb, x);
            self.fb.jump(join, &[v]);
            self.fb.switch_to_block(next);
        }
        // Past every tag with a rule of its own: rare values, kept off the hot path.
        if spec.truth.iter().take(64).any(|t| *t != Truth::Slow) {
            self.fb.mark_cold();
        }
        if self.skip(pc) {
            self.fb.switch_to_block(join);
            return res;
        }
        let st = self.call_pc(helpers::h_truthy::<L> as helpers::H2<L> as usize, pc, Some(r as u32));
        self.throw_if_two(st, pc);
        self.fb.jump(join, &[st]);
        self.fb.switch_to_block(join);
        res
    }
    /// Whether register `r` is of one of `kinds` ([`Op::IsKind`]), as I32 0 / 1.
    fn kind_test(&mut self, r: usize, kinds: Kinds) -> V {
        let test = self.spec.kind_test(kinds);
        if self.var(r).is_some() {
            let tag = match self.kind(r) {
                Kind::Bool => <L::Value as VmValue>::BOOL_TAG,
                Kind::Int => self.int_tag(),
                _ => self.spec.num_tag,
            };
            if (test.yes | test.no) >> tag & 1 != 0 {
                return self.i32c((test.yes >> tag & 1) as i64);
            }
            self.sync(r);
        }
        let t = self.tag(r);
        if test.whole && test.some.is_empty() {
            return self.in_mask(test.yes, t);
        }
        let join = self.fb.create_block();
        let res = self.fb.append_block_param(join, Type::I32);
        let ask = self.fb.create_block();
        if test.yes | test.no != 0 {
            let told = self.in_mask(test.yes | test.no, t);
            let (by_tag, other) = (self.fb.create_block(), self.fb.create_block());
            self.fb.brif(told, by_tag, &[], other, &[]);
            self.fb.switch_to_block(by_tag);
            let is = self.in_mask(test.yes, t);
            self.fb.jump(join, &[is]);
            self.fb.switch_to_block(other);
        }
        for (n, &(tag, byte)) in test.some.iter().enumerate() {
            let other = self.fb.create_block();
            if !test.whole || n + 1 < test.some.len() {
                let is_t = self.is_tag(t, tag);
                let hit = self.fb.create_block();
                self.fb.brif(is_t, hit, &[], other, &[]);
                self.fb.switch_to_block(hit);
            }
            let s = self.slots();
            let ptr = self.fb.load(PTR_MEM, s, Self::roff(r) + PAYLOAD);
            let is = self.kind_by_byte(ptr, byte, ask);
            self.fb.jump(join, &[is]);
            self.fb.switch_to_block(other);
        }
        self.fb.jump(ask, &[]);
        self.fb.switch_to_block(ask);
        self.fb.mark_cold();
        let h = self.helper(helpers::h_is_kind::<L> as unsafe extern "C" fn(*const L, *const L::Value, u32) -> u32 as usize, &[PTR, PTR, Type::I32], Some(Type::I32));
        let (at, of) = (self.slot_addr(r), self.i32c(i64::from(kinds.0 as i32)));
        let is = self.fb.call_fn_with(h, &[self.lang, at, of], CallEffects::READONLY)[0];
        self.fb.jump(join, &[is]);
        self.fb.switch_to_block(join);
        res
    }

    /// Whether the object whose handle is `ptr` is of one of the kinds that `byte` tells; to `ask` when
    /// it does not tell.
    pub(super) fn kind_by_byte(&mut self, ptr: V, byte: super::KindByte, ask: Block) -> V {
        if let Some(switch) = byte.odd {
            let is_off = self.is_off(switch);
            self.guard_or(is_off, ask);
        }
        if byte.set == 0 {
            return self.i32c(0);
        }
        let b = self.fb.load(MemKind::I32U8, ptr, byte.at);
        if byte.set.is_power_of_two() {
            let k = self.i32c(byte.set.trailing_zeros().into());
            return self.fb.icmp(IntCC::Eq, b, k);
        }
        let (set, one) = (self.i32c(i64::from(byte.set as i32)), self.i32c(1));
        let bit = self.fb.binary(BinaryOp::Ushr, set, b);
        self.fb.binary(BinaryOp::Band, bit, one)
    }

    /// The truth of a value with tag `t` at `base + o` whose tag's rule reads its handle
    /// ([`Truth::Flag`], [`Truth::Len`]) to `join`; others fall through.
    pub(super) fn handle_truth(&mut self, t: V, base: V, o: i32, join: Block) {
        for (tag, rule) in self.spec.truth.iter().enumerate().take(64) {
            let (off, flag) = match *rule {
                Truth::Flag(off, switch) => (off, Some(switch)),
                Truth::Len(off) => (off, None),
                _ => continue,
            };
            let is_t = self.is_tag(t, tag as u8);
            let hit = self.fb.create_block();
            let next = self.fb.create_block();
            self.fb.brif(is_t, hit, &[], next, &[]);
            self.fb.switch_to_block(hit);
            let ptr = self.fb.load(PTR_MEM, base, o + PAYLOAD);
            self.handle_truth_at(ptr, off, flag, join, next);
            self.fb.switch_to_block(next);
        }
    }

    /// [`Self::handle_truth`] for handle pointer `ptr`: to `join` with the truth, or to `other`.
    pub(super) fn handle_truth_at(&mut self, ptr: V, off: i32, flag: Option<&'static Switch>, join: Block, other: Block) {
        if let Some(switch) = flag {
            let is_off = self.is_off(switch);
            let yes = self.i32c(1);
            let ask = self.fb.create_block();
            self.fb.brif(is_off, join, &[yes], ask, &[]);
            self.fb.switch_to_block(ask);
            self.fb.mark_cold();
            let b = self.fb.load(MemKind::I32U8, ptr, off);
            let zero = self.i32c(0);
            let set = self.fb.icmp(IntCC::Ne, b, zero);
            let one = self.i32c(1);
            self.fb.brif(set, join, &[one], other, &[]);
        } else {
            let n = self.fb.load(MemKind::I32, ptr, off);
            let zero = self.i32c(0);
            let nz = self.fb.icmp(IntCC::Ne, n, zero);
            self.fb.jump(join, &[nz]);
        }
    }

    /// Truthiness of an unboxed integer as I32 0 / 1.
    fn int_truth(&mut self, x: V) -> V {
        match self.spec.truth_of(self.int_tag()) {
            Truth::Nonzero | Truth::NonzeroNotNan => emit::int_truth(&mut self.fb, x),
            Truth::False => self.i32c(0),
            _ => self.i32c(1),
        }
    }
    fn num_truth(&mut self, x: V) -> Option<V> {
        Some(match self.spec.truth_of(self.spec.num_tag) {
            Truth::True => self.i32c(1),
            Truth::False => self.i32c(0),
            Truth::Nonzero => emit::float_truth(&mut self.fb, x, false),
            Truth::NonzeroNotNan => emit::float_truth(&mut self.fb, x, true),
            _ => return None,
        })
    }

    // ---- blocks -------------------------------------------------------------------------

    fn block_at(&mut self, pc: usize) -> Block {
        let k = self.an.index(pc);
        match self.blocks[k] {
            Some(b) => b,
            None => {
                let b = self.fb.create_block();
                if self.back[k] {
                    self.fb.head_block(b);
                }
                self.blocks[k] = Some(b);
                b
            }
        }
    }
    /// The block at `pc`, to continue there with what is known now.
    fn to(&mut self, pc: usize) -> Block {
        let k = self.an.index(pc);
        self.edge(k);
        self.block_at(pc)
    }
    fn goto(&mut self, pc: usize) {
        let b = self.to(pc);
        self.fb.jump(b, &[]);
    }
    /// The conditional jump `insn` at `pc`, on to `then_pc` when `cond`.
    fn branch(&mut self, pc: usize, insn: &Insn, cond: V, then_pc: usize, else_pc: usize) {
        let t = self.to(then_pc);
        let e = self.to(else_pc);
        self.fb.brif(cond, t, &[], e, &[]);
        if let Some((jumped, fell)) = self.p.jit.ways(pc, *insn) {
            let (yes, no) = if insn.target(pc) == Some(then_pc) { (jumped, fell) } else { (fell, jumped) };
            self.fb.mark_odds(yes, no);
        }
    }

    /// Have memory for all handlers that the frame may have at once, where that is known, so that
    /// none that it pushes needs to look.
    fn room_for_handlers(&mut self) {
        let Some(most) = self.an.most_handlers() else { return };
        let need = self.handlers_after(most);
        let have = self.fb.load(PTR_MEM, self.th, self.lay.t_hcap);
        let room = self.fb.icmp(IntCC::Ule, need, have);
        let (grow, on) = (self.fb.create_block(), self.fb.create_block());
        self.fb.brif(room, on, &[], grow, &[]);
        self.fb.switch_to_block(grow);
        self.fb.mark_cold();
        let f = self.helper(helpers::h_handler_room::<L> as helpers::HHandlerRoom<L> as usize, &[PTR, PTR], None);
        self.fb.call_fn(f, &[self.th, need]);
        self.fb.jump(on, &[]);
        self.fb.switch_to_block(on);
    }

    /// Make entry `at` of the thread's handler stack, for which there is memory, the handler at `catch`,
    /// which takes its exception in register `a`.
    fn enter_handler(&mut self, at: V, a: usize, catch: usize) {
        let lay = &self.lay;
        let (t_hptr, h_size, h_catch, h_depth, f_base) = (lay.t_hptr, lay.h_size, lay.h_catch, lay.h_depth, lay.f_base);
        let entries = self.fb.load(PTR_MEM, self.th, t_hptr);
        let size = self.ptrc(h_size as i64);
        let off = self.fb.binary(BinaryOp::Imul, at, size);
        let e = self.fb.binary(BinaryOp::Iadd, entries, off);
        let c = self.ptrc(catch as i64);
        // Only what `room_for_handlers` saw to is there wherever this code may move to.
        let flags = MemFlags::new(HANDLERS_CLASS).writeback();
        let flags = if self.an.handlers.is_empty() { flags } else { flags.notrap() };
        self.fb.store_with(PTR_MEM, e, c, h_catch, flags);
        let base = if self.hands {
            self.own_base()
        } else {
            let fr = self.own_frame();
            self.fb.load_with(U32_AS_PTR, fr, f_base, OWN_FRAME)
        };
        let ra = self.ptrc(a as i64);
        let depth = self.fb.binary(BinaryOp::Iadd, base, ra);
        self.fb.store_with(PTR_MEM, e, depth, h_depth, flags);
    }

    /// The entry dispatch on `frame.resume` and one entry block per entry: guard the unboxed
    /// registers live there, release whatever non-trivial value the slots of the others hold.
    ///
    /// `enter[i]` is whether loop header `i` gets an entry; the others dispatch to one block
    /// that fails the entry.
    fn entries(&mut self, enter: &[bool]) -> Vec<Vec<(u8, Kind)>> {
        let pcs: Vec<usize> = std::iter::once(0).chain(self.an.headers.iter().map(|h| h.pc)).chain(self.an.resumes.iter().copied()).collect();
        let has_entry: Vec<bool> = std::iter::once(true).chain(enter.iter().copied()).collect();
        let nope = if has_entry.iter().all(|&l| l) && self.inner.is_empty() { None } else { Some(self.fb.create_block()) };
        let mut blocks: Vec<Block> = Vec::with_capacity(pcs.len());
        for &l in &has_entry {
            blocks.push(match nope {
                Some(n) if !l => n,
                _ => self.fb.create_block(),
            });
        }
        if pcs.len() == 1 && nope.is_none() {
            self.fb.jump(blocks[0], &[]);
            self.fb.switch_to_block(blocks[0]);
            return vec![self.entry_at(0, pcs[0])];
        }
        let resume = self.fb.load(MemKind::I64, self.frame, off::RESUME);
        let idx = self.fb.convert(ConvOp::Wrap, Type::I32, resume);
        let targets: Vec<(Block, Vec<V>)> = blocks.iter().map(|&b| (b, Vec::new())).collect();
        if let (Some(at), Some(nope), false) = (self.fb.current_block(), nope, self.inner.is_empty()) {
            let slots = pcs.iter().enumerate().skip(1).filter(|(_, pc)| self.inner.contains(&(**pc as u32))).map(|(e, _)| e).collect();
            self.fb.head_block(nope);
            self.cut = Some(Cut { at, nope, slots });
        }
        self.fb.br_table(idx, &targets, (blocks[0], &[]));
        let mut info = Vec::new();
        for (e, (&pc, &b)) in pcs.iter().zip(&blocks).enumerate() {
            if !has_entry[e] {
                info.push(Vec::new());
                continue;
            }
            self.fb.switch_to_block(b);
            info.push(self.entry_at(e, pc));
        }
        if let Some(n) = nope {
            self.fb.switch_to_block(n);
            self.fb.mark_cold();
            let w = self.i64c(exit(0, EXIT_ENTRY_FAIL) as i64);
            self.fb.ret(&[w]);
        }
        info
    }

    /// Have the code keep `pin`, which that of others keeps as well.
    fn pin(&mut self, pin: super::Pin) {
        self.pins.push(Rc::new(pin));
    }

    /// Guard that all holds that the unit takes for given, if it does so.
    fn guard_given(&mut self, bail: Block) -> bool {
        let Some(flag) = self.unit.given.flag() else { return false };
        let at = self.ptrc(flag.at() as i64);
        super::steady_guard(&mut self.fb, at, bail);
        true
    }

    /// Guard that there is one closure of the function when its code is for that.
    fn guard_only(&mut self, bail: Block) {
        if self.only.is_none() || self.guard_given(bail) {
            return;
        }
        let at = self.ptrc(self.p.whole().closures.as_ptr() as i64);
        let made = self.fb.load(MemKind::I32, at, 0);
        let one = self.i32c(1);
        let ok = self.fb.icmp(IntCC::Eq, made, one);
        self.guard_or(ok, bail);
    }

    /// Entry `e` (at `pc`) from the current block: its guards, then the jump to `pc`. Returns
    /// the unboxed registers it guards.
    fn entry_at(&mut self, e: usize, pc: usize) -> Vec<(u8, Kind)> {
        // A call that only native code knows of made sure of the registers.
        let ready = (e == 0 && L::JIT_LATE.is_some() && self.outer.is_none() && !self.aot)
            .then(|| self.fb.load(MemKind::I32, self.frame, off::LATE));
        if self.outer.is_none() && self.p.insns().any(|(_, i)| i.op() == Some(Op::PushHandler)) {
            if L::JIT_LATE.is_some() && !self.aot {
                self.hands = false;
                let own = if e == 0 { self.fb.load(PTR_MEM, self.th, self.lay.t_hlen) } else { self.handlers_after(0) };
                self.fb.store(PTR_MEM, self.frame, own, off::HANDS);
                self.hands = true;
            } else if e == 0 {
                self.told();
                self.told = true;
            }
            self.room_for_handlers();
        }
        if e == 0 {
            self.param_guards();
        }
        let k = self.an.index(pc);
        let live = self.an.live_in[k];
        let mut regs = Vec::new();
        let fail = self.fb.create_block();
        self.guard_only(fail);
        for r in 0..self.n() {
            let kind = self.an.kind_in(k, r);
            if let (Some(var), true) = (self.var_of(r, kind), live.contains(r)) {
                regs.push((r as u8, kind));
                let t = self.tag(r);
                let want = match kind {
                    Kind::Num => self.spec.num_tag,
                    Kind::Int => self.int_tag(),
                    _ => <L::Value as VmValue>::BOOL_TAG,
                };
                let ok = self.is_tag(t, want);
                let cont = self.fb.create_block();
                self.fb.brif(ok, cont, &[], fail, &[]);
                self.fb.switch_to_block(cont);
                let v = match kind {
                    Kind::Num => self.payload_f64(r),
                    Kind::Int if self.spec.num_ints => {
                        let f = self.payload_f64(r);
                        let bounds = self.an.entry_ints[e].iter().find(|&&(er, _)| er as usize == r).map(|&(_, b)| b);
                        // What a loop counts from there on stays exact (see `whole_limits` of the code
                        // generator).
                        let (lo, hi) = bounds.unwrap_or((i64::MIN, i64::MAX));
                        let (lo, hi) = (lo.max(-emit::EXACT / 2), hi.min(emit::EXACT / 2));
                        let i = emit::integer_within(&mut self.fb, f, lo, hi, fail);
                        // Negative zero is no integer.
                        let bits = self.payload_i64(r);
                        let nz = self.i64c(i64::MIN);
                        let ok = self.fb.icmp(IntCC::Ne, bits, nz);
                        self.guard_or(ok, fail);
                        i
                    }
                    Kind::Int => self.payload_i64(r),
                    _ => {
                        let s = self.slots();
                        self.fb.load(MemKind::I32U8, s, Self::roff(r) + Self::BOOL)
                    }
                };
                self.fb.def_var(var, v);
            }
        }
        let on = ready.map(|late| {
            let (on, check) = (self.fb.create_block(), self.fb.create_block());
            let zero = self.i32c(0);
            let ready = self.fb.icmp(IntCC::Ne, late, zero);
            let called = self.fb.create_block();
            self.fb.brif(ready, called, &[], check, &[]);
            self.fb.switch_to_block(called);
            // Every so often such a call is made for real, which counts.
            self.entry_poll(self.metered);
            self.fb.jump(on, &[]);
            self.fb.switch_to_block(check);
            on
        });
        if L::JIT_FACTS {
            self.check_plain_entry(live, fail);
        }
        let release: Vec<usize> = self.an.entry_release[e].iter().filter(|&r| r < self.n()).collect();
        if !release.is_empty() {
            self.release_counted(&release);
        }
        let mut drops: Vec<usize> = self.an.entry_drop[e].iter().filter(|&r| r < self.n()).collect();
        if let Some(on) = on {
            // What such a call leaves with nothing to release in it.
            let empty = late::window(self.p.whole(), self.aot).map_or(RegSet::default(), |w| w.nil.union(&w.scratch));
            let (bare, others): (Vec<usize>, Vec<usize>) = drops.iter().partition(|&&r| empty.contains(r));
            if !bare.is_empty() {
                self.release_counted(&bare);
            }
            self.entry_poll(true);
            self.fb.jump(on, &[]);
            self.fb.switch_to_block(on);
            for r in bare {
                self.store_tag(r, self.spec.nil_tag);
            }
            drops = others;
        }
        if e == 0 {
            self.drop_regs(&drops, true);
        } else if !drops.is_empty() {
            self.drop_slots_at_entry(&drops);
        }
        for (r, deny) in self.an.entry_holes[e].clone() {
            let t = self.tag(r as usize);
            let bad = self.in_mask(deny, t);
            let cont = self.fb.create_block();
            self.fb.brif(bad, fail, &[], cont, &[]);
            self.fb.switch_to_block(cont);
        }
        if e == 0 {
            if on.is_none() {
                self.entry_poll(true);
            }
            if self.first && !self.onward {
                let started = self.ptrc(std::ptr::from_ref(&self.stretch.misses().started) as i64);
                let one = self.i32c(1);
                self.fb.store(MemKind::I32, started, one, 0);
            }
        }
        if let Some(bv) = self.budget.filter(|_| self.inner.contains(&(pc as u32))) {
            // The loop around it leaves the code at once, to go on in the code that has no such entry.
            let least = self.i64c(INNER_BUDGET);
            self.fb.def_var(bv, least);
        }
        self.goto(pc);
        self.fb.switch_to_block(fail);
        self.fb.mark_cold();
        let w = self.i64c(exit(pc, EXIT_ENTRY_FAIL) as i64);
        self.ret_word(w);
        regs
    }

    /// `due`, or that quickly compiled code ran all of [`Misses::work`] with the `words` it runs now.
    fn count_work(&mut self, words: usize, due: V) -> V {
        let words = self.i64c(words.max(1) as i64);
        self.count_run(words, due)
    }

    /// [`Tr::count_work`] of as many words as the constant `words` is.
    fn count_run(&mut self, words: V, due: V) -> V {
        let Some(counted) = self.counted else { return due };
        let (work, spent) = (std::ptr::from_ref(&self.stretch.misses().work) as i64, std::ptr::from_ref(&self.stretch.misses().spent) as i64);
        let (count, over, cont) = (self.fb.create_block(), self.fb.create_block(), self.fb.create_block());
        let result = self.fb.append_block_param(cont, Type::I32);
        self.fb.brif_kept(counted, count, &[], cont, &[due]);
        self.fb.switch_to_block(count);
        let at = self.ptrc(work);
        let had = self.fb.load(MemKind::I64, at, 0);
        let left = self.fb.binary(BinaryOp::Isub, had, words);
        self.fb.store(MemKind::I64, at, left, 0);
        let zero = self.i64c(0);
        let out = self.fb.icmp(IntCC::Sle, left, zero);
        self.fb.brif(out, over, &[], cont, &[due]);
        self.fb.switch_to_block(over);
        self.fb.mark_cold();
        let (at, again, spent, one) = (self.ptrc(work), self.i64c(super::WARM_WORK), self.ptrc(spent), self.i32c(1));
        self.fb.store(MemKind::I64, at, again, 0);
        self.fb.store(MemKind::I32, spent, one, 0);
        self.fb.jump(cont, &[one]);
        self.fb.switch_to_block(cont);
        result
    }

    /// The thread's attention word. Whatever takes a box of the heap may raise it, as that is when the
    /// collector is due.
    fn attention(&mut self) -> V {
        let flags = MemFlags::new(AliasClass::BOXES).notrap();
        self.fb.load_with(MemKind::I32, self.th, layout::<L>().t_attention, flags)
    }

    /// What of the thread's attention word native code is left for.
    fn urgent(&mut self) -> V {
        let (bits, most) = (self.attention(), self.i32c(i64::from(!attn::SOON as i32)));
        self.fb.binary(BinaryOp::Band, bits, most)
    }

    /// The safepoint of loop header `pc`, while the thread's attention word is nonzero or
    /// (`Lang::SAFEPOINTS`) every `SAFEPOINT_BUDGET` turns: write the live unboxed registers back
    /// and call `h_poll` with the frame at the header, or leave for the interpreter to do so.
    fn poll_check(&mut self, pc: usize) {
        let leaves = L::CALL_FEEDBACK && self.left.is_some() && self.outer.is_none() && self.entered.iter().any(|&(lo, hi)| (lo as usize..=hi as usize).contains(&pc));
        let bits = if leaves { self.urgent() } else { self.attention() };
        let zero = self.i32c(0);
        let mut due = self.fb.icmp(IntCC::Ne, bits, zero);
        let words = self.an.headers.iter().filter(|h| h.pc == pc).map(|h| h.back - pc).max().unwrap_or(0);
        due = self.count_work(words, due);
        // The loop around one that has no entry polls for both, unless that takes too long.
        let inner = self.inner.contains(&(pc as u32));
        let mut left = None;
        if self.metered {
            due = self.count_tick(if inner { -PERIOD } else { 0 }, due);
        } else if let Some(bv) = self.budget {
            let b = self.fb.use_var(bv);
            let one = self.i64c(1);
            let b1 = self.fb.binary(BinaryOp::Isub, b, one);
            self.fb.def_var(bv, b1);
            left = Some(b1);
            let least = self.i64c(if inner { 0 } else { INNER_BUDGET });
            let out = self.fb.icmp(IntCC::Slt, b1, least);
            due = self.fb.binary(BinaryOp::Bor, due, out);
        }
        let slow = self.fb.create_block();
        let cont = self.fb.create_block();
        let header = self.fb.current_block();
        self.fb.brif(due, slow, &[], cont, &[]);
        self.fb.switch_to_block(slow);
        self.fb.mark_cold();
        if let Some(left) = left {
            self.count_turns(left);
        }
        if leaves {
            // The interpreter polls, and comes back at the end of an iteration.
            let (leave, poll) = (self.fb.create_block(), self.fb.create_block());
            self.fb.brif(bits, leave, &[], poll, &[]);
            self.fb.switch_to_block(leave);
            self.fb.mark_cold();
            self.exit(pc, EXIT_SKIP);
            self.fb.switch_to_block(poll);
            self.fb.mark_cold();
            self.exit(pc, EXIT_POLL);
            if let Some(h) = header.filter(|_| !self.slow_pcs.contains(&(pc as u32))) {
                self.fb.mark_leaves(h, leave);
            }
            self.fb.switch_to_block(cont);
            return;
        }
        if let Some(bv) = self.budget {
            let full = self.i64c(INNER_BUDGET + SAFEPOINT_BUDGET);
            self.fb.def_var(bv, full);
        }
        for (r, k) in self.an.sig_in(self.cur) {
            self.sync_as(r as usize, k);
        }
        let st = self.call_pc(helpers::h_poll::<L> as helpers::H1<L> as usize, pc, None);
        self.status(st, pc);
        self.fb.jump(cont, &[]);
        self.fb.switch_to_block(cont);
    }

    /// `due`, or that the thread is to poll as it has at most `least` calls and loop turns left after this one.
    fn count_tick(&mut self, least: i64, due: V) -> V {
        let left = self.take_tick();
        let least = self.i32c(least);
        let out = self.fb.icmp(IntCC::Sle, left, least);
        self.fb.binary(BinaryOp::Bor, due, out)
    }

    /// Count a call or a loop turn: what is left until the thread is to poll.
    fn take_tick(&mut self) -> V {
        self.add_ticks(-1)
    }

    /// Add `n` to what is left until the thread is to poll.
    fn add_ticks(&mut self, n: i64) -> V {
        let at = layout::<L>().t_poll_in;
        // No field of an object or register is there, and only calls that may do anything look at it.
        let flags = MemFlags::new(AliasClass::OTHER).notrap();
        let had = self.fb.load_with(MemKind::I32, self.th, at, flags);
        let more = self.i32c(n);
        let left = self.fb.binary(BinaryOp::Iadd, had, more);
        self.fb.store_with(MemKind::I32, self.th, left, at, flags);
        left
    }

    /// Count the call of a function whose body ran in place, where it returned: a way that leaves the body
    /// makes the call anew. What the call is in polls.
    fn count_call(&mut self) {
        if self.metered {
            self.take_tick();
        }
    }

    /// Take the turns off the thread's count that were made since `budget` was full, `left` what is left
    /// of it.
    fn count_turns(&mut self, left: V) {
        let at = layout::<L>().t_poll_in;
        let full = self.i64c(INNER_BUDGET + SAFEPOINT_BUDGET);
        let made = self.fb.binary(BinaryOp::Isub, full, left);
        let made = self.fb.convert(ConvOp::Wrap, Type::I32, made);
        let had = self.fb.load(MemKind::I32, self.th, at);
        let now = self.fb.binary(BinaryOp::Isub, had, made);
        self.fb.store(MemKind::I32, self.th, now, at);
    }

    /// The function entry's safepoint, while the thread's attention word is nonzero or
    /// (`Lang::SAFEPOINTS`) every `ENTRY_BUDGET` entries of the thread: recursion without loops
    /// polls too. The registers are still in their slots, so nothing is written back. Only a
    /// `counted` entry is one of those.
    fn entry_poll(&mut self, counted: bool) {
        let bits = self.attention();
        let zero = self.i32c(0);
        let mut due = self.fb.icmp(IntCC::Ne, bits, zero);
        if L::SAFEPOINTS && counted {
            due = self.count_tick(0, due);
        }
        let longest = self.an.headers.iter().map(|h| h.back - h.pc).max().unwrap_or(0);
        due = self.count_work(self.p.code.len() - longest, due);
        let slow = self.fb.create_block();
        let cont = self.fb.create_block();
        self.fb.brif(due, slow, &[], cont, &[]);
        self.fb.switch_to_block(slow);
        self.fb.mark_cold();
        let st = self.call_pc(helpers::h_poll::<L> as helpers::H1<L> as usize, 0, None);
        self.status(st, 0);
        self.fb.jump(cont, &[]);
        self.fb.switch_to_block(cont);
    }

    /// Whether instruction `k` starts a way that is left to the interpreter as nothing took it.
    fn never_taken(&self, k: usize) -> bool {
        let rare = L::BRANCH_FEEDBACK && self.an.leader[k] && self.an.incoming.get(k) == Some(&super::profile::Incoming::Rare);
        let pc = self.an.insns[k].0 as u32;
        if pc == 0 && self.onward && self.outer.is_none() {
            return true;
        }
        self.outer.is_none() && (rare && self.taken.as_ref().is_some_and(|t| !t.contains(&pc)) || self.is_idle(k))
    }

    /// The start of the outermost loop around `pc`, or `pc` itself.
    fn outermost(&self, pc: usize) -> usize {
        self.an.headers.iter().filter(|l| (l.pc..=l.back).contains(&pc)).map(|l| l.pc).min().unwrap_or(pc)
    }

    /// Whether instruction `k` is the head of a loop that is left to the interpreter.
    fn is_idle(&self, k: usize) -> bool {
        self.back[k] && self.outer.is_none() && self.idle.contains(&(self.an.insns[k].0 as u32))
    }

    fn body(&mut self, region: Option<&Region>) -> Result<(), String> {
        let mut emitted = 0;
        for k in 0..self.an.insns.len() {
            if k < emitted || !self.an.reachable[k] {
                continue;
            }
            let (pc, insn) = self.an.insns[k];
            let action = region.map_or(Action::Emit, |r| r.actions[pc]);
            if action == Action::Skip {
                continue;
            }
            if self.an.leader[k] {
                self.borrowed = 0;
                let b = self.block_at(pc);
                if !self.fb.is_filled() {
                    self.edge(k);
                    self.fb.jump(b, &[]);
                }
                if !self.back[k] && !self.fb.is_reached(b) {
                    continue;
                }
                self.fb.switch_to_block(b);
                if L::BRANCH_FEEDBACK && self.an.incoming.get(k) == Some(&super::profile::Incoming::Rare) {
                    self.fb.mark_cold();
                }
                self.enter(k);
            } else if self.fb.is_filled() {
                continue;
            }
            if self.may_jump(k) {
                self.forget_writes(k);
            }
            self.keep_tags = false;
            self.begin(k);
            self.brief = self.stretch.behind(k);
            if action == Action::Exit {
                // No part of this instruction has executed. Sync the live-in
                // values before the interpreter resumes at the target itself.
                self.exit(pc, EXIT_RESUME);
                continue;
            }
            if self.never_taken(k) {
                self.untaken.push(pc as u32);
                self.exit(pc, EXIT_RESUME);
                continue;
            }
            if self.an.leader[k] {
                if let Ok(h) = self.an.headers.binary_search_by_key(&pc, |h| h.pc) {
                    self.mark_trips(h);
                    self.poll_check(pc);
                }
            }
            if region.is_none() {
                self.stretch(k);
                if self.fb.is_filled() {
                    continue;
                }
                self.brief = self.stretch.behind(k);
            }
            if self.spec.num_ints {
                self.ints_as_nums(&insn);
            }
            let consumed = self.borrowed;
            let lent = self.borrow_at(k, &insn, region);
            self.start = self.fb.current_block();
            self.borrow_def = lent.map(|(r, _)| r);
            if !(insn.is_ext() && self.ext_run(k, region)) {
                self.op(pc, &insn, region).map_err(|e| format!("{e} (pc {pc}, {:?})", insn.op()))?;
            }
            let over = consumed == 0 || self.cur >= self.borrow_end;
            if consumed != 0 && over && !self.fb.is_filled() {
                // An unboxed result, or none, leaves the slot alone: it must not keep the
                // uncounted copy.
                let r = consumed.trailing_zeros() as usize;
                if self.def_kind(r) != Kind::Boxed || !self.an.defs[self.cur].contains(r) {
                    self.store_tag(r, self.spec.nil_tag);
                    self.facts.forget(r);
                }
            }
            self.borrow_def = None;
            self.borrowed = match lent {
                Some((r, end)) => {
                    self.borrow_end = end;
                    1 << r
                }
                None if over => 0,
                None => consumed,
            };
            // An extension run or a call with a fused adoption can consume
            // more than one instruction, never crossing a region boundary.
            emitted = self.cur + 1;
            if !self.keep_tags {
                (k..emitted).for_each(|k| self.forget_writes(k));
            }
            let (last, i) = self.an.insns[self.cur];
            let next = last + i.len as usize;
            if !self.fb.is_filled() && next < self.p.code.len() {
                let nk = self.an.at[next];
                if nk != u32::MAX && self.an.leader[nk as usize] && !self.an.reachable[nk as usize] {
                    // Falls into code native flow never reaches otherwise: leave there.
                    self.exit(next, EXIT_RESUME);
                }
            }
        }
        self.clean = RegSet::default();
        Ok(())
    }

    /// Integer operands the instruction does not read as integers become numbers for it
    /// (`JitSpec::num_ints`).
    fn ints_as_nums(&mut self, insn: &Insn) {
        let keep = self.int_operands(insn);
        for r in analyze::op_uses(self.p, insn, self.n()).iter() {
            if r >= self.n() || self.kv[r] != Kind::Int || keep.contains(r) {
                continue;
            }
            let (Some(iv), Some(nv)) = (self.vars[r][1], self.vars[r][0]) else { continue };
            let i = self.int_val(r, iv);
            let f = self.fb.convert(ConvOp::FromSint, Type::F64, i);
            self.fb.def_var(nv, f);
            self.kv[r] = Kind::Num;
        }
    }

    /// The operands `insn` reads as integers when they are unboxed ones.
    fn int_operands(&self, insn: &Insn) -> RegSet {
        let mut s = RegSet::default();
        let (a, b, c) = (insn.a(), insn.b(), insn.c());
        match insn.op() {
            Some(Op::Move | Op::Not | Op::Neg | Op::AddK | Op::SubK | Op::MulK | Op::DivK | Op::IDivK | Op::ModK | Op::PowK) => s.insert(b),
            Some(
                Op::Add | Op::Sub | Op::Mul | Op::Div | Op::IDiv | Op::Mod | Op::Pow | Op::Eq | Op::Ne | Op::Lt | Op::Le | Op::Gt
                | Op::Ge,
            ) => {
                s.insert(b);
                s.insert(c);
            }
            Some(Op::JumpIf | Op::JumpIfNot | Op::JumpIfNil) => s.insert(a),
            Some(Op::JumpIfEq | Op::JumpIfNe | Op::JumpIfLt | Op::JumpIfLe | Op::JumpIfGt | Op::JumpIfGe) => {
                s.insert(a);
                s.insert((insn.aux & 0xff) as usize);
            }
            Some(Op::GetIndex | Op::SetIndex) if self.index_takes_int() => s.insert(c),
            Some(_) => {}
            None => match L::jit_ext(insn) {
                ExtJit::Int32 { x, y, .. } => {
                    s.insert(x as usize);
                    s.insert(y as usize);
                }
                // A checked move copies its source's kind (`analyze::writes`), as `Op::Move` does.
                ExtJit::Move { src, .. } => s.insert(src as usize),
                ExtJit::LeafBranch { idle: Some(_), writes: Some((first, count)), .. } => {
                    for r in first as usize..(first as usize + count as usize).min(self.n()) {
                        s.insert(r);
                    }
                }
                // The registers it leaves as they are keep their kinds.
                ExtJit::Pass { reg, writes, .. } => {
                    s.insert(reg as usize);
                    if let Some((first, count)) = writes {
                        for r in first as usize..first as usize + count as usize {
                            s.insert(r);
                        }
                    }
                }
                _ => {}
            },
        }
        s
    }

    fn call(&mut self, pc: usize, insn: &Insn, region: Option<&Region>) -> Result<(), String> {
        let (a, b, c) = (insn.a(), insn.b(), insn.c());
        let op = Op::Call;
        let used = uses_of::<L>(self.p, insn, self.n());
        if c == 2 && L::jit_helper(op) && b.checked_sub(1).is_some_and(|n| self.math_call(pc, a, n, &used)) {
            return Ok(());
        }
        if matches!(c, 1 | 2) && L::jit_helper(op) && b.checked_sub(1).is_some_and(|n| self.raw_call(pc, a, n, c == 2, &used)) {
            return Ok(());
        }
        self.sync_set(&used);
        if !L::jit_helper(op) {
            self.exit(pc, EXIT_RESUME);
            return Ok(());
        }
        if b != 0 && self.word_native(pc, a, b - 1, c)? {
            return Ok(());
        }
        if self.spec.call.is_some() {
            if b == 0 || !self.inline_memory_call(pc, a, b - 1, c, region)? {
                self.direct_call(pc, a, b.checked_sub(1), c);
            }
        } else {
            let st = self.call_pc(helpers::h_call::<L> as helpers::H1<L> as usize, pc, None);
            self.status(st, pc);
        }
        Ok(())
    }

    /// An instruction that rarely runs ([`Self::brief`]), as a call of its helper; false when it is
    /// no smaller that way.
    fn brief_op(&mut self, pc: usize, insn: &Insn, op: Op) -> Result<bool, String> {
        if !L::jit_helper(op) {
            return Ok(false);
        }
        match op {
            Op::GetUpvalCell | Op::SetUpvalCell | Op::GetCell | Op::SetCell | Op::GetField | Op::SetField | Op::GetIndex | Op::SetIndex
            | Op::GetGlobal | Op::Method | Op::Len | Op::IterNext => {}
            Op::Eq | Op::Ne | Op::Lt | Op::Le | Op::Gt | Op::Ge
                if !analyze::cmp_unboxed(&self.spec, insn, &self.kv) || self.widened(pc) => {}
            Op::Call => {
                let used = uses_of::<L>(self.p, insn, self.n());
                self.sync_set(&used);
                let st = self.call_pc(helpers::h_call::<L> as helpers::H1<L> as usize, pc, None);
                self.status(st, pc);
                if self.def_kind(insn.a()) == Kind::Num {
                    self.typed_tail(pc, insn.a(), pc + insn.len as usize)?;
                }
                return Ok(true);
            }
            _ => return Ok(false),
        }
        let dst = dest_of(op, insn);
        let typed = dst.is_some_and(|d| self.def_kind(d) == Kind::Num) && matches!(op, Op::GetField | Op::GetIndex);
        if !typed && dst.is_some_and(|d| self.def_kind(d) != Kind::Boxed) {
            return Ok(false);
        }
        self.typed = dst.filter(|_| typed).map(|d| (d, self.fb.current_block().expect("a block is filled")));
        let done = self.generic(pc, insn);
        self.typed = None;
        done?;
        if typed && !self.fb.is_filled() {
            self.typed_tail(pc, insn.a(), pc + insn.len as usize)?;
        }
        Ok(true)
    }

    fn op(&mut self, pc: usize, insn: &Insn, region: Option<&Region>) -> Result<(), String> {
        let Some(op) = insn.op() else {
            return self.ext(pc, insn);
        };
        let (a, b, c) = (insn.a(), insn.b(), insn.c());
        let next = pc + insn.len as usize;
        if self.brief && self.brief_op(pc, insn, op)? {
            return Ok(());
        }
        match op {
            Op::AddI32 | Op::SubI32 | Op::MulI32 | Op::DivI32 | Op::RemI32 if L::TYPED_ARITH => {
                let int_op = match op {
                    Op::AddI32 => I32Op::Add,
                    Op::SubI32 => I32Op::Sub,
                    Op::MulI32 => I32Op::Mul,
                    Op::DivI32 => I32Op::Div,
                    _ => I32Op::Rem,
                };
                self.i32_op(pc, insn, int_op, a, b, c, None)?;
            }
            Op::AddF32 | Op::SubF32 | Op::MulF32 | Op::DivF32 | Op::RemF32 if L::TYPED_ARITH => {
                self.f32_op(pc, insn, op)?;
            }
            Op::AddI32 | Op::SubI32 | Op::MulI32 | Op::DivI32 | Op::RemI32
            | Op::AddF32 | Op::SubF32 | Op::MulF32 | Op::DivF32 | Op::RemF32 => self.generic(pc, insn)?,
            Op::AddI64 | Op::SubI64 | Op::MulI64 | Op::DivI64 | Op::RemI64
            | Op::AddF64 | Op::SubF64 | Op::MulF64 | Op::DivF64 | Op::RemF64 => {
                unreachable!("64-bit arithmetic normalized during analysis")
            }
            Op::Nop | Op::Capture => {}
            Op::Move => match (self.def_kind(a), self.var(b)) {
                (_, Some(vb)) => {
                    let v = self.fb.use_var(vb);
                    self.store_kind(a, self.kind(b), v)?;
                }
                (Kind::Boxed, None) => {
                    let transfer = !self.known_trivial(b) && self.dies_here(pc, b) && a != b;
                    if self.known_trivial(b) {
                        self.move_trivial(a, b);
                    } else if transfer {
                        // The source dies here: its reference moves along, and it holds nil.
                        self.copy_boxed(a, Src::Reg(b));
                        // The whole word, so that a wider load of it later forwards from this store.
                        let nil = self.i64c(self.spec.nil_tag as i64);
                        let s = self.slots();
                        self.fb.store(MemKind::I64, s, nil, Self::roff(b));
                    } else {
                        self.move_boxed(a, Src::Reg(b), pc, Fallback::Move(a, b));
                    }
                    if !self.known_trivial(b) {
                        self.facts.copy(a, b);
                    }
                    if transfer {
                        self.facts.forget(b);
                        self.facts.tags[b] = Some(self.spec.nil_tag);
                    }
                    self.keep_tags = true;
                }
                (_, None) => return Err(format!("move of boxed {b} into unboxed {a}")),
            },
            Op::LoadNil => {
                for r in a..=a + b {
                    self.boxed(r)?;
                }
                let regs: Vec<usize> = (a..=a + b).collect();
                self.drop_regs(&regs, true);
                for r in regs {
                    self.facts.forget(r);
                    self.facts.tags[r] = Some(self.spec.nil_tag);
                }
                self.keep_tags = true;
            }
            Op::LoadBool => {
                let v = self.i32c((b != 0) as i64);
                self.store_bool(a, v)?;
                if c != 0 {
                    self.goto(insn.target(pc).ok_or("LoadBool target")?);
                }
            }
            Op::LoadInt => {
                let k = L::from_int(insn.d() as i64);
                let as_num = self.spec.num_ints && self.def_kind(a) != Kind::Int;
                if let Some(i) = analyze::int_const::<L>(&self.spec, &k).filter(|_| !as_num) {
                    let v = self.i64c(i);
                    self.store_int(a, v)?;
                } else {
                    let x = L::num(&k).ok_or("LoadInt makes no number")?;
                    let v = self.fb.f64const(x);
                    self.store_num(a, v)?;
                }
            }
            Op::LoadK | Op::LoadKX => {
                let k = if op == Op::LoadK { insn.du() } else { insn.aux as usize };
                let as_int = self.spec.num_ints && self.def_kind(a) == Kind::Int;
                match L::num(&self.p.consts[k]).filter(|_| !as_int) {
                    Some(x) => {
                        let v = self.fb.f64const(x);
                        self.store_num(a, v)?;
                    }
                    None => match analyze::int_const::<L>(&self.spec, &self.p.consts[k]) {
                        Some(i) => {
                            let v = self.i64c(i);
                            self.store_int(a, v)?;
                        }
                        None => {
                            self.boxed(a)?;
                            // Constant tags are fixed. A bit-copy constant needs neither a
                            // source tag test nor a clone helper in the generated code.
                            if L::trivial(&self.p.consts[k]) {
                                self.load_trivial(a, k);
                            } else {
                                self.move_boxed(a, Src::Const(k), pc, Fallback::Op);
                                self.facts.forget(a);
                                if !self.aot {
                                    // SAFETY: a `VmValue` has its tag at byte zero.
                                    self.facts.tags[a] = Some(unsafe { *std::ptr::from_ref(&self.p.consts[k]).cast::<u8>() });
                                }
                                self.keep_tags = true;
                            }
                        }
                    },
                }
            }
            Op::GetUpval => {
                self.boxed(a)?;
                if self.borrow_def == Some(a) {
                    self.borrow_boxed(a, Src::Upval(b), pc);
                } else {
                    self.move_boxed(a, Src::Upval(b), pc, Fallback::Op);
                }
            }
            Op::Running if !self.p.vararg => {
                self.boxed(a)?;
                if self.borrow_def == Some(a) {
                    self.borrow_boxed(a, Src::Running, pc);
                } else {
                    self.move_boxed(a, Src::Running, pc, Fallback::Op);
                }
            }
            Op::GetUpvalCell | Op::GetCell
                if self.spec.cell.is_some_and(|c| c.packed.is_some() || !(op == Op::GetCell && a == b)) =>
            {
                self.boxed(a)?;
                let cell = self.spec.cell.unwrap();
                let src = if op == Op::GetCell { Src::Reg(b) } else { Src::Upval(b) };
                let t = self.tag_at(src);
                let is_cell = self.is_tag(t, cell.tag);
                let fast = self.fb.create_block();
                let slow = self.fb.create_block();
                let join = self.fb.create_block();
                self.fb.brif(is_cell, fast, &[], slow, &[]);
                self.fb.switch_to_block(fast);
                let (base, o) = self.src_addr(src);
                let ptr = self.fb.load(PTR_MEM, base, o + PAYLOAD);
                if let Some(kind) = cell.kind {
                    let (at, byte) = kind();
                    let k = self.fb.load_with(MemKind::I32U8, ptr, at, MemFlags::new(cell.kind_class).stable());
                    let ok = self.is_tag(k, byte);
                    let hit = self.fb.create_block();
                    self.fb.brif(ok, hit, &[], slow, &[]);
                    self.fb.switch_to_block(hit);
                }
                match cell.packed {
                    Some(words) => {
                        let w = self.fb.load_with(MemKind::I64, ptr, (cell.offset)(), MemFlags::new(cell.class).stable());
                        self.word_to(a, w, words, slow, join)?;
                    }
                    None => {
                        self.move_boxed(a, Src::Mem(ptr, (cell.offset)()), pc, Fallback::Op);
                        self.fb.jump(join, &[]);
                    }
                }
                self.fb.switch_to_block(slow);
                self.fb.mark_cold();
                if self.borrow_def == Some(a) {
                    self.exit(pc, EXIT_RESUME);
                    self.fb.switch_to_block(join);
                } else {
                    self.generic_join(pc, insn, join)?;
                }
            }
            Op::GetIndex | Op::GetField if self.def_kind(a) == Kind::Num => self.typed_read(pc, insn, next)?,
            Op::GetIndex | Op::SetIndex if self.keyed(pc, insn).is_some() => self.keyed_access(pc, insn)?,
            Op::SetUpvalCell | Op::SetCell if self.cell_num_set_inlines(insn) => self.cell_num_set(pc, insn)?,
            Op::GetIndex if self.get_index_inlines(insn) => self.get_index_inline(pc, insn)?,
            Op::SetIndex if self.set_index_inlines(insn) => self.set_index_inline(pc, insn)?,
            Op::GetIndex if self.get_index_elem_inlines(insn) => self.get_index_elem(pc, insn)?,
            Op::SetIndex if self.set_index_elem_inlines(insn) => self.set_index_elem(pc, insn)?,
            Op::Len if self.len_inlines(insn) => self.len_inline(pc, insn)?,
            Op::Len if L::JIT_LEN.is_some() && !self.aot => self.len_words(pc, insn)?,
            Op::GetField if self.num_field_inlines(insn) => self.num_field_get(pc, insn, next)?,
            Op::GetField if self.get_field_inlines(insn) => self.get_field_inline(pc, insn)?,
            Op::GetField if self.ic_field_inlines(insn) => self.ic_field_get(pc, insn)?,
            Op::SetField if self.set_field_inlines(insn) => self.set_field_inline(pc, insn)?,
            Op::SetField if self.ic_field_set_inlines(insn) => self.ic_field_set(pc, insn)?,
            Op::GetField | Op::SetField | Op::GetIndex | Op::SetIndex if self.record_inlines(pc, insn) => self.record_access(pc, insn)?,
            Op::GetField if self.slot_field_inlines(insn) => self.slot_field_get(pc, insn)?,
            Op::SetField if self.slot_field_set_inlines(insn) => self.slot_field_set(pc, insn)?,
            Op::GetGlobal if !self.aot && L::JIT_GLOBAL_GET.is_some() => self.global_get(pc, insn)?,
            Op::SetGlobal if !self.aot && L::JIT_GLOBAL_SET.is_some() => self.global_set(pc, insn)?,
            Op::GetGlobal if self.slot_global_inlines() => self.slot_global_get(pc, insn)?,
            Op::GetGlobal if self.table_global_inlines(insn) => self.table_global_get(pc, insn)?,
            Op::SetGlobal if self.table_global_set_inlines(insn) => self.table_global_set(pc, insn)?,
            // Only the handler stack changes. Ordinary calls and throws
            // still materialize the catch's live registers at their own pc.
            Op::PushHandler if L::jit_helper(op) && !self.an.handlers.is_empty() => {
                let catch = insn.target(pc).ok_or("handler target")?;
                let n = self.an.handlers[self.cur];
                let at = self.handlers_after(n);
                self.enter_handler(at, a, catch);
                let len = self.handlers_after(n + 1);
                self.fb.store(PTR_MEM, self.th, len, self.lay.t_hlen);
            }
            // The handler stack is pushed in place while it has room.
            Op::PushHandler if L::jit_helper(op) => {
                let catch = insn.target(pc).ok_or("handler target")?;
                let (t_hlen, t_hcap) = (self.lay.t_hlen, self.lay.t_hcap);
                let th = self.th;
                let hlen = self.fb.load(PTR_MEM, th, t_hlen);
                let hcap = self.fb.load(PTR_MEM, th, t_hcap);
                let room = self.fb.icmp(IntCC::Ult, hlen, hcap);
                let fast = self.fb.create_block();
                let grow = self.fb.create_block();
                let join = self.fb.create_block();
                self.fb.brif(room, fast, &[], grow, &[]);
                self.fb.switch_to_block(fast);
                self.enter_handler(hlen, a, catch);
                let one = self.ptrc(1);
                let n = self.fb.binary(BinaryOp::Iadd, hlen, one);
                self.fb.store(PTR_MEM, th, n, t_hlen);
                self.fb.jump(join, &[]);
                self.fb.switch_to_block(grow);
                self.fb.mark_cold();
                self.told();
                let f = self.helper(
                    helpers::h_push_handler::<L> as helpers::HPushHandler<L> as usize,
                    &[PTR, Type::I32, Type::I32],
                    None,
                );
                let target = self.i32c(catch as i64);
                let reg = self.i32c(a as i64);
                self.fb.call_fn(f, &[self.th, target, reg]);
                self.fb.jump(join, &[]);
                self.fb.switch_to_block(join);
            }
            // Drops the frame's innermost handler, if it has one.
            Op::PopHandler if L::jit_helper(op) => {
                let t_hlen = self.lay.t_hlen;
                let th = self.th;
                if let Some(&n) = self.an.handlers.get(self.cur) {
                    let left = self.handlers_after(n.saturating_sub(1));
                    self.fb.store(PTR_MEM, th, left, t_hlen);
                    return Ok(());
                }
                let hlen = self.fb.load(PTR_MEM, th, t_hlen);
                let own = self.handlers_after(0);
                let some = self.fb.icmp(IntCC::Ugt, hlen, own);
                let one = self.ptrc(1);
                let less = self.fb.binary(BinaryOp::Isub, hlen, one);
                let n = self.fb.select(some, less, hlen);
                self.fb.store(PTR_MEM, th, n, t_hlen);
            }
            Op::IterNext if L::JIT_SEQUENCE.is_some() && L::JIT_ELEM.is_some() && self.kind(insn.b()) == Kind::Boxed && self.kind(insn.b() + 1) == Kind::Boxed => {
                self.sequence_step(pc, insn)?
            }
            Op::GetUpvalCell | Op::SetUpvalCell | Op::NewCell | Op::GetCell | Op::SetCell | Op::NewClosure
            | Op::GetGlobal | Op::SetGlobal | Op::GetIndex | Op::SetIndex | Op::GetField | Op::SetField
            | Op::Method | Op::Len | Op::Concat | Op::PushHandler | Op::PopHandler | Op::IterNext | Op::Running => {
                self.generic(pc, insn)?;
                if op == Op::NewClosure && !self.fb.is_filled() {
                    let skip = self.p.captures(insn.du());
                    if skip > 0 {
                        self.goto(next + skip);
                    }
                }
            }
            Op::Add | Op::Sub | Op::Mul | Op::Div | Op::IDiv | Op::Mod | Op::Pow | Op::AddK | Op::SubK
            | Op::MulK | Op::DivK | Op::IDivK | Op::ModK | Op::PowK | Op::Neg => {
                let widened = self.widened(pc);
                let ints = self.ints.binary_search(&(pc as u32)).is_ok();
                let nums = self.nums.binary_search(&(pc as u32)).is_ok();
                if analyze::arith_int(self.p, &self.spec, insn, &self.kv, widened, ints, nums) {
                    return self.int_arith(pc, op, a, b, c);
                }
                if !analyze::arith_numeric(self.p, &self.spec, insn, &self.kv, widened, self.speculate, ints) {
                    if (widened || !self.speculate) && self.int_dispatch_ok(op, a, b, c) {
                        return self.int_arith_dispatch(pc, insn, op, a, b, c);
                    }
                    if self.vec_arith_ok(op, b, c) {
                        return self.vec_arith(pc, insn, op, a, b, c);
                    }
                    return self.generic(pc, insn);
                }
                if op == Op::Neg {
                    let x = self.num_in(b, pc);
                    let z = self.fb.unary(UnaryOp::Fneg, x);
                    return self.store_num(a, z);
                }
                // Boxed output lets both paths meet in the same slot. A
                // tag miss calls the language operation exactly once and
                // continues in this image, with normal exception handling.
                let k = analyze::is_k(op);
                let fallback = if self.aot && self.def_kind(a) == Kind::Boxed
                    && analyze::split_numeric::<L>(&self.spec, insn, &self.kv)
                {
                    let (fast, slow) = self.num_pair_split(b, if k { b } else { c });
                    self.fb.switch_to_block(fast);
                    Some(slow)
                } else {
                    None
                };
                let x = if fallback.is_some() { self.num_unguarded(b) } else { self.num_in(b, pc) };
                let y = if k {
                    let k = L::num(&self.p.consts[c]).ok_or("constant operand")?;
                    self.fb.f64const(k)
                } else if fallback.is_some() {
                    self.num_unguarded(c)
                } else {
                    self.num_in(c, pc)
                };
                let aop = ArithOp::of(op).ok_or("arith")?;
                let z = if op == Op::PowK && analyze::squares(self.p, insn) {
                    self.fb.binary(BinaryOp::Fmul, x, x)
                } else if self.spec.is_ieee(aop) {
                    emit::float_arith(&mut self.fb, aop, x, y).ok_or_else(|| format!("{aop:?} is not an IEEE operation"))?
                } else if let (ArithOp::Mod, Some(fm)) = (aop, self.spec.float_mod) {
                    self.float_mod(fm, x, y)
                } else {
                    self.num_helper(pc, aop, x, y)
                };
                self.store_num(a, z)?;
                if let Some(slow) = fallback {
                    let join = self.fb.create_block();
                    self.fb.jump(join, &[]);
                    self.fb.switch_to_block(slow);
                    self.generic_join(pc, insn, join)?;
                }
            }
            Op::IsKind => {
                let is = self.kind_test(b, Kinds(insn.aux));
                let negate = self.i32c((insn.c() != 0).into());
                let is = self.fb.binary(BinaryOp::Bxor, is, negate);
                self.bool_result(a, is)?;
            }
            Op::Not => {
                let t = self.truth(b, pc);
                let one = self.i32c(1);
                let n = self.fb.binary(BinaryOp::Bxor, t, one);
                self.store_bool(a, n)?;
            }
            Op::Eq | Op::Ne | Op::Lt | Op::Le | Op::Gt | Op::Ge => {
                let cc = fcc(CmpOp::of(op).ok_or("cmp")?);
                let widened = self.widened(pc);
                if !widened && analyze::cmp_unboxed(&self.spec, insn, &self.kv) && self.kind(b) == Kind::Int && self.kind(c) == Kind::Int {
                    let (x, y) = (self.int_in(b, pc), self.int_in(c, pc));
                    let z = self.fb.icmp(icc(CmpOp::of(op).ok_or("cmp")?), x, y);
                    return self.bool_result(a, z);
                }
                if !widened && analyze::cmp_unboxed(&self.spec, insn, &self.kv) {
                    let x = self.num_in(b, pc);
                    let y = self.num_in(c, pc);
                    let z = self.fb.fcmp(cc, x, y);
                    return self.bool_result(a, z);
                }
                if !widened && self.int_mix(b, c) {
                    self.boxed(a)?;
                    let icc = icc(CmpOp::of(op).ok_or("cmp")?);
                    let (fast, slow) = self.int_pair_split(b, c);
                    let join = self.fb.create_block();
                    self.fb.switch_to_block(fast);
                    let (x, y) = (self.int_unguarded(b), self.int_unguarded(c));
                    let z = self.fb.icmp(icc, x, y);
                    self.store_bool(a, z)?;
                    self.fb.jump(join, &[]);
                    self.fb.switch_to_block(slow);
                    if self.kind(b) == Kind::Boxed && self.kind(c) == Kind::Boxed {
                        let (fast, slow) = self.num_pair_split(b, c);
                        self.fb.switch_to_block(fast);
                        let (x, y) = (self.num_unguarded(b), self.num_unguarded(c));
                        let z = self.fb.fcmp(cc, x, y);
                        self.store_bool(a, z)?;
                        self.fb.jump(join, &[]);
                        self.fb.switch_to_block(slow);
                    }
                    return self.generic_join(pc, insn, join);
                }
                if self.unboxed_other(b) || self.unboxed_other(c) {
                    return self.generic(pc, insn);
                }
                if let Some(z) = self.eq_with_num(b, c, op) {
                    return self.bool_result(a, z);
                }
                self.boxed(a)?;
                let branch = self.branch_reads(a);
                let (fast, slow) = self.eq_split(b, c, op);
                let join = self.fb.create_block();
                let tv = branch.map(|_| self.fb.append_block_param(join, Type::I32));
                self.fb.switch_to_block(fast);
                let (x, y) = (self.num_unguarded(b), self.num_unguarded(c));
                let z = self.fb.fcmp(cc, x, y);
                self.store_bool(a, z)?;
                self.fb.jump(join, &[z][..usize::from(tv.is_some())]);
                self.fb.switch_to_block(slow);
                if let (Some(eq), Op::Eq | Op::Ne) = (L::JIT_EQ, op) {
                    if self.kind(b) == Kind::Boxed && self.kind(c) == Kind::Boxed {
                        let decided = self.fb.create_block();
                        let e = self.fb.append_block_param(decided, Type::I32);
                        let helper = self.fb.create_block();
                        self.equal_by_tags(b, c, eq, decided, helper);
                        self.fb.switch_to_block(decided);
                        let t = if op == Op::Ne {
                            let one = self.i32c(1);
                            self.fb.binary(BinaryOp::Bxor, e, one)
                        } else {
                            e
                        };
                        self.store_bool(a, t)?;
                        self.fb.jump(join, &[t][..usize::from(tv.is_some())]);
                        self.fb.switch_to_block(helper);
                        self.fb.mark_cold();
                    }
                }
                self.generic(pc, insn)?;
                self.join_result(join, branch.zip(tv).map(|(at, tv)| (a, at, tv)));
            }
            Op::Jump | Op::JumpBack | Op::JumpX => self.goto(insn.target(pc).ok_or("jump target")?),
            Op::JumpIf | Op::JumpIfNot => {
                let t = self.truth(a, pc);
                let target = insn.target(pc).ok_or("jump target")?;
                if op == Op::JumpIf {
                    self.branch(pc, insn, t, target, next);
                } else {
                    self.branch(pc, insn, t, next, target);
                }
            }
            Op::JumpIfNil => {
                let target = insn.target(pc).ok_or("jump target")?;
                // A register that is kept unboxed holds a number or a boolean, whatever its slot says.
                if self.kind(a) != Kind::Boxed {
                    self.goto(if insn.aux & CMP_NEGATE != 0 { target } else { next });
                    return Ok(());
                }
                let t = self.tag(a);
                let mut nil = self.is_tag(t, self.spec.nil_tag);
                if let (true, Some(null)) = (insn.aux & NIL_NULL != 0, self.spec.null_tag) {
                    let is_null = self.is_tag(t, null);
                    nil = self.fb.select(nil, nil, is_null);
                }
                if insn.aux & CMP_NEGATE != 0 {
                    self.branch(pc, insn, nil, next, target);
                } else {
                    self.branch(pc, insn, nil, target, next);
                }
            }
            Op::JumpIfEq | Op::JumpIfNe | Op::JumpIfLt | Op::JumpIfLe | Op::JumpIfGt | Op::JumpIfGe => {
                let cc = fcc(CmpOp::of(op).ok_or("cmp")?);
                let y = (insn.aux & 0xff) as usize;
                let negate = insn.aux & CMP_NEGATE != 0;
                let target = insn.target(pc).ok_or("jump target")?;
                let t = if self.kind(a) == Kind::Num && self.kind(y) == Kind::Num {
                    let (xv, yv) = (self.num_in(a, pc), self.num_in(y, pc));
                    self.fb.fcmp(cc, xv, yv)
                } else if self.kind(a) == Kind::Int && self.kind(y) == Kind::Int {
                    let (xv, yv) = (self.int_in(a, pc), self.int_in(y, pc));
                    self.fb.icmp(icc(CmpOp::of(op).ok_or("cmp")?), xv, yv)
                } else if self.brief {
                    self.cmp_helper(pc, a, y)
                } else if self.int_mix(a, y) {
                    let icc = icc(CmpOp::of(op).ok_or("cmp")?);
                    let join = self.fb.create_block();
                    let res = self.fb.append_block_param(join, Type::I32);
                    self.i32_compare_split(a, y, icc, join);
                    self.f32_compare_split(a, y, cc, join);
                    let (fast, other) = self.int_pair_split(a, y);
                    self.fb.switch_to_block(fast);
                    let (xv, yv) = (self.int_unguarded(a), self.int_unguarded(y));
                    let z = self.fb.icmp(icc, xv, yv);
                    self.fb.jump(join, &[z]);
                    self.fb.switch_to_block(other);
                    if self.kind(a) == Kind::Boxed && self.kind(y) == Kind::Boxed {
                        let (fast, slow) = self.num_pair_split(a, y);
                        self.fb.switch_to_block(fast);
                        let (xv, yv) = (self.num_unguarded(a), self.num_unguarded(y));
                        let z = self.fb.fcmp(cc, xv, yv);
                        self.fb.jump(join, &[z]);
                        self.fb.switch_to_block(slow);
                        self.eq_by_tags_split(a, y, op, join);
                    }
                    let st = self.cmp_helper(pc, a, y);
                    self.fb.jump(join, &[st]);
                    self.fb.switch_to_block(join);
                    res
                } else if let Some(z) = self.eq_with_num(a, y, op) {
                    z
                } else if !self.unboxed_other(a) && !self.unboxed_other(y) {
                    let join = self.fb.create_block();
                    let res = self.fb.append_block_param(join, Type::I32);
                    self.i32_compare_split(a, y, icc(CmpOp::of(op).ok_or("cmp")?), join);
                    self.f32_compare_split(a, y, cc, join);
                    let (fast, slow) = self.eq_split(a, y, op);
                    self.fb.switch_to_block(fast);
                    let (xv, yv) = (self.num_unguarded(a), self.num_unguarded(y));
                    let z = self.fb.fcmp(cc, xv, yv);
                    self.fb.jump(join, &[z]);
                    self.fb.switch_to_block(slow);
                    self.eq_by_tags_split(a, y, op, join);
                    let st = self.cmp_helper(pc, a, y);
                    self.fb.jump(join, &[st]);
                    self.fb.switch_to_block(join);
                    res
                } else {
                    self.cmp_helper(pc, a, y)
                };
                if negate {
                    self.branch(pc, insn, t, next, target);
                } else {
                    self.branch(pc, insn, t, target, next);
                }
            }
            Op::Call if c == 2 && self.def_kind(a) == Kind::Num => {
                // A call that returned only numbers: its result written boxed as usual, then
                // taken into the register's variable, anything else exiting after the call.
                let done = self.fb.create_block();
                self.typed = Some((a, done));
                let r = self.call(pc, insn, region);
                self.typed = None;
                r?;
                if !self.fb.is_filled() {
                    self.typed_tail(pc, a, next)?;
                    self.fb.jump(done, &[]);
                }
                self.fb.switch_to_block(done);
            }
            Op::Call => self.call(pc, insn, region)?,
            Op::Return => {
                let counted = (0..self.n()).filter(|&r| self.plain.get(r) != Some(&true)).count();
                if b != 0 && b - 1 <= MAX_FAST_RETS && !self.p.vararg && counted <= MAX_FAST_CLEAR {
                    self.fast_return(pc, a, b - 1);
                } else {
                    self.exit(pc, EXIT_RETURN);
                }
            }
            Op::TailCall => self.exit(pc, EXIT_RESUME),
            Op::Varargs => {
                self.sync_from(a);
                let _ = self.call_pc(helpers::h_varargs::<L> as helpers::H1<L> as usize, pc, None);
            }
            Op::Yield => self.exit(pc, EXIT_YIELD),
            Op::MoveFrom | Op::MoveTo | Op::CallWide | Op::Raise | Op::Lower => return Err("wide register".into()),
            Op::ForNPrep if analyze::int_loop(&self.kv, a, !self.widened(pc), self.int_fb(pc)) && self.int_index(a + 2, pc) => {
                let lim = self.int_in(a, pc);
                let step = self.int_in(a + 1, pc);
                let i = self.int_in(a + 2, pc);
                let go = emit::within_limit(&mut self.fb, step, i, lim, true);
                self.branch(pc, insn, go, next, insn.target(pc).ok_or("for target")?);
            }
            Op::ForNLoop if analyze::int_loop(&self.kv, a, !self.widened(pc), self.int_fb(pc)) && self.int_index(a + 2, pc) => {
                let lim = self.int_in(a, pc);
                let step = self.int_in(a + 1, pc);
                let i = self.int_in(a + 2, pc);
                let (n, ov) = emit::checked(&mut self.fb, CheckedOp::IaddOv, i, step);
                let out = self.to(next);
                let no = self.fb.create_block();
                self.fb.brif(ov, out, &[], no, &[]);
                self.fb.switch_to_block(no);
                let go = emit::within_limit(&mut self.fb, step, n, lim, true);
                let cont = self.fb.create_block();
                self.fb.brif(go, cont, &[], out, &[]);
                self.fb.switch_to_block(cont);
                self.store_int(a + 2, n)?;
                self.goto(insn.target(pc).ok_or("for target")?);
            }
            Op::ForNPrep => {
                let lim = self.num_in(a, pc);
                let step = self.num_in(a + 1, pc);
                let i = self.num_in(a + 2, pc);
                let go = emit::within_limit(&mut self.fb, step, i, lim, true);
                self.branch(pc, insn, go, next, insn.target(pc).ok_or("for target")?);
            }
            Op::ForNLoop => {

                let lim = self.num_in(a, pc);
                let step = self.num_in(a + 1, pc);
                let i = self.num_in(a + 2, pc);
                let n = self.fb.binary(BinaryOp::Fadd, i, step);
                let go = emit::within_limit(&mut self.fb, step, n, lim, true);
                let cont = self.fb.create_block();
                let out = self.to(next);
                self.fb.brif(go, cont, &[], out, &[]);
                self.fb.switch_to_block(cont);
                self.store_num(a + 2, n)?;
                self.goto(insn.target(pc).ok_or("for target")?);
            }
            Op::ForGenPrep => {
                for r in a..a + 3 {
                    self.boxed(r)?;
                }
                let n = self.n();
                let used = uses_of::<L>(self.p, insn, n);
                self.sync_set(&used);
                let st = self.call_pc(helpers::h_op::<L> as helpers::H1<L> as usize, pc, None);
                self.status(st, pc);
                self.goto(insn.target(pc).ok_or("for target")?);
            }
            Op::ForGenCall => {
                self.sync_from(a);
                let st = self.call_pc(helpers::h_forgen::<L> as helpers::H1<L> as usize, pc, None);
                self.status(st, pc);
            }
            Op::ForGenLoop => {
                self.boxed(a + 2)?;
                self.boxed(a + 3)?;
                let t = self.tag(a + 3);
                let nil = self.i32c(self.spec.nil_tag as i64);
                let more = self.fb.icmp(IntCC::Ne, t, nil);
                let mv = self.fb.create_block();
                let out = self.to(next);
                self.fb.brif(more, mv, &[], out, &[]);
                self.fb.switch_to_block(mv);
                self.move_boxed(a + 2, Src::Reg(a + 3), pc, Fallback::Move(a + 2, a + 3));
                self.goto(insn.target(pc).ok_or("for target")?);
            }
        }
        Ok(())
    }

    /// An unboxed register that is not a number (a bool or an integer): no inline float path.
    fn unboxed_other(&self, r: usize) -> bool {
        match self.kind(r) {
            Kind::Bool => true,
            Kind::Int => !self.spec.num_ints,
            _ => false,
        }
    }

    /// `R(a) = R(b) op R(c) / K(c)` (`Add`, `Sub`, `Mul`, their constant forms, `ModK`, `Neg`) on
    /// integers; an overflow resumes the interpreter at the op, which takes the slow path.
    fn int_arith(&mut self, pc: usize, op: Op, a: usize, b: usize, c: usize) -> Result<(), String> {
        if let Some(d) = self.spec.int_div.filter(|d| d.covers(op)) {
            return self.int_divide(pc, op, d, a, b, c);
        }
        if self.spec.num_ints {
            return self.num_int_arith(pc, op, a, b, c);
        }
        let x = self.int_in(b, pc);
        let (cop, y) = match op {
            Op::Neg => {
                let z = self.i64c(0);
                (CheckedOp::IsubOv, Some((z, x)))
            }
            _ => {
                let y = if analyze::is_k(op) {
                    let k = analyze::int_const::<L>(&self.spec, &self.p.consts[c]).ok_or("constant operand")?;
                    self.i64c(k)
                } else {
                    self.int_in(c, pc)
                };
                let cop = match op {
                    Op::Add | Op::AddK => CheckedOp::IaddOv,
                    Op::Sub | Op::SubK => CheckedOp::IsubOv,
                    _ => CheckedOp::ImulOv,
                };
                (cop, Some((x, y)))
            }
        };
        let (l, r) = y.expect("operands");
        let (z, ov) = emit::checked(&mut self.fb, cop, l, r);
        let ok = emit::not(&mut self.fb, ov);
        match self.undoable(op, a, b, c) {
            Some(add) => self.deopt_unless_undo(ok, pc, a, z, r, add),
            None => self.deopt_unless(ok, pc),
        }
        self.store_int(a, z)
    }

    /// [`Self::int_arith`] on numbers kept as integers (`JitSpec::num_ints`): a result that is
    /// no such integer (out of range, a negative zero) resumes the interpreter at the op.
    fn num_int_arith(&mut self, pc: usize, op: Op, a: usize, b: usize, c: usize) -> Result<(), String> {
        let safe = self.an.int_safe[self.cur];
        let (in_range, no_neg_zero) = (safe & analyze::INT_IN_RANGE != 0, safe & analyze::INT_NO_NEG_ZERO != 0);
        let x = self.int_in(b, pc);
        let zero = self.i64c(0);
        if op == Op::Neg {
            if !no_neg_zero {
                let ok = self.fb.icmp(IntCC::Ne, x, zero);
                self.deopt_unless(ok, pc);
            }
            let z = self.fb.binary(BinaryOp::Isub, zero, x);
            return self.store_int(a, z);
        }
        let y = if analyze::is_k(op) {
            let k = analyze::int_const::<L>(&self.spec, &self.p.consts[c]).ok_or("constant operand")?;
            self.i64c(k)
        } else {
            self.int_in(c, pc)
        };
        let mut ok = None;
        let z = match op {
            Op::Add | Op::AddK => self.fb.binary(BinaryOp::Iadd, x, y),
            Op::Sub | Op::SubK => self.fb.binary(BinaryOp::Isub, x, y),
            Op::ModK => {
                let round = if self.spec.float_mod == Some(FloatMod::Floored) { emit::Round::Floor } else { emit::Round::Trunc };
                let z = emit::int_divide(&mut self.fb, x, y, false, round);
                if !no_neg_zero {
                    // No remainder of a number below zero is negative zero.
                    let nz = self.fb.icmp(IntCC::Ne, z, zero);
                    let pos = self.fb.icmp(IntCC::Sge, x, zero);
                    ok = Some(self.fb.binary(BinaryOp::Bor, nz, pos));
                }
                z
            }
            _ => {
                let z = if in_range {
                    self.fb.binary(BinaryOp::Imul, x, y)
                } else {
                    let (z, ov) = emit::checked(&mut self.fb, CheckedOp::ImulOv, x, y);
                    ok = Some(emit::not(&mut self.fb, ov));
                    z
                };
                if !no_neg_zero {
                    // Zero with a negative factor is negative zero.
                    let nz = self.fb.icmp(IntCC::Ne, z, zero);
                    let signs = self.fb.binary(BinaryOp::Bor, x, y);
                    let pos = self.fb.icmp(IntCC::Sge, signs, zero);
                    let sign_ok = self.fb.binary(BinaryOp::Bor, nz, pos);
                    ok = Some(match ok {
                        Some(o) => self.fb.binary(BinaryOp::Band, o, sign_ok),
                        None => sign_ok,
                    });
                }
                z
            }
        };
        if !in_range {
            let inr = emit::exact_range(&mut self.fb, z);
            ok = Some(match ok {
                Some(o) => self.fb.binary(BinaryOp::Band, o, inr),
                None => inr,
            });
        }
        if let Some(ok) = ok {
            match self.undoable(op, a, b, c) {
                Some(add) => self.deopt_unless_undo(ok, pc, a, z, y, add),
                None => self.deopt_unless(ok, pc),
            }
        }
        self.store_int(a, z)
    }

    /// `Lang::arith_num(aop, x, y)` through the helper; a `None` resumes the interpreter at `pc`.
    fn num_helper(&mut self, pc: usize, aop: ArithOp, x: V, y: V) -> V {
        let (ok, z) = self.num_call(aop, x, y);
        self.deopt_unless(ok, pc);
        z
    }

    /// Whether [`helpers::h_num`] computes `x <aop> y`, and what it is then.
    fn num_call(&mut self, aop: ArithOp, x: V, y: V) -> (V, V) {
        let flags = MemFlags::new(AliasClass::FRAME);
        self.fb.store_with(MemKind::F64, self.frame, x, off::SCRATCH, flags);
        self.fb.store_with(MemKind::F64, self.frame, y, off::SCRATCH + 8, flags);
        let f = self.helper(helpers::h_num::<L> as helpers::H1<L> as usize, &[PTR, Type::I32], Some(Type::I32));
        let opv = self.i32c(arith_index(aop) as i64);
        let frame = AliasSet::of(AliasClass::FRAME);
        let at = Some(lumen_codegen::ArgWrite { arg: 0, class: AliasClass::FRAME, offset: off::SCRATCH, bytes: 8 });
        let ok = self.fb.call_fn_with(f, &[self.frame, opv], CallEffects { reads: frame, writes: frame, at, early: false })[0];
        (ok, self.fb.load_with(MemKind::F64, self.frame, off::SCRATCH, flags))
    }

    /// `x % y` on floats per [`FloatMod`] (`JitSpec::float_mod`), as F64.
    fn float_mod(&mut self, fm: FloatMod, x: V, y: V) -> V {
        if fm == FloatMod::Floored {
            return emit::float_floor_mod(&mut self.fb, x, y);
        }
        self.rem(x, y)
    }

    /// `x % y` on floats as C's `fmod` has it.
    fn rem(&mut self, x: V, y: V) -> V {
        let f = self.helper(emit::float_rem as *const () as usize, &[Type::F64, Type::F64], Some(Type::F64));
        emit::float_rem_or(&mut self.fb, x, y, f)
    }

    /// Integer `Mod` or quotient (`JitSpec::int_div`); a zero divisor or an overflow deopts.
    fn int_divide(&mut self, pc: usize, op: Op, d: IntDivSpec, a: usize, b: usize, c: usize) -> Result<(), String> {
        let x = self.int_in(b, pc);
        let y = if analyze::is_k(op) {
            let k = analyze::int_const::<L>(&self.spec, &self.p.consts[c]).ok_or("constant operand")?;
            self.i64c(k)
        } else {
            self.int_in(c, pc)
        };
        let rem = ArithOp::of(op) == Some(ArithOp::Mod);
        let defined = emit::division_defined(&mut self.fb, x, y, !rem || d.checked_rem);
        self.deopt_unless(defined, pc);
        let round = match d.round {
            IntRound::Trunc => emit::Round::Trunc,
            IntRound::Floor => emit::Round::Floor,
        };
        let z = emit::int_divide(&mut self.fb, x, y, !rem, round);
        self.store_int(a, z)
    }

    /// Whether `Add`/`Sub`/`Mul` into a boxed register can test its operands' tags inline
    /// instead of always calling the generic op: code that does not speculate (or a widened pc)
    /// still adds integers without a call, and anything else takes the generic op, never a deopt.
    fn int_dispatch_ok(&self, op: Op, a: usize, b: usize, c: usize) -> bool {
        let int_or_boxed = |k: Kind| matches!(k, Kind::Int | Kind::Boxed);
        if self.spec.int_tag.is_none() || self.def_kind(a) != Kind::Boxed || !int_or_boxed(self.kind(b)) {
            return false;
        }
        match op {
            Op::Add | Op::Sub | Op::Mul => int_or_boxed(self.kind(c)),
            Op::AddK | Op::SubK | Op::MulK => analyze::int_const::<L>(&self.spec, &self.p.consts[c]).is_some(),
            _ => false,
        }
    }

    /// See [`Self::int_dispatch_ok`]: integers (no overflow) inline, the rest generic.
    fn int_arith_dispatch(&mut self, pc: usize, insn: &Insn, op: Op, a: usize, b: usize, c: usize) -> Result<(), String> {
        let k = analyze::is_k(op);
        let (fast, slow) = if k { self.int_pair_split(b, b) } else { self.int_pair_split(b, c) };
        let join = self.fb.create_block();
        self.fb.switch_to_block(fast);
        let x = self.int_unguarded(b);
        let y = if k {
            let v = analyze::int_const::<L>(&self.spec, &self.p.consts[c]).ok_or("constant operand")?;
            self.i64c(v)
        } else {
            self.int_unguarded(c)
        };
        let cop = match op {
            Op::Add | Op::AddK => CheckedOp::IaddOv,
            Op::Sub | Op::SubK => CheckedOp::IsubOv,
            _ => CheckedOp::ImulOv,
        };
        let (z, ov) = emit::checked(&mut self.fb, cop, x, y);
        let done = self.fb.create_block();
        self.fb.brif(ov, slow, &[], done, &[]);
        self.fb.switch_to_block(done);
        self.store_as(a, Kind::Int, z)?;
        self.fb.jump(join, &[]);
        self.fb.switch_to_block(slow);
        self.fb.mark_cold();
        self.generic_join(pc, insn, join)
    }

    /// Split on whether registers `x` and `y` (each a number or boxed) both hold numbers:
    /// `(fast, slow)`; the current block ends.
    fn num_pair_split(&mut self, x: usize, y: usize) -> (Block, Block) {
        let (fast, slow) = self.pair_split(x, y, self.spec.num_tag);
        // Operands that are not numbers are the rare case: off the hot path, so a loop of
        // numbers keeps its invariant guards hoistable.
        self.fb.switch_to_block(slow);
        self.fb.mark_cold();
        (fast, slow)
    }

    /// [`Tr::num_pair_split`] for a compare: the pairs an equality decides by their tags are
    /// as common as two numbers.
    fn eq_split(&mut self, x: usize, y: usize, op: Op) -> (Block, Block) {
        let equality = matches!(op, Op::Eq | Op::Ne | Op::JumpIfEq | Op::JumpIfNe);
        if L::JIT_EQ.is_none() || !equality || self.kind(x) != Kind::Boxed || self.kind(y) != Kind::Boxed {
            return self.num_pair_split(x, y);
        }
        let (fast, slow) = self.pair_split(x, y, self.spec.num_tag);
        self.fb.switch_to_block(slow);
        (fast, slow)
    }

    /// Whether the boxed one of `x` and `y` equals the other, an unboxed number, where no value but
    /// a number equals one (`op` an equality or its opposite).
    fn eq_with_num(&mut self, x: usize, y: usize, op: Op) -> Option<V> {
        let negate = match op {
            Op::Eq | Op::JumpIfEq => false,
            Op::Ne | Op::JumpIfNe => true,
            _ => return None,
        };
        let num = |k: Kind| k == Kind::Num || k == Kind::Int && self.spec.num_ints;
        let kinds = (self.kind(x), self.kind(y));
        let one = kinds.0 == Kind::Boxed && num(kinds.1) || num(kinds.0) && kinds.1 == Kind::Boxed;
        if !one || self.spec.int_tag.is_some() || L::JIT_EQ?.distinct >> self.spec.num_tag & 1 == 0 {
            return None;
        }
        let (fast, slow) = self.pair_split(x, y, self.spec.num_tag);
        let join = self.fb.create_block();
        let z = self.fb.append_block_param(join, Type::I32);
        self.fb.switch_to_block(fast);
        let (xv, yv) = (self.num_unguarded(x), self.num_unguarded(y));
        let same = self.fb.fcmp(if negate { FloatCC::Ne } else { FloatCC::Eq }, xv, yv);
        self.fb.jump(join, &[same]);
        self.fb.switch_to_block(slow);
        let other = self.i32c(negate as i64);
        self.fb.jump(join, &[other]);
        self.fb.switch_to_block(join);
        Some(z)
    }

    /// Registers compared as integers when the boxed ones hold integers (a language with an
    /// integer tag; integers or boxed values, not both unboxed).
    fn int_mix(&self, x: usize, y: usize) -> bool {
        let ok = |k: Kind| matches!(k, Kind::Int | Kind::Boxed);
        self.spec.int_tag.is_some() && ok(self.kind(x)) && ok(self.kind(y)) && !(self.kind(x) == Kind::Int && self.kind(y) == Kind::Int)
    }

    /// Blocks for "every boxed one of `x`, `y` holds an integer" and the rest.
    fn int_pair_split(&mut self, x: usize, y: usize) -> (Block, Block) {
        self.pair_split(x, y, self.int_tag())
    }

    /// Only boxed inputs need a tag check. A constant right operand or
    /// repeated register needs one check even before value numbering.
    fn pair_split(&mut self, x: usize, y: usize, tag: u8) -> (Block, Block) {
        let mut ok = None;
        for r in std::iter::once(x).chain((y != x).then_some(y)) {
            if self.var(r).is_none() {
                let t = self.tag(r);
                let is = self.is_tag(t, tag);
                ok = Some(match ok {
                    None => is,
                    Some(o) => self.fb.binary(BinaryOp::Band, o, is),
                });
            }
        }
        let fast = self.fb.create_block();
        let slow = self.fb.create_block();
        match ok {
            Some(ok) => self.fb.brif(ok, fast, &[], slow, &[]),
            None => self.fb.jump(fast, &[]),
        }
        (fast, slow)
    }

    fn int_unguarded(&mut self, r: usize) -> V {
        match self.var(r) {
            Some(v) => self.fb.use_var(v),
            None => self.payload_i64(r),
        }
    }

    // ---- inline vectors ([`JitSpec::vector`]) -------------------------------------------------

    /// Whether arithmetic `op` on `b`, `c` may take the inline vector path: the language has
    /// vectors doing `op`, and some operand may hold one.
    fn vec_arith_ok(&self, op: Op, b: usize, c: usize) -> bool {
        let Some(vs) = self.spec.vector else { return false };
        let maybe_num = |k: Kind| matches!(k, Kind::Boxed | Kind::Num);
        if op == Op::Neg {
            return vs.neg && self.kind(b) == Kind::Boxed;
        }
        let Some(aop) = ArithOp::of(op) else { return false };
        if !vs.lanewise.contains(&aop) && !vs.scaled.contains(&aop) {
            return false;
        }
        if analyze::is_k(op) {
            return self.kind(b) == Kind::Boxed
                && vs.scaled.contains(&aop)
                && L::num(&self.p.consts[c]).is_some();
        }
        maybe_num(self.kind(b))
            && maybe_num(self.kind(c))
            && (self.kind(b) == Kind::Boxed || self.kind(c) == Kind::Boxed)
    }

    /// A vector constant with `bits` in every component lane (zero elsewhere).
    fn vec_lanes(&mut self, bits: u32) -> V {
        let lanes = self.spec.vector.expect("vector spec").lanes;
        let v = (0..4).filter(|k| lanes >> k & 1 != 0).fold(0u128, |v, k| v | (bits as u128) << (32 * k));
        self.fb.vconst(v)
    }

    /// Vector register `r`'s components (the tag word zeroed, so it cannot slow the float unit).
    fn vec_in(&mut self, r: usize) -> V {
        let s = self.slots();
        let v = self.fb.load(MemKind::V128, s, Self::roff(r));
        let mask = self.vec_lanes(u32::MAX);
        self.fb.vector_binary(VectorOp::And, v, mask)
    }

    /// A number operand rounded to `f32` in every lane.
    fn vec_splat(&mut self, x: V) -> V {
        let x = self.fb.convert(ConvOp::Demote, Type::F32, x);
        self.fb.vsplat(Lane::F32, x)
    }

    /// Store vector components `v` (other lanes ignored) into boxed register `a`.
    fn vec_out(&mut self, a: usize, v: V) {
        let vs = self.spec.vector.expect("vector spec");
        let mask = self.vec_lanes(u32::MAX);
        let v = self.fb.vector_binary(VectorOp::And, v, mask);
        let tag = self.fb.vconst(vs.tag as u128);
        let v = self.fb.vector_binary(VectorOp::Or, v, tag);
        self.drop_reg(a);
        let s = self.slots();
        self.fb.store(MemKind::V128, s, v, Self::roff(a));
    }

    fn vec_op(&mut self, aop: ArithOp, x: V, y: V) -> V {
        let op = match aop {
            ArithOp::Add => VectorOp::F32x4Add,
            ArithOp::Sub => VectorOp::F32x4Sub,
            ArithOp::Mul => VectorOp::F32x4Mul,
            _ => VectorOp::F32x4Div,
        };
        self.fb.vector_binary(op, x, y)
    }

    /// Branch on register `r`'s tag being `tag`.
    fn split_tag(&mut self, r: usize, tag: u8, yes: Block, no: Block) {
        let t = self.tag(r);
        let ok = self.is_tag(t, tag);
        self.fb.brif(ok, yes, &[], no, &[]);
    }

    /// Arithmetic `op` on inline vectors as SIMD, everything else through [`Tr::generic`].
    fn vec_arith(&mut self, pc: usize, insn: &Insn, op: Op, a: usize, b: usize, c: usize) -> Result<(), String> {
        let vs = self.spec.vector.expect("vector spec");
        let num = self.spec.num_tag;
        self.boxed(a)?;
        let join = self.fb.create_block();
        let slow = self.fb.create_block();
        if op == Op::Neg {
            let neg = self.fb.create_block();
            self.split_tag(b, vs.tag, neg, slow);
            self.fb.switch_to_block(neg);
            let x = self.vec_in(b);
            let sign = self.vec_lanes(0x8000_0000);
            let z = self.fb.vector_binary(VectorOp::Xor, x, sign);
            self.vec_out(a, z);
            self.fb.jump(join, &[]);
        } else {
            let aop = ArithOp::of(op).ok_or("arith")?;
            let lanewise = vs.lanewise.contains(&aop);
            let scaled = vs.scaled.contains(&aop);
            if analyze::is_k(op) {
                let k = L::num(&self.p.consts[c]).ok_or("constant operand")?;
                let vn = self.fb.create_block();
                self.split_tag(b, vs.tag, vn, slow);
                self.fb.switch_to_block(vn);
                let x = self.vec_in(b);
                let kv = self.fb.f64const(k);
                let y = self.vec_splat(kv);
                let z = self.vec_op(aop, x, y);
                self.vec_out(a, z);
                self.fb.jump(join, &[]);
            } else {
                // `b` a vector: `c` a vector or a number.
                let b_vec = self.fb.create_block();
                let b_other = self.fb.create_block();
                if self.kind(b) == Kind::Boxed {
                    self.split_tag(b, vs.tag, b_vec, b_other);
                } else {
                    self.fb.jump(b_other, &[]);
                }
                self.fb.switch_to_block(b_vec);
                let vn = self.fb.create_block();
                if self.kind(c) == Kind::Boxed {
                    let vv = self.fb.create_block();
                    let c_other = self.fb.create_block();
                    if lanewise {
                        self.split_tag(c, vs.tag, vv, c_other);
                    } else {
                        self.fb.jump(c_other, &[]);
                    }
                    self.fb.switch_to_block(vv);
                    if lanewise {
                        let (x, y) = (self.vec_in(b), self.vec_in(c));
                        let z = self.vec_op(aop, x, y);
                        self.vec_out(a, z);
                        self.fb.jump(join, &[]);
                    } else {
                        self.fb.jump(slow, &[]);
                    }
                    self.fb.switch_to_block(c_other);
                    if scaled {
                        self.split_tag(c, num, vn, slow);
                    } else {
                        self.fb.jump(slow, &[]);
                    }
                } else if scaled {
                    self.fb.jump(vn, &[]);
                } else {
                    self.fb.jump(slow, &[]);
                }
                self.fb.switch_to_block(vn);
                if scaled {
                    let x = self.vec_in(b);
                    let n = self.num_unguarded(c);
                    let y = self.vec_splat(n);
                    let z = self.vec_op(aop, x, y);
                    self.vec_out(a, z);
                    self.fb.jump(join, &[]);
                } else {
                    self.fb.jump(slow, &[]);
                }
                // `b` a number, `c` a vector.
                self.fb.switch_to_block(b_other);
                if scaled && self.kind(c) == Kind::Boxed {
                    let b_num = self.fb.create_block();
                    let nv = self.fb.create_block();
                    if self.kind(b) == Kind::Boxed {
                        self.split_tag(b, num, b_num, slow);
                    } else {
                        self.fb.jump(b_num, &[]);
                    }
                    self.fb.switch_to_block(b_num);
                    self.split_tag(c, vs.tag, nv, slow);
                    self.fb.switch_to_block(nv);
                    let n = self.num_unguarded(b);
                    let x = self.vec_splat(n);
                    let y = self.vec_in(c);
                    let z = self.vec_op(aop, x, y);
                    self.vec_out(a, z);
                    self.fb.jump(join, &[]);
                } else {
                    self.fb.jump(slow, &[]);
                }
            }
        }
        self.fb.switch_to_block(slow);
        self.generic_join(pc, insn, join)
    }

    /// A register known (on this path) to hold a number.
    fn num_unguarded(&mut self, r: usize) -> V {
        match self.var(r) {
            Some(v) if self.kind(r) == Kind::Int => {
                let i = self.int_val(r, v);
                self.fb.convert(ConvOp::FromSint, Type::F64, i)
            }
            Some(v) => self.fb.use_var(v),
            None => self.payload_f64(r),
        }
    }

    fn cmp_helper(&mut self, pc: usize, x: usize, y: usize) -> V {
        self.sync(x);
        self.sync(y);
        let st = self.call_pc(helpers::h_cmp::<L> as helpers::H1<L> as usize, pc, None);
        self.throw_if_two(st, pc);
        st
    }

    /// Share a native call and register synchronization across straight-line
    /// extensions with the same unboxed live-ins. Throws and pending
    /// retries share the same exit tail without overwriting earlier results.
    fn ext_run(&mut self, first: usize, region: Option<&Region>) -> bool {
        if self.spec.num_ints || L::JIT_FRAME_VISIBLE {
            return false;
        }
        let start = self.an.insns[first].0;
        let mut end = start;
        let mut last = first;
        let mut used = RegSet::default();
        for k in first..self.an.insns.len() {
            let (pc, i) = self.an.insns[k];
            if pc != end || !i.is_ext() || !self.an.reachable[k]
                || (k != first && self.an.leader[k])
                || region.is_some_and(|r| r.actions[pc] != Action::Emit)
                || self.an.kin[k] != self.an.kin[first]
                || self.an.kdef[k] != [RegSet::default(); 3]
                || !L::jit_ext_fast(&i)
                || L::jit_memory(&i).is_some()
                || L::jit_scalar(&i).is_some()
                || self.fixed_slot(pc).is_some()
                || !matches!(L::jit_ext(&i), ExtJit::Leaf { .. } | ExtJit::Call { branch: None, .. })
            {
                break;
            }
            used = used.union(&uses_of::<L>(self.p, &i, self.n()));
            end += i.len as usize;
            last = k;
        }
        if last == first {
            return false;
        }
        self.sync_set(&used);
        let addr = helpers::h_ext_run::<L> as helpers::HExtRun<L> as usize;
        let run = self.helper(addr, &[PTR, Type::I32, Type::I32], Some(Type::I64));
        let from = self.i32c(start as i64);
        let to = self.i32c(end as i64);
        let word = self.fb.call_fn(run, &[self.frame, from, to])[0];
        self.reload();
        let done = self.i64c(EXIT_DONE as i64);
        let ok = self.fb.icmp(IntCC::Eq, word, done);
        let cont = self.fb.create_block();
        let bad = self.fb.create_block();
        self.fb.brif(ok, cont, &[], bad, &[]);
        self.fb.switch_to_block(bad);
        self.fb.mark_cold();
        let tail = self.exit_tail(self.an.sig_in(first));
        self.fb.jump(tail, &[word]);
        self.fb.switch_to_block(cont);
        self.begin(last);
        true
    }

    fn ext(&mut self, pc: usize, insn: &Insn) -> Result<(), String> {
        if let Some(slot) = self.fixed_slot(pc) {
            if self.fixed_copy(pc, insn, slot)? {
                return Ok(());
            }
        }
        if let Some(op) = L::jit_memory(insn) {
            if self.memory(pc, insn, op)? {
                return Ok(());
            }
        }
        if let Some(x) = L::jit_ext_words(insn) {
            if self.ext_words(pc, insn, x)? {
                return Ok(());
            }
        }
        match L::jit_ext(insn) {
            ExtJit::Deopt => self.exit(pc, EXIT_RESUME),
            ExtJit::Int32 { op, dst, x, y } => self.int32(pc, insn, op, dst, x as usize, y as usize)?,
            ExtJit::Equal { dst, x, y, negate, identity, alike, loose } => {
                self.equal(pc, insn, dst, x as usize, y as usize, negate, identity, alike, loose)?
            }
            ExtJit::Pass { reg, tags, writes } => self.pass(pc, insn, reg as usize, tags, writes)?,
            ExtJit::Clear { reg, poll } => self.clear(pc, insn, reg as usize, poll)?,
            ExtJit::Call { writes, branch } => self.ext_call(pc, insn, writes, branch)?,
            ExtJit::Store { reg, store } => self.ext_store(pc, insn, reg as usize, store)?,
            ExtJit::Leaf { writes, leaf } => self.ext_leaf(pc, insn, writes, leaf)?,
            ExtJit::State { writes } => self.ext_state(pc, insn, writes)?,
            ExtJit::LeafBranch { idle, writes, .. } if analyze::idles(idle, &self.kv) => {
                self.preserve_written(writes)?;
                self.keep_tags = true;
            }
            ExtJit::LeafBranch { writes, leaf, branch, idle: None } => self.ext_leaf_branch(pc, insn, writes, leaf, branch)?,
            ExtJit::LeafBranch { writes, leaf, branch, idle: Some((x, y)) } => {
                let (run, join) = (self.fb.create_block(), self.fb.create_block());
                self.before_leaf(insn, writes)?;
                let (x, y) = (self.tag(x as usize), self.tag(y as usize));
                let (x, y) = (self.is_tag(x, self.spec.num_tag), self.is_tag(y, self.spec.num_tag));
                let any = self.fb.binary(BinaryOp::Bor, x, y);
                self.fb.brif(any, join, &[], run, &[]);
                self.fb.switch_to_block(run);
                self.ext_leaf_branch(pc, insn, writes, leaf, branch)?;
                if !self.fb.is_filled() {
                    self.fb.jump(join, &[]);
                }
                self.fb.switch_to_block(join);
            }
            ExtJit::LeafRead { writes, leaf, read } => self.ext_leaf_read(pc, insn, writes, leaf, read)?,
            ExtJit::Own { dst, on, how, site, leaf } => self.ext_own(pc, insn, (dst as usize, on as usize), site as usize, how, leaf)?,
            ExtJit::Known { dst, k, stale } => self.ext_known(pc, insn, dst as usize, k as usize, stale)?,
            ExtJit::Int64 { op, dst, x, y } => {
                let (x, y) = (x as usize, y as usize);
                let y = (self.kind(x) == Kind::Int && self.kind(y) == Kind::Int).then(|| self.int_in(y, pc));
                self.int64(pc, insn, op, dst as usize, x, y)?
            }
            ExtJit::Int64K { op, dst, x, k } => {
                let y = analyze::int_const::<L>(&self.spec, &self.p.consts[k as usize]).filter(|_| self.kind(x as usize) == Kind::Int);
                let y = y.map(|y| self.i64c(y));
                self.int64(pc, insn, op, dst as usize, x as usize, y)?
            }
            ExtJit::ToNum { dst, src } => self.to_num(pc, insn, dst as usize, src as usize)?,
            ExtJit::Move { dst, src, deny, .. } => self.ext_move(pc, insn, dst as usize, src as usize, deny)?,
            ExtJit::I32 { op, dst, x, y, leaf } => self.i32_op(pc, insn, op, dst as usize, x as usize, y as usize, leaf)?,
        }
        Ok(())
    }

    /// A tag mismatch on a typed add, subtract or multiply can resume
    /// at the instruction itself. No store or release has run on that edge.
    /// Keep the successful path's payloads in SSA across the arithmetic
    /// chain instead of joining it with an opaque helper after every lane.
    /// Integer division and remainder still need their exception paths.
    fn arithmetic_join(
        &mut self,
        pc: usize,
        insn: &Insn,
        miss: Block,
        before: facts::Facts,
        slow: impl FnOnce(&mut Self) -> Result<(), String>,
    ) -> Result<(), String> {
        let simple = matches!(insn.op(), Some(
            Op::AddF32 | Op::SubF32 | Op::MulF32 | Op::DivF32 | Op::AddI32 | Op::SubI32 | Op::MulI32
        ));
        if !self.aot || !L::JIT_FACTS || self.outer.is_some() || !simple {
            return self.memory_join(miss, pc + insn.len as usize, before, slow);
        }
        let next = self.fb.create_block();
        self.fb.jump(next, &[]);
        self.fb.switch_to_block(miss);
        self.fb.mark_cold();
        self.exit(pc, EXIT_RESUME);
        self.guarded.push(pc as u32);
        self.fb.switch_to_block(next);
        Ok(())
    }

    /// Single precision throughout, including division. Mismatched tags and
    /// unboxed operands still use the language's full arithmetic semantics.
    fn f32_op(&mut self, pc: usize, insn: &Insn, op: Op) -> Result<(), String> {
        let Some(tag) = L::JIT_F32 else { return self.generic(pc, insn) };
        let (dst, x, y) = (insn.a(), insn.b(), insn.c());
        if self.var(x).is_some() || self.var(y).is_some() {
            return self.generic(pc, insn);
        }
        self.boxed(dst)?;
        let before = self.facts.clone();
        let miss = self.fb.create_block();
        let a = self.source(x, tag, MemKind::F32, miss);
        let b = self.source(y, tag, MemKind::F32, miss);
        let bop = match ArithOp::of(op).and_then(emit::float_op) {
            Some(bop) => bop,
            None => {
                // A dividend smaller than the divisor is the remainder.
                let (m, n) = (self.fb.unary(UnaryOp::Fabs, a), self.fb.unary(UnaryOp::Fabs, b));
                let smaller = self.fb.fcmp(FloatCC::Lt, m, n);
                self.guard_or(smaller, miss);
                self.memory_result(dst as u8, tag, MemKind::F32, a);
                let next = pc + insn.len as usize;
                self.memory_join(miss, next, before, |t| t.generic(pc, insn))?;
                self.keep_tags = true;
                return Ok(());
            }
        };
        let z = self.fb.binary(bop, a, b);
        self.memory_result(dst as u8, tag, MemKind::F32, z);
        self.arithmetic_join(pc, insn, miss, before, |t| t.generic(pc, insn))?;
        self.keep_tags = true;
        Ok(())
    }

    /// The `i32` payload of boxed register `r`.
    fn payload_i32(&mut self, r: usize) -> V {
        if let Some(v) = self.held(r, MemKind::I32) {
            return v;
        }
        let s = self.slots();
        self.fb.load(MemKind::I32, s, Self::roff(r) + PAYLOAD)
    }

    /// An [`ExtJit::I32`]: inline when both registers hold 32-bit integers, else the leaf, else
    /// the extension op's helper.
    #[allow(clippy::too_many_arguments)]
    fn i32_op(&mut self, pc: usize, insn: &Insn, op: I32Op, dst: usize, x: usize, y: usize, leaf: Option<super::ExtLeaf>) -> Result<(), String> {
        let Some(tag) = L::JIT_I32 else {
            return self.i32_slow(pc, insn, dst, leaf);
        };
        if self.var(x).is_some() || self.var(y).is_some() {
            return self.i32_slow(pc, insn, dst, leaf);
        }
        self.boxed(dst)?;
        let before = self.facts.clone();
        let miss = self.fb.create_block();
        let a = self.source(x, tag, MemKind::I32, miss);
        let b = self.source(y, tag, MemKind::I32, miss);
        let z = match op {
            I32Op::Div | I32Op::Rem | I32Op::DivUn | I32Op::RemUn => {
                let ok = emit::division_defined(&mut self.fb, a, b, matches!(op, I32Op::Div | I32Op::Rem));
                self.guard_or(ok, miss);
                let bop = match op {
                    I32Op::Div => BinaryOp::Sdiv,
                    I32Op::Rem => BinaryOp::Srem,
                    I32Op::DivUn => BinaryOp::Udiv,
                    _ => BinaryOp::Urem,
                };
                self.fb.binary(bop, a, b)
            }
            other => match int_binary(other) {
                Some(bop) => self.fb.binary(bop, a, b),
                None => self.fb.icmp(int_cc(other), a, b),
            },
        };
        self.memory_result(dst as u8, tag, MemKind::I32, z);
        self.arithmetic_join(pc, insn, miss, before, |t| t.i32_slow(pc, insn, dst, leaf))?;
        self.keep_tags = true;
        Ok(())
    }

    /// The slow path of an [`ExtJit::I32`]: its leaf, else the helper.
    fn i32_slow(&mut self, pc: usize, insn: &Insn, dst: usize, leaf: Option<super::ExtLeaf>) -> Result<(), String> {
        if !insn.is_ext() {
            return self.generic(pc, insn);
        }
        match leaf {
            Some(l) => self.ext_slow(pc, insn, Some((dst as u8, 1)), l),
            None => self.ext_call(pc, insn, Some((dst as u8, 1)), None),
        }
    }

    /// With `Lang::JIT_I32` and both `x` and `y` boxed: jump to `join` with `x cc y` (I32 0 / 1)
    /// when both hold 32-bit integers; the current block continues with every other case.
    fn i32_compare_split(&mut self, x: usize, y: usize, cc: IntCC, join: Block) {
        let Some(tag) = L::JIT_I32 else { return };
        if self.var(x).is_some() || self.var(y).is_some() {
            return;
        }
        let tx = self.tag(x);
        let ok_x = self.is_tag(tx, tag);
        let ty = self.tag(y);
        let ok_y = self.is_tag(ty, tag);
        let ok = self.fb.binary(BinaryOp::Band, ok_x, ok_y);
        let fast = self.fb.create_block();
        let other = self.fb.create_block();
        self.fb.brif(ok, fast, &[], other, &[]);
        self.fb.switch_to_block(fast);
        let (a, b) = (self.payload_i32(x), self.payload_i32(y));
        let z = self.fb.icmp(cc, a, b);
        self.fb.jump(join, &[z]);
        self.fb.switch_to_block(other);
    }

    /// [`Tr::i32_compare_split`] for two single-precision values.
    fn f32_compare_split(&mut self, x: usize, y: usize, cc: FloatCC, join: Block) {
        let Some(tag) = L::JIT_F32 else { return };
        if self.var(x).is_some() || self.var(y).is_some() {
            return;
        }
        let tx = self.tag(x);
        let ok_x = self.is_tag(tx, tag);
        let ty = self.tag(y);
        let ok_y = self.is_tag(ty, tag);
        let ok = self.fb.binary(BinaryOp::Band, ok_x, ok_y);
        let fast = self.fb.create_block();
        let other = self.fb.create_block();
        self.fb.brif(ok, fast, &[], other, &[]);
        self.fb.switch_to_block(fast);
        let s = self.slots();
        let [a, b] = [x, y].map(|r| match self.held(r, MemKind::F32) {
            Some(v) => v,
            None => self.fb.load(MemKind::F32, s, Self::roff(r) + PAYLOAD),
        });
        let z = self.fb.fcmp(cc, a, b);
        self.fb.jump(join, &[z]);
        self.fb.switch_to_block(other);
    }

    /// With `Lang::JIT_EQ`, for a `JumpIfEq` / `JumpIfNe` (`op`) of two boxed registers: jump to
    /// `join` with the condition (I32 0 / 1) when the tags decide it; the current block continues
    /// with the pairs they do not.
    fn eq_by_tags_split(&mut self, x: usize, y: usize, op: Op, join: Block) {
        let both_boxed = self.kind(x) == Kind::Boxed && self.kind(y) == Kind::Boxed;
        let (Some(eq), true, Op::JumpIfEq | Op::JumpIfNe) = (L::JIT_EQ, both_boxed, op) else { return };
        let decided = self.fb.create_block();
        let e = self.fb.append_block_param(decided, Type::I32);
        let helper = self.fb.create_block();
        self.equal_by_tags(x, y, eq, decided, helper);
        self.fb.switch_to_block(decided);
        let t = if op == Op::JumpIfNe {
            let one = self.i32c(1);
            self.fb.binary(BinaryOp::Bxor, e, one)
        } else {
            e
        };
        self.fb.jump(join, &[t]);
        self.fb.switch_to_block(helper);
        self.fb.mark_cold();
    }

    /// An [`ExtJit::Int64`]: inline for two unboxed integers, else the extension op's helper.
    fn int64(&mut self, pc: usize, insn: &Insn, op: super::Int64Op, dst: usize, x: usize, y: Option<V>) -> Result<(), String> {
        use super::Int64Op;
        let Some(yv) = y else { return self.ext_call_into(pc, insn, dst) };
        let xv = self.int_in(x, pc);
        let bop = match op {
            Int64Op::And => BinaryOp::Band,
            Int64Op::Or => BinaryOp::Bor,
            Int64Op::Xor => BinaryOp::Bxor,
            Int64Op::Shl => BinaryOp::Ishl,
            Int64Op::Shr => BinaryOp::Sshr,
            Int64Op::Narrow(w) => {
                let z = narrow64(&mut self.fb, xv, w);
                return self.store_int(dst, z);
            }
        };
        if !matches!(op, Int64Op::Shl | Int64Op::Shr) {
            let z = self.fb.binary(bop, xv, yv);
            return self.store_int(dst, z);
        }
        let ok = emit::shift_count_in_range(&mut self.fb, Type::I64, yv);
        let fast = self.fb.create_block();
        let slow = self.fb.create_block();
        let join = self.fb.create_block();
        self.fb.brif(ok, fast, &[], slow, &[]);
        self.fb.switch_to_block(fast);
        let z = self.fb.binary(bop, xv, yv);
        self.store_int(dst, z)?;
        self.fb.jump(join, &[]);
        self.fb.switch_to_block(slow);
        self.fb.mark_cold();
        self.ext_call_into(pc, insn, dst)?;
        if !self.fb.is_filled() {
            self.fb.jump(join, &[]);
        }
        self.fb.switch_to_block(join);
        Ok(())
    }

    /// An [`ExtJit::Move`]: a move unless the source's tag is denied, else the extension op's helper.
    fn ext_move(&mut self, pc: usize, insn: &Insn, dst: usize, src: usize, deny: u64) -> Result<(), String> {
        if let Some(var) = self.var(src) {
            let k = self.kind(src);
            let t = match k {
                Kind::Num => self.spec.num_tag,
                Kind::Int => self.int_tag(),
                _ => <L::Value as VmValue>::BOOL_TAG,
            };
            if deny >> t & 1 != 0 {
                self.sync(src);
                return self.ext_call_into(pc, insn, dst);
            }
            let v = self.fb.use_var(var);
            return self.store_kind(dst, k, v);
        }
        self.boxed(dst)?;
        if self.an.move_init[self.cur] {
            self.move_boxed(dst, Src::Reg(src), pc, Fallback::Move(dst, src));
            return Ok(());
        }
        let fast = self.fb.create_block();
        let slow = self.fb.create_block();
        let join = self.fb.create_block();
        let t = self.tag(src);
        let bad = self.in_mask(deny, t);
        self.fb.brif(bad, slow, &[], fast, &[]);
        self.fb.switch_to_block(fast);
        self.move_boxed(dst, Src::Reg(src), pc, Fallback::Move(dst, src));
        if !self.fb.is_filled() {
            self.fb.jump(join, &[]);
        }
        self.fb.switch_to_block(slow);
        self.fb.mark_cold();
        self.ext_call_into(pc, insn, dst)?;
        if !self.fb.is_filled() {
            self.fb.jump(join, &[]);
        }
        self.fb.switch_to_block(join);
        Ok(())
    }

    fn promote_single(&mut self, src: usize) -> V {
        let f = self.held(src, MemKind::F32).unwrap_or_else(|| {
            let slots = self.slots();
            self.fb.load(MemKind::F32, slots, Self::roff(src) + PAYLOAD)
        });
        self.fb.convert(ConvOp::Promote, Type::F64, f)
    }

    /// An [`ExtJit::ToNum`]. Only an explicit float conversion accepts
    /// singles. Retain the unboxed result across mixed-precision joins.
    fn to_num(&mut self, pc: usize, insn: &Insn, dst: usize, src: usize) -> Result<(), String> {
        match self.kind(src) {
            Kind::Num | Kind::Int => {
                let v = self.num_in(src, pc);
                return self.store_num(dst, v);
            }
            Kind::Bool => return self.ext_call_into(pc, insn, dst),
            _ => {}
        }
        let single = L::JIT_F32.filter(|_| matches!(
            L::jit_scalar(insn), Some(super::ScalarOp::FloatConvert { to_double: true })
        ));
        if L::JIT_FACTS && single.is_some() && self.facts.tags[src] == single {
            let v = self.promote_single(src);
            return self.store_num(dst, v);
        }
        let t = self.tag(src);
        let is_num = self.is_tag(t, self.spec.num_tag);
        let is_int = self.is_tag(t, self.int_tag());
        let num = self.fb.create_block();
        let other = self.fb.create_block();
        let int = self.fb.create_block();
        let slow = self.fb.create_block();
        let join = self.fb.create_block();
        if let Some(tag) = single {
            let single = self.is_tag(t, tag);
            let (promote, rest) = (self.fb.create_block(), self.fb.create_block());
            self.fb.brif(single, promote, &[], rest, &[]);
            self.fb.switch_to_block(promote);
            let v = self.promote_single(src);
            self.store_num(dst, v)?;
            self.fb.jump(join, &[]);
            self.fb.switch_to_block(rest);
        }
        self.fb.brif(is_num, num, &[], other, &[]);
        self.fb.switch_to_block(num);
        let v = self.payload_f64(src);
        self.store_num(dst, v)?;
        self.fb.jump(join, &[]);
        self.fb.switch_to_block(other);
        let not_int = match L::JIT_I32 {
            Some(_) => self.fb.create_block(),
            None => slow,
        };
        self.fb.brif(is_int, int, &[], not_int, &[]);
        self.fb.switch_to_block(int);
        let i = self.payload_i64(src);
        let v = self.fb.convert(ConvOp::FromSint, Type::F64, i);
        self.store_num(dst, v)?;
        self.fb.jump(join, &[]);
        if let Some(it) = L::JIT_I32 {
            self.fb.switch_to_block(not_int);
            let is_i32 = self.is_tag(t, it);
            let i32b = self.fb.create_block();
            self.fb.brif(is_i32, i32b, &[], slow, &[]);
            self.fb.switch_to_block(i32b);
            let i = self.payload_i32(src);
            let v = self.fb.convert(ConvOp::FromSint, Type::F64, i);
            self.store_num(dst, v)?;
            self.fb.jump(join, &[]);
        }
        self.fb.switch_to_block(slow);
        self.fb.mark_cold();
        self.ext_call_into(pc, insn, dst)?;
        if !self.fb.is_filled() {
            self.fb.jump(join, &[]);
        }
        self.fb.switch_to_block(join);
        Ok(())
    }

    /// An [`ExtJit::Equal`] of two boxed registers inline (see there), else the helper.
    #[allow(clippy::too_many_arguments)]
    fn equal(
        &mut self, pc: usize, insn: &Insn, dst: u8, x: usize, y: usize, negate: bool, identity: u64, alike: u64,
        loose: Option<&'static Switch>,
    ) -> Result<(), String> {
        let unboxed = |t: &Self, r: usize| match (t.var(r), t.kind(r)) {
            (Some(v), k @ (Kind::Num | Kind::Bool)) => Ok(Some((k, v))),
            (Some(_), _) => Err(()),
            (None, _) => Ok(None),
        };
        let (Ok(ux), Ok(uy)) = (unboxed(self, x), unboxed(self, y)) else {
            return self.ext_call_into(pc, insn, dst as usize);
        };
        if self.brief && (ux.is_none() || uy.is_none()) {
            return self.ext_call_into(pc, insn, dst as usize);
        }
        let num_ok = identity >> self.spec.num_tag & 1 != 0;
        if !num_ok && [ux, uy].iter().any(|u| matches!(u, Some((Kind::Num, _)))) {
            return self.ext_call_into(pc, insn, dst as usize);
        }
        let done = self.fb.create_block();
        let e = self.fb.append_block_param(done, Type::I32);
        let slow = self.fb.create_block();
        let join = self.fb.create_block();
        let bool_tag = <L::Value as VmValue>::BOOL_TAG;
        match (ux, uy) {
            (None, None) => self.equal_boxed(x, y, identity, alike, loose, done, slow),
            (Some((kx, vx)), Some((ky, vy))) if kx == ky => {
                let (a, b) = (self.fb.use_var(vx), self.fb.use_var(vy));
                let r = if kx == Kind::Num { self.fb.fcmp(FloatCC::Eq, a, b) } else { self.fb.icmp(IntCC::Eq, a, b) };
                self.fb.jump(done, &[r]);
            }
            (Some((k, v)), None) | (None, Some((k, v))) => {
                // An unboxed operand against a boxed one: the same kind compares here, a
                // value of the `alike` set differs, anything else is the helper's.
                let o = if ux.is_some() { y } else { x };
                let want = if k == Kind::Num { self.spec.num_tag } else { bool_tag };
                if alike >> want & 1 != 0 || identity >> want & 1 == 0 {
                    return self.ext_call_into(pc, insn, dst as usize);
                }
                let t = self.tag(o);
                let same = self.is_tag(t, want);
                let cmp = self.fb.create_block();
                let other = self.fb.create_block();
                self.fb.brif(same, cmp, &[], other, &[]);
                self.fb.switch_to_block(cmp);
                let a = self.fb.use_var(v);
                let r = if k == Kind::Num {
                    let b = self.payload_f64(o);
                    self.fb.fcmp(FloatCC::Eq, a, b)
                } else {
                    let s = self.slots();
                    let b = self.fb.load(MemKind::I32U8, s, Self::roff(o) + Self::BOOL);
                    self.fb.icmp(IntCC::Eq, a, b)
                };
                self.fb.jump(done, &[r]);
                self.fb.switch_to_block(other);
                let al = self.in_mask(alike, t);
                let unlike = self.fb.create_block();
                self.fb.brif(al, unlike, &[], slow, &[]);
                self.fb.switch_to_block(unlike);
                self.unlike(loose, done, slow);
            }
            _ => self.fb.jump(slow, &[]),
        }

        self.fb.switch_to_block(done);
        let v = if negate {
            let one = self.i32c(1);
            self.fb.binary(BinaryOp::Bxor, e, one)
        } else {
            e
        };
        self.store_bool(dst as usize, v)?;
        self.fb.jump(join, &[]);

        self.fb.switch_to_block(slow);
        self.fb.mark_cold();
        self.ext_call_into(pc, insn, dst as usize)?;
        if !self.fb.is_filled() {
            self.fb.jump(join, &[]);
        }
        self.fb.switch_to_block(join);
        Ok(())
    }

    /// [`Tr::equal`] of two boxed registers: the result to `done`, undecided pairs to `slow`.
    #[allow(clippy::too_many_arguments)]
    fn equal_boxed(&mut self, x: usize, y: usize, identity: u64, alike: u64, loose: Option<&'static Switch>, done: Block, slow: Block) {
        let alike_b = self.fb.create_block();
        let rest = self.fb.create_block();
        let cmp = self.fb.create_block();
        let tx = self.tag(x);
        let ty = self.tag(y);
        let ax = self.in_mask(alike, tx);
        let ay = self.in_mask(alike, ty);
        let any = self.fb.binary(BinaryOp::Bor, ax, ay);
        self.fb.brif(any, alike_b, &[], rest, &[]);

        self.fb.switch_to_block(alike_b);
        let both = self.fb.binary(BinaryOp::Band, ax, ay);
        let one = self.i32c(1);
        let unlike = self.fb.create_block();
        self.fb.brif(both, done, &[one], unlike, &[]);
        self.fb.switch_to_block(unlike);
        self.unlike(loose, done, slow);

        self.fb.switch_to_block(rest);
        let same = self.fb.icmp(IntCC::Eq, tx, ty);
        let idt = self.in_mask(identity, tx);
        let ok = self.fb.binary(BinaryOp::Band, same, idt);
        self.fb.brif(ok, cmp, &[], slow, &[]);

        self.fb.switch_to_block(cmp);
        self.equal_payloads(x, y, tx, done);
    }

    /// A pair of an `alike` value and another of an [`ExtJit::Equal`]: unequal, unless `loose`
    /// says other values may equal the alike ones now.
    fn unlike(&mut self, loose: Option<&'static Switch>, done: Block, slow: Block) {
        let zero = self.i32c(0);
        match loose {
            Some(switch) => {
                let strict = self.is_off(switch);
                self.fb.brif(strict, done, &[zero], slow, &[]);
            }
            None => self.fb.jump(done, &[zero]),
        }
    }

    /// Take for given that `switch` is off, if that can be: the flag for all that the unit does.
    fn take_off(&self, switch: &'static Switch) -> Option<crate::heap::Flag> {
        let flag = self.unit.given.flag().filter(|_| !self.aot && switch.off().holds())?;
        switch.off().carry(flag);
        Some(flag.clone())
    }

    /// Whether `switch` is off.
    pub(super) fn is_off(&mut self, switch: &'static Switch) -> V {
        if let Some(flag) = self.take_off(switch) {
            let at = self.ptrc(flag.at() as i64);
            return super::steady_holds(&mut self.fb, at);
        }
        let at = self.static_addr(switch.off().at() as usize);
        let is = self.fb.load(MemKind::I32, at, 0);
        let one = self.i32c(1);
        self.fb.icmp(IntCC::Eq, is, one)
    }

    /// `Lang::equals` of two boxed registers where their tags decide it ([`EqSpec`]): the
    /// result to `done`, every other pair to `slow`.
    fn equal_by_tags(&mut self, x: usize, y: usize, eq: super::EqSpec, done: Block, slow: Block) {
        let same_b = self.fb.create_block();
        let differ = self.fb.create_block();
        let unit_b = self.fb.create_block();
        let rest = self.fb.create_block();
        let cmp = self.fb.create_block();
        let never = self.fb.create_block();
        let tx = self.tag(x);
        let ty = self.tag(y);
        let same = self.fb.icmp(IntCC::Eq, tx, ty);
        self.fb.brif(same, same_b, &[], differ, &[]);

        self.fb.switch_to_block(differ);
        let dx = self.in_mask(eq.distinct, tx);
        let dy = self.in_mask(eq.distinct, ty);
        let any = self.fb.binary(BinaryOp::Bor, dx, dy);
        self.fb.brif(any, never, &[], slow, &[]);
        self.fb.switch_to_block(never);
        let no = self.i32c(0);
        self.fb.jump(done, &[no]);

        self.fb.switch_to_block(same_b);
        let unit = self.in_mask(eq.unit, tx);
        self.fb.brif(unit, unit_b, &[], rest, &[]);
        self.fb.switch_to_block(unit_b);
        let yes = self.i32c(1);
        self.fb.jump(done, &[yes]);

        self.fb.switch_to_block(rest);
        let idt = self.in_mask(eq.identity, tx);
        let other = match eq.sized {
            Some(_) => self.fb.create_block(),
            None => slow,
        };
        self.fb.brif(idt, cmp, &[], other, &[]);
        self.fb.switch_to_block(cmp);
        self.equal_payloads(x, y, tx, done);
        if let Some(sized) = eq.sized {
            // Same handle: equal. Different lengths: unequal. Anything else compares contents.
            self.fb.switch_to_block(other);
            let is = self.in_mask(sized.tags, tx);
            let by_len = self.fb.create_block();
            self.fb.brif(is, by_len, &[], slow, &[]);
            self.fb.switch_to_block(by_len);
            // Each pointer is behind a check of its own tag (see `word_equal`).
            let own = self.in_mask(sized.tags, ty);
            self.guard_or(own, slow);
            let s = self.slots();
            let px = self.fb.load(PTR_MEM, s, Self::roff(x) + PAYLOAD);
            let py = self.fb.load(PTR_MEM, s, Self::roff(y) + PAYLOAD);
            let same = self.fb.icmp(IntCC::Eq, px, py);
            let lens = self.fb.create_block();
            let yes = self.i32c(1);
            self.fb.brif(same, done, &[yes], lens, &[]);
            self.fb.switch_to_block(lens);
            let lx = self.fb.load(MemKind::I32, px, sized.len);
            let ly = self.fb.load(MemKind::I32, py, sized.len);
            let differ = self.fb.icmp(IntCC::Ne, lx, ly);
            let no = self.i32c(0);
            match sized.eq {
                Some(eq) => {
                    let bytes = self.fb.create_block();
                    self.fb.brif(differ, done, &[no], bytes, &[]);
                    self.fb.switch_to_block(bytes);
                    self.apart_by_hash(px, py, sized, done);
                    let f = self.helper(eq as usize, &[PTR, PTR], Some(Type::I32));
                    self.fb.func.set_func_effects(f, lumen_codegen::CallEffects::reads(AliasSet::of(AliasClass::HEAP)));
                    let r = self.fb.call_fn(f, &[px, py])[0];
                    self.fb.jump(done, &[r]);
                }
                None => self.fb.brif(differ, done, &[no], slow, &[]),
            }
        }
    }

    /// To `done` with 0 where the hashes kept with the values at `px` and `py` tell them apart.
    pub(super) fn apart_by_hash(&mut self, px: V, py: V, sized: super::SizedEq, done: Block) {
        let Some((at, least)) = sized.hash else { return };
        let (hx, hy) = (self.fb.load(MemKind::I32, px, at), self.fb.load(MemKind::I32, py, at));
        let least = self.i32c(i64::from(least));
        let (kx, ky) = (self.fb.icmp(IntCC::Uge, hx, least), self.fb.icmp(IntCC::Uge, hy, least));
        let known = self.fb.binary(BinaryOp::Band, kx, ky);
        let differ = self.fb.icmp(IntCC::Ne, hx, hy);
        let apart = self.fb.binary(BinaryOp::Band, known, differ);
        let (no, rest) = (self.i32c(0), self.fb.create_block());
        self.fb.brif(apart, done, &[no], rest, &[]);
        self.fb.switch_to_block(rest);
    }

    /// Whether boxed registers `x` and `y`, both of tag `tx` (one compared by payload), hold
    /// equal payloads: to `done`.
    fn equal_payloads(&mut self, x: usize, y: usize, tx: V, done: Block) {
        let num_b = self.fb.create_block();
        let other = self.fb.create_block();
        let bool_b = self.fb.create_block();
        let word_b = self.fb.create_block();
        let isn = self.is_tag(tx, self.spec.num_tag);
        self.fb.brif(isn, num_b, &[], other, &[]);
        self.fb.switch_to_block(num_b);
        let (fx, fy) = (self.payload_f64(x), self.payload_f64(y));
        let r = self.fb.fcmp(FloatCC::Eq, fx, fy);
        self.fb.jump(done, &[r]);

        self.fb.switch_to_block(other);
        let isb = self.is_tag(tx, <L::Value as VmValue>::BOOL_TAG);
        self.fb.brif(isb, bool_b, &[], word_b, &[]);
        self.fb.switch_to_block(bool_b);
        let s = self.slots();
        let bx = self.fb.load(MemKind::I32U8, s, Self::roff(x) + Self::BOOL);
        let by = self.fb.load(MemKind::I32U8, s, Self::roff(y) + Self::BOOL);
        let r = self.fb.icmp(IntCC::Eq, bx, by);
        self.fb.jump(done, &[r]);
        self.fb.switch_to_block(word_b);
        // On 32-bit hosts a handle's payload is pointer-wide (the rest is padding); integers
        // keep all 64 bits.
        if HANDLE_AS_I64 != MemKind::I64 {
            if let Some(it) = self.spec.int_tag {
                let int_b = self.fb.create_block();
                let handle_b = self.fb.create_block();
                let isi = self.is_tag(tx, it);
                self.fb.brif(isi, int_b, &[], handle_b, &[]);
                self.fb.switch_to_block(int_b);
                self.payload_eq(x, y, MemKind::I64, done);
                self.fb.switch_to_block(handle_b);
            }
        }
        self.payload_eq(x, y, HANDLE_AS_I64, done);
    }

    fn payload_eq(&mut self, x: usize, y: usize, mk: MemKind, done: Block) {
        let s = self.slots();
        let wx = self.fb.load(mk, s, Self::roff(x) + PAYLOAD);
        let wy = self.fb.load(mk, s, Self::roff(y) + PAYLOAD);
        let r = self.fb.icmp(IntCC::Eq, wx, wy);
        self.fb.jump(done, &[r]);
    }

    /// The extension is a no-op, but the outgoing definition of a live
    /// register can have a different representation after a control-flow
    /// join. Carry each incoming value into its outgoing representation.
    fn preserve_written(&mut self, writes: Option<(u8, u8)>) -> Result<(), String> {
        if let Some((first, count)) = writes {
            for r in first as usize..(first as usize + count as usize).min(self.n()) {
                let kind = self.an.kind_in(self.cur, r);
                if kind != self.def_kind(r) {
                    if let Some(var) = self.var_of(r, kind) {
                        let v = self.fb.use_var(var);
                        self.store_as(r, kind, v)?;
                    } else {
                        self.boxed(r)?;
                    }
                }
            }
        }
        Ok(())
    }

    /// An [`ExtJit::Pass`]: nothing when `R(reg)`'s tag is in `tags`, else the helper.
    fn pass(&mut self, pc: usize, insn: &Insn, reg: usize, tags: u64, writes: Option<(u8, u8)>) -> Result<(), String> {
        let written = writes.map_or(0..0, |(f, c)| f as usize..(f as usize + c as usize).min(self.n()));
        match self.var(reg) {
            Some(_) => {
                let t = match self.kind(reg) {
                    Kind::Num => self.spec.num_tag,
                    Kind::Int => self.int_tag(),
                    _ => <L::Value as VmValue>::BOOL_TAG,
                };
                if tags >> t & 1 != 0 {
                    return self.preserve_written(writes);
                }
                self.ext_call(pc, insn, writes, None)
            }
            None => {
                for r in written {
                    self.sync(r);
                }
                let slow = self.fb.create_block();
                let join = self.fb.create_block();
                let t = self.tag(reg);
                let ok = self.in_mask(tags, t);
                self.fb.brif(ok, join, &[], slow, &[]);
                self.fb.switch_to_block(slow);
                self.fb.mark_cold();
                self.ext_call(pc, insn, writes, None)?;
                if !self.fb.is_filled() {
                    self.fb.jump(join, &[]);
                }
                self.fb.switch_to_block(join);
                Ok(())
            }
        }
    }

    /// An [`ExtJit::Clear`]: nil stored over a trivial value or a counted handle with a
    /// reference left (released inline), else the helper.
    fn clear(&mut self, pc: usize, insn: &Insn, reg: usize, poll: Option<unsafe extern "C" fn() -> u32>) -> Result<(), String> {
        self.boxed(reg)?;
        let join = self.fb.create_block();
        let slow = self.fb.create_block();
        let done = self.fb.create_block();
        if self.var(reg).is_some() && !self.an.dirty[self.cur].contains(reg) {
            self.fb.jump(done, &[]);
            return self.clear_tail(pc, insn, reg, poll, join, slow, done);
        }
        let t = self.tag(reg);
        let triv = self.in_mask(self.spec.trivial, t);
        match self.spec.rc {
            Some(rc) => {
                let other = self.fb.create_block();
                self.fb.brif(triv, done, &[], other, &[]);
                self.fb.switch_to_block(other);
                let is_rc = self.in_mask(rc.tags, t);
                self.guard_or(is_rc, slow);
                let s = self.slots();
                let ptr = self.fb.load(PTR_MEM, s, Self::roff(reg) + PAYLOAD);
                let (mk, ty) = if rc.wide { (MemKind::I64, Type::I64) } else { (MemKind::I32, Type::I32) };
                let n = self.fb.load_with(mk, ptr, rc.offset, MemFlags::new(RC_CLASS));
                let one = self.fb.iconst(ty, 1);
                let last = if rc.sticky {
                    let two = self.fb.iconst(ty, 2);
                    let m = self.fb.binary(BinaryOp::Isub, n, two);
                    let span = self.fb.iconst(ty, -3);
                    self.fb.icmp(IntCC::Uge, m, span)
                } else {
                    self.fb.icmp(IntCC::Ule, n, one)
                };
                let dec = self.fb.create_block();
                self.fb.brif(last, slow, &[], dec, &[]);
                self.fb.switch_to_block(dec);
                let n1 = self.fb.binary(BinaryOp::Isub, n, one);
                self.fb.store_with(mk, ptr, n1, rc.offset, MemFlags::new(RC_CLASS));
                self.fb.jump(done, &[]);
            }
            None => self.fb.brif(triv, done, &[], slow, &[]),
        }
        self.clear_tail(pc, insn, reg, poll, join, slow, done)
    }

    #[allow(clippy::too_many_arguments)]
    fn clear_tail(
        &mut self,
        pc: usize,
        insn: &Insn,
        reg: usize,
        poll: Option<unsafe extern "C" fn() -> u32>,
        join: Block,
        slow: Block,
        done: Block,
    ) -> Result<(), String> {
        self.fb.switch_to_block(done);
        self.store_tag(reg, self.spec.nil_tag);
        match poll {
            Some(f) => {
                let f = self.helper(f as usize, &[], Some(Type::I32));
                let st = self.fb.call_fn(f, &[])[0];
                let zero = self.i32c(0);
                let quiet = self.fb.icmp(IntCC::Eq, st, zero);
                self.fb.brif(quiet, join, &[], slow, &[]);
            }
            None => self.fb.jump(join, &[]),
        }
        self.fb.switch_to_block(slow);
        self.fb.mark_cold();
        self.ext_call(pc, insn, Some((reg as u8, 1)), None)?;
        if !self.fb.is_filled() {
            self.fb.jump(join, &[]);
        }
        self.fb.switch_to_block(join);
        Ok(())
    }

    /// An [`ExtJit::Int32`]: inline for two numbers, else the extension op's helper.
    fn int32(&mut self, pc: usize, insn: &Insn, op: Int32Op, dst: u8, x: usize, y: usize) -> Result<(), String> {
        if self.unboxed_other(x) || self.unboxed_other(y) {
            return self.ext_call_into(pc, insn, dst as usize);
        }
        let (fast, slow) = self.num_pair_split(x, y);
        let join = self.fb.create_block();
        self.fb.switch_to_block(fast);
        let (xi, yi) = (self.int32_unguarded(x), self.int32_unguarded(y));
        let zi = self.fb.binary(emit::bits_op(op), xi, yi);
        if self.spec.num_ints {
            let ext = if op == Int32Op::UShr { ConvOp::Uext } else { ConvOp::Sext };
            let z = self.fb.convert(ext, Type::I64, zi);
            self.store_int(dst as usize, z)?;
        } else {
            let conv = if op == Int32Op::UShr { ConvOp::FromUint } else { ConvOp::FromSint };
            let z = self.fb.convert(conv, Type::F64, zi);
            self.store_num(dst as usize, z)?;
        }
        self.fb.jump(join, &[]);
        self.fb.switch_to_block(slow);
        self.fb.mark_cold();
        self.ext_call_into(pc, insn, dst as usize)?;
        if !self.fb.is_filled() {
            self.fb.jump(join, &[]);
        }
        self.fb.switch_to_block(join);
        Ok(())
    }

    /// ToInt32 of a register known (on this path) to hold a number.
    fn int32_unguarded(&mut self, r: usize) -> V {
        match self.var(r) {
            Some(v) if self.kind(r) == Kind::Int => {
                let i = self.int_val(r, v);
                self.fb.convert(ConvOp::Wrap, Type::I32, i)
            }
            _ => {
                let f = self.num_unguarded(r);
                emit::to_int32(&mut self.fb, f)
            }
        }
    }

    /// [`Tr::ext_call`] of an op writing only `R(dst)`, which may be unboxed: the op's contract
    /// makes its result a value of the register's kind, read back into its variable.
    fn ext_call_into(&mut self, pc: usize, insn: &Insn, dst: usize) -> Result<(), String> {
        let kind = self.def_kind(dst);
        let Some(var) = self.var_of(dst, kind) else {
            return self.ext_call(pc, insn, Some((dst as u8, 1)), None);
        };
        self.ext_call(pc, insn, None, None)?;
        if self.fb.is_filled() {
            return Ok(());
        }
        let v = match kind {
            Kind::Num => self.payload_f64(dst),
            Kind::Int if self.spec.num_ints => {
                let f = self.payload_f64(dst);
                self.fb.convert(ConvOp::ToSintSat, Type::I64, f)
            }
            Kind::Int => self.payload_i64(dst),
            Kind::Bool => {
                let s = self.slots();
                self.fb.load(MemKind::I32U8, s, Self::roff(dst) + Self::BOOL)
            }
            k => return Err(format!("register {dst}: an extension result into {k:?}")),
        };
        self.fb.def_var(var, v);
        Ok(())
    }

    /// An [`ExtJit::Leaf`]: the language's leaf, else the op's helper.
    fn ext_leaf(&mut self, pc: usize, insn: &Insn, writes: Option<(u8, u8)>, leaf: super::ExtLeaf) -> Result<(), String> {
        if let Some(op) = L::jit_scalar(insn) {
            return self.scalar_leaf(pc, insn, writes, leaf, op);
        }
        if L::JIT_SEQUENCE.and_then(|s| (s.start)(insn)).is_some() {
            let ways = self.sequence_start(insn, writes)?;
            if let Some((slow, _)) = ways {
                self.fb.switch_to_block(slow);
                self.fb.mark_cold();
            }
            let borrowed = std::mem::take(&mut self.borrowed);
            self.promote(borrowed);
            self.ext_leaf_branch(pc, insn, writes, leaf, None)?;
            if borrowed != 0 && !self.fb.is_filled() {
                self.drop_reg(borrowed.trailing_zeros() as usize);
            }
            self.borrowed = borrowed;
            if let Some((_, join)) = ways {
                if !self.fb.is_filled() {
                    self.fb.jump(join, &[]);
                }
                self.fb.switch_to_block(join);
            }
            return Ok(());
        }
        self.ext_leaf_branch(pc, insn, writes, leaf, None)
    }

    /// The start of a loop over a sequence by index ([`super::SequenceSpec::start`]), if `insn` is
    /// one: the block to make any other iterator in, and the one to go on in.
    fn sequence_start(&mut self, insn: &Insn, writes: Option<(u8, u8)>) -> Result<Option<(Block, Block)>, String> {
        let (Some(seq), Some(_), false) = (L::JIT_SEQUENCE, self.spec.rc, self.aot) else { return Ok(None) };
        let Some(host) = self.host else { return Ok(None) };
        let Some((dst, src)) = (seq.start)(insn).map(|(d, s)| (d as usize, s as usize)) else { return Ok(None) };
        self.before_leaf(insn, writes)?;
        let slow = self.fb.create_block();
        let on = self.slot_addr(src);
        if (seq.steps)(&mut self.fb, host, &mut self.pins, on, slow).is_none() {
            return Ok(None);
        }
        // The sequence of the last loop is most often the same one again.
        let s = self.slots();
        let (to, from) = (self.tag(dst), self.tag(src));
        let alike = self.fb.icmp(IntCC::Eq, to, from);
        let tagged = self.fb.load(MemKind::I64, s, Self::roff(src));
        let new = self.fb.load(PTR_MEM, s, Self::roff(src) + PAYLOAD);
        let old = self.fb.load(PTR_MEM, s, Self::roff(dst) + PAYLOAD);
        let same = self.fb.icmp(IntCC::Eq, new, old);
        let same = self.fb.binary(BinaryOp::Band, alike, same);
        let (other, put, join) = (self.fb.create_block(), self.fb.create_block(), self.fb.create_block());
        self.fb.brif(same, put, &[], other, &[]);
        self.fb.switch_to_block(other);
        self.rc_inc_ptr(new);
        self.drop_reg(dst);
        self.fb.jump(put, &[]);
        self.fb.switch_to_block(put);
        // Stored either way: what reads the register next is then known to find this sequence.
        let s = self.slots();
        self.fb.store(MemKind::I64, s, tagged, Self::roff(dst));
        self.fb.store(PTR_MEM, s, new, Self::roff(dst) + PAYLOAD);
        let first = self.fb.f64const(0.0);
        self.store_num(dst + 1, first)?;
        self.fb.jump(join, &[]);
        Ok(Some((slow, join)))
    }

    /// An [`ExtJit::LeafRead`]: the inline read, else the leaf, else the helper.
    fn ext_leaf_read(&mut self, pc: usize, insn: &Insn, writes: Option<(u8, u8)>, leaf: super::ExtLeaf, read: super::ExtRead) -> Result<(), String> {
        if self.aot {
            return self.ext_leaf_branch(pc, insn, writes, leaf, None);
        }
        let slow = self.fb.create_block();
        let proto = self.p.at().cast();
        let at = read.slot.and_then(|f| f(&mut self.fb, self.lang, proto, pc, slow));
        let w = match at {
            Some(_) => None,
            None => match (read.get)(&mut self.fb, self.lang, proto, pc, slow) {
                Some(w) => Some(w),
                None => return self.ext_leaf_branch(pc, insn, writes, leaf, None),
            },
        };
        let join = self.fb.create_block();
        if let Some((first, count)) = writes {
            let mut regs = Vec::new();
            for r in first as usize..(first as usize + count as usize).min(self.n()) {
                self.boxed(r)?;
                if r != read.reg as usize {
                    regs.push(r);
                }
            }
            self.drop_regs(&regs, true);
        }
        match (at, w) {
            (Some(at), _) => self.value_to(read.reg as usize, at, read.slot_flags, slow, join),
            (None, Some(w)) => self.word_to(read.reg as usize, w, read.words, slow, join)?,
            (None, None) => unreachable!("an inline read has an address or a word"),
        }
        self.fb.switch_to_block(slow);
        self.fb.mark_cold();
        self.ext_leaf_branch(pc, insn, writes, leaf, None)?;
        if !self.fb.is_filled() {
            self.fb.jump(join, &[]);
        }
        self.fb.switch_to_block(join);
        Ok(())
    }

    /// An [`ExtJit::Known`]: the constant, else the extension op's helper.
    fn ext_known(&mut self, pc: usize, insn: &Insn, dst: usize, k: usize, stale: usize) -> Result<(), String> {
        if self.aot || L::is_nil(&self.p.consts[k]) {
            return self.ext_call_into(pc, insn, dst);
        }
        self.boxed(dst)?;
        let (slow, join) = (self.fb.create_block(), self.fb.create_block());
        let flag = self.fb.load(MemKind::I32U8, self.lang, stale as i32);
        let zero = self.i32c(0);
        let known = self.fb.icmp(IntCC::Eq, flag, zero);
        self.guard_or(known, slow);
        let at = self.ptrc(std::ptr::from_ref(&self.p.consts[k]) as i64);
        self.value_to(dst, at, MemFlags::new(super::HEAP), slow, join);
        self.fb.switch_to_block(slow);
        self.fb.mark_cold();
        self.ext_call_into(pc, insn, dst)?;
        if !self.fb.is_filled() {
            self.fb.jump(join, &[]);
        }
        self.fb.switch_to_block(join);
        Ok(())
    }

    /// An [`ExtJit::Own`]: the entry that the cache of the site finds, else the leaf, else the helper.
    fn ext_own(&mut self, pc: usize, insn: &Insn, (dst, on): (usize, usize), site: usize, how: super::OwnUse, leaf: super::ExtLeaf) -> Result<(), String> {
        let (writes, store) = (Some((dst as u8, 1)), how == super::OwnUse::Put);
        let key = self.p.own_key(pc).filter(|_| !self.aot && how != super::OwnUse::Add);
        let field = L::JIT_FIELD.filter(|f| f.words.layout.word_size == 8);
        let boxed = self.kind(on) == Kind::Boxed && self.kind(on + 1) == Kind::Boxed
            && (!store || matches!(self.kind(on + 2), Kind::Num | Kind::Bool | Kind::Boxed));
        let (Some((tag, word)), Some(fs), true) = (key, field, boxed) else {
            return self.ext_leaf_branch(pc, insn, writes, leaf, None);
        };
        self.before_leaf(insn, writes)?;
        let (slow, join) = (self.fb.create_block(), self.fb.create_block());
        let (t, expected) = (self.tag(on + 1), self.i32c(tag as i64));
        let same = self.fb.icmp(IntCC::Eq, t, expected);
        self.guard_or(same, slow);
        let s = self.slots();
        let (at, expected) = (self.fb.load(PTR_MEM, s, Self::roff(on + 1) + PAYLOAD), self.ptrc(word as i64));
        let same = self.fb.icmp(IntCC::Eq, at, expected);
        self.guard_or(same, slow);
        let cells = self.p.ic(site) as *const std::cell::Cell<L::Ic>;
        let obj = self.slot_addr(on);
        if store {
            let stored = self.fb.create_block();
            self.cached_store(fs, cells, std::ptr::null(), obj, (on + 2, false), stored)?;
            self.fb.jump(slow, &[]);
            self.fb.switch_to_block(stored);
            self.drop_reg(dst);
            self.store_tag(dst, self.spec.nil_tag);
            self.fb.jump(join, &[]);
        } else {
            match self.field_word(cells, false, slow, |tr| (fs.get)(&mut tr.fb, cells, obj, slow)) {
                Some((w, _)) => self.word_to(dst, w, fs.words, slow, join)?,
                None => self.fb.jump(slow, &[]),
            }
        }
        self.fb.switch_to_block(slow);
        self.fb.mark_cold();
        self.ext_leaf_branch(pc, insn, writes, leaf, None)?;
        if !self.fb.is_filled() {
            self.fb.jump(join, &[]);
        }
        self.fb.switch_to_block(join);
        Ok(())
    }

    /// An [`ExtJit::Store`]: `R(a)` moved over the value the language addresses
    /// ([`Tr::value_store`], then the register released); else the store's leaf, else the helper.
    fn ext_store(&mut self, pc: usize, insn: &Insn, a: usize, store: super::ExtStore) -> Result<(), String> {
        let writes = Some((a as u8, 1));
        if a >= self.n() || self.aot {
            return self.ext_store_slow(pc, insn, writes, store);
        }
        self.boxed(a)?;
        self.sync(a);
        let slow = self.fb.create_block();
        let proto = self.p.at().cast();
        let Some(at) = (store.slot)(&mut self.fb, self.lang, proto, pc, slow) else {
            return self.ext_store_slow(pc, insn, writes, store);
        };
        let join = self.fb.create_block();
        self.value_store(a, at, store.flags, slow)?;
        self.drop_reg(a);
        self.store_tag(a, self.spec.nil_tag);
        self.fb.jump(join, &[]);
        self.fb.switch_to_block(slow);
        self.fb.mark_cold();
        self.ext_store_slow(pc, insn, writes, store)?;
        if !self.fb.is_filled() {
            self.fb.jump(join, &[]);
        }
        self.fb.switch_to_block(join);
        Ok(())
    }

    fn ext_store_slow(&mut self, pc: usize, insn: &Insn, writes: Option<(u8, u8)>, store: super::ExtStore) -> Result<(), String> {
        match store.leaf {
            Some(leaf) => self.ext_leaf_branch(pc, insn, writes, leaf, None),
            None => self.ext_call(pc, insn, writes, None),
        }
    }

    /// A clone of the VM value at `at` (loaded with flags `fl`, borrowed) into boxed `R(a)`,
    /// then to `join`: trivial values and counted handles; anything else to `slow`.
    pub(super) fn value_to(&mut self, a: usize, at: V, fl: MemFlags, slow: Block, join: Block) {
        let t = self.fb.load_with(MemKind::I32U8, at, 0, fl);
        let triv = self.in_mask(self.spec.trivial, t);
        let copy = self.fb.create_block();
        let other = self.fb.create_block();
        self.fb.brif(triv, copy, &[], other, &[]);
        self.fb.switch_to_block(other);
        match self.spec.rc {
            Some(rc) => {
                let is_rc = self.in_mask(rc.tags, t);
                let inc = self.fb.create_block();
                self.fb.brif(is_rc, inc, &[], slow, &[]);
                self.fb.switch_to_block(inc);
                let ptr = self.fb.load_with(PTR_MEM, at, PAYLOAD, fl);
                self.rc_inc_ptr(ptr);
                self.fb.jump(copy, &[]);
            }
            None => self.fb.jump(slow, &[]),
        }
        self.fb.switch_to_block(copy);
        // Read before the release, which may free what holds the value.
        let w0 = self.fb.load_with(MemKind::I64, at, 0, fl);
        let w1 = self.fb.load_with(MemKind::I64, at, 8, fl);
        self.drop_reg(a);
        let s = self.slots();
        self.fb.store(MemKind::I64, s, w0, Self::roff(a));
        self.fb.store(MemKind::I64, s, w1, Self::roff(a) + 8);
        self.fb.jump(join, &[]);
    }

    /// Which fields of a literal get the register's own reference. A repeated
    /// register or a computed field leaves the whole operation to the usual leaf.
    fn moving_leaf(&mut self, pc: usize, insn: &Insn) -> Option<(super::MovingLeaf, u32)> {
        let leaf = L::jit_moving_leaf(insn)?;
        let make = self.p.record(pc, insn)?;
        if make.by.is_some() || make.fill.is_some() || make.next.is_some() || make.fields.len() > u32::BITS as usize {
            return None;
        }
        let mut seen = RegSet::default();
        let mut mask = 0u32;
        for (k, &field) in make.fields.iter().enumerate() {
            let super::RecordField::Reg(r) = field else { return None };
            let r = r as usize;
            if r >= self.n() || seen.contains(r) {
                return None;
            }
            seen.insert(r);
            if r != make.dst as usize && self.kind(r) == Kind::Boxed && !self.known_trivial(r) && self.dies_here(pc, r) {
                mask |= 1 << k;
            }
        }
        if mask == 0 {
            return None;
        }
        // A slow call after a decline can leave the original in each slot.
        for (k, &field) in make.fields.iter().enumerate() {
            if let super::RecordField::Reg(r) = field {
                if mask >> k & 1 != 0 {
                    self.facts.forget(r as usize);
                }
            }
        }
        Some((leaf, mask))
    }

    /// An [`ExtJit::LeafBranch`] (`branch` set) or [`ExtJit::Leaf`]: the leaf, else the helper.
    fn ext_leaf_branch(&mut self, pc: usize, insn: &Insn, writes: Option<(u8, u8)>, leaf: super::ExtLeaf, branch: impl Into<Option<usize>>) -> Result<(), String> {
        let branch = branch.into();
        // It goes on in a call, or begins one.
        if branch.is_some() {
            self.told();
        }
        self.before_leaf(insn, writes)?;
        let moving = if self.aot || branch.is_some() { None } else { self.moving_leaf(pc, insn) };
        let (call, count, mask) = match moving {
            Some((take, mask)) => (take as usize, 5, mask),
            None => (leaf as usize, 4, 0),
        };
        let params = [PTR, PTR, Type::I32, PTR, Type::I32];
        let f = self.helper(call, &params[..count], Some(Type::I32));
        let proto = self.sym(Sym::Proto, self.p.at() as i64);
        let pcv = self.i32c(pc as i64);
        let s = self.slots();
        let args = [self.lang, proto, pcv, s, if mask != 0 { self.i32c(mask as i32 as i64) } else { pcv }];
        let args = &args[..count];
        let r = match L::jit_leaf_writes(insn) {
            // A leaf leaves the thread alone: it writes its registers and the interpreter's state.
            Some(classes) => {
                let w = classes.iter().fold(AliasSet::of(INTERP_CLASS), |w, &c| w.with(c));
                let effects = match writes {
                    _ if moving.is_some() => lumen_codegen::CallEffects::writes(w.with(SLOTS_CLASS)),
                    Some((first, count)) => lumen_codegen::CallEffects::writes_at(
                        w,
                        lumen_codegen::ArgWrite { arg: 3, class: SLOTS_CLASS, offset: Self::roff(first as usize), bytes: count as u32 * VS as u32 },
                    ),
                    None => lumen_codegen::CallEffects::writes(w),
                };
                self.fb.call_fn_with(f, args, effects)[0]
            }
            None => self.fb.call_fn(f, args)[0],
        };
        self.after_leaf(pc, insn, writes, r, branch)
    }

    /// An [`ExtJit::State`].
    fn ext_state(&mut self, pc: usize, insn: &Insn, writes: Option<(u8, u8)>) -> Result<(), String> {
        // A saved body cannot embed a process-local frame layout index.
        // h_ext reads the live instruction at this pc and tries the same
        // ext_fast_state path before entering the full extension.
        if self.aot && L::EXT_FAST {
            return self.ext_call(pc, insn, writes, None);
        }
        self.before_leaf(insn, writes)?;
        let f = self.helper(helpers::h_state::<L> as helpers::HState<L> as usize, &[PTR, PTR, Type::I32, Type::I32, PTR], Some(Type::I32));
        let (word, aux) = (self.i32c(insn.word as i32 as i64), self.i32c(insn.aux as i32 as i64));
        let s = self.slots();
        let r = self.fb.call_fn(f, &[self.lang, self.th, word, aux, s])[0];
        self.after_leaf(pc, insn, writes, r, None)
    }

    /// The registers a leaf for `insn` reads and writes are in their slots.
    fn before_leaf(&mut self, insn: &Insn, writes: Option<(u8, u8)>) -> Result<(), String> {
        if let Some((first, count)) = writes {
            for r in first as usize..(first as usize + count as usize).min(self.n()) {
                self.boxed(r)?;
            }
        }
        let used = uses_of::<L>(self.p, insn, self.n());
        self.sync_set(&used);
        Ok(())
    }

    /// Go on after a leaf that returned `r`, through the op's helper if it declined.
    fn after_leaf(&mut self, pc: usize, insn: &Insn, writes: Option<(u8, u8)>, r: V, branch: Option<usize>) -> Result<(), String> {
        let zero = self.i32c(0);
        let done = self.fb.icmp(IntCC::Eq, r, zero);
        let slow = self.fb.create_block();
        let join = self.fb.create_block();
        match branch {
            Some(t) => {
                let other = self.fb.create_block();
                self.fb.brif(done, join, &[], other, &[]);
                self.fb.switch_to_block(other);
                let two = self.i32c(2);
                let taken = self.fb.icmp(IntCC::Eq, r, two);
                let to = self.to(t);
                self.fb.brif(taken, to, &[], slow, &[]);
            }
            None => self.fb.brif(done, join, &[], slow, &[]),
        }
        self.fb.switch_to_block(slow);
        self.fb.mark_cold();
        self.ext_call(pc, insn, writes, branch)?;
        if !self.fb.is_filled() {
            self.fb.jump(join, &[]);
        }
        self.fb.switch_to_block(join);
        Ok(())
    }

    /// Run the leaf op `insn` whose inline form did not apply: in one call, unless that keeps
    /// happening.
    fn ext_slow(&mut self, pc: usize, insn: &Insn, writes: Option<(u8, u8)>, leaf: super::ExtLeaf) -> Result<(), String> {
        if self.loose.contains(&((pc + insn.len as usize) as u32)) {
            return self.ext_leaf_branch(pc, insn, writes, leaf, None);
        }
        self.ext_call(pc, insn, writes, None)
    }

    fn ext_call(&mut self, pc: usize, insn: &Insn, writes: Option<(u8, u8)>, branch: Option<usize>) -> Result<(), String> {
        if self.skip(pc) {
            return Ok(());
        }
        if let Some((first, count)) = writes {
            for r in first as usize..first as usize + count as usize {
                if r < self.n() {
                    self.boxed(r)?;
                }
            }
        }
        let used = uses_of::<L>(self.p, insn, self.n());
        self.sync_set(&used);
        let st = self.call_pc(helpers::h_ext::<L> as helpers::H1<L> as usize, pc, None);
        if L::YIELD_AT_POLL && branch.is_none() {
            self.status(st, pc);
            return Ok(());
        }
        let one = self.i32c(1);
        let thrown = self.fb.icmp(IntCC::Eq, st, one);
        let cont = self.fb.create_block();
        let bad = self.fb.create_block();
        self.fb.brif(thrown, bad, &[], cont, &[]);
        self.fb.switch_to_block(bad);
        self.fb.mark_cold();
        self.exit(pc, EXIT_THROW);
        self.fb.switch_to_block(cont);
        let next = pc + insn.len as usize;
        if let Some(t) = branch {
            let three = self.i32c(3);
            let jump = self.fb.icmp(IntCC::Eq, st, three);
            self.branch(pc, insn, jump, t, next);
        }
        Ok(())
    }
}

/// Small helpers for common core operations, including dynamic addition
/// (for example, string concatenation). Other operations share `h_op`.
fn op_helper<L: Lang>(op: Op) -> usize {
    macro_rules! one {
        ($($o:ident),*) => {
            match op {
                $(Op::$o => helpers::h_one::<L, { Op::$o as u8 }> as helpers::H1<L> as usize,)*
                _ => helpers::h_op::<L> as helpers::H1<L> as usize,
            }
        };
    }
    one!(GetIndex, SetIndex, GetField, SetField, Method, GetGlobal, SetGlobal, Len, Concat, Add, GetUpvalCell, SetUpvalCell)
}

/// The fast-hook leaf of `op` ([`Lang::JIT_FAST_HOOKS`]).
fn fast_hook<L: Lang>(op: Op) -> Option<usize> {
    if !L::JIT_FAST_HOOKS {
        return None;
    }
    macro_rules! one {
        ($($o:ident),*) => {
            match op {
                $(Op::$o => Some(helpers::h_fast::<L, { Op::$o as u8 }> as helpers::H1<L> as usize),)*
                _ => None,
            }
        };
    }
    match op {
        Op::NewClosure if L::JIT_CLOSURE_LEAF => Some(helpers::h_closure::<L> as helpers::H1<L> as usize),
        Op::Add | Op::AddK if !L::JIT_ADD_QUICK => None,
        _ => one!(GetIndex, SetIndex, GetField, SetField, Method, GetGlobal, Add, AddK),
    }
}

/// How [`Tr::move_boxed`] copies a value it does not handle inline.
#[derive(Clone, Copy)]
enum Fallback {
    /// Run the op at the pc (`LoadK`, `GetUpval`).
    Op,
    /// `R(dst) = R(src)`.
    Move(usize, usize),
}

pub(super) fn int_cc(op: I32Op) -> IntCC {
    match op {
        I32Op::Eq => IntCC::Eq,
        I32Op::Ne => IntCC::Ne,
        I32Op::Lt => IntCC::Slt,
        I32Op::Le => IntCC::Sle,
        I32Op::Gt => IntCC::Sgt,
        I32Op::Ge => IntCC::Sge,
        I32Op::LtUn => IntCC::Ult,
        I32Op::LeUn => IntCC::Ule,
        I32Op::GtUn => IntCC::Ugt,
        _ => IntCC::Uge,
    }
}

/// The register an op that `h_op` runs writes (its first, for `Method`).
fn dest_of(op: Op, insn: &Insn) -> Option<usize> {
    match op {
        Op::SetUpvalCell | Op::SetCell | Op::SetGlobal | Op::SetIndex | Op::SetField | Op::PushHandler
        | Op::PopHandler | Op::ForGenPrep => None,
        _ => Some(insn.a()),
    }
}

/// Registers the op reads.
fn uses_of<L: Lang>(p: &Frozen<L>, insn: &Insn, n: usize) -> RegSet {
    analyze::uses(p, insn, n)
}

impl<L: Lang> Tr<'_, '_, L> {
    // ---- direct calls and returns -------------------------------------------------------

    fn ptrc(&mut self, v: i64) -> V {
        self.fb.iconst(PTR, v)
    }

    /// A pointer-sized integer truncated to I32.
    fn ptr_to_i32(&mut self, v: V) -> V {
        if PTR == Type::I32 { v } else { self.fb.convert(ConvOp::Wrap, Type::I32, v) }
    }

    /// An I32 zero-extended to a pointer-sized integer.
    fn i32_to_ptr(&mut self, v: V) -> V {
        if PTR == Type::I32 { v } else { self.fb.convert(ConvOp::Uext, PTR, v) }
    }

    /// An I64 truncated to a pointer-sized integer.
    fn i64_to_ptr(&mut self, v: V) -> V {
        if PTR == Type::I64 { v } else { self.fb.convert(ConvOp::Wrap, PTR, v) }
    }

    /// The address `live` that `s` names: a constant, or in an AOT compile its symbol.
    fn sym(&mut self, s: Sym, live: i64) -> V {
        if !self.aot {
            return self.ptrc(live);
        }
        let id = match self.syms.iter().position(|&x| x == s) {
            Some(i) => i as u32,
            None => {
                self.externs.push(live as u64);
                self.syms.push(s);
                self.externs.len() as u32 - 1
            }
        };
        self.fb.symbol_addr(id)
    }

    /// The address of static data of this binary (pointer-sized).
    fn static_addr(&mut self, addr: usize) -> V {
        if self.aot {
            self.sym(Sym::Code(addr), addr as i64)
        } else {
            self.ptrc(addr as i64)
        }
    }

    /// Continue in a fresh block when `ok`, else jump to `bad`.
    fn guard_or(&mut self, ok: V, bad: Block) {
        self.fb.guard(ok, bad);
        self.holds(ok);
    }

    /// Write the unboxed registers below `a` back to their slots.
    fn sync_below(&mut self, a: usize) {
        for r in 0..a.min(self.n()) {
            self.sync(r);
        }
    }

    /// `Call a, nargs + 1, c` where the callee is a closure whose prototype has native code:
    /// push its frame inline and call its code on a slab frame, without the interpreter. A
    /// callee that returns the values wanted finishes the return itself (`EXIT_DONE`); `h_land`
    /// finishes another return, or runs what is left of a callee that exited. Everything unusual (another callee, no code, too few arguments, the depth
    /// limit, a full frame or slab buffer, too short a register stack) takes `h_call`. `nargs` is
    /// `None` for `B == 0` (the arguments up to the top).
    fn direct_call(&mut self, pc: usize, a: usize, nargs: Option<usize>, c: usize) {
        if c == 2 && nargs.is_some_and(|n| self.inline_constant_call(pc, a, n) || self.forward_call(pc, a, n) || self.each_call(pc, a, n)) {
            return;
        }
        if nargs.is_some_and(|n| self.stand_in_call((pc, a, n, c))) {
            return;
        }
        if self.compact_call(pc, a) || (!self.aot && L::JIT_FRAME.is_some() && self.p.jit.only_natives(pc)) {
            let st = self.call_pc(helpers::h_call::<L> as helpers::H1<L> as usize, pc, None);
            self.status(st, pc);
            return;
        }
        let cs = self.spec.call.expect("call spec");
        let lay = &self.lay;
        let (fs, f_closure, f_func, f_base, f_extent, f_pc, f_nvarargs, f_handlers, f_want, f_tails) = (
            lay.frame_size,
            lay.f_closure,
            lay.f_func,
            lay.f_base,
            lay.f_extent,
            lay.f_pc,
            lay.f_nvarargs,
            lay.f_handlers,
            lay.f_want,
            lay.f_tails,
        );
        let (t_fptr, t_flen, t_fcap, t_hlen, t_slen, t_limit, t_jtop, t_jend) = (
            lay.t_fptr, lay.t_flen, lay.t_fcap, lay.t_hlen, lay.t_slen, lay.t_limit, lay.t_jtop, lay.t_jend,
        );
        let (cl_proto, cl_upvals, rc_value, p_nparams, p_max_stack, p_dentry, p_dconsts) = (
            lay.cl_proto,
            lay.cl_upvals,
            lay.rc_value,
            lay.p_nparams,
            lay.p_max_stack,
            lay.p_dentry,
            lay.p_dconsts,
        );
        let (jfs, jf_slots, jf_consts, jf_chunk, jf_upvals) = (
            lay.jf_size,
            lay.jf_slots,
            lay.jf_consts,
            lay.jf_chunk,
            lay.jf_upvals,
        );
        let th = self.th;
        let slow = self.fb.create_block();
        let join = self.fb.create_block();

        // The callee: a closure with a direct entry and enough arguments.
        let t = self.tag(a);
        let is_fn = self.is_tag(t, cs.tag);
        self.guard_or(is_fn, slow);
        let leaf = self.inline_target(pc, c);
        let splice = if leaf.is_none() { self.splice_target(pc) } else { None };
        if let Some((n, late)) = nargs.filter(|_| leaf.is_none() && splice.is_none()).and_then(|n| Some((n, self.late((pc, a, n, c))?))) {
            self.late_call((pc, a, n, c), late, slow, join);
            self.slow_call(pc, slow, join);
            return;
        }
        // With frame leaves the site caches its callees: `cell` is the way holding this one
        // (null when the site resolved it without binding).
        let (cl, cell) = match (L::JIT_FRAME, L::JIT_RESOLVE) {
            (Some(_), _) => {
                let s = self.slots();
                let word = self.fb.load(HANDLE_AS_I64, s, Self::roff(a) + PAYLOAD);
                let (cl, cell) = self.bound_way(word, slow, (self.p.at(), pc), |t, sitep| {
                    let f = t.helper(
                        helpers::h_bind::<L> as helpers::HBind<L> as usize,
                        &[PTR, PTR, Type::I32, Type::I32],
                        Some(PTR),
                    );
                    let (rv, pcv) = (t.i32c(a as i64), t.i32c(pc as i64));
                    t.fb.call_fn(f, &[t.frame, sitep, rv, pcv])[0]
                });
                (cl, Some(cell))
            }
            (None, Some(resolve)) => {
                let sa = self.slot_addr(a);
                let f = self.helper(resolve as usize, &[PTR], Some(PTR));
                let cl = self.fb.call_fn(f, &[sa])[0];
                let z = self.ptrc(0);
                let some = self.fb.icmp(IntCC::Ne, cl, z);
                self.guard_or(some, slow);
                (cl, None)
            }
            (None, None) => {
                let s = self.slots();
                let h = self.fb.load(PTR_MEM, s, Self::roff(a) + PAYLOAD);
                if let Some((koff, kv)) = cs.kind {
                    let k = self.fb.load(MemKind::I32U8, h, koff());
                    let ok = self.is_tag(k, kv);
                    self.guard_or(ok, slow);
                }
                let co = self.ptrc((cs.closure)() as i64);
                (self.fb.binary(BinaryOp::Iadd, h, co), None)
            }
        };
        let rcw = self.fb.load_with(PTR_MEM, cl, cl_proto, CLOSURE_PROTO);
        let ro = self.ptrc(rc_value as i64);
        let p = self.fb.binary(BinaryOp::Iadd, rcw, ro);
        if let (Some(q), Some(cellp), Some(n), Some((word, mask))) = (leaf, cell, nargs, L::JIT_FRAME.and_then(|f| f.inline)) {
            // The site's bound way names the prototype the interpreter saw, and the language
            // allows running it in place.
            let call = self.fb.create_block();
            let z = self.ptrc(0);
            let bound = self.fb.icmp(IntCC::Ne, cellp, z);
            let checks = self.fb.create_block();
            self.fb.brif(bound, checks, &[], call, &[]);
            self.fb.switch_to_block(checks);
            let want = self.ptrc(q.at() as i64);
            let same = self.fb.icmp(IntCC::Eq, p, want);
            let w = self.fb.load_with(MemKind::I64, cellp, self.lay.c_words + 8 * word as i32, SITE_WORDS);
            let m = self.i64c(mask as i64);
            let bits = self.fb.binary(BinaryOp::Band, w, m);
            let z64 = self.i64c(0);
            let allowed = self.fb.icmp(IntCC::Ne, bits, z64);
            let ok = self.fb.binary(BinaryOp::Band, same, allowed);
            let body = self.fb.create_block();
            self.fb.brif(ok, body, &[], call, &[]);
            self.fb.switch_to_block(body);
            self.inlined.push(q);
            let wo = self.ptrc(self.lay.c_words as i64);
            let words = self.fb.binary(BinaryOp::Iadd, cellp, wo);
            self.inline_leaf(pc, &q, a, n, c, cl, words, call, join);
            self.fb.switch_to_block(call);
            // The interpreter saw the body that runs in place: a call of anything else is rare.
            self.fb.mark_cold();
            if self.skip(pc) {
                self.fb.switch_to_block(slow);
                self.fb.mark_cold();
                self.exit(pc, EXIT_SKIP);
                self.fb.switch_to_block(join);
                return;
            }
        }
        self.told();
        let entry = self.fb.load(PTR_MEM, p, p_dentry);
        let z = self.ptrc(0);
        let has = self.fb.icmp(IntCC::Ne, entry, z);
        self.guard_or(has, slow);
        // A small conditional function may call itself. Compare live
        // prototype identities, including in relocatable AOT code. The
        // helper proves the actual captured callee and both poll budgets.
        if L::DIRECT_LEAVES && self.outer.is_none() && c == 2
            && nargs.is_some_and(|n| crate::bytecode::NumericLeaf::may_recur(self.p.whole(), n))
        {
            let current = if L::JIT_LATE.is_some() && !self.aot {
                self.ptrc(self.p.at() as i64)
            } else {
                self.fb.load(PTR_MEM, self.frame, jf_chunk)
            };
            let same = self.fb.icmp(IntCC::Eq, p, current);
            let attempt = self.fb.create_block();
            let call = self.fb.create_block();
            self.fb.brif(same, attempt, &[], call, &[]);
            self.fb.switch_to_block(attempt);
            let helper = self.helper(helpers::h_self_call::<L> as helpers::H1<L> as usize, &[PTR, Type::I32], Some(Type::I32));
            let at = self.i32c(pc as i64);
            let done = self.fb.call_fn(helper, &[self.frame, at])[0];
            self.fb.brif(done, join, &[], call, &[]);
            self.fb.switch_to_block(call);
        }
        // The spliced body stands for the callee's code as it was compiled last.
        let splice = splice.map(|s| {
            let want = self.ptrc(s.q.at() as i64);
            let same = self.fb.icmp(IntCC::Eq, p, want);
            // The executable arena can give another body the very same address.
            let now = self.fb.load(PTR_MEM, p, self.lay.p_revision);
            let compiled = self.ptrc(s.q.revision as i64);
            let fresh = self.fb.icmp(IntCC::Eq, now, compiled);
            (s, self.fb.binary(BinaryOp::Band, same, fresh))
        });

        // Room: depth, frame buffer, slab, register stack.
        let flen = self.fb.load(PTR_MEM, th, t_flen);
        let one = self.ptrc(1);
        let depth = self.fb.binary(BinaryOp::Iadd, flen, one);
        let limit = self.fb.load(U32_AS_PTR, th, t_limit);
        let under = self.fb.icmp(IntCC::Ult, depth, limit);
        self.guard_or(under, slow);
        let fcap = self.fb.load(PTR_MEM, th, t_fcap);
        let room = self.fb.icmp(IntCC::Ult, flen, fcap);
        self.guard_or(room, slow);
        let jf = self.fb.load(PTR_MEM, th, t_jtop);
        let jend = self.fb.load(PTR_MEM, th, t_jend);
        let free = self.fb.icmp(IntCC::Ne, jf, jend);
        self.guard_or(free, slow);
        let fptr = self.fb.load(PTR_MEM, th, t_fptr);
        let fsz = self.ptrc(fs as i64);
        let off = self.fb.binary(BinaryOp::Imul, flen, fsz);
        let nf = self.fb.binary(BinaryOp::Iadd, fptr, off);
        let caller = self.fb.binary(BinaryOp::Isub, nf, fsz);
        let waits = i64::from(self.may_wait(pc, slow));
        let cbase = self.fb.load(MemKind::I32, caller, f_base);
        let delta = self.i32c(a as i64 + 1);
        let nb = self.fb.binary(BinaryOp::Iadd, cbase, delta);
        // A frame hook's entry helper fills missing parameters of a known-count call, and so
        // does the defaults leaf.
        let check_params = !((L::FRAME_HOOKS || (L::BIND_ARGS && L::DEFAULTS)) && nargs.is_some());
        let np = self.fb.load(MemKind::I32U8, p, p_nparams);
        let enough = match nargs {
            Some(n) => {
                let na = self.i32c(n as i64);
                self.fb.icmp(IntCC::Ule, np, na)
            }
            None => {
                // `B == 0`: the arguments run up to the top a multi-result op left.
                let top = self.fb.load(PTR_MEM, th, self.lay.t_top);
                let top32 = self.ptr_to_i32(top);
                let na = self.fb.binary(BinaryOp::Isub, top32, nb);
                self.fb.icmp(IntCC::Sge, na, np)
            }
        };
        if check_params {
            self.guard_or(enough, slow);
        }
        // With `Lang::DEFAULTS`, a known-count call passing fewer arguments than the parameters:
        // whether it passed them all (else the defaults leaf fills the rest).
        let mut fill = None;
        if L::BIND_ARGS {
            // The interpreter binds the arguments of a prototype that asks for it, or of a call
            // with another count than its parameters: `h_call` does, unless defaults fill them.
            let bind = self.fb.load(MemKind::I32U8, p, self.lay.p_bind);
            let z8 = self.i32c(0);
            let plain = self.fb.icmp(IntCC::Eq, bind, z8);
            self.guard_or(plain, slow);
            match nargs {
                Some(n) => {
                    let na = self.i32c(n as i64);
                    let exact = self.fb.icmp(IntCC::Eq, np, na);
                    if L::DEFAULTS {
                        let fewer = self.fb.icmp(IntCC::Ugt, np, na);
                        let ok = self.fb.binary(BinaryOp::Bor, exact, fewer);
                        self.guard_or(ok, slow);
                        fill = Some((exact, n));
                    } else {
                        self.guard_or(exact, slow);
                    }
                }
                None => {
                    let top = self.fb.load(PTR_MEM, th, self.lay.t_top);
                    let top32 = self.ptr_to_i32(top);
                    let na = self.fb.binary(BinaryOp::Isub, top32, nb);
                    let exact = self.fb.icmp(IntCC::Eq, na, np);
                    self.guard_or(exact, slow);
                }
            }
        }
        let ms = self.fb.load(MemKind::I32U16, p, p_max_stack);
        let ext = self.fb.binary(BinaryOp::Iadd, nb, ms);
        let extp = self.i32_to_ptr(ext);
        let slen = self.fb.load(PTR_MEM, th, t_slen);
        let fits = self.fb.icmp(IntCC::Ule, extp, slen);
        self.guard_or(fits, slow);
        if nargs.is_none() && !(L::BIND_ARGS || L::FRAME_HOOKS) {
            // The interpreter drops the arguments behind the registers of the callee.
            let top = self.fb.load(PTR_MEM, th, self.lay.t_top);
            let within = self.fb.icmp(IntCC::Ule, top, extp);
            self.guard_or(within, slow);
        }
        if let Some((exact, n)) = fill {
            let filled = self.fb.create_block();
            let leaf = self.fb.create_block();
            self.fb.brif(exact, filled, &[], leaf, &[]);
            self.fb.switch_to_block(leaf);
            let f = self.helper(
                helpers::h_defaults::<L> as helpers::HDefaults<L> as usize,
                &[PTR, Type::I32, Type::I32],
                Some(Type::I32),
            );
            let sa = self.slot_addr(a);
            let na = self.i32c(n as i64);
            let st = self.fb.call_fn(f, &[sa, na, np])[0];
            let zero = self.i32c(0);
            let ok = self.fb.icmp(IntCC::Eq, st, zero);
            self.fb.brif(ok, filled, &[], slow, &[]);
            self.fb.switch_to_block(filled);
        }

        // Commit: this frame's pc past the call, the callee's frame, a slab frame.
        let npc = self.i32c(pc as i64 + 1);
        self.fb.store(MemKind::I32, caller, npc, f_pc);
        self.fb.store(PTR_MEM, nf, cl, f_closure);
        let one32 = self.i32c(1);
        let func = self.fb.binary(BinaryOp::Isub, nb, one32);
        self.fb.store(MemKind::I32, nf, func, f_func);
        self.fb.store(MemKind::I32, nf, nb, f_base);
        self.fb.store(MemKind::I32, nf, ext, f_extent);
        let z32 = self.i32c(0);
        self.fb.store(MemKind::I32, nf, z32, f_pc);
        self.fb.store(MemKind::I32, nf, z32, f_nvarargs);
        let hlen = self.fb.load(PTR_MEM, th, t_hlen);
        let hlen32 = self.ptr_to_i32(hlen);
        self.fb.store(MemKind::I32, nf, hlen32, f_handlers);
        let want = self.i32c(c as i64 - 1);
        self.fb.store(MemKind::I32, nf, want, f_want);
        if L::TAIL_NEST != 0 {
            let (tails, waits) = (self.fb.load(MemKind::I32, th, self.lay.t_tails), self.i32c(waits));
            let tails = self.fb.binary(BinaryOp::Iadd, tails, waits);
            self.fb.store(MemKind::I32, caller, tails, f_tails);
            self.fb.store(MemKind::I32, nf, tails, f_tails);
        }
        self.fb.store(PTR_MEM, th, depth, t_flen);
        let jsz = self.ptrc(jfs as i64);
        let jnext = self.fb.binary(BinaryOp::Iadd, jf, jsz);
        self.fb.store(PTR_MEM, th, jnext, t_jtop);
        let s = self.slots();
        let win = self.ptrc((a as i64 + 1) * VS as i64);
        let cslots = self.fb.binary(BinaryOp::Iadd, s, win);
        self.fb.store(PTR_MEM, jf, cslots, jf_slots);
        let dc = self.fb.load(PTR_MEM, p, p_dconsts);
        self.fb.store(PTR_MEM, jf, dc, jf_consts);
        self.fb.store(PTR_MEM, jf, p, jf_chunk);
        self.fb.store(PTR_MEM, jf, cl, off::CLOSURE);
        if L::JIT_LATE.is_some() {
            let base = self.i32_to_ptr(nb);
            self.fb.store(PTR_MEM, jf, base, off::BASE);
        }
        let up = self.fb.load_with(PTR_MEM, cl, cl_upvals, MemFlags::new(CLOSURE_CLASS).readonly().stable());
        self.fb.store(PTR_MEM, jf, up, jf_upvals);
        if L::JIT_LATE.is_some() {
            self.fb.store(MemKind::I32, jf, z32, off::LATE);
        }
        if L::FRAME_HOOKS {
            let na = match nargs {
                Some(n) => self.i32c(n as i64),
                None => {
                    let top = self.fb.load(PTR_MEM, th, self.lay.t_top);
                    let top32 = self.ptr_to_i32(top);
                    self.fb.binary(BinaryOp::Isub, top32, nb)
                }
            };
            let entered = self.fb.create_block();
            let hook = self.fb.create_block();
            match (L::JIT_FRAME, cell) {
                (Some(leaves), Some(cellp)) => {
                    let leaf = self.fb.create_block();
                    let z = self.ptrc(0);
                    let bound = self.fb.icmp(IntCC::Ne, cellp, z);
                    self.fb.brif(bound, leaf, &[], hook, &[]);
                    self.fb.switch_to_block(leaf);
                    let f = self.helper(leaves.enter as usize, &[PTR, PTR, PTR, Type::I32], Some(Type::I32));
                    let wo = self.ptrc(self.lay.c_words as i64);
                    let words = self.fb.binary(BinaryOp::Iadd, cellp, wo);
                    let scope = self.fb.load_with(MemKind::I64, cellp, self.lay.c_words, SITE_WORDS);
                    self.fb.store(MemKind::I64, jf, scope, off::SCOPE);
                    let st = self.fb.call_fn(f, &[self.lang, words, cslots, na])[0];
                    let zero = self.i32c(0);
                    let ok = self.fb.icmp(IntCC::Eq, st, zero);
                    self.fb.brif(ok, entered, &[], hook, &[]);
                }
                _ => self.fb.jump(hook, &[]),
            }
            self.fb.switch_to_block(hook);
            let f = self.helper(
                helpers::h_enter::<L> as helpers::HEnter<L> as usize,
                &[PTR, PTR, Type::I32],
                Some(Type::I32),
            );
            let st = self.fb.call_fn(f, &[self.frame, jf, na])[0];
            let zero = self.i32c(0);
            let ok = self.fb.icmp(IntCC::Eq, st, zero);
            let refused = self.fb.create_block();
            self.fb.brif(ok, entered, &[], refused, &[]);
            self.fb.switch_to_block(refused);
            self.fb.mark_cold();
            self.fb.store(PTR_MEM, th, jf, t_jtop);
            self.reload();
            self.status(st, pc);
            self.fb.jump(join, &[]);
            self.fb.switch_to_block(entered);
        }

        let after = self.fb.create_block();
        let word = self.fb.append_block_param(after, Type::I64);
        let sig = self.fb.func.import_signature(Signature::own(vec![PTR], vec![Type::I64]));
        self.wait(waits);
        if let Some((s, ok)) = splice {
            let body = self.fb.create_block();
            let call = self.fb.create_block();
            self.fb.brif(ok, body, &[], call, &[]);
            self.fb.switch_to_block(body);
            self.splice(s, jf, dc, up, a, after);
            self.fb.switch_to_block(call);
        }
        let w = self.fb.call_indirect(sig, entry, &[jf])[0];
        if L::JIT_TAIL_CALLS {
            // Keep the callee's slab frame reserved until its final
            // activation returns. Only a resume can name a TailCall.
            let follow = self.fb.create_block();
            let mask = self.i64c(0xff);
            let kind = self.fb.binary(BinaryOp::Band, w, mask);
            let resume = self.i64c(EXIT_RESUME as i64);
            let retry = self.fb.icmp(IntCC::Eq, kind, resume);
            self.fb.brif(retry, follow, &[], after, &[w]);
            self.fb.switch_to_block(follow);
            let tail = self.helper(helpers::h_tail::<L> as helpers::HTail<L> as usize, &[PTR, Type::I64], Some(Type::I64));
            let result = self.fb.call_fn(tail, &[jf, w])[0];
            self.fb.jump(after, &[result]);
        } else {
            self.fb.jump(after, &[w]);
        }
        self.fb.switch_to_block(after);
        self.wait(-waits);
        self.returned(pc, (word, jf), a, join);
        self.slow_call(pc, slow, join);
    }

    /// The callee of the call at `pc`, of `R(a)`, whose native frame is `jf`, left with `word`: go on at
    /// `join`.
    fn returned(&mut self, pc: usize, (word, jf): (V, V), a: usize, join: Block) {
        let (t_jtop, jf_slots) = (self.lay.t_jtop, self.lay.jf_slots);
        let win = self.ptrc((a as i64 + 1) * VS as i64);
        self.fb.store(PTR_MEM, self.th, jf, t_jtop);
        // The callee's helpers keep its slots current; ours are just below.
        let js = self.fb.load(PTR_MEM, jf, jf_slots);
        let ns = self.fb.binary(BinaryOp::Isub, js, win);
        if self.outer.is_some() {
            // A spliced body's frame is not this code's own: the reload reads it as other memory.
            self.fb.store(PTR_MEM, self.frame, ns, off::SLOTS);
        } else {
            self.fb.store_with(PTR_MEM, self.frame, ns, off::SLOTS, MemFlags::new(AliasClass::FRAME));
        }
        // Read back from the frame, so accesses through it keep the slots' alias class.
        self.reload();
        let mask = self.i64c(0xff);
        let kind = self.fb.binary(BinaryOp::Band, word, mask);
        let done = self.i64c(EXIT_DONE as i64);
        let is_done = self.fb.icmp(IntCC::Eq, kind, done);
        let not_done = self.fb.create_block();
        self.fb.brif(is_done, join, &[], not_done, &[]);

        self.fb.switch_to_block(not_done);
        self.fb.mark_cold();
        let f = self.helper(
            helpers::h_land::<L> as helpers::HLand<L> as usize,
            &[PTR, PTR, Type::I64],
            Some(Type::I32),
        );
        let st = self.fb.call_fn(f, &[self.frame, jf, word])[0];
        self.reload();
        let left = self.i32c(STATUS_LEFT as i64);
        let left = self.fb.icmp(IntCC::Eq, st, left);
        let (leave, landed) = (self.fb.create_block(), self.fb.create_block());
        self.fb.brif(left, leave, &[], landed, &[]);
        self.fb.switch_to_block(leave);
        self.fb.mark_cold();
        self.sync_below(a);
        self.ret_word(word);
        self.fb.switch_to_block(landed);
        self.fb.mark_cold();
        self.status(st, pc);
        self.fb.jump(join, &[]);
    }

    /// The way `slow` of the call at `pc`, on to `join`.
    fn slow_call(&mut self, pc: usize, slow: Block, join: Block) {
        self.fb.switch_to_block(slow);
        self.fb.mark_cold();
        let skipped = self.p.jit.callee_at(pc).is_some_and(|q| q.native) && self.skip(pc);
        if !skipped {
            let st = self.call_pc(helpers::h_call::<L> as helpers::H1<L> as usize, pc, None);
            self.status(st, pc);
            self.fb.jump(join, &[]);
        }
        self.fb.switch_to_block(join);
    }

    /// Whether the call at `pc` is in tail position. The way `slow` when one more may not wait.
    fn may_wait(&mut self, pc: usize, slow: Block) -> bool {
        if !self.in_tail(pc) {
            return false;
        }
        self.room_to_wait(0, slow);
        if let Some(left) = &mut self.left {
            left.push(pc as u32);
        }
        true
    }

    /// Go on for one more call in tail position, `own` of those that wait not counted yet, or `slow`
    /// where the interpreter has to replace frames: `h_call` leaves to it.
    fn room_to_wait(&mut self, own: usize, slow: Block) {
        let tails = self.fb.load(MemKind::I32, self.th, self.lay.t_tails);
        let most = self.i32c((L::TAIL_NEST as i64 - own as i64).max(0));
        let under = self.fb.icmp(IntCC::Ult, tails, most);
        self.guard_or(under, slow);
    }

    /// `count` more calls in tail position wait for what runs from here on.
    fn wait(&mut self, count: i64) {
        if count != 0 {
            let (tails, count) = (self.fb.load(MemKind::I32, self.th, self.lay.t_tails), self.i32c(count));
            let tails = self.fb.binary(BinaryOp::Iadd, tails, count);
            self.fb.store(MemKind::I32, self.th, tails, self.lay.t_tails);
        }
    }

    /// Whether the `Call` at `pc` is in tail position.
    fn in_tail(&self, pc: usize) -> bool {
        let code = &self.p.code;
        L::TAIL_NEST != 0 && crate::bytecode::insn::in_tail(code[pc], code[pc + 1])
    }

    /// `Return a, n + 1` when the frame's caller wants exactly `n` values (or none, dropping
    /// them), no handler of the frame is left and nothing lies above it: the results move to
    /// the callee slot and up, the
    /// frame's registers are cleared, the frame is popped, the top is left above the results
    /// (as the interpreter's return leaves it, so that the caller's own return finds nothing
    /// above its frame), and the code returns `EXIT_DONE` (without writing unboxed registers
    /// back). Otherwise the interpreter returns (`EXIT_RETURN`).
    fn fast_return(&mut self, pc: usize, a: usize, n: usize) {
        let lay = &self.lay;
        let (fs, f_extent, f_handlers, f_want, f_func, t_fptr, t_flen, t_hlen, t_top) = (
            lay.frame_size,
            lay.f_extent,
            lay.f_handlers,
            lay.f_want,
            lay.f_func,
            lay.t_fptr,
            lay.t_flen,
            lay.t_hlen,
            lay.t_top,
        );
        let th = self.th;
        let slow = self.fb.create_block();
        // The results are placed for a caller that takes them (or none), whose count it is.
        let place = self.fb.create_block();
        let taken = self.fb.append_block_param(place, Type::I32);
        if L::FRAME_HOOKS {
            // The hook sees the results in their slots (and may replace them).
            for r in a..a + n {
                self.sync(r);
            }
        }
        if L::JIT_LATE.is_some() && !self.told {
            // Nobody knows of the call: nothing lies above its registers.
            let late = self.fb.load(MemKind::I32, self.frame, off::LATE);
            let (here, told) = (self.fb.create_block(), self.fb.create_block());
            let zero = self.i32c(0);
            let known = self.fb.icmp(IntCC::Eq, late, zero);
            self.fb.brif(known, told, &[], here, &[]);
            self.fb.switch_to_block(here);
            if self.hands && self.an.handlers.get(self.cur) != Some(&0) {
                let (now, own) = (self.fb.load(PTR_MEM, th, t_hlen), self.handlers_after(0));
                let left = self.fb.icmp(IntCC::Eq, now, own);
                self.guard_or(left, slow);
            }
            let (all, one) = (self.i32c(n as i64 + 1), self.i32c(1));
            let exact = self.fb.icmp(IntCC::Eq, late, all);
            if n != 1 {
                let none = self.fb.icmp(IntCC::Eq, late, one);
                let ok = self.fb.binary(BinaryOp::Bor, exact, none);
                self.guard_or(ok, slow);
            }
            self.fb.jump(place, &[exact]);
            self.fb.switch_to_block(told);
        }
        let flen = self.fb.load(PTR_MEM, th, t_flen);
        let fptr = self.fb.load(PTR_MEM, th, t_fptr);
        let fsz = self.ptrc(fs as i64);
        let end = self.fb.binary(BinaryOp::Imul, flen, fsz);
        let end = self.fb.binary(BinaryOp::Iadd, fptr, end);
        let fr = self.fb.binary(BinaryOp::Isub, end, fsz);
        let want = self.fb.load(MemKind::I32, fr, f_want);
        let func = self.fb.load(U32_AS_PTR, fr, f_func);
        let nn = self.i32c(n as i64);
        let exact = self.fb.icmp(IntCC::Eq, want, nn);
        let zero = self.i32c(0);
        let none = self.fb.icmp(IntCC::Eq, want, zero);
        let ok_want = if n > 0 { self.fb.binary(BinaryOp::Bor, exact, none) } else { exact };
        let hl = self.fb.load(PTR_MEM, th, t_hlen);
        let fh = self.fb.load(U32_AS_PTR, fr, f_handlers);
        let ok_h = self.fb.icmp(IntCC::Eq, hl, fh);
        let top = self.fb.load(PTR_MEM, th, t_top);
        let ext = self.fb.load(U32_AS_PTR, fr, f_extent);
        let ok_top = self.fb.icmp(IntCC::Ule, top, ext);
        let ok = self.fb.binary(BinaryOp::Band, ok_want, ok_h);
        let ok = self.fb.binary(BinaryOp::Band, ok, ok_top);
        // The stores below are relative to base - 1. A tail transfer can
        // leave a counted owner between the result slot and the arguments.
        // Let ret_move release it and place results at the real destination.
        let base = self.fb.load(U32_AS_PTR, fr, self.lay.f_base);
        let one = self.ptrc(1);
        let first = self.fb.binary(BinaryOp::Iadd, func, one);
        let adjacent = self.fb.icmp(IntCC::Eq, base, first);
        let ok = self.fb.binary(BinaryOp::Band, ok, adjacent);
        self.guard_or(ok, slow);
        if L::FRAME_HOOKS {
            self.frame_left(a, n);
        }
        let below = self.fb.binary(BinaryOp::Isub, flen, one);
        self.fb.store(PTR_MEM, th, below, t_flen);
        let count = self.i32_to_ptr(want);
        let top = self.fb.binary(BinaryOp::Iadd, func, count);
        self.fb.store(PTR_MEM, th, top, t_top);
        self.fb.jump(place, &[exact]);

        self.fb.switch_to_block(slow);
        self.fb.mark_cold();
        self.exit(pc, EXIT_RETURN);

        self.fb.switch_to_block(place);
        if n > 0 {
            let (all, dropped) = (self.fb.create_block(), self.fb.create_block());
            self.fb.brif(taken, all, &[], dropped, &[]);
            self.fb.switch_to_block(dropped);
            let (facts, clean) = (self.facts.clone(), self.clean);
            for r in a..a + n {
                if !L::FRAME_HOOKS && self.var(r).is_some() {
                    continue;
                }
                self.drop_reg(r);
                self.store_tag(r, self.spec.nil_tag);
            }
            (self.facts, self.clean) = (facts, clean);
            self.fb.jump(all, &[]);
            self.fb.switch_to_block(all);
        }
        self.place_values(pc, a, n, taken);
    }

    /// `Lang::frame_leave` of the running frame, which the language knows, returning `n` values from
    /// `R(a)` on, which are in their slots.
    fn frame_left(&mut self, a: usize, n: usize) {
        let cont = self.fb.create_block();
        if let Some(leaves) = L::JIT_FRAME {
            let f = self.helper(leaves.leave as usize, &[PTR, PTR, PTR], Some(Type::I32));
            let regs = self.slots();
            let ret = if n >= 1 { self.slot_addr(a) } else { self.ptrc(0) };
            let st = self.fb.call_fn(f, &[self.lang, regs, ret])[0];
            let zero = self.i32c(0);
            let left = self.fb.icmp(IntCC::Eq, st, zero);
            let hooked = self.fb.create_block();
            self.fb.brif(left, cont, &[], hooked, &[]);
            self.fb.switch_to_block(hooked);
            self.fb.mark_cold();
        }
        let f = self.helper(helpers::h_leave::<L> as helpers::HLeave<L> as usize, &[PTR, Type::I32, Type::I32], None);
        let (ra, rn) = (self.i32c(a as i64), self.i32c(n as i64));
        self.fb.call_fn(f, &[self.frame, ra, rn]);
        self.reload();
        self.fb.jump(cont, &[]);
        self.fb.switch_to_block(cont);
    }

    /// Place the `n` results of the frame, which is popped, from its function's slot on. The caller
    /// takes all of them, if `taken`, or none. Its other registers are released.
    fn place_values(&mut self, pc: usize, a: usize, n: usize, taken: V) {
        let nil = self.spec.nil_tag;
        let mut moved = RegSet::default();
        for i in 0..n {
            let src = a + i;
            let dst = i as i32 - 1;
            self.drop_slot(dst);
            let s = self.slots();
            let var = if L::FRAME_HOOKS { None } else { self.var(src) };
            match var {
                Some(var) => {
                    let v = self.fb.use_var(var);
                    if matches!(self.kind(src), Kind::Num | Kind::Int) {
                        let (mk, tag) = match self.kind(src) {
                            Kind::Num => (MemKind::F64, self.spec.num_tag),
                            _ => (MemKind::I64, self.int_tag()),
                        };
                        self.fb.store(mk, s, v, dst * VS + PAYLOAD);
                        let (t, nil) = (self.i32c(tag as i64), self.i32c(nil as i64));
                        let t = self.fb.select(taken, t, nil);
                        self.fb.store(MemKind::I32U8, s, t, dst * VS);
                    } else {
                        self.fb.store(MemKind::I32U8, s, v, dst * VS + Self::BOOL);
                        let (t, nil) = (self.i32c(<L::Value as VmValue>::BOOL_TAG as i64), self.i32c(nil as i64));
                        let t = self.fb.select(taken, t, nil);
                        self.fb.store(MemKind::I32U8, s, t, dst * VS);
                    }
                }
                None => {
                    let w0 = self.fb.load(MemKind::I64, s, Self::roff(src));
                    let w1 = self.fb.load(MemKind::I64, s, Self::roff(src) + 8);
                    self.fb.store(MemKind::I64, s, w0, dst * VS);
                    self.fb.store(MemKind::I64, s, w1, dst * VS + 8);
                    self.store_tag(src, nil);
                    moved.insert(src);
                }
            }
        }
        if n == 0 {
            self.drop_slot(-1);
            let s = self.slots();
            let t = self.i32c(nil as i64);
            self.fb.store(MemKind::I32U8, s, t, -VS);
        }
        // What is left above the results needs no release, whatever it is.
        let rest: Vec<usize> = (n.saturating_sub(1)..self.p.max_stack as usize)
            .filter(|&r| !moved.contains(r) && self.an.dirty[self.cur].contains(r) && !self.known_trivial(r))
            .collect();
        let counted = |tag: u8| self.spec.rc.is_some_and(|rc| tag < 64 && rc.tags >> tag & 1 != 0);
        let (known, others): (Vec<usize>, Vec<usize>) =
            rest.into_iter().filter(|&r| !self.clean.contains(r)).partition(|&r| self.facts.tags[r].is_some_and(counted) || r < 64 && self.borrowed >> r & 1 != 0);
        for r in known {
            self.drop_reg(r);
            self.store_tag(r, nil);
        }
        if !others.is_empty() {
            let any = self.any_counted(&others);
            let (some, cont) = (self.fb.create_block(), self.fb.create_block());
            self.fb.brif(any, some, &[], cont, &[]);
            self.fb.switch_to_block(some);
            if others.len() <= MOST_COUNTED / 2 {
                for &r in &others {
                    self.release_slot(r as i32, true);
                }
            } else {
                self.call_with_masks(helpers::h_release_mask::<L>, &others, false);
            }
            for &r in &others {
                self.store_tag(r, nil);
            }
            self.fb.jump(cont, &[]);
            self.fb.switch_to_block(cont);
        }
        let w = self.i64c(exit(pc, EXIT_DONE) as i64);
        self.ret_word(w);
    }
}
