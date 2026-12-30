//! Instructions that code entered on words has run one at a time ([`helpers::one`]): it gives the words
//! of the registers that the instruction reads and takes those of the registers it wrote. And what such
//! code makes for others to see that it did without so far: functions and the cells they capture.

use super::helpers::{self, Ran};
use super::words::{release, value, word};
use super::{analyze, frozen, ExtJit, ExtLeaf, Frame};
use crate::bytecode::insn::Insn;
use crate::bytecode::op::Op;
use crate::bytecode::{Given, Lang, Proto};

/// An instruction that runs by itself.
#[derive(Debug)]
pub(super) struct StepSite {
    /// The prototype, which the code keeps.
    pub(super) of: *const u8,
    pub(super) pc: u32,
    /// See [`leaf_of`].
    pub(super) leaf: Option<ExtLeaf>,
    /// The registers whose words it gets, and those whose words the code takes.
    pub(super) reads: Box<[u8]>,
    pub(super) gives: Box<[u8]>,
    /// All that may hold something then.
    pub(super) clears: Box<[u8]>,
    /// For [`h_next`]: which of the words it gives are the value, whether there was one, and the position.
    pub(super) next: [Option<u8>; 3],
}

/// What [`h_step`] gives: the instruction ran, it threw what the frame has, the interpreter has to run
/// it, or it ran and jumps (see [`Ran::Held`]).
pub(super) const DONE: u32 = 0;
pub(super) const THREW: u32 = 1;
pub(super) const DECLINED: u32 = 2;
pub(super) const HELD: u32 = 3;

impl StepSite {
    unsafe fn give<L: Lang>(&self, regs: *mut L::Value, words: *const u64) {
        for (k, &r) in self.reads.iter().enumerate() {
            *regs.add(r.into()) = value::<L>(*words.add(k));
        }
    }

    unsafe fn take<L: Lang>(&self, regs: *mut L::Value, words: *mut u64) {
        for (k, &r) in self.gives.iter().enumerate() {
            *words.add(k) = word::<L>(std::mem::take(&mut *regs.add(r.into())));
        }
    }

    unsafe fn clear<L: Lang>(&self, regs: *mut L::Value) {
        for &r in &self.clears {
            *regs.add(r.into()) = L::Value::default();
        }
    }
}

/// Whether the instruction `i` at `pc` of `p` can run by itself.
pub(super) fn steps<L: Lang>(p: &frozen::Frozen<L>, pc: usize, i: &Insn) -> bool {
    if analyze::flow(p, pc, i).1 {
        return false;
    }
    let Some(op) = i.op() else { return L::jit_ext_reads(p.whole(), i).is_some() };
    matches!(
        op.untyped(),
        Op::GetGlobal | Op::SetGlobal | Op::GetIndex | Op::SetIndex | Op::GetField | Op::SetField | Op::Method | Op::GetUpvalCell
            | Op::SetUpvalCell | Op::GetCell | Op::SetCell | Op::Add | Op::Sub | Op::Mul | Op::Div | Op::IDiv | Op::Mod | Op::Pow | Op::AddK
            | Op::SubK | Op::MulK | Op::DivK | Op::IDivK | Op::ModK | Op::PowK | Op::Neg | Op::Not | Op::IsKind | Op::Len | Op::Concat | Op::IterNext | Op::Eq
            | Op::Ne | Op::Lt | Op::Le | Op::Gt | Op::Ge | Op::JumpIf | Op::JumpIfNot | Op::JumpIfEq | Op::JumpIfNe | Op::JumpIfLt | Op::JumpIfLe
            | Op::JumpIfGt | Op::JumpIfGe
    )
}

/// What runs all of an extension op, or none, on registers alone.
pub(super) fn leaf_of<L: Lang>(i: &Insn) -> Option<ExtLeaf> {
    match L::jit_ext(i) {
        ExtJit::Leaf { leaf, .. } | ExtJit::LeafRead { leaf, .. } | ExtJit::LeafBranch { leaf, .. } | ExtJit::Own { leaf, .. } => Some(leaf),
        ExtJit::I32 { leaf, .. } => leaf,
        ExtJit::Store { store, .. } => store.leaf,
        _ => None,
    }
}

/// Run the instruction of `site` by the leaf it has, which needs no frame, with the words it gets at
/// `words`, where those are then that it gives; `None` when it did nothing.
unsafe fn by_leaf<L: Lang>(f: *mut Frame<L>, site: &StepSite, leaf: ExtLeaf, words: *mut u64) -> Option<u32> {
    let (lang, th) = helpers::context(f);
    let regs = th.jit.room();
    site.give::<L>(regs, words);
    let how = match leaf(std::ptr::from_mut(lang).cast(), site.of, site.pc, regs.cast()) {
        0 => Some(DONE),
        2 => Some(HELD),
        _ => None,
    };
    if how.is_some() {
        site.take::<L>(regs, words);
    }
    site.clear::<L>(regs);
    how
}

/// Run the instruction of `site` for the code of `f`, entered on words. `words`: those it gets, and then
/// those it gives.
pub(super) unsafe extern "C" fn h_step<L: Lang>(f: *mut Frame<L>, site: *const StepSite, words: *mut u64) -> u32 {
    let site = &*site;
    if let Some(how) = site.leaf.and_then(|leaf| by_leaf(f, site, leaf, words)) {
        return how;
    }
    let (p, pc) = (&*site.of.cast::<Proto<L>>(), site.pc as usize);
    let i = super::insn_at(p, pc);
    let (lang, th) = helpers::parts(f);
    if !helpers::calls_may_nest(th) {
        return DECLINED;
    }
    if let Some(counts) = &mut th.jit.exits {
        counts.helper(p, pc, "step");
    }
    let top = th.jit.past(f);
    let own = th.frames.last_mut().unwrap_unchecked();
    own.pc = pc as u32 + u32::from(i.len);
    let base = own.base as usize;
    if let Err(e) = helpers::asked(lang, th) {
        (*f).exception = e;
        (*f).tail.raised = 1;
        th.jit.top = top;
        return THREW;
    }
    let regs = th.stack.as_mut_ptr().add(base);
    site.give::<L>(regs, words);
    let fast = i.op().is_some_and(|op| L::JIT_FAST_HOOKS && helpers::fast(lang, p, op, &i, regs));
    let ran = if fast { Ok(Ran::On) } else { helpers::one(lang, th, p, pc, i) };
    // It may have moved the stack.
    let regs = th.stack.as_mut_ptr().add(base);
    let how = match ran {
        Ok(Ran::Again) => DECLINED,
        Ok(ran) => {
            site.take::<L>(regs, words);
            if ran == Ran::Held { HELD } else { DONE }
        }
        Err(e) => {
            (*f).exception = e;
            (*f).tail.raised = 1;
            THREW
        }
    };
    site.clear::<L>(regs);
    th.jit.top = top;
    how
}

/// [`h_step`] for an [`Op::IterNext`] that gets the words of the iterator and its position alone.
pub(super) unsafe extern "C" fn h_next<L: Lang>(f: *mut Frame<L>, site: *const StepSite, words: *mut u64) -> u32 {
    let (lang, _) = helpers::context(f);
    let Some((value, position)) = lang.next_words(*words, *words.add(1)) else { return h_step(f, site, words) };
    let has = word::<L>(L::from_bool(value.is_some()));
    let value = value.unwrap_or_else(|| word::<L>(L::Value::default()));
    for (at, w) in (*site).next.into_iter().zip([value, has, position]) {
        match at {
            Some(at) => *words.add(at.into()) = w,
            None => release::<L>(w),
        }
    }
    DONE
}

pub(super) type HStep<L> = unsafe extern "C" fn(*mut Frame<L>, *const StepSite, *mut u64) -> u32;

/// [`h_step`] for one with a leaf, when that does it: nonzero, nothing changed, when it does not.
pub(super) unsafe extern "C" fn h_leaf<L: Lang>(f: *mut Frame<L>, site: *const StepSite, words: *mut u64) -> u32 {
    let site = &*site;
    let done = site.leaf.and_then(|leaf| by_leaf(f, site, leaf, words));
    u32::from(done != Some(DONE))
}

/// A function that code makes.
#[derive(Debug)]
pub(super) struct FnSite {
    /// The prototype whose instruction makes it, which the code keeps, and which of its functions.
    pub(super) of: *const u8,
    pub(super) child: usize,
    pub(super) captures: usize,
}

/// The word of the function of `site`. `given`: the words of the one that makes it and of what it
/// captures.
pub(super) unsafe extern "C" fn h_make_fn<L: Lang>(lang: *mut L, site: *const FnSite, given: *const u64) -> u64 {
    let (lang, site) = (&mut *lang, &*site);
    let q = &*site.of.cast::<Proto<L>>();
    let maker = value::<L>(*given);
    let captured = (0..site.captures).map(|k| Given::<L>(value::<L>(*given.add(1 + k))));
    word::<L>(lang.new_closure_by(&maker, &q.protos[site.child], captured))
}

pub(super) type HMakeFn<L> = unsafe extern "C" fn(*mut L, *const FnSite, *const u64) -> u64;

/// The word of a new cell that holds the value of `w`.
pub(super) unsafe extern "C" fn h_make_cell<L: Lang>(lang: *mut L, w: u64) -> u64 {
    let v = value::<L>(w);
    word::<L>((*lang).new_cell(v))
}

pub(super) type HMakeCell<L> = unsafe extern "C" fn(*mut L, u64) -> u64;

/// Have the cell of the word `cell` hold the value of `w`.
pub(super) unsafe extern "C" fn h_fill_cell<L: Lang>(cell: u64, w: u64) {
    L::cell_set(&value::<L>(cell), value::<L>(w));
}

pub(super) type HFillCell = unsafe extern "C" fn(u64, u64);
