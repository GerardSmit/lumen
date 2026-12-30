//! Descriptions of the functions that Lumen IR compiled (`crate::ir`), and what the engine needs
//! around them: the frame layout and the name and property caches of a function ([`Chunk`]), the
//! entry into its shared-VM body ([`run`], [`enter_frame`]), and the reference to its names and
//! call sites that its instructions carry ([`Op`]).
//!
//! The tree-walker is the reference oracle. A function either has an IR body or runs in the
//! tree-walker; there is no partial compilation and no deoptimization.
//!
//! Tier selection (see `Interp::tier`): `bytecode` (default) or `interp` (IR is never entered; the
//! tree-walker runs). Compilation kicks in at `tier_threshold` calls (0 = immediately).
//! Selectable via the `LUMEN_TIER` / `LUMEN_TIER_THRESHOLD` env vars, the CLI's `--tier`, or
//! `Engine::set_tier`.

#[cfg(feature = "compiler")]
pub(crate) mod array_destructure;
#[cfg(feature = "compiler")]
pub(crate) mod array_iterator_step;
pub(crate) mod class_fields;
pub(crate) mod ctor_plan;
pub(crate) mod iter_fast;
#[cfg(feature = "compiler")]
mod capture_scan;
#[cfg(feature = "compiler")]
pub(crate) use capture_scan::CaptureScan;
#[cfg(all(feature = "compiler", feature = "parallel"))]
pub(crate) use capture_scan::function_free_identifiers;
#[cfg(feature = "compiler")]
pub(crate) mod ext_ops;
pub(crate) mod for_await;
pub(crate) mod generator;
#[cfg(feature = "compiler")]
pub(crate) mod inline_callback;
mod memsize;
#[cfg(feature = "compiler")]
mod name_path;
pub(crate) mod reflect;
pub(crate) use memsize::ChunkBytes;
pub(crate) mod positions;
mod prepared_call;
pub(crate) use prepared_call::PreparedCall;
#[cfg(feature = "compiler")]
pub(crate) mod walk;
pub(crate) mod serialize;
#[cfg(feature = "compiler")]
pub(crate) mod shared;
/// JS on the shared bytecode loop, as a `lumen_vm::bytecode::Lang` (for debuggers).
#[cfg(feature = "compiler")]
pub use shared::JsLang;

use crate::value::Gc;
use std::rc::Rc;

use crate::interpreter::{Abrupt, Env, Interp};
use crate::value::Value;

/// Execution tier. `Interp` must not touch any codegen path at all; `Bytecode` (the default)
/// compiles eligible functions to bytecode, run on the shared loop. The string `"jit"` (CLI
/// `--tier`, `LUMEN_TIER`) is accepted as an alias for `Bytecode`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tier {
    Interp,
    Bytecode,
}

/// Per-site property inline-cache state. `depth == IC_EMPTY` means the site has not cached yet.
/// Otherwise the property was last found as an own, non-accessor data property of the object
/// `depth` prototype hops above the receiver, at `entries` slot `slot` — and every hop below the
/// holder had *no* own property of that name. A hit re-validates all of that (each hop plain and
/// missing `name`, the holder's cached slot still keyed `name`), so a stale cache — including a
/// *different* object reaching this shared per-site cache — can only cost time, never correctness.
///
/// `recv_shape` / `holder_shape` are the receiver's and holder's [object shapes] at cache time.
/// For a `depth == 0` or `depth == 1` hit on non-exotic objects they turn validation into shape-
/// id compares (no per-hop key/hash checks): shapes are shared across structurally-identical
/// objects, so matching one recorded from object A on object B guarantees B's `slot` maps `name`
/// too. Deeper hits, exotics (arrays), and shape misses fall back to the key-checked walk.
///
/// [object shapes]: crate::value::Props::shape
#[derive(Clone, Copy, PartialEq)]
pub struct IcState {
    pub recv_shape: u32,
    pub holder_shape: u32,
    pub slot: u32,
    pub depth: u8,
    /// Bit 0: `mid_shape` was recorded (`depth ≥ 2`); bit 1: `mid2_shape` too (depth 3). [`IC_OPEN`] at a
    /// site that stores over a value. [`IC_ARRAYS`].
    pub mid_ok: u8,
    /// The intermediate (depth-1) hop's shape for a `depth == 2` hit: a match proves that hop
    /// still lacks the name, making the two-hop shape fast path sound. At a site that stores over a value,
    /// this and `mid2_shape` are the halves of the address of the object it did so in last.
    pub mid_shape: u32,
    /// The depth-2 hop's shape for a `depth == 3` hit (three-level class hierarchies put base
    /// methods three hops from an instance; without this they'd re-walk every access). Recorded
    /// iff `mid_ok & 2`.
    pub mid2_shape: u32,
}

impl IcState {
    /// The way of a site that found the entry `slot` of `o` itself.
    pub(crate) fn own(o: &crate::value::Object, slot: u32) -> IcState {
        let shape = o.props.shape();
        let mid_ok = if crate::value::Kinds::ORDINARY.has(o.exotic) { 0 } else { IC_ARRAYS };
        IcState { recv_shape: shape, holder_shape: shape, slot, depth: 0, mid_ok, mid_shape: 0, mid2_shape: 0 }
    }

    /// This way after it stored over a value of the object at `at`.
    pub(crate) fn stored_in(self, at: usize) -> IcState {
        IcState { mid_shape: at as u32, mid2_shape: (at as u64 >> 32) as u32, ..self }
    }

    /// The kinds that the object of every level is of.
    #[inline(always)]
    pub(crate) fn kinds(&self) -> crate::value::Kinds {
        if self.mid_ok & IC_ARRAYS != 0 { crate::value::Kinds::PLAIN } else { crate::value::Kinds::ORDINARY }
    }
}

/// `mid_ok` flag of the way of a site that stores over a value: that it does so again and again is noted
/// ([`crate::value::expect_writes`]), and code for it need not look whether something relies on that value.
pub const IC_OPEN: u8 = 1;
/// `mid_ok` flag of a way of which some level is an array. The name of the site is neither `length` nor an
/// index then ([`crate::value::Kinds::with`]).
pub const IC_ARRAYS: u8 = 4;
pub const IC_EMPTY: u8 = u8::MAX;
/// `IcState::depth` marker for a cached ABSENT property: on a receiver of `recv_shape`, `name`
/// is missing along the entire (all plain) prototype chain. The chain's
/// shapes sit in recv_shape/mid_shape/mid2_shape/holder_shape in walk order with the level
/// count in `slot` (1-4); a hit re-walks the live chain validating each shape and yields
/// `undefined`. Shape-only proof is sound for absence: a shape pins the exact key set of a
/// non-elem-mode map, and every level's exotic/side-table gates are re-checked live.
pub const IC_ABSENT: u8 = 0xFC;
/// Way count of a property IC site; the probes walk all of them (objects of a few kinds, each with or
/// without some of its optional properties, are that many shapes, and a site with more of them than
/// ways derives them again and again).
pub const PROP_IC_WAYS: usize = 8;
/// Flag bit OR'd into `IcState::depth` when the resolved entry is an accessor with a getter:
/// the read calls it (`Interp::get_prop_ic`). The data probes, and every JIT reader of the
/// states (which want exact depths), ignore such states. Only meaningful while `depth < 0x80`.
pub const IC_GETTER: u8 = 0x20;
/// Deepest prototype hop that a miss looks at. A way has room for the shapes of three.
pub const IC_MAX_DEPTH: u8 = 4;
/// `IcState::depth` marker for a property-*creation* cache (constructor `this.x = v` on a fresh
/// shape): `recv_shape` is the shape BEFORE the insert and `mid_shape` holds the
/// [`crate::value::proto_epoch`] at fill. A hit requires the same shape, the same receiver
/// prototype *identity* (weak-pinned by identity in `Interp::creation_pins` — same shape does NOT
/// imply same proto), an unchanged epoch (no marked prototype mutated, no proto swap, no defineProperty
/// anywhere), a live `extensible` receiver, and a non-index name (guaranteed at fill): together
/// they re-prove the fill-time chain walk ("no hop has an own copy / setter / non-writable shadow
/// of this name"), so the insert can skip the whole `OrdinarySet` walk.
pub const IC_CREATE: u8 = 0xFD;

/// Per-site free-name inline-cache state (`LoadName` / `LoadNameForCall`): the last successful
/// *depth-0* resolution — the name was found directly in the scope the chunk runs under (`env`),
/// as a plain initialized binding (no `with` object on that scope, no live module import).
///
/// A hit revalidates: (1) the current env is *the same allocation* — `env` compares raw pointers,
/// which is ABA-safe because `Chunk::name_pins` holds a `Weak` to the cached scope, pinning its
/// allocation for the cache's lifetime; (2) the scope's [`crate::interpreter::VarMap`] generation
/// is unchanged — every structural map mutation bumps it, so `binding` still points at the live
/// entry *and* no insert/remove could have changed what the name resolves to. Depth-0-only is
/// what makes the generation check complete: with no intermediate scopes between start and
/// holder, there is nothing else whose mutation could re-route the name (a sloppy direct `eval`
/// hoisting into this scope, or a `delete`, is an insert/remove here and bumps the generation).
///
/// In-place binding writes don't bump the generation, so a hit reads the *live* value and the
/// live `initialized` flag through the pointer — both exactly what the slow path would see.
///
/// A second mode covers *globals* (`Math`, a script-level `var`, a top-level function): when the
/// chunk's env IS the global scope (no intermediate scopes to guard), a resolution that missed
/// the scope and landed on an own data property of the ordinary global object caches
/// `(env|1, shape<<32|slot, gen)` — the low bit of `env` tags the mode (scope pointers are
/// ≥8-aligned). A hit revalidates the scope generation (no shadowing binding appeared) and the
/// global object's shape (same ordered key layout ⇒ the slot still maps this name), then
/// re-checks `accessor` at the slot (attributes are not part of the shape).
///
/// A third mode (bit 2, tag 4; seeded by `Chunk::name_path_fill`) covers the same globals read
/// from a function nested in a chain of up to [`STATIC_CHAIN`] closure scopes under the global
/// scope (every function of a bundle wrapped in an IIFE). `env` is the chain's innermost scope
/// `A`, which is the run env of a chunk without an activation, or its parent when the chunk makes
/// one (a pristine activation, generation 0). `gen` is `A`'s generation, `act_gen` the global
/// scope's, `binding` as in global mode; the chain length and the generations of the scopes
/// above `A` are in the cache's [`NameChain`]. Scopes are only ever created with their parent,
/// so a match of `A` (pinned like any cached scope) proves the chain; the generations prove no
/// scope on it gained the name (a sloppy direct `eval` `var` or a later script's
/// `let`/`const`/`class` is an insert), and the last scope's parent must be this interp's global
/// scope. No chain scope is a `with` scope (fixed at creation). Only the native code reads this
/// mode.
#[derive(Clone, Copy, PartialEq)]
pub struct NameIc {
    /// `Rc::as_ptr` of the scope at cache time (0 = empty). Low tag bits (scope allocations
    /// are ≥8-aligned): bit 0 = global-object mode; bit 1 = depth-1 mode, where the pointer
    /// is the current env's PARENT — the current env is this chunk's activation, whose fresh
    /// per-call pointer could never hit an exact compare (see `Chunk::name_ic_fill`).
    pub env: usize,
    /// Scope mode: the resolved `&Binding` within that scope's map. Global mode: shape<<32|slot.
    /// `u64` (not `usize`) so the packing is well-defined on 32-bit targets (wasm).
    pub binding: u64,
    /// Generation of the map holding `binding` at fill time (structural changes invalidate).
    pub gen: u32,
    /// Depth-1 mode: the activation's post-construction generation — chunk-determined (the
    /// cap_inits insert count), so it validates EVERY fresh activation of this chunk while
    /// catching a sloppy inner eval's var hoisted into a live one. 0 otherwise.
    pub act_gen: u32,
}

/// Longest chain of scopes (the anchor included, the global scope excluded) a static-global
/// [`NameIc`] covers.
pub const STATIC_CHAIN: usize = 4;

/// A name's cache as native code checks it ([`Chunk::name_proof`]): the running environment is at
/// `anchor` and each generation word holds its value; then
/// the name is what `holder` says. The anchor owns the other scopes, so the addresses stay valid
/// while it matches and `pin` keeps its allocation.
#[cfg(feature = "jit")]
pub(crate) struct NameProof {
    pub anchor: usize,
    pub pin: std::rc::Weak<std::cell::RefCell<crate::interpreter::Scope>>,
    /// The scopes that have to stay as they are.
    pub scopes: Vec<Env>,
    pub holder: NameHolder,
}

/// The state of a name's cache: [`Chunk::name_proof`] gives the same as long as that stays.
#[cfg(feature = "jit")]
#[derive(PartialEq)]
pub(crate) struct NameState {
    ic: NameIc,
    path: Option<(usize, usize, u32)>,
}

#[cfg(feature = "jit")]
pub(crate) enum NameHolder {
    /// Entry `slot` of the global object, while the interpreter's global scope is `env` and that
    /// object has `shape`.
    Global { env: usize, shape: u32, slot: u32 },
    /// A binding, of another module when `import`.
    Binding { at: *const crate::interpreter::Binding, import: bool },
}

#[cfg(feature = "jit")]
impl NameProof {
    fn new(anchor: &Env, scopes: Vec<Env>, holder: NameHolder) -> Self {
        Self {
            anchor: Rc::as_ptr(anchor) as usize,
            pin: Rc::downgrade(anchor),
            scopes,
            holder,
        }
    }
}

/// The part of a static-global [`NameIc`] that does not fit in it: how many scopes the chain
/// holds and the generations of all but the anchor (whose generation is `NameIc::gen`).
#[derive(Clone, Copy)]
pub struct NameChain {
    pub depth: u32,
    pub gens: [u32; STATIC_CHAIN - 1],
}

impl NameChain {
    pub const EMPTY: NameChain = NameChain {
        depth: 0,
        gens: [0; STATIC_CHAIN - 1],
    };
}

impl NameIc {
    pub const EMPTY: NameIc = NameIc {
        env: 0,
        binding: 0,
        gen: 0,
        act_gen: 0,
    };
}

impl IcState {
    pub const EMPTY: IcState = IcState {
        recv_shape: 0,
        holder_shape: 0,
        slot: 0,
        depth: IC_EMPTY,
        mid_ok: 0,
        mid_shape: 0,
        mid2_shape: 0,
    };
}

impl lumen_vm::exec::IcSlot for IcState {
    const EMPTY: IcState = IcState::EMPTY;

    #[inline(always)]
    fn is_empty(&self) -> bool {
        self.depth == IC_EMPTY
    }

    fn covers(&self, now: &IcState) -> bool {
        let found = |s: &IcState| (s.recv_shape, s.holder_shape, s.slot, s.depth, s.mid_ok);
        // The other halves of an own way are of the last object only.
        let between = |s: &IcState| (s.mid_shape, s.mid2_shape);
        found(self) == found(now) && (self.depth == 0 || between(self) == between(now))
    }

    #[cfg(feature = "jit")]
    fn is_early(&self, usual: &IcState) -> bool {
        use crate::value::{is_early, SHAPE_PLACE};
        let ok = |s: &IcState| if s.depth == 0 { s.mid_ok & !IC_OPEN } else { s.mid_ok };
        let found = |s: &IcState| (s.holder_shape & !SHAPE_PLACE, s.slot, s.depth, ok(s));
        let between = |s: &IcState| (s.mid_shape, s.mid2_shape);
        is_early(self.recv_shape, usual.recv_shape)
            && found(self) == found(usual)
            && (self.depth == 0 || self.holder_shape == usual.holder_shape && between(self) == between(usual) || self.depth == IC_CREATE)
    }
}

/// The property inline caches of a code unit.
#[cfg_attr(not(feature = "compiler"), allow(dead_code))]
pub(crate) type PropCaches = lumen_vm::exec::IcSites<IcState, PROP_IC_WAYS>;

/// Which update `UpdateLocal` performs, and the value it leaves on the stack: `Pre*` push the
/// updated value, `Post*` push the original (coerced) value, `*Discard` push nothing (the update
/// is a statement or a `for` update — its value is unobservable).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdKind {
    PreInc,
    PreDec,
    PostInc,
    PostDec,
    IncDiscard,
    DecDiscard,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ArithKind {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    UShr,
}

impl ArithKind {
    #[cfg(feature = "compiler")]
    fn name(self) -> &'static str {
        match self {
            ArithKind::Add => "+",
            ArithKind::Sub => "-",
            ArithKind::Mul => "*",
            ArithKind::Div => "/",
            ArithKind::Mod => "%",
            ArithKind::BitAnd => "&",
            ArithKind::BitOr => "|",
            ArithKind::BitXor => "^",
            ArithKind::Shl => "<<",
            ArithKind::Shr => ">>",
            ArithKind::UShr => ">>>",
        }
    }
    #[inline(always)]
    #[cfg(feature = "compiler")]
    fn num(self, a: f64, b: f64) -> f64 {
        use crate::eval::to_int32 as i32_;
        match self {
            ArithKind::Add => a + b,
            ArithKind::Sub => a - b,
            ArithKind::Mul => a * b,
            ArithKind::Div => a / b,
            ArithKind::Mod => crate::eval::js_mod(a, b),
            ArithKind::BitAnd => (i32_(a) & i32_(b)) as f64,
            ArithKind::BitOr => (i32_(a) | i32_(b)) as f64,
            ArithKind::BitXor => (i32_(a) ^ i32_(b)) as f64,
            ArithKind::Shl => i32_(a).wrapping_shl(i32_(b) as u32 & 31) as f64,
            ArithKind::Shr => (i32_(a) >> (i32_(b) as u32 & 31)) as f64,
            ArithKind::UShr => ((i32_(a) as u32) >> (i32_(b) as u32 & 31)) as f64,
        }
    }
}

/// What an instruction of a function that Lumen IR wrote refers to by number: a variable's read
/// or write with its cache, or a call site (see [`Chunk::for_ir`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    /// A read of the variable named `names[.0]`, with name cache `.1`.
    LoadName(u32, u32),
    /// A write of the variable named `names[.0]`, with name cache `.1`.
    StoreNameCached(u32, u32),
    Call(u8),
    New(u8),
}

pub struct Chunk {
    ops: Vec<Op>,
    names: Vec<Rc<str>>,
    pub(crate) n_slots: usize,
    /// Parameter positions map onto slots [0, n_params).
    #[cfg_attr(not(feature = "compiler"), allow(dead_code))]
    n_params: usize,
    /// Slot holding the ordinary function's materialized `arguments` object.
    #[cfg_attr(not(feature = "compiler"), allow(dead_code))]
    arguments_slot: Option<u16>,
    uses_this: bool,
    /// The rest parameter's slot: seeded with an array of the arguments past `n_params`.
    #[cfg_attr(not(feature = "compiler"), allow(dead_code))]
    rest_slot: Option<u16>,
    /// One [`NameIc`] slot per free-name op, persisting across calls.
    name_caches: Vec<std::cell::Cell<NameIc>>,
    /// Chain data of the static-global caches (parallel to `name_caches`).
    name_chains: Vec<std::cell::Cell<NameChain>>,
    #[cfg(feature = "compiler")]
    name_paths: Vec<std::cell::RefCell<Option<name_path::NamePath>>>,
    /// Weak handles pinning each name cache's scope allocation (parallel to `name_caches`), so
    /// the cached raw `env` pointer can never be recycled into a different scope while cached.
    name_pins: std::cell::RefCell<
        Vec<Option<std::rc::Weak<std::cell::RefCell<crate::interpreter::Scope>>>>,
    >,
    /// A derived class constructor: returns apply the derived [[Construct]] rule.
    derived: bool,
    /// The source positions of the call sites, for stack traces (see [`positions`]).
    positions: Box<[u8]>,
    /// The shared-loop function of this chunk (`None`: the function object holds it).
    #[cfg(feature = "compiler")]
    shared: std::cell::OnceCell<Option<Box<lumen_vm::bytecode::Closure<shared::JsLang>>>>,
}

/// What an instruction of a function that Lumen IR wrote refers to by number (see [`Chunk::for_ir`]).
#[cfg(feature = "compiler")]
#[derive(Clone, Copy)]
pub(crate) enum IrRef {
    /// A read of the variable with this name.
    Read(u32),
    Write(u32),
    /// A call, or a `new` with `construct`, at a source position.
    Site { construct: bool, pos: u32 },
}

/// What [`Chunk::for_ir`] needs to know of a function.
#[cfg(feature = "compiler")]
#[derive(Default)]
pub(crate) struct IrFrame {
    /// Field keys and variable names.
    pub(crate) names: Vec<Rc<str>>,
    /// What the instructions refer to by number, in that order.
    pub(crate) refs: Vec<IrRef>,
    /// The first registers are the parameters, then come the hidden slots. `this` follows them.
    pub(crate) params: usize,
    pub(crate) slots: usize,
    pub(crate) arguments: Option<u16>,
    pub(crate) rest: Option<u16>,
    pub(crate) this: bool,
    pub(crate) derived: bool,
}

impl Chunk {
    /// The chunk of a function that Lumen IR wrote: how its frame is laid out, its names and their
    /// caches, and the source positions of its calls. Its ops are what the instructions of the
    /// function refer to by number ([`IrFrame::refs`]), each read or write of a variable with a
    /// cache of its own.
    #[cfg(feature = "compiler")]
    pub(crate) fn for_ir(frame: &IrFrame) -> Rc<Chunk> {
        let ops: Vec<Op> = frame
            .refs
            .iter()
            .enumerate()
            .map(|(c, r)| match *r {
                IrRef::Read(n) => Op::LoadName(n, c as u32),
                IrRef::Write(n) => Op::StoreNameCached(n, c as u32),
                IrRef::Site { construct: true, .. } => Op::New(0),
                IrRef::Site { .. } => Op::Call(0),
            })
            .collect();
        let sites: Vec<u32> = frame.refs.iter().filter_map(|r| match *r {
            IrRef::Site { pos, .. } => Some(pos),
            _ => None,
        }).collect();
        let positions = positions::encode(&ops, &sites);
        let caches = ops.len();
        Rc::new(Chunk {
            ops,
            names: frame.names.clone(),
            n_slots: frame.slots,
            n_params: frame.params,
            arguments_slot: frame.arguments,
            uses_this: frame.this,
            rest_slot: frame.rest,
            name_caches: vec![std::cell::Cell::new(NameIc::EMPTY); caches],
            name_chains: vec![std::cell::Cell::new(NameChain::EMPTY); caches],
            name_paths: (0..caches).map(|_| std::cell::RefCell::new(None)).collect(),
            name_pins: std::cell::RefCell::new(vec![None; caches]),
            derived: frame.derived,
            positions,
            // Its instructions are in the function object, not here.
            shared: std::cell::OnceCell::from(None),
        })
    }

    /// What this chunk was made of with [`Chunk::for_ir`].
    #[cfg(all(feature = "compiler", feature = "embed"))]
    pub(crate) fn ir_frame(&self) -> IrFrame {
        let part = |(pc, op): (usize, &Op)| match *op {
            Op::LoadName(n, _) => IrRef::Read(n),
            Op::StoreNameCached(n, _) => IrRef::Write(n),
            Op::New(_) => IrRef::Site { construct: true, pos: self.call_site_pos(pc) },
            _ => IrRef::Site { construct: false, pos: self.call_site_pos(pc) },
        };
        IrFrame {
            names: self.names.clone(),
            refs: self.ops.iter().enumerate().map(part).collect(),
            params: self.n_params,
            slots: self.n_slots,
            arguments: self.arguments_slot,
            rest: self.rest_slot,
            this: self.uses_this,
            derived: self.derived,
        }
    }

    /// A chunk like this one that runs `closure`, whose code has this one: another chunk, since one that
    /// its own closure leads back to would never go.
    #[cfg(feature = "compiler")]
    pub(crate) fn around(&self, closure: lumen_vm::bytecode::Closure<shared::JsLang>) -> Rc<Chunk> {
        let caches = self.ops.len();
        Rc::new(Chunk {
            ops: self.ops.clone(),
            names: self.names.clone(),
            name_caches: vec![std::cell::Cell::new(NameIc::EMPTY); caches],
            name_chains: vec![std::cell::Cell::new(NameChain::EMPTY); caches],
            name_paths: (0..caches).map(|_| std::cell::RefCell::new(None)).collect(),
            name_pins: std::cell::RefCell::new(vec![None; caches]),
            positions: self.positions.clone(),
            shared: std::cell::OnceCell::from(Some(Box::new(closure))),
            ..*self
        })
    }

    /// Whether the chunk is all it takes to run its function. The code of a function inside another
    /// one is in the function objects that the outer one makes.
    pub(crate) fn runs_alone(&self) -> bool {
        #[cfg(feature = "compiler")]
        return self.shared.get().is_some_and(Option::is_some);
        #[cfg(not(feature = "compiler"))]
        false
    }

    /// The name index of the read or write op at `op` of a [`Chunk::for_ir`] chunk.
    #[cfg(feature = "compiler")]
    pub(crate) fn name_op(&self, op: usize) -> (u32, u32) {
        match self.ops[op] {
            Op::LoadName(n, c) | Op::StoreNameCached(n, c) => (n, c),
            _ => unreachable!("not an access to a name"),
        }
    }

    /// The text of name `n`.
    #[cfg(feature = "compiler")]
    pub(crate) fn name_text(&self, n: u32) -> &Rc<str> {
        &self.names[n as usize]
    }

    /// The source position of the call op at `pc` (`ast::NO_POS` if none is known).
    pub(crate) fn call_site_pos(&self, pc: usize) -> u32 {
        positions::lookup(&self.ops, &self.positions, pc)
    }

    /// A derived class constructor.
    pub(crate) fn is_derived(&self) -> bool {
        self.derived
    }

    /// Whether the body reads `this`, so the caller must bind it.
    pub fn uses_this(&self) -> bool {
        self.uses_this
    }

    /// Whether slot `r` has the rest parameter; none when it has not the `arguments` either.
    #[inline]
    #[cfg(feature = "jit")]
    fn list_in(&self, r: usize) -> Option<bool> {
        let is = |slot: Option<u16>| slot.is_some_and(|slot| slot as usize == r);
        if is(self.rest_slot) { Some(true) } else { is(self.arguments_slot).then_some(false) }
    }
}

impl std::fmt::Debug for Chunk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Chunk({} ops, {} slots)", self.ops.len(), self.n_slots)
    }
}

#[cfg(not(feature = "compiler"))]
pub fn run(i: &mut Interp, _: &Chunk, _: &Gc, _: &Env, _: Value, _: &[Value]) -> Result<Value, Abrupt> {
    Err(i.throw("EvalError", "bytecode execution is not available in this build"))
}

/// Execute the body that Lumen IR wrote for `chunk`, that of the function `callee`. `env` is the root
/// for free-name resolution. Parameters seed straight into slots; `this_val` is the already-bound `this`.
#[cfg(feature = "compiler")]
pub fn run(
    i: &mut Interp,
    chunk: &Chunk,
    callee: &Gc,
    env: &Env,
    this_val: Value,
    args: &[Value],
) -> Result<Value, Abrupt> {
    let Some(c) = shared::closure(chunk) else {
        return Err(i.throw("EvalError", "function has no compiled body"));
    };
    if shared::direct_closure(callee).is_none() {
        // It may be one that was not told of yet.
        c.proto.note_function();
    }
    run_body(i, chunk, c, callee, env, this_val, args)
}

/// Run the constructor `ctor` on the instance `inst` that a derived class made, as `super(...)` does:
/// a class constructor that Lumen IR wrote runs its body; anything else constructs normally.
#[cfg(feature = "compiler")]
pub(crate) fn construct_body(i: &mut Interp, ctor: &Value, inst: Gc, new_target: Value, args: &[Value]) -> Result<Value, Abrupt> {
    shared::ensure_written(i, ctor)?;
    let callee = match ctor {
        Value::Obj(o) => match &o.borrow().call {
            crate::value::Callable::User(u) => match (u.func.code.get(), &u.body) {
                (Some(Some(chunk)), Some(_)) => Some(InlineCallee {
                    chunk: chunk.clone(),
                    env: u.env.clone(),
                    strict: u.func.is_strict,
                    arrow: false,
                    body: shared::FnBody::Of(o.clone()),
                }),
                _ => None,
            },
            _ => None,
        },
        _ => None,
    };
    let Some(c) = callee else { return i.construct_nt(ctor.clone(), args, new_target) };
    let saved = std::mem::replace(&mut i.super_call_ok, c.chunk.is_derived());
    let r = run_frame_one(i, ctor.clone(), Value::Undefined, args, c, Some((inst, new_target)));
    i.super_call_ok = saved;
    r
}

/// [`run`] for a function whose `body` is at hand: `chunk` describes its frame.
#[cfg(feature = "compiler")]
pub(crate) fn run_body(
    i: &mut Interp,
    chunk: &Chunk,
    body: &lumen_vm::bytecode::Closure<shared::JsLang>,
    callee: &Gc,
    env: &Env,
    this_val: Value,
    args: &[Value],
) -> Result<Value, Abrupt> {
    let (mut slots, stack) = i.vm_pool.take();
    body_slots(i, chunk, args, &mut slots);
    let r = shared::run_frame(i, chunk, body, Value::Obj(callee.clone()), env, &mut slots, this_val);
    i.vm_pool.give(slots, stack);
    r
}

/// The slots of a [`run_body`] frame. The `arguments` object does not alias the parameters, which are
/// no bindings.
#[cfg(feature = "compiler")]
pub(crate) fn body_slots(i: &mut Interp, chunk: &Chunk, args: &[Value], slots: &mut Vec<Value>) {
    slots.extend_from_slice(&args[..chunk.n_params.min(args.len())]);
    slots.resize(chunk.n_slots, Value::Undefined);
    if let Some(s) = chunk.arguments_slot {
        slots[s as usize] = Value::Obj(i.make_compiled_arguments_unaliased(args));
    }
    if let Some(s) = chunk.rest_slot {
        slots[s as usize] = i.make_array_iter(args.iter().skip(chunk.n_params).cloned());
    }
}

/// A call frame record of [`run_frame_one`]: what an ordinary call keeps of the engine's state
/// across the body.
#[derive(Default)]
#[cfg(feature = "compiler")]
pub(crate) struct InlineFrame {
    this_val: Value,
    /// The callee function object, kept alive for the frame's `FnFrame` (`fn_ptr`) invariant.
    callee: Value,
    /// `[[Construct]]` frames: the fresh instance (the result unless the body returns an
    /// object). `Undefined` for calls.
    construct_this: Value,
    env: Option<Env>,
    slots: Vec<Value>,
    saved_nt: Option<Value>,
    saved_strict: bool,
    saved_tco: bool,
    saved_field_init: bool,
    saved_agb: bool,
    saved_ctor: bool,
}

/// A callee [`call_compiled`] can run: an ordinary (non-class, non-proxy) user function whose body
/// Lumen IR wrote and is synchronous, in the active realm, not under a `with`. Anything else
/// (natives, bound functions, generators and async functions, not yet compiled bodies, the
/// recursion limit) takes `Interp::call`.
#[cfg(feature = "compiler")]
pub(crate) struct InlineCallee {
    chunk: Rc<Chunk>,
    env: Env,
    strict: bool,
    arrow: bool,
    /// The function that runs.
    body: shared::FnBody,
}

/// A callee that [`call_compiled`] can run.
#[inline]
#[cfg(feature = "compiler")]
pub(crate) fn compiled_callee(i: &Interp, callee: &Value) -> Option<InlineCallee> {
    let Value::Obj(o) = callee else {
        return None;
    };
    let b = o.borrow();
    let crate::value::Callable::User(u) = &b.call else {
        return None;
    };
    let f = &u.func;
    let Some(Some(chunk)) = f.code.get() else {
        return None;
    };
    if u.body.is_none() || reflect::records(f) {
        return None;
    }
    if f.is_generator
        || f.is_async
        || i.depth >= i.depth_limit
        || matches!(i.tier, Tier::Interp)
        || i.multi_realm()
    {
        return None;
    }
    // Class constructors (never [[Call]]able) are strict non-arrow functions; a registered
    // proxy object is never inlined.
    let key = Gc::as_ptr(o) as usize;
    if (f.is_strict && !f.is_arrow && !i.class_info.is_empty() && i.class_info.contains_key(&key))
        || (!i.proxies.is_empty() && i.proxies.contains_key(&key))
        || u.env.borrow().under_with()
    {
        return None;
    }
    Some(InlineCallee {
        chunk: chunk.clone(),
        env: u.env.clone(),
        strict: f.is_strict,
        arrow: f.is_arrow,
        body: shared::FnBody::Of(o.clone()),
    })
}

/// Whether `callee` is a compiled constructor whose instance needs nothing before its body runs.
#[inline]
#[cfg(feature = "compiler")]
pub(crate) fn is_inline_ctor(i: &Interp, callee: &Value) -> bool {
    let Value::Obj(o) = callee else {
        return false;
    };
    let b = o.borrow();
    let crate::value::Callable::User(u) = &b.call else {
        return false;
    };
    let f = &u.func;
    if !matches!(f.code.get(), Some(Some(_))) {
        return false;
    }
    if f.is_arrow
        || f.is_method
        || f.is_generator
        || f.is_async
        || i.depth >= i.depth_limit
        || matches!(i.tier, Tier::Interp)
        || i.multi_realm()
    {
        return false;
    }
    let key = Gc::as_ptr(o) as usize;
    // Lumen IR writes no code that a direct `eval` could add a `super(...)` to.
    let bare = |c| if u.body.is_some() { is_bare(c) } else { bare_base_class(i, c) };
    !((!i.class_info.is_empty() && i.class_info.get(&key).is_some_and(|c| !bare(c)))
        || (!i.proxies.is_empty() && i.proxies.contains_key(&key))
        || u.env.borrow().under_with())
}

/// A base class that [is bare](is_bare). Its body runs with `super(...)` forbidden, which it already is
/// unless a derived constructor is running.
fn bare_base_class(i: &Interp, c: &crate::interpreter::ClassInfo) -> bool {
    !i.super_call_ok && !c.derived && is_bare(c)
}

/// A class whose constructor body defines the fields itself, as that of every class that Lumen IR wrote
/// does.
pub(crate) fn is_bare(c: &crate::interpreter::ClassInfo) -> bool {
    c.fields.is_empty() && c.instance_initializers.is_empty() && c.private_members.is_empty()
}

/// Fill record `f` for a call of `callee` (described by `c`): exactly the ordinary call path's
/// entry work (`call_dispatch` -> `call_user` -> `call_user_inner`) in the same order. The `args`
/// are cloned into the parameter slots.
#[cfg(feature = "compiler")]
fn enter_frame(
    i: &mut Interp,
    f: &mut InlineFrame,
    callee: Value,
    this: Value,
    instance: Option<(Gc, Value)>,
    c: &InlineCallee,
    args: &[Value],
) {
    let construct = instance.is_some();
    let fn_ptr = match &callee {
        Value::Obj(o) => Gc::as_ptr(o) as usize,
        _ => unreachable!("inline callee is a function object"),
    };
    let this = match instance {
        // Install the actual target before seeding the activation. It can
        // differ from the callee under super() or Reflect.construct.
        Some((inst, target)) => {
            f.saved_ctor = i.constructing;
            let nt = std::mem::replace(&mut i.new_target, target);
            f.saved_nt = Some(nt);
            drop_value_fast(std::mem::take(&mut i.pending_new_target));
            drop_value_fast(this);
            f.construct_this = Value::Obj(inst.clone());
            Value::Obj(inst)
        }
        None => {
            f.saved_ctor = std::mem::replace(&mut i.constructing, false);
            // An ordinary call clears new.target (an arrow inherits it).
            if !c.arrow && !matches!(i.new_target, Value::Undefined) {
                f.saved_nt = Some(std::mem::replace(&mut i.new_target, Value::Undefined));
            }
            this
        }
    };
    f.callee = callee;
    i.fn_frames.push(crate::interpreter::FnFrame {
        fn_ptr,
        coro: i.cur_coro,
        caller_site: std::mem::replace(&mut i.cur_site, crate::interpreter::frames::NO_SITE),
        strict: c.strict,
        construct,
        extra: None,
    });
    #[cfg(feature = "profiler")]
    if i.call_trace.is_some() {
        i.trace_enter();
    }
    let chunk = &*c.chunk;
    f.this_val = if chunk.uses_this() {
        i.bind_compiled_this_flags(c.strict, chunk, this, construct)
    } else {
        drop_value_fast(this);
        Value::Undefined
    };
    f.saved_strict = std::mem::replace(&mut i.strict, c.strict);
    f.saved_tco = std::mem::replace(&mut i.tco_ok, c.strict && !construct);
    f.saved_field_init = i.in_field_init_code;
    f.saved_agb = i.in_async_gen_body;
    if !c.arrow {
        i.in_field_init_code = false;
        i.in_async_gen_body = false;
    }
    f.slots.reserve(chunk.n_slots);
    body_slots(i, chunk, args, &mut f.slots);
    f.env = Some(c.env.clone());
}

/// A call op's error `e` (the op at `pc` of `chunk`, whose callee was `callee`): when the callee
/// is not callable — so `e` is `Interp::call`'s generic "<type> is not a function" — the
/// TypeError the tree-walker throws instead, naming the callee expression as written.
#[cold]
#[inline(never)]
#[cfg(feature = "compiler")]
pub(crate) fn call_error(i: &mut Interp, chunk: &Chunk, pc: usize, callee: &Value, e: Abrupt) -> Abrupt {
    if callee.is_callable() {
        return e;
    }
    let desc = i.innermost_source().and_then(|src| {
        crate::interpreter::stack_trace::describe_callee_text(&src.text(), chunk.call_site_pos(pc))
    });
    match desc {
        Some(d) => i.throw("TypeError", format!("{d} is not a function")),
        None => e,
    }
}

/// The exit half of the ordinary call path, in the same order — buffers emptied, per-body flags,
/// the reflection frame, the dispatch's `constructing`/`new.target`. The record is retired in
/// place (every value field emptied).
#[cfg(feature = "compiler")]
fn leave_frame(i: &mut Interp, f: &mut InlineFrame) {
    clear_values_fast(&mut f.slots);
    drop_value_fast(std::mem::take(&mut f.this_val));
    f.env = None;
    i.strict = f.saved_strict;
    i.tco_ok = f.saved_tco;
    i.in_field_init_code = f.saved_field_init;
    i.in_async_gen_body = f.saved_agb;
    let n = i.fn_frames.len() - 1;
    #[cfg(feature = "profiler")]
    if i.call_trace.is_some() {
        i.trace_exit(n + 1);
    }
    i.cur_site = i.fn_frames[n].caller_site;
    i.fn_frames.truncate(n);
    i.constructing = f.saved_ctor;
    if let Some(nt) = f.saved_nt.take() {
        drop_value_fast(std::mem::replace(&mut i.new_target, nt));
    }
    drop_value_fast(std::mem::take(&mut f.callee));
    drop_value_fast(std::mem::take(&mut f.construct_this));
}

/// `Interp::call`'s shortcut for a callee [`compiled_callee`] accepted: run the compiled body on a
/// fresh VM frame without the generic dispatch chain.
/// The caller has already counted the recursion depth and polled the collector.
#[cfg(feature = "compiler")]
pub(crate) fn call_compiled(
    i: &mut Interp,
    callee: Value,
    this: Value,
    args: &[Value],
    c: InlineCallee,
) -> Result<Value, Abrupt> {
    run_frame_one(i, callee, this, args, c, None)
}

/// Ordinary calls and class constructors enter the same shared VM. The constructor supplies its
/// allocated instance and new.target before the frame is entered.
#[cfg(feature = "compiler")]
fn run_frame_one(
    i: &mut Interp,
    callee: Value,
    this: Value,
    args: &[Value],
    c: InlineCallee,
    instance: Option<(Gc, Value)>,
) -> Result<Value, Abrupt> {
    let mut rec = i.vm_frame_one.take().unwrap_or_default();
    enter_frame(i, &mut rec, callee, this, instance, &c, args);
    let r = {
        let InlineFrame { callee, env, this_val, slots, .. } = &mut *rec;
        let env = env.as_ref().expect("entered frame");
        let this = std::mem::take(this_val);
        shared::run_frame(i, &c.chunk, &c.body, callee.clone(), env, slots, this)
    };
    leave_frame(i, &mut rec);
    i.vm_frame_one.put(rec);
    r
}

/// Drop a `Value`, skipping the out-of-line drop glue for the refcount-free variants (tags
/// `0..=4`, see [`Value`]'s layout note) — most slot values on a hot call path.
#[inline(always)]
fn drop_value_fast(v: Value) {
    if matches!(
        v,
        Value::Undefined | Value::Empty | Value::Null | Value::Bool(_) | Value::Num(_)
    ) {
        std::mem::forget(v);
    } else {
        drop(v);
    }
}

/// `values.clear()` through [`drop_value_fast`].
#[inline(always)]
#[cfg_attr(not(feature = "compiler"), allow(dead_code))]
fn clear_values_fast(values: &mut Vec<Value>) {
    while let Some(v) = values.pop() {
        drop_value_fast(v);
    }
}


#[cfg(feature = "compiler")]
/// Shared `++`/`--` tail for property/element updates: ToNumeric the old value, write old±1 back
/// through `set`, and return the value to leave on the stack — old / new / nothing per `kind`.
/// Post variants yield the *coerced* old value, matching the oracle's `eval_update`; a BigInt
/// stays a BigInt.
#[cfg(feature = "compiler")]
fn step_value(
    i: &mut Interp,
    kind: UpdKind,
    old: Value,
    set: impl FnOnce(&mut Interp, Value) -> Result<(), Abrupt>,
) -> Result<Option<Value>, Abrupt> {
    let inc = matches!(
        kind,
        UpdKind::PreInc | UpdKind::PostInc | UpdKind::IncDiscard
    );
    let old = if matches!(old, Value::Num(_)) { old } else { i.to_numeric(old)? };
    Ok(match old {
        Value::BigInt(n) => {
            let new = match n.checked_step(inc) {
                Ok(v) => v,
                Err(e) => return Err(i.throw("RangeError", e.message())),
            };
            set(i, Value::BigInt(new.clone()))?;
            match kind {
                UpdKind::PreInc | UpdKind::PreDec => Some(Value::BigInt(new)),
                UpdKind::PostInc | UpdKind::PostDec => Some(Value::BigInt(n)),
                UpdKind::IncDiscard | UpdKind::DecDiscard => None,
            }
        }
        other => {
            let oldn = match other {
                Value::Num(n) => n,
                other => i.to_number(&other)?,
            };
            let new = if inc { oldn + 1.0 } else { oldn - 1.0 };
            set(i, Value::Num(new))?;
            match kind {
                UpdKind::PreInc | UpdKind::PreDec => Some(Value::Num(new)),
                UpdKind::PostInc | UpdKind::PostDec => Some(Value::Num(oldn)),
                UpdKind::IncDiscard | UpdKind::DecDiscard => None,
            }
        }
    })
}


pub(crate) trait PushValue {
    fn push_value(&mut self, v: Value);
}
impl PushValue for Vec<Value> {
    #[inline(always)]
    fn push_value(&mut self, v: Value) {
        self.push(v)
    }
}

#[cfg(feature = "compiler")]
impl Chunk {
    /// Name-cache hit check (see [`NameIc`] for the validation story): a pointer compare, a
    /// generation compare, and a value clone. `None` = miss (including TDZ — the slow path
    /// throws the proper error).
    #[inline]
    pub(crate) fn name_ic_hit(&self, i: &Interp, env: &Env, c: u32) -> Option<Value> {
        if let Some(value) = self.name_ic_modes(i, env, c) {
            return Some(value);
        }
        self.name_path_hit(i, env, c)
    }

    /// What native code checks for name cache `c` while it still holds.
    #[cfg(feature = "jit")]
    pub(crate) fn name_proof(&self, c: u32) -> Option<NameProof> {
        self.name_static_proof(c).or_else(|| self.name_binding_proof(c)).or_else(|| self.name_paths.get(c as usize)?.borrow().as_ref()?.proof())
    }

    #[cfg(feature = "jit")]
    pub(crate) fn name_state(&self, c: u32) -> NameState {
        let path = self.name_paths[c as usize].borrow().as_ref().map(name_path::NamePath::state);
        NameState { ic: self.name_caches[c as usize].get(), path }
    }

    /// [`Chunk::name_proof`] of a binding of the running environment itself.
    #[cfg(feature = "jit")]
    fn name_binding_proof(&self, c: u32) -> Option<NameProof> {
        let ic = self.name_caches.get(c as usize)?.get();
        let anchor = self.name_pins.borrow().get(c as usize)?.as_ref()?.upgrade()?;
        if Rc::as_ptr(&anchor) as usize != ic.env {
            return None;
        }
        if anchor.try_borrow().ok()?.vars.generation() != ic.gen {
            return None;
        }
        let at = ic.binding as usize as *const crate::interpreter::Binding;
        Some(NameProof::new(&anchor, vec![anchor.clone()], NameHolder::Binding { at, import: false }))
    }

    /// [`Chunk::name_proof`] of a global-object or static-global cache (see
    /// [`Chunk::name_ic_modes`]). A global-object cache is a static one whose chain is the global
    /// scope alone.
    #[cfg(feature = "jit")]
    fn name_static_proof(&self, c: u32) -> Option<NameProof> {
        let ic = self.name_caches.get(c as usize)?.get();
        let tag = ic.env & 7;
        let depth = match tag {
            1 => 0,
            4 => self.name_chains.get(c as usize)?.get().depth as usize,
            _ => return None,
        };
        if depth > STATIC_CHAIN || tag == 4 && depth == 0 {
            return None;
        }
        let chain = self.name_chains.get(c as usize)?.get();
        let anchor = self.name_pins.borrow().get(c as usize)?.as_ref()?.upgrade()?;
        if Rc::as_ptr(&anchor) as usize | tag != ic.env {
            return None;
        }
        let mut scopes = Vec::with_capacity(depth + 1);
        let mut cur = anchor.clone();
        for hop in 0..=depth {
            let want = if hop == depth && tag == 4 {
                ic.act_gen
            } else if hop == 0 {
                ic.gen
            } else {
                chain.gens[hop - 1]
            };
            let parent = {
                let s = cur.try_borrow().ok()?;
                if s.vars.generation() != want {
                    return None;
                }
                s.parent.clone()
            };
            scopes.push(cur.clone());
            if hop < depth {
                cur = parent?;
            }
        }
        let env = crate::bytecode::shared::env_bits(&cur);
        let holder = NameHolder::Global { env, shape: (ic.binding >> 32) as u32, slot: ic.binding as u32 };
        Some(NameProof::new(&anchor, scopes, holder))
    }

    /// The static-global mode of [`NameIc`] (tag 4), as the native code validates it: the anchor
    /// scope (the env, or the pristine activation's parent), each scope of the chain at its
    /// recorded generation, the chain's end being the global scope at its recorded generation,
    /// then the global object's entry at the recorded shape.
    fn name_static_hit(&self, i: &Interp, env: &Env, c: u32, ic: NameIc) -> Option<Value> {
        let chain = self.name_chains[c as usize].get();
        let depth = chain.depth as usize;
        if !(1..=STATIC_CHAIN).contains(&depth) {
            return None;
        }
        let mut word: *const std::cell::RefCell<crate::interpreter::Scope> = Rc::as_ptr(env);
        if ic.env != word as usize | 4 {
            return None;
        }
        for hop in 0..depth {
            // SAFETY: `word` is the anchor (held by the caller's env chain) or a parent of a
            // scope just borrowed, which owns it; no JS runs during this walk.
            let scope = unsafe { (*word).try_borrow_unguarded() }.ok()?;
            let want = if hop == 0 { ic.gen } else { chain.gens[hop - 1] };
            if scope.vars.generation() != want {
                return None;
            }
            word = Rc::as_ptr(scope.parent.as_ref()?);
        }
        if word != Rc::as_ptr(&i.global_env) {
            return None;
        }
        // SAFETY: only reads a number.
        if unsafe { i.global_env.try_borrow_unguarded() }.ok()?.vars.generation() != ic.act_gen {
            return None;
        }
        Self::global_hit(i, ic)
    }

    /// The data property of the global object that a global cache names, while the object is as it was then.
    #[inline(always)]
    fn global_hit(i: &Interp, ic: NameIc) -> Option<Value> {
        // SAFETY: only copies a data value.
        let g = unsafe { i.global.try_borrow_unguarded() }.ok()?;
        if !matches!(g.exotic, crate::value::Exotic::None) || g.props.shape() != (ic.binding >> 32) as u32 {
            return None;
        }
        g.props.data_at(ic.binding as u32 as usize)
    }

    #[inline]
    fn name_ic_modes(&self, i: &Interp, env: &Env, c: u32) -> Option<Value> {
        let ic = self.name_caches[c as usize].get();
        let raw = Rc::as_ptr(env) as usize;
        if ic.env & 7 == 4 {
            return self.name_static_hit(i, env, c, ic);
        }
        if ic.env == raw {
            // SAFETY: only copies a value.
            let b = unsafe { env.try_borrow_unguarded() }.ok()?;
            if b.vars.generation() != ic.gen {
                return None;
            }
            // The unchanged generation proves the map is structurally untouched since the fill:
            // the pointer is live and the resolution unchanged (see NameIc). The value and TDZ
            // flag are read live — in-place writes flow through.
            let bd = unsafe { &*(ic.binding as usize as *const crate::interpreter::Binding) };
            return if bd.initialized {
                Some(bd.value.clone())
            } else {
                None
            };
        }
        if ic.env == raw | 1 {
            // Global-object mode (see NameIc): scope still empty of this name (generation),
            // global layout unchanged (shape) → the cached slot is still the resolution.
            // SAFETY: only reads a number.
            if unsafe { env.try_borrow_unguarded() }.ok()?.vars.generation() != ic.gen {
                return None;
            }
            return Self::global_hit(i, ic);
        }
        if ic.env & 2 != 0 {
            // Depth-1 mode (see NameIc): `env` is this chunk's fresh activation. Its expected
            // generation proves it holds exactly the chunk's cap_inits — which can never
            // include a LoadName'd free name — so the parent resolution still applies; the
            // parent's generation proves the binding pointer live and unmoved.
            let b = env.borrow();
            if b.vars.generation() != ic.act_gen {
                return None;
            }
            let p = b.parent.as_ref()?;
            if Rc::as_ptr(p) as usize | 2 != ic.env {
                return None;
            }
            let pb = p.borrow();
            if pb.vars.generation() != ic.gen {
                return None;
            }
            let bd = unsafe { &*(ic.binding as usize as *const crate::interpreter::Binding) };
            return if bd.initialized {
                Some(bd.value.clone())
            } else {
                None
            };
        }
        None
    }

    /// Depth-0 cache fill: the name resolves directly in `env` as a plain initialized binding —
    /// no `with` object on the scope, no live import redirect. When `env` *is* the global scope
    /// and misses, an own data property of the ordinary global object fills the global mode
    /// instead. Returns the value on success; `None` = not cacheable at this site (the caller
    /// runs the interpreter's full walk, uncached).
    pub(crate) fn name_ic_fill(&self, i: &Interp, env: &Env, n: u32, c: u32) -> Option<Value> {
        {
            let b = env.borrow();
            if b.with_obj().is_some() {
                return None;
            }
            if let Some(bd) = b.vars.get(&self.names[n as usize]) {
                if bd.import {
                    drop(b);
                    return self.name_path_fill(i, env, n, c);
                }
                if !bd.initialized {
                    return None;
                }
                let v = bd.value.clone();
                self.name_caches[c as usize].set(NameIc {
                    env: Rc::as_ptr(env) as usize,
                    binding: bd as *const _ as usize as u64,
                    gen: b.vars.generation(),
                    act_gen: 0,
                });
                drop(b);
                // Pin the scope allocation so the raw `env` compare stays ABA-safe.
                self.name_pins.borrow_mut()[c as usize] = Some(Rc::downgrade(env));
                return Some(v);
            }
        }
        // Global mode: only when there are no intermediate scopes whose later mutation could
        // re-route the name — i.e. the chunk runs directly under the global scope.
        if !Rc::ptr_eq(env, &i.global_env) {
            return self.name_path_fill(i, env, n, c);
        }
        if i.global_proxy.is_some() || !i.ordinary_get_ptr(Gc::as_ptr(&i.global) as usize) {
            return None;
        }
        let g = i.global.borrow();
        if !matches!(g.exotic, crate::value::Exotic::None) {
            return None;
        }
        let slot = g.props.slot_of(&self.names[n as usize])?;
        let p = g.props.entry_at(slot)?;
        if p.accessor() {
            return None;
        }
        let v = p.value();
        self.name_caches[c as usize].set(NameIc {
            env: Rc::as_ptr(env) as usize | 1,
            binding: ((g.props.shape() as u64) << 32) | slot as u64,
            gen: env.borrow().vars.generation(),
            act_gen: 0,
        });
        drop(g);
        self.name_pins.borrow_mut()[c as usize] = Some(Rc::downgrade(env));
        Some(v)
    }
    /// Cached free-name read: primary or guarded-path hit, refill, then the interpreter's
    /// full walk for dynamic resolutions, imports, TDZ and uncached global properties.
    pub(crate) fn load_name_ic(
        &self,
        i: &mut Interp,
        env: &Env,
        n: u32,
        c: u32,
    ) -> Result<Value, Abrupt> {
        if let Some(v) = self.name_ic_hit(i, env, c) {
            return Ok(v);
        }
        if let Some(v) = self.name_ic_fill(i, env, n, c) {
            return Ok(v);
        }
        i.get_var(&self.names[n as usize], env)
    }

    /// Cached free-name write. A cache hit validates the same resolution proof as a read and
    /// updates a live mutable binding/plain writable global property in place. Misses perform the
    /// full PutValue operation, then side-effect-freely seed a cache when the resulting resolution
    /// is cacheable.
    pub(crate) fn store_name_ic(
        &self,
        i: &mut Interp,
        env: &Env,
        n: u32,
        c: u32,
        value: Value,
    ) -> Result<(), Abrupt> {
        let value = match self.store_name_hit(i, env, c, value) {
            Ok(()) => return Ok(()),
            Err(v) => v,
        };
        #[cfg(feature = "jit")]
        let over = crate::value::facts::set_already(&i.global, &self.names[n as usize]);
        i.assign_free_name(&self.names[n as usize], value, env)?;
        let _ = self.name_ic_fill(i, env, n, c);
        #[cfg(feature = "jit")]
        if let Some((shape, slot)) = over {
            crate::value::expect_writes(shape, slot);
        }
        Ok(())
    }

    /// The cache hit of [`Chunk::store_name_ic`]: the write in place, running nothing;
    /// `Err(value)` on a miss, with nothing done.
    pub(crate) fn store_name_hit(&self, i: &Interp, env: &Env, c: u32, value: Value) -> Result<(), Value> {
        let ic = self.name_caches[c as usize].get();
        let raw = Rc::as_ptr(env) as usize;
        let value = if ic.env == raw {
            let b = env.borrow_mut();
            if b.vars.generation() == ic.gen {
                let bd = unsafe { &mut *(ic.binding as usize as *mut crate::interpreter::Binding) };
                if bd.initialized && bd.mutable && !bd.import {
                    bd.value = value;
                    return Ok(());
                }
            }
            value
        } else if ic.env == raw | 1 {
            if env.borrow().vars.generation() == ic.gen {
                let mut g = i.global.borrow_mut();
                if matches!(g.exotic, crate::value::Exotic::None)
                    && g.props.shape() == (ic.binding >> 32) as u32
                {
                    let slot = ic.binding as u32;
                    // Told once that it writes over values.
                    let over = ic.act_gen == 0 && g.props.data_word(slot as usize).is_some_and(|w| w != crate::value::PACK_UNDEFINED);
                    if g.props.write_data_slot(slot as usize, &value) {
                        g.wrote(slot);
                        #[cfg(feature = "jit")]
                        if over {
                            self.name_caches[c as usize].set(NameIc { act_gen: 1, ..ic });
                            crate::value::expect_writes((ic.binding >> 32) as u32, slot);
                        }
                        #[cfg(not(feature = "jit"))]
                        let _ = over;
                        return Ok(());
                    }
                }
            }
            value
        } else if ic.env & 2 != 0 {
            let parent = {
                let b = env.borrow();
                (b.vars.generation() == ic.act_gen)
                    .then(|| b.parent.clone())
                    .flatten()
            };
            if let Some(parent) = parent {
                if Rc::as_ptr(&parent) as usize | 2 == ic.env {
                    let pb = parent.borrow_mut();
                    if pb.vars.generation() == ic.gen {
                        let bd = unsafe {
                            &mut *(ic.binding as usize as *mut crate::interpreter::Binding)
                        };
                        if bd.initialized && bd.mutable && !bd.import {
                            bd.value = value;
                            return Ok(());
                        }
                    }
                }
            }
            value
        } else {
            value
        };
        self.name_path_store(i, env, c, value)
    }
}

/// `s[n]` on a string primitive known all-ASCII (byte index == code-unit index): the one-unit
/// string for an in-range integer index. `None` = generic path (out of range, non-integer,
/// possibly non-ASCII content).
#[inline]
#[cfg(feature = "compiler")]
pub(crate) fn str_index_fast(s: &crate::lstr::LStr, n: f64) -> Option<Value> {
    if !s.ascii_hint() || !(0.0..s.len() as f64).contains(&n) || n.fract() != 0.0 {
        return None;
    }
    Some(Value::Str(crate::jstr::unit_lstr(u16::from(
        s.as_bytes()[n as usize],
    ))))
}

/// `s[n]` for an in-range integer index of a string that may be non-ASCII (through the
/// UTF-16 position index). `None` = generic path.
#[inline(never)]
#[cfg(feature = "compiler")]
pub(crate) fn str_index_units(
    i: &mut crate::interpreter::Interp,
    s: &crate::lstr::LStr,
    n: f64,
) -> Option<Value> {
    i.unit_at(s, crate::eval::array_index(n)? as usize)
        .map(|u| Value::Str(crate::jstr::unit_lstr(u)))
}

#[cfg(all(feature = "parallel", not(feature = "compiler")))]
pub(crate) fn function_free_identifiers(
    _func: &crate::ast::Function,
) -> Option<std::collections::HashSet<String>> {
    None
}
