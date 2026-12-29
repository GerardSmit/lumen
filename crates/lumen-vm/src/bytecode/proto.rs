//! Function prototypes (code, constants, child prototypes, line table, IC cells, tier
//! counters), closures, and the builder that assembles and verifies a prototype.

mod compact;
mod fold;
mod inline;
mod operands;
mod promote;
#[cfg(feature = "jit")]
mod splice;
pub use fold::{Fold, FoldUses, Moved};
pub use inline::LeafOp;
pub use promote::{FrameField, FrameLayout, FrameSlot};
pub use operands::{Operand, Storage};
#[cfg(feature = "jit")]
pub use splice::Inlined;

use std::cell::{Cell, RefCell};
use std::fmt;
use std::rc::Rc;

use super::insn::{self, decode, Insn, Insns, D_MAX, D_MIN, E_MAX, E_MIN};
use super::op::{Aux, Format, Op, CAPTURE_REG, CAPTURE_UPVAL, CMP_NEGATE, EXT_BASE, NIL_NULL};
use super::debug::{Code, DebugInfo, LocalVar, UpvalName};
use super::{Captures, Lang};
#[cfg(feature = "jit")]
use super::jit::ProtoJit;
use crate::exec::tier::TierCounters;
use crate::exec::IcSites;

/// The most states a cache site keeps (see [`IcSites`]).
pub const IC_WAYS: usize = 8;

/// The most registers a frame can have ([`Proto::max_stack`]).
pub const MAX_REGS: usize = u16::MAX as usize;

impl<L: Lang> Proto<L> {
    /// Ask for native code at the prototype's next entry, compiled synchronously. What replaces that
    /// code later compiles as for any other prototype. No effect while the JIT is off for the language.
    pub fn request_native(&self) {
        self.native_hint.set(true);
        #[cfg(feature = "jit")]
        if self.tier.fstate.get() == crate::exec::tier::FS_COLD {
            self.tier.fstate.set(crate::exec::tier::FS_PENDING);
        }
    }

    /// Whether [`Proto::request_native`] asked for native code.
    pub fn native_requested(&self) -> bool {
        self.native_hint.get()
    }

    /// Guard the parameters' tags at the pc-0 entry of native code compiled from now on:
    /// parameter `i` needs a tag whose bit is set in `masks[i]` (missing or 0: any).
    pub fn set_param_guards(&self, masks: impl Into<Box<[u64]>>) {
        let masks = masks.into();
        let n = self.nparams as usize;
        *self.guards.borrow_mut() = if masks.len() > n { masks[..n].into() } else { masks };
    }

    /// The masks [`Proto::set_param_guards`] set.
    pub fn param_guards(&self) -> Box<[u64]> {
        self.guards.borrow().clone()
    }
}

/// A compiled function: immutable once built (the IC cells and tier counters are interior
/// state). Built only by [`Builder::finish`], which verifies every operand the dispatch loop
/// reads unchecked.
#[repr(C)]
pub struct Proto<L: Lang> {
    // What a call by the interpreter reads comes first, in few cache lines.
    pub tier: TierCounters,
    pub nparams: u8,
    pub vararg: bool,
    /// Every call runs `Lang::bind_args` first (`Builder::bind`), not only one whose argument
    /// count differs from `nparams`.
    pub bind: bool,
    /// Registers the frame needs, including wide slots and call windows.
    pub max_stack: u16,
    /// The instruction words. A breakpoint patches an instruction to `debug::BREAK` (the
    /// original stays in `debug`); [`Proto::insn`] and [`Proto::insns`] decode the originals.
    pub code: Code,
    pub consts: Box<[L::Value]>,
    pub ics: IcSites<L::Ic, IC_WAYS>,
    pub data: L::ProtoData,
    /// Native code and its tier bookkeeping (see [`jit`](super::jit)).
    #[cfg(feature = "jit")]
    pub jit: ProtoJit,
    pub protos: Box<[Rc<Proto<L>>]>,
    /// `(pc, line)` at each line change, by pc.
    pub lines: Box<[(u32, u32)]>,
    pub ic_count: u32,
    /// Optional interpreter specialization, independent of native code.
    pub(super) numeric: std::cell::OnceCell<Option<Rc<super::numeric_leaf::Plan>>>,
    /// Serialized with the bytecode even when the host only interprets it.
    pub(super) native_hint: Cell<bool>,
    guards: RefCell<Box<[u64]>>,
    /// How many closures were made of it ([`Proto::note_function`]).
    pub(in crate::bytecode) closures: Cell<u32>,
    /// It has no code yet, only what closures of it need. The language writes it before anything
    /// runs it ([`Proto::fill`]).
    pub shell: bool,
    pub nupvals: u8,
    pub name: Rc<str>,
    /// Local variable and upvalue names, breakpoints and the debugging twin.
    pub debug: DebugInfo<L>,
    /// The context key this prototype was specialised for (0 for the base code); see
    /// [`Proto::variant`].
    pub ctx_key: u128,
    variants: RefCell<Vec<(u128, Rc<Proto<L>>)>>,
    /// One bit per word: an instruction starts there.
    starts: Box<[u64]>,
    /// The functions whose code runs in this prototype's frame.
    #[cfg(feature = "jit")]
    pub inlined: Option<Box<Inlined>>,
    #[cfg(feature = "jit")]
    pub(super) splice: splice::Splice<L>,
}

impl<L: Lang> Proto<L> {
    /// Gives a [shell](Proto::shell) the code of `written`. The closures made of it run that.
    ///
    /// # Safety
    /// Nothing holds a reference into `shell`: no frame runs it and nothing on the stack reads it.
    pub unsafe fn fill(shell: &Rc<Self>, written: Self) {
        debug_assert!(shell.shell && shell.nupvals == written.nupvals);
        written.closures.set(shell.closures.get());
        let at = Rc::as_ptr(shell).cast_mut();
        // SAFETY: the pointer covers the value, which nothing else looks at (see above).
        drop(unsafe { std::mem::replace(&mut *at, written) });
    }

    /// One more function runs the code, a closure or what the language has for one ([`Closure::shared`]).
    pub fn note_function(&self) {
        let before = self.closures.get();
        self.closures.set(before.saturating_add(1));
        #[cfg(feature = "jit")]
        if before == 1 {
            // Code may be for the one there was.
            crate::heap::over_at(self.closures.as_ptr() as usize);
        }
    }

    /// Whether so many closures were made of it that one more is nothing that code has to be told of.
    pub fn has_closures(&self) -> bool {
        self.closures.get() > 1
    }

    /// What the log calls it: its name, or where it starts.
    pub fn label(&self) -> std::borrow::Cow<'_, str> {
        if self.name.is_empty() { format!("@{}", L::first_line(self)).into() } else { (&*self.name).into() }
    }

    /// The source line of the instruction at `pc` (0 when unknown).
    pub fn line_at(&self, pc: usize) -> u32 {
        let i = self.lines.partition_point(|&(p, _)| p as usize <= pc);
        if i == 0 {
            0
        } else {
            self.lines[i - 1].1
        }
    }

    /// The instructions in order.
    pub fn insns(&self) -> Insns<'_, L> {
        Insns::new(self)
    }

    /// The instruction at `pc`.
    pub fn insn(&self, pc: usize) -> Option<Insn> {
        match self.debug.original(pc) {
            None => decode::<L>(&self.code, pc),
            Some(w) => {
                let mut words = [w, 0, 0];
                let n = (self.code.len() - pc).min(3);
                words[1..n].copy_from_slice(&self.code[pc + 1..pc + n]);
                decode::<L>(&words[..n], 0)
            }
        }
    }

    /// Whether an instruction starts at `pc`.
    #[inline]
    pub fn is_start(&self, pc: usize) -> bool {
        self.starts
            .get(pc / 64)
            .is_some_and(|w| w >> (pc % 64) & 1 != 0)
    }

    /// The start of the instruction covering word `pc`.
    pub fn insn_start(&self, pc: usize) -> usize {
        (0..=pc).rev().find(|&p| self.is_start(p)).unwrap_or(0)
    }

    /// The first IC cell of `slot`.
    #[inline(always)]
    pub fn ic(&self, slot: usize) -> &Cell<L::Ic> {
        self.ics.at(slot)
    }

    /// [`Proto::ic`], none while nothing was put in one of the site's cells.
    #[inline(always)]
    pub(super) fn known_ic(&self, slot: usize) -> Option<&Cell<L::Ic>> {
        self.ics.known(slot)
    }

    /// The bytes of its code, constants, caches and native code. What the constants hold is not in
    /// there, and neither are the functions in it ([`Proto::parts`]).
    pub fn bytes(&self) -> usize {
        use crate::footprint::block;
        let names = self.debug.locals.len() * size_of::<LocalVar>() + self.debug.upvals.len() * size_of::<UpvalName>();
        let bytes = size_of::<Self>()
            + block(size_of_val(&*self.code))
            + block(size_of_val(&*self.consts))
            + block(size_of_val(&*self.lines))
            + block(size_of_val(&*self.starts))
            + block(names)
            + self.ics.heap_bytes();
        #[cfg(feature = "jit")]
        let bytes = bytes + self.jit.bytes();
        bytes
    }

    /// The functions made in it, and the forms of it made for a context.
    pub fn parts(&self) -> Vec<Rc<Proto<L>>> {
        self.protos.iter().cloned().chain(self.variants.borrow().iter().map(|(_, p)| p.clone())).collect()
    }

    /// A disassembly listing.
    pub fn disassemble(&self) -> String {
        let mut s = String::new();
        for (pc, i) in self.insns() {
            s += &format!("{pc:5} {}\n", insn::render(&i));
        }
        s
    }
}

/// A function value's VM part: its prototype and captured upvalues. An upvalue is a captured
/// value, or a cell (a language value made by [`Lang::new_cell`]) for a captured-and-assigned
/// local. A language embeds this in its function object and traces `upvals` and the
/// prototype's `consts`.
pub struct Closure<L: Lang> {
    pub proto: Rc<Proto<L>>,
    /// Native code made for the only closure there is of a prototype takes these for constants.
    pub upvals: Captures<L::Value>,
    /// Made by [`Closure::over`], which counts it, or [`Closure::shared`].
    _counted: (),
}

impl<L: Lang> Closure<L> {
    pub fn new(proto: Rc<Proto<L>>, upvals: Box<[L::Value]>) -> Closure<L> {
        Closure::over(proto, upvals.into())
    }

    /// The closure of `proto` that captured `upvals`.
    #[inline]
    pub fn over(proto: Rc<Proto<L>>, upvals: Captures<L::Value>) -> Closure<L> {
        proto.note_function();
        Closure { proto, upvals, _counted: () }
    }

    /// A closure that captured nothing, for several functions of the language that differ in what it keeps
    /// for them itself. It is none of them: the language has to tell of each
    /// ([`Proto::note_function`]) before that runs.
    pub fn shared(proto: Rc<Proto<L>>) -> Closure<L> {
        Closure { proto, upvals: Default::default(), _counted: () }
    }
}

impl<L: Lang> Clone for Closure<L> {
    /// The same closure once more, not another one of its prototype: what it captured is the same.
    fn clone(&self) -> Self {
        Closure { proto: self.proto.clone(), upvals: self.upvals.clone(), _counted: () }
    }
}

/// Why [`Builder::finish`] rejected a prototype.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifyError {
    pub pc: usize,
    pub msg: String,
}

impl fmt::Display for VerifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "bytecode verify error at pc {}: {}", self.pc, self.msg)
    }
}

impl std::error::Error for VerifyError {}

/// A forward branch to patch ([`Builder::patch`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub struct Label(usize);

/// Assembles one prototype. Register operands are `u8`; constants, IC slots and child
/// prototypes are numbered in order of creation.
pub struct Builder<L: Lang> {
    code: Vec<u32>,
    consts: Vec<L::Value>,
    protos: Vec<Rc<Proto<L>>>,
    lines: Vec<(u32, u32)>,
    line: u32,
    ics: u32,
    nparams: u8,
    vararg: bool,
    bind: bool,
    nupvals: u8,
    reserve: u16,
    name: Rc<str>,
    locals: Vec<LocalVar>,
    upval_names: Vec<UpvalName>,
    fold: Option<(Fold, fold::Copies)>,
    shell: bool,
}

impl<L: Lang> Builder<L> {
    pub fn new(name: &str, nparams: u8, vararg: bool) -> Self {
        Builder {
            code: Vec::new(),
            consts: Vec::new(),
            protos: Vec::new(),
            lines: Vec::new(),
            line: 0,
            ics: 0,
            nparams,
            vararg,
            bind: false,
            nupvals: 0,
            reserve: nparams as u16,
            name: name.into(),
            locals: Vec::new(),
            upval_names: Vec::new(),
            fold: None,
            shell: false,
        }
    }

    /// The prototype is a [shell](Proto::shell).
    pub fn shell(&mut self) -> &mut Self {
        self.shell = true;
        self
    }

    /// Run `Lang::bind_args` on every call of this prototype (see [`Proto::bind`]).
    pub fn bind(&mut self, on: bool) -> &mut Self {
        self.bind = on;
        self
    }

    /// Word `pc` as emitted so far.
    pub fn word_at(&self, pc: usize) -> u32 {
        self.code[pc]
    }

    /// Overwrite word `pc` (an auxiliary word whose value is known only later, such as an
    /// extension op's branch target).
    pub fn set_word(&mut self, pc: usize, w: u32) {
        self.code[pc] = w;
    }

    /// The upvalue count closures of this prototype capture.
    pub fn upvals(&mut self, n: u8) -> &mut Self {
        self.nupvals = n;
        self
    }

    /// Make the frame at least `n` registers big (registers used only through `B == 0` /
    /// `C == 0` windows, or by extension ops).
    pub fn reserve(&mut self, n: u8) -> &mut Self {
        self.reserve_wide(n as usize)
    }

    /// [`Builder::reserve`] for frames of more than 256 registers (at most [`MAX_REGS`]); the
    /// registers past 255 are reached through [`Op::MoveFrom`] / [`Op::MoveTo`] and call windows.
    pub fn reserve_wide(&mut self, n: usize) -> &mut Self {
        self.reserve = self.reserve.max(n.min(MAX_REGS) as u16);
        self
    }

    /// The source line of the instructions emitted from now on.
    pub fn line(&mut self, line: u32) {
        self.line = line;
    }

    /// A local variable for debuggers: `name` lives in register `reg` (in a cell when `cell`:
    /// captured and assigned) while the pc is in `start..end`. Declare locals in source order;
    /// the n-th active one is what `getlocal(level, n)` reports.
    pub fn local(&mut self, name: &str, reg: u8, start: usize, end: usize, cell: bool) {
        self.local_wide(name, reg as u16, start, end, cell);
    }

    /// [`Builder::local`] for a register past 255.
    pub fn local_wide(&mut self, name: &str, reg: u16, start: usize, end: usize, cell: bool) {
        self.locals.push(LocalVar {
            name: name.into(),
            reg,
            start: start as u32,
            end: end as u32,
            cell,
        });
    }

    /// The names of the upvalues, in order.
    pub fn upval_names(&mut self, names: Vec<UpvalName>) {
        self.upval_names = names;
    }

    /// The pc of the next instruction.
    pub fn pc(&self) -> usize {
        self.code.len()
    }

    /// How many constants the pool has.
    pub fn const_count(&self) -> usize {
        self.consts.len()
    }

    pub fn konst(&mut self, v: L::Value) -> u32 {
        self.consts.push(v);
        (self.consts.len() - 1) as u32
    }

    pub fn child(&mut self, p: Rc<Proto<L>>) -> u32 {
        self.protos.push(p);
        (self.protos.len() - 1) as u32
    }

    fn mark_line(&mut self) {
        if self.lines.last().is_none_or(|&(_, l)| l != self.line) {
            self.lines.push((self.code.len() as u32, self.line));
        }
    }

    /// Emit a raw instruction word (any op, extension ops included).
    pub fn word(&mut self, w: u32) -> usize {
        self.mark_line();
        self.code.push(w);
        self.code.len() - 1
    }

    pub fn abc(&mut self, op: Op, a: u8, b: u8, c: u8) -> usize {
        debug_assert_eq!(op.info().format, Format::Abc);
        self.mark_line();
        self.code.push(insn::abc(op as u8, a, b, c));
        self.code.len() - 1
    }

    pub fn ad(&mut self, op: Op, a: u8, d: i16) -> usize {
        debug_assert_eq!(op.info().format, Format::Ad);
        self.mark_line();
        self.code.push(insn::ad(op as u8, a, d));
        self.code.len() - 1
    }

    /// An extension instruction word in `Abc` layout.
    pub fn ext(&mut self, op: u8, a: u8, b: u8, c: u8) -> usize {
        assert!(op >= EXT_BASE);
        self.mark_line();
        self.code.push(insn::abc(op, a, b, c));
        self.code.len() - 1
    }

    /// An auxiliary word.
    pub fn aux(&mut self, w: u32) {
        self.code.push(w);
    }

    /// `R(a) = K(k)` (`LoadK`, or `LoadKX` for a large index).
    pub fn load_k(&mut self, a: u8, k: u32) {
        match i16::try_from(k) {
            Ok(d) => {
                self.ad(Op::LoadK, a, d);
            }
            Err(_) => {
                self.abc(Op::LoadKX, a, 0, 0);
                self.aux(k);
            }
        }
    }

    /// `R(a) = n` for an integer, as `LoadInt` when it fits `D`; `None` otherwise.
    pub fn load_int(&mut self, a: u8, n: i64) -> Option<()> {
        let d = i16::try_from(n).ok()?;
        self.ad(Op::LoadInt, a, d);
        Some(())
    }

    /// A [`Aux::KeyIc`] op (`GetField` / `SetField` / `Method` with `a`, `b`; `GetGlobal` /
    /// `SetGlobal` with `a`) on constant `k`, with a fresh IC slot. Returns the slot.
    pub fn keyed(&mut self, op: Op, a: u8, b: u8, k: u32) -> u32 {
        assert_eq!(op.info().aux, Aux::KeyIc);
        let ic = self.ics;
        self.ics += 1;
        if k <= 0xffff && ic <= 0xffff {
            self.abc(op, a, b, 0);
            self.aux(k | ic << 16);
        } else {
            self.abc(op, a, b, 1);
            self.aux(k);
            self.aux(ic);
        }
        ic
    }

    /// A fresh IC slot for an extension op, which keeps the number in its operands.
    pub fn site(&mut self) -> u32 {
        self.ics += 1;
        self.ics - 1
    }

    /// A `SetField` that defines the field (see [`insn::DEFINES`]).
    pub fn define_field(&mut self, a: u8, b: u8, k: u32) {
        let ic = self.ics;
        self.ics += 1;
        self.abc(Op::SetField, a, b, insn::DEFINES as u8);
        self.aux(k);
        self.aux(ic);
    }

    /// `R(a) = closure(P(child))` capturing `caps` (`(CAPTURE_REG | CAPTURE_UPVAL, index)`).
    pub fn closure(&mut self, a: u8, child: u32, caps: &[(u8, u8)]) {
        self.ad(Op::NewClosure, a, child as i16);
        for &(kind, idx) in caps {
            self.code.push(insn::abc(Op::Capture as u8, kind, idx, 0));
        }
    }

    /// A forward branch with `a` (and `aux` for compare-and-jump ops), patched by
    /// [`Builder::patch`].
    pub fn jump(&mut self, op: Op, a: u8) -> Label {
        let pc = self.ad(op, a, 0);
        if op.info().aux == Aux::One {
            self.aux(0);
        }
        Label(pc)
    }

    /// A compare-and-jump `if (R(a) op R(b)) != negate then goto label`.
    pub fn cmp_jump(&mut self, op: Op, a: u8, b: u8, negate: bool) -> Label {
        let pc = self.ad(op, a, 0);
        self.aux(b as u32 | if negate { CMP_NEGATE } else { 0 });
        Label(pc)
    }

    /// A forward `JumpX` (24-bit offset), patched by [`Builder::patch`].
    pub fn jump_far(&mut self) -> Label {
        self.mark_line();
        self.code.push(insn::e(Op::JumpX as u8, 0));
        Label(self.code.len() - 1)
    }

    /// Point a forward branch at `target` (usually [`Builder::pc`]).
    pub fn patch(&mut self, l: Label, target: usize) -> Result<(), VerifyError> {
        let w = self.code[l.0];
        let op = Op::from_u8(insn::op_of(w)).expect("label on a core op");
        let len = if op.info().aux == Aux::One { 2 } else { 1 };
        let off = target as i64 - (l.0 + len) as i64;
        let too_far = || VerifyError {
            pc: l.0,
            msg: format!("branch offset {off} out of range"),
        };
        self.code[l.0] = if op.info().format == Format::E {
            if off < E_MIN as i64 || off > E_MAX as i64 {
                return Err(too_far());
            }
            insn::e(op as u8, off as i32)
        } else {
            if off < D_MIN as i64 || off > D_MAX as i64 {
                return Err(too_far());
            }
            (w & 0xffff) | ((off as i16 as u16) as u32) << 16
        };
        Ok(())
    }

    /// Patch to the next instruction.
    pub fn here(&mut self, l: Label) -> Result<(), VerifyError> {
        let pc = self.pc();
        self.patch(l, pc)
    }

    /// A branch with `a` (and `aux` for compare-and-jump ops) to an earlier `target`.
    pub fn jump_to(&mut self, op: Op, a: u8, aux: Option<u32>, target: usize) -> Result<(), VerifyError> {
        let pc = self.ad(op, a, 0);
        if let Some(x) = aux {
            self.aux(x);
        }
        self.patch(Label(pc), target)
    }

    /// Verify and build. The frame size is the largest register any instruction names, plus one
    /// (at least the [`Builder::reserve`]d size).
    pub fn finish(self, data: L::ProtoData) -> Result<Proto<L>, VerifyError> {
        self.finish_inner(data, None)
    }

    /// Like [`Builder::finish`], also accounting for the registers an extension
    /// instruction accesses. The callback returns an exclusive register bound,
    /// including implicit operands and scratch space. Use a conservative bound
    /// when an operation's footprint is not known. Explicit reservations remain
    /// a lower bound. Sizing runs in the verifier's existing instruction walk.
    pub fn finish_with_ext_regs(
        self,
        data: L::ProtoData,
        ext_regs: impl Fn(&Insn) -> usize,
    ) -> Result<Proto<L>, VerifyError> {
        self.finish_inner(data, Some(&ext_regs))
    }

    fn finish_inner(mut self, mut data: L::ProtoData, ext_regs: Option<&dyn Fn(&Insn) -> usize>) -> Result<Proto<L>, VerifyError> {
        #[cfg(not(target_family = "wasm"))]
        let input_words = self.code.len();
        self.run_fold(&mut data);
        let Builder {
            code,
            consts,
            protos,
            lines,
            ics,
            nparams,
            vararg,
            bind,
            nupvals,
            reserve,
            name,
            locals,
            upval_names,
            shell,
            ..
        } = self;
        let (max_stack, starts) = verify::<L>(&code, consts.len(), &protos, nupvals, ics, vararg, reserve, ext_regs)?;
        let proto = Proto {
            closures: Cell::new(0),
            shell,
            debug: DebugInfo::new(locals, upval_names),
            #[cfg(feature = "jit")]
            jit: ProtoJit::new(code.len()),
            native_hint: Cell::new(false),
            guards: RefCell::default(),
            numeric: Default::default(),
            tier: TierCounters::default(),
            code: Code::new(code),
            consts: consts.into(),
            protos: protos.into(),
            lines: lines.into(),
            ics: IcSites::new(ics as usize),
            ic_count: ics,
            nparams,
            vararg,
            bind,
            max_stack,
            nupvals,
            name,
            data,
            ctx_key: 0,
            variants: RefCell::new(Vec::new()),
            starts,
            #[cfg(feature = "jit")]
            inlined: None,
            #[cfg(feature = "jit")]
            splice: splice::Splice::default(),
        };
        #[cfg(not(target_family = "wasm"))]
        {
            static DUMP: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
            if *DUMP.get_or_init(|| std::env::var_os("LUMEN_VM_BC_DUMP").is_some()) {
                eprintln!(
                    "[vm] {} words={input_words}->{} registers={}\n{}",
                    proto.name, proto.code.len(), proto.max_stack, proto.disassemble()
                );
            }
        }
        Ok(proto)
    }
}

/// Check every operand the dispatch loop reads unchecked; returns the frame size and the
/// instruction-start bitmap.
fn verify<L: Lang>(
    code: &[u32],
    nconsts: usize,
    protos: &[Rc<Proto<L>>],
    nupvals: u8,
    nics: u32,
    vararg: bool,
    reserve: u16,
    ext_regs: Option<&dyn Fn(&Insn) -> usize>,
) -> Result<(u16, Box<[u64]>), VerifyError> {
    let mut starts = vec![0u64; code.len().div_ceil(64)];
    let mut max: usize = reserve as usize;
    let mut targets: Vec<(usize, usize)> = Vec::new();
    // How far `Raise` moved register 0, by instruction: a branch stays at one height.
    let mut raised = 0usize;
    let mut heights: Vec<(usize, usize)> = Vec::new();
    let mut pc = 0;
    let mut last_term = false;
    while pc < code.len() {
        let err = |msg: String| VerifyError { pc, msg };
        let i = decode::<L>(code, pc).ok_or_else(|| err(format!("bad instruction {:#x}", code[pc])))?;
        starts[pc / 64] |= 1 << (pc % 64);
        if raised != 0 {
            heights.push((pc, raised));
        }
        let next = pc + i.len as usize;
        last_term = false;
        let shift = raised;
        let mut reg = |r: usize| max = max.max(r + shift + 1);
        let k = |x: usize| {
            if x < nconsts {
                Ok(())
            } else {
                Err(err(format!("constant {x} out of range")))
            }
        };
        let up = |x: usize| {
            if x < nupvals as usize {
                Ok(())
            } else {
                Err(err(format!("upvalue {x} out of range")))
            }
        };
        let Some(op) = i.op() else {
            if let Some(registers) = ext_regs {
                max = max.max(registers(&i) + shift);
            }
            pc = next;
            continue;
        };
        let (a, b, c) = (i.a(), i.b(), i.c());
        match op.untyped() {
            Op::Nop | Op::PopHandler => {}
            Op::Capture => return Err(err("capture outside a closure".into())),
            Op::Move | Op::NewCell | Op::GetCell | Op::SetCell | Op::Neg | Op::Not | Op::Len | Op::IsKind => {
                reg(a);
                reg(b);
            }
            Op::LoadNil => reg(a + b),
            Op::LoadBool => {
                reg(a);
                targets.push((pc, next + c));
            }
            Op::LoadInt | Op::Running => reg(a),
            Op::LoadK => {
                reg(a);
                k(i.du())?;
            }
            Op::LoadKX => {
                reg(a);
                k(i.aux as usize)?;
            }
            Op::GetUpval | Op::GetUpvalCell | Op::SetUpvalCell => {
                reg(a);
                up(b)?;
            }
            Op::NewClosure => {
                reg(a);
                let child = protos
                    .get(i.du())
                    .ok_or_else(|| err(format!("child prototype {} out of range", i.du())))?;
                let n = child.nupvals as usize;
                if next + n > code.len() {
                    return Err(err("captures run past the end".into()));
                }
                for (j, &w) in code[next..next + n].iter().enumerate() {
                    if insn::op_of(w) != Op::Capture as u8 {
                        return Err(err(format!("missing capture {j}")));
                    }
                    match insn::a_of(w) as u8 {
                        CAPTURE_REG => reg(insn::b_of(w)),
                        CAPTURE_UPVAL => up(insn::b_of(w))?,
                        kind => return Err(err(format!("bad capture kind {kind}"))),
                    }
                }
                pc = next + n;
                continue;
            }
            Op::GetGlobal | Op::SetGlobal | Op::GetField | Op::SetField | Op::Method => {
                reg(a);
                if matches!(op, Op::GetField | Op::SetField | Op::Method) {
                    reg(b);
                }
                if op == Op::Method {
                    reg(a + 1);
                }
                if c > 1 && !(op == Op::SetField && c == insn::DEFINES) {
                    return Err(err("bad keyed form".into()));
                }
                k(i.k())?;
                if i.ic() >= nics as usize {
                    return Err(err(format!("IC slot {} out of range", i.ic())));
                }
            }
            Op::GetIndex
            | Op::SetIndex
            | Op::Add
            | Op::Sub
            | Op::Mul
            | Op::Div
            | Op::IDiv
            | Op::Mod
            | Op::Pow
            | Op::Eq
            | Op::Ne
            | Op::Lt
            | Op::Le
            | Op::Gt
            | Op::Ge => {
                reg(a);
                reg(b);
                reg(c);
            }
            Op::AddK | Op::SubK | Op::MulK | Op::DivK | Op::IDivK | Op::ModK | Op::PowK => {
                reg(a);
                reg(b);
                k(c)?;
            }
            Op::Concat => {
                if b > c {
                    return Err(err("empty concat range".into()));
                }
                reg(a);
                reg(c);
            }
            Op::Jump | Op::JumpBack | Op::JumpX => {
                targets.push((pc, i.target(pc).ok_or_else(|| err("branch before 0".into()))?));
                last_term = true;
            }
            Op::JumpIf | Op::JumpIfNot | Op::ForNPrep | Op::ForNLoop | Op::PushHandler => {
                reg(a);
                if matches!(op, Op::ForNPrep | Op::ForNLoop) {
                    reg(a + 2);
                }
                targets.push((pc, i.target(pc).ok_or_else(|| err("branch before 0".into()))?));
            }
            Op::ForGenPrep | Op::ForGenLoop => {
                reg(a + 3);
                targets.push((pc, i.target(pc).ok_or_else(|| err("branch before 0".into()))?));
            }
            Op::ForGenCall => {
                if c == 0 {
                    return Err(err("generic for without variables".into()));
                }
                reg(a + 5);
                reg(a + 2 + c);
            }
            Op::JumpIfEq | Op::JumpIfNe | Op::JumpIfLt | Op::JumpIfLe | Op::JumpIfGt | Op::JumpIfGe => {
                reg(a);
                reg((i.aux & 0xff) as usize);
                if i.aux & !(0xff | CMP_NEGATE) != 0 {
                    return Err(err("bad compare aux".into()));
                }
                targets.push((pc, i.target(pc).ok_or_else(|| err("branch before 0".into()))?));
            }
            Op::IterNext => {
                reg(a);
                reg(b + 1);
                reg(c);
            }
            Op::JumpIfNil => {
                reg(a);
                if i.aux & !(NIL_NULL | CMP_NEGATE) != 0 {
                    return Err(err("bad nil test aux".into()));
                }
                targets.push((pc, i.target(pc).ok_or_else(|| err("branch before 0".into()))?));
            }
            Op::MoveFrom | Op::MoveTo => {
                reg(a);
                reg(i.aux as usize);
            }
            Op::Raise => raised = raised.checked_add(i.aux as usize).filter(|&r| r < MAX_REGS).ok_or_else(|| err("raised too far".into()))?,
            Op::Lower => raised = raised.checked_sub(i.aux as usize).ok_or_else(|| err("lowered below the frame".into()))?,
            Op::Call | Op::CallWide | Op::Yield => {
                reg(a);
                if op == Op::CallWide {
                    if b != 0 || i.aux as usize >= MAX_REGS - a {
                        return Err(err("invalid wide call window".into()));
                    }
                    reg(a + i.aux as usize);
                } else if b > 0 {
                    reg(a + b - 1);
                }
                if c > 1 {
                    reg(a + c - 2);
                }
            }
            Op::TailCall | Op::Return if shift != 0 => return Err(err("a frame that leaves while raised".into())),
            Op::TailCall => {
                reg(a);
                if c != 0 {
                    reg(c - 1);
                }
                if b > 0 {
                    reg(a + b - 1);
                }
                last_term = true;
            }
            Op::Return => {
                reg(a);
                if b > 1 {
                    reg(a + b - 2);
                }
                last_term = true;
            }
            Op::Varargs => {
                if !vararg {
                    return Err(err("varargs in a fixed-arity function".into()));
                }
                reg(a);
                if b > 1 {
                    reg(a + b - 2);
                }
            }
            _ => unreachable!("typed arithmetic maps to a core operation"),
        }
        pc = next;
    }
    if !last_term || raised != 0 {
        return Err(VerifyError {
            pc: code.len(),
            msg: if raised != 0 { "code ends raised".into() } else { "code can run past its end".into() },
        });
    }
    let is_start = |t: usize| starts.get(t / 64).is_some_and(|w| w >> (t % 64) & 1 != 0);
    let height = |at: usize| heights.binary_search_by_key(&at, |&(pc, _)| pc).map_or(0, |k| heights[k].1);
    for (from, t) in targets {
        if !is_start(t) {
            return Err(VerifyError {
                pc: from,
                msg: format!("branch to {t}, not an instruction"),
            });
        }
        if height(from) != height(t) {
            return Err(VerifyError {
                pc: from,
                msg: format!("branch to {t} at another height of the frame"),
            });
        }
    }
    if max > MAX_REGS {
        return Err(VerifyError {
            pc: 0,
            msg: format!("more than {MAX_REGS} registers"),
        });
    }
    Ok((max.max(1) as u16, starts.into()))
}

/// Everything a [`Builder`] collects, as a bytecode image stores it ([`Proto::from_parts`]).
pub struct Parts<L: Lang> {
    pub code: Vec<u32>,
    pub consts: Vec<L::Value>,
    pub protos: Vec<Rc<Proto<L>>>,
    pub lines: Vec<(u32, u32)>,
    pub ics: u32,
    pub nparams: u8,
    pub vararg: bool,
    pub bind: bool,
    pub nupvals: u8,
    pub reserve: u16,
    pub name: Rc<str>,
    pub locals: Vec<LocalVar>,
    pub upval_names: Vec<UpvalName>,
    pub data: L::ProtoData,
}

impl<L: Lang> Proto<L> {
    /// A prototype from its parts (a decoded image), verified as [`Builder::finish`] verifies.
    pub fn from_parts(p: Parts<L>) -> Result<Proto<L>, VerifyError> {
        let b = Builder {
            code: p.code,
            consts: p.consts,
            protos: p.protos,
            lines: p.lines,
            line: 0,
            ics: p.ics,
            nparams: p.nparams,
            vararg: p.vararg,
            bind: p.bind,
            nupvals: p.nupvals,
            reserve: p.reserve,
            name: p.name,
            locals: p.locals,
            upval_names: p.upval_names,
            fold: None,
            shell: false,
        };
        b.finish(p.data)
    }
}

impl<L: Lang> Proto<L> {
    /// A prototype like this one with other code, line table and data (constants, child
    /// prototypes and IC slots shared or copied; fresh tier and JIT state), verified.
    pub(super) fn with_code(
        &self,
        code: Vec<u32>,
        lines: Vec<(u32, u32)>,
        data: L::ProtoData,
    ) -> Result<Proto<L>, VerifyError> {
        let (max_stack, starts) = verify::<L>(
            &code,
            self.consts.len(),
            &self.protos,
            self.nupvals,
            self.ic_count,
            self.vararg,
            self.max_stack,
            None,
        )?;
        Ok(Proto {
            closures: Cell::new(0),
            shell: false,
            debug: DebugInfo::default(),
            #[cfg(feature = "jit")]
            jit: ProtoJit::new(code.len()),
            code: Code::new(code),
            consts: self.consts.clone(),
            protos: self.protos.clone(),
            lines: lines.into(),
            ics: IcSites::new(self.ic_count as usize),
            ic_count: self.ic_count,
            native_hint: Cell::new(false),
            guards: RefCell::default(),
            numeric: Default::default(),
            tier: TierCounters::default(),
            nparams: self.nparams,
            vararg: self.vararg,
            bind: self.bind,
            max_stack,
            nupvals: self.nupvals,
            name: self.name.clone(),
            data,
            ctx_key: self.ctx_key,
            variants: RefCell::new(Vec::new()),
            starts,
            #[cfg(feature = "jit")]
            inlined: None,
            #[cfg(feature = "jit")]
            splice: splice::Splice::default(),
        })
    }

    /// The most variants one prototype keeps; further keys run the base code.
    pub const MAX_VARIANTS: usize = 16;

    /// A copy of this prototype for context key `key`: same code, child prototypes and IC
    /// layout, `overrides` (`(constant index, value)`) replacing constants, fresh tier and JIT
    /// state. The JIT compiles it as an ordinary prototype, so each override is a constant the
    /// compiler sees (a folded dictionary slot, a known value kind) and
    /// [`Lang::jit_entry_reg`] can read `p.ctx_key` to declare parameter kinds.
    pub fn specialize(
        &self,
        key: u128,
        overrides: &[(u32, L::Value)],
        data: L::ProtoData,
    ) -> Result<Proto<L>, VerifyError> {
        let mut consts = self.consts.to_vec();
        for (k, v) in overrides {
            match consts.get_mut(*k as usize) {
                Some(c) => *c = v.clone(),
                None => {
                    return Err(VerifyError {
                        pc: 0,
                        msg: format!("variant constant {k} out of range"),
                    })
                }
            }
        }
        let lines = self.lines.to_vec();
        let mut p = self.with_code(self.code.to_vec(), lines, data)?;
        p.consts = consts.into();
        p.ctx_key = key;
        // A variant has its own tier state, but it starts with the same
        // declared signature and compilation request as the base prototype.
        p.set_param_guards(self.param_guards());
        if self.native_requested() {
            p.request_native();
        }
        Ok(p)
    }

    /// The variant of this (base) prototype for `key`, built by `make` on first use (it returns
    /// the constant overrides and the variant's language data) and cached. The key is whatever
    /// small context the language specialises on: an instantiation's type arguments, the kinds
    /// of the arguments at a call site. After [`Proto::MAX_VARIANTS`] keys, or when `make`
    /// declines (`None`), the base prototype itself is returned.
    pub fn variant(
        self: &Rc<Self>,
        key: u128,
        make: impl FnOnce() -> Option<(Vec<(u32, L::Value)>, L::ProtoData)>,
    ) -> Rc<Proto<L>> {
        if key == self.ctx_key {
            return self.clone();
        }
        if let Some((_, p)) = self.variants.borrow().iter().find(|(k, _)| *k == key) {
            return p.clone();
        }
        if self.variants.borrow().len() >= Self::MAX_VARIANTS {
            return self.clone();
        }
        let Some((overrides, data)) = make() else { return self.clone() };
        match self.specialize(key, &overrides, data) {
            Ok(p) => {
                let p = Rc::new(p);
                self.variants.borrow_mut().push((key, p.clone()));
                p
            }
            Err(_) => self.clone(),
        }
    }

    /// The variants built so far, with their keys.
    pub fn variants(&self) -> Vec<(u128, Rc<Proto<L>>)> {
        self.variants.borrow().clone()
    }
}

/// A context key from the kinds of `values`: the first byte of each value is its tag (the layout
/// contract every `Lang::Value` follows), packed into a key, so a call site that passes ints
/// and one that passes floats get different keys. At most 15 values count; the key is never 0.
pub fn kind_key<V: crate::value::VmValue>(values: &[V]) -> u128 {
    let mut key = 1u128;
    for v in values.iter().take(15) {
        // SAFETY: every value starts with its tag byte (the layout contract).
        let tag = unsafe { *(v as *const V as *const u8) };
        key = key << 8 | tag as u128;
    }
    key
}
