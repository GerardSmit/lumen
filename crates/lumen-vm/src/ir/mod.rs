//! Lumen IR: the one program format between a language frontend and everything after it.
//!
//! A frontend turns its source into a [`Module`]. Lowering, checking and printing read only the
//! module, so they work for every language and cannot tell which one a program came from. What a
//! language decides is written down in the module: in the operations, in their operands and in the
//! [`Rules`] of the module.
//!
//! The format is described in `docs/lumen-ir.md`.

pub(crate) mod arguments;
mod assigned;
pub mod bound;
#[cfg(feature = "aot-dynamic-lowering")]
pub(crate) mod attempts;
#[cfg(feature = "aot-dynamic-lowering")]
mod joins;
#[cfg(feature = "aot-dynamic-lowering")]
pub(crate) mod branches;
mod build;
#[cfg(feature = "aot-dynamic-lowering")]
pub(crate) mod classes;
#[cfg(feature = "aot-dynamic-lowering")]
pub(crate) mod copies;
#[cfg(feature = "aot-dynamic-lowering")]
pub(crate) mod cursors;
#[cfg(feature = "aot-dynamic-lowering")]
pub(crate) mod definitions;
#[cfg(feature = "aot-dynamic-lowering")]
pub(crate) mod handlers;
pub mod encode;
mod exits;
#[cfg(feature = "aot-dynamic-lowering")]
pub(crate) mod expect;
pub(crate) mod expand;
pub(crate) mod fit;
mod generators;
#[cfg(feature = "aot-dynamic-lowering")]
pub(crate) mod names;
#[cfg(feature = "aot-dynamic-lowering")]
pub(crate) mod natives;
#[cfg(feature = "aot-dynamic-lowering")]
pub(crate) mod receivers;
#[cfg(feature = "aot-dynamic-lowering")]
pub(crate) mod inline;
mod flow;
pub mod infer;
mod layout;
mod literal;
pub mod live;
mod op;
mod opt;
#[cfg(feature = "aot-dynamic-lowering")]
mod order;
mod print;
mod prune;
#[cfg(feature = "aot-dynamic-lowering")]
pub(crate) mod resolve;
#[cfg(feature = "aot-dynamic-lowering")]
pub(crate) mod scalars;
pub mod settled;
pub mod sharing;
#[cfg(feature = "aot-dynamic-lowering")]
pub(crate) mod statics;
mod spaces;
mod specialize;
mod bodies;
pub(crate) mod splice;
#[cfg(all(test, feature = "aot-dynamic-lowering"))]
mod tests;
mod verify;

pub use build::{Binding, Builder, Label};
pub use exits::{Cleanup, Ending};
pub use flow::{successors, Flow, Handler, Node};
pub use opt::fold_binary;
pub use crate::kind::Kinds;
pub(crate) use op::STATIC;
pub use op::{attempt_gives, attempted, attempted_as, Args, Arith, Capture, Compare, Members, Narrow, Op, Operand, Over, Part, Private, Results, Spread};

use crate::aot_abi::dynamic as abi;
pub use crate::aot_abi::dynamic::{float_step, Hook, Intrinsic, NumberFormat, Rules};
use std::collections::BTreeMap;
use std::sync::Arc;

/// A virtual register of a function. There is no upper limit.
pub type Reg = usize;

/// A function of the module.
pub type FuncId = usize;

/// `count` registers from `first`.
pub fn run(first: Reg, count: usize) -> Vec<Reg> { (first..first + count).collect() }

/// Whether `LUMEN_IR_LOG` asks for the program and its bytecode on stderr. With `declined` it only
/// asks why a program is not one.
pub fn logging() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LUMEN_IR_LOG").is_some_and(|v| v != "declined"))
}

/// A constant. Equal constants are stored once.
#[derive(Clone, PartialEq)]
pub enum Const {
    Nil,
    Null,
    /// The absence of a value: an unset variable or an array hole.
    Hole,
    Bool(bool),
    Int(i64),
    Num(f64),
    Int32(i32),
    Float32(f32),
    Native(Intrinsic),
    /// Valid spelling of the module's unit mode: UTF-8, or raw bytes.
    Text(Vec<u8>),
    /// A symbol with this description: it equals the text, but it is another type and listings of keys skip it.
    Symbol(Vec<u8>),
    /// An integer of any size: sign and little endian magnitude.
    Big { negative: bool, magnitude: Vec<u8> },
    /// Immutable bytes.
    Bytes(Vec<u8>),
    /// Shared immutable composites of other constants, made once at load.
    List(Vec<Const>),
    Tuple(Vec<Const>),
    Set(Vec<Const>),
    FrozenSet(Vec<Const>),
    Map(Vec<(Const, Const)>),
    /// An instance of a value type, which only [`Op::Const`] loads.
    Value(Box<Instance>),
    /// A list or map of constants by its spelling, which `lumen_common::json::Options::LITERAL`
    /// reads. Only [`Op::Literal`] takes one: large ones are best left as they are until then.
    Spelled(Arc<String>),
    /// What [`Intrinsic::RegexCompile`] makes of these texts, for which a frontend saw that it can. Only
    /// [`Op::Literal`] takes one.
    Regex { source: Vec<u8>, flags: Vec<u8> },
}

/// An instance of a value type that the compiler computed. Bytecode keeps it as a constant, and
/// [`Module::spell`] writes the operations that make it where values are tables.
#[derive(Clone, Debug, PartialEq)]
pub struct Instance {
    /// The global that holds the prototype.
    pub prototype: String,
    pub fields: Vec<(String, Const)>,
}

impl Instance {
    /// Make the instance in `dst` with the registers from `next` on. Returns the register after the last one.
    fn spell(&self, dst: Reg, next: Reg, out: &mut Vec<Op>) -> Reg {
        out.push(Op::GetGlobal { dst: next, name: Const::text(&self.prototype), optional: false });
        out.push(Op::NewObject { dst, kind: crate::aot_abi::dynamic::VALUE, proto: next });
        let mut end = next + 1;
        for (name, value) in &self.fields {
            match value {
                Const::Value(inner) => end = end.max(inner.spell(next, next + 1, out)),
                value => out.push(Op::Const { dst: next, value: value.clone() }),
            }
            out.push(Op::SetField { on: dst, name: Const::text(name), src: next });
        }
        end
    }
}

impl Const {
    /// What a [`Const::Spelled`] spells.
    pub fn spelled(text: &str) -> Option<Self> { literal::read(text) }

    fn any_intrinsic(&self, found: impl Fn(Intrinsic) -> bool + Copy) -> bool {
        match self {
            Self::Native(id) => found(*id),
            Self::List(items) | Self::Tuple(items) | Self::Set(items) | Self::FrozenSet(items) =>
                items.iter().any(|c| c.any_intrinsic(found)),
            Self::Map(entries) => entries.iter().any(|(k, v)| k.any_intrinsic(found) || v.any_intrinsic(found)),
            Self::Value(v) => v.fields.iter().any(|(_, c)| c.any_intrinsic(found)),
            Self::Regex { .. } => found(Intrinsic::RegexCompile),
            _ => false,
        }
    }

    pub fn text(s: &str) -> Self { Self::Text(s.as_bytes().to_vec()) }

    /// Whether this is the name of a field that objects only have themselves, see `abi::OWN_NAME`.
    pub fn is_own_name(&self) -> bool { matches!(self, Self::Text(name) if name.starts_with(crate::aot_abi::dynamic::OWN_NAME)) }

    /// The double used for a numeric bitwise operand. A wide integer must
    /// round to double before its low bits are taken.
    pub(crate) fn bit_number(&self) -> Option<f64> {
        match *self {
            Self::Num(n) => Some(n),
            Self::Int(n) => Some(n as f64),
            Self::Int32(n) => Some(f64::from(n)),
            Self::Float32(n) => Some(f64::from(n)),
            _ => None,
        }
    }
}

impl From<&str> for Const {
    fn from(s: &str) -> Self { Self::text(s) }
}
impl From<String> for Const {
    fn from(s: String) -> Self { Self::Text(s.into_bytes()) }
}
impl From<&String> for Const {
    fn from(s: &String) -> Self { Self::text(s) }
}

/// Where an instruction comes from, for errors and debuggers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Position {
    pub line: u32,
    /// Zero when it is not known.
    pub column: u16,
}

#[derive(Clone, Debug)]
pub struct Inst {
    pub op: Op,
    pub at: Position,
    /// The rules of this operation, when they differ from those of its function.
    pub rules: Option<Rules>,
}

/// The shape of a class: its fields at fixed places.
pub type LayoutId = usize;

/// What is known about a value.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Type {
    #[default]
    Any,
    Bool,
    Int32,
    /// 64 bits.
    Int,
    Float32,
    Num,
    Text,
    /// An instance of a class with this layout, or of one that extends it, or nil.
    Object(LayoutId),
}

/// The fields of a class, after those of its base.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Layout {
    pub name: String,
    pub base: Option<LayoutId>,
    pub fields: Vec<(String, Type)>,
}

/// How a function is called and what its body may do.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Traits {
    /// Extra arguments are kept, see [`Op::Varargs`] and [`Op::RestList`].
    pub variadic: bool,
    pub generator: bool,
    /// A generator that runs when it is called, up to its first [`Op::Yield`], whose values nobody
    /// sees: what comes before that yield, such as defaults of parameters, belongs to the call.
    pub primed: bool,
    pub asynchronous: bool,
    /// The body of an asynchronous function that returns a promise at its first suspension.
    pub promise: bool,
    /// The receiver arrives in the first register.
    pub method: bool,
    /// Named arguments no parameter takes arrive as a map after the parameters.
    pub collects_named: bool,
    /// The first capture holds the default values as a tuple, and the second one the defaults of
    /// named parameters as a map.
    pub defaults_captured: bool,
    pub named_defaults_captured: bool,
    /// Its frames show in the trace of an exception.
    pub traced: bool,
    /// Parameters the caller did not supply, and that have no constant default, arrive as HOLE instead of
    /// NIL. A HOLE argument counts as not supplied. [`Op::BranchGiven`] tells them apart.
    pub marks_missing: bool,
    /// Nothing constructs it. Trying to is an error.
    pub only_called: bool,
    /// Its code is not in the module, which only makes closures of it.
    pub elsewhere: bool,
    /// It is a part of what calls it: its body goes in place of every call that is known to be one of it, whatever its
    /// size, where the output has no bodies of its own for calls. Operations without rules of their own follow those of
    /// the call there.
    pub in_place: bool,
}

/// A variable as the source names it, for error messages and debuggers.
#[derive(Clone, Debug)]
pub struct Local {
    pub name: Arc<str>,
    pub reg: Reg,
    /// The instructions it is visible in.
    pub from: usize,
    pub to: usize,
}

/// What the source says a register holds at one place, without a promise.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Expected {
    pub reg: Reg,
    pub ty: Type,
    /// The instruction before which it holds.
    pub at: usize,
}

/// A captured variable as the source names it.
#[derive(Clone, Debug)]
pub struct Captured {
    pub name: Arc<str>,
    /// It is held in a cell, so it can change.
    pub cell: bool,
}

/// A byte range in retained source. Nested functions can share the enclosing text.
#[derive(Clone, Debug)]
pub struct FunctionSource {
    pub text: Arc<str>,
    pub start: u32,
    pub end: u32,
}

#[derive(Clone, Debug, Default)]
pub struct Function {
    pub name: String,
    pub source: Option<FunctionSource>,
    /// The number the frontend gave it ([`Module::link`]), to find data it keeps beside the module.
    pub origin: FuncId,
    pub traits: Traits,
    /// Parameters arrive in the first registers.
    pub params: usize,
    /// How many of the first parameters a caller must supply, where the language checks arity. A parameter
    /// that must be named is required unless it has a default or the function marks missing parameters.
    pub required: usize,
    /// Parameter names for calls with named arguments, by parameter. Empty when the language has none.
    pub names: Vec<String>,
    /// How many of the first parameters cannot be named, and how many of the last ones can only be. The
    /// parameters that must be named take no positional argument. All of them need a name.
    pub only_positional: usize,
    pub only_named: usize,
    /// Constant values of parameters the caller did not supply, by parameter, which the call itself fills in.
    /// A container that can change is no constant. Other defaults are code behind [`Op::BranchGiven`]
    /// in a function with [`Traits::marks_missing`].
    pub defaults: Vec<Option<Const>>,
    /// The types the parameters and the result are guaranteed to have. Missing ones are `Any`.
    pub param_types: Vec<Type>,
    pub result: Type,
    /// What the source says registers hold although no caller has to keep to it, such as annotations that
    /// nothing checks. Only a hint: when registers hold something else, the function does what it does without it.
    pub expects: Vec<Expected>,
    /// The rules of its operations, when they differ from those of the module.
    pub rules: Option<Rules>,
    pub captures: usize,
    /// The captured variables as the source names them, where the language keeps the names.
    pub captured: Vec<Captured>,
    pub regs: usize,
    /// Branch targets are indexes into this list. Execution starts at the first instruction.
    pub code: Vec<Inst>,
    /// A handler that covers the whole body. Ordinary control that reaches it carries no exception.
    pub frame_handler: Option<Handler>,
    pub locals: Vec<Local>,
}

/// The initial value of a global.
#[derive(Clone, Debug)]
pub enum Global {
    Value(Const),
    /// A map from names to values, such as a `math` library.
    Library(Vec<(String, Global)>),
    /// An error class, deriving from another global class when named.
    ErrorClass { base: Option<String> },
    /// A library that can also be called, and constructed when `construct` is set. The intrinsics
    /// receive the arguments only.
    Callable { call: Intrinsic, construct: Option<Intrinsic>, fields: Vec<(String, Global)> },
}

impl Global {
    /// Walk declared functions and constructors, including nested libraries.
    /// A declaration can suggest a fast path but cannot prove a mutable binding.
    pub(crate) fn any_intrinsic(entries: &[(String, Global)], found: impl Fn(&str, Intrinsic) -> bool + Copy) -> bool {
        entries.iter().any(|(name, entry)| match entry {
            Self::Value(c) => c.any_intrinsic(|id| found(name, id)),
            Self::Library(fields) => Self::any_intrinsic(fields, found),
            Self::Callable { call, construct, fields } => {
                found(name, *call) || construct.is_some_and(|id| found(name, id)) || Self::any_intrinsic(fields, found)
            }
            _ => false,
        })
    }

    fn has_symbol(entries: &[(String, Global)], name: &[u8]) -> bool {
        entries.iter().any(|(_, entry)| match entry {
            Self::Value(Const::Symbol(s)) => s == name,
            Self::Library(fields) | Self::Callable { fields, .. } => Self::has_symbol(fields, name),
            _ => false,
        })
    }
}

/// The names a language gives to what the runtime provides. Data, never code.
#[derive(Clone, Debug, Default)]
pub struct Library {
    /// Tables of functions are nested lists.
    pub globals: Vec<(String, Global)>,
    /// `(receiver kind, name, intrinsic)`, kinds from `aot_abi::dynamic::ON_*`.
    pub methods: Vec<(u8, String, Intrinsic)>,
    /// Like `methods`, evaluated when the field is read.
    pub properties: Vec<(u8, String, Intrinsic)>,
    pub hooks: Vec<(Hook, String)>,
    /// Type names as the language prints them.
    pub kinds: Vec<(u8, String)>,
    /// Global classes that represent runtime errors, by error code.
    pub errors: Vec<(u32, String)>,
    /// Global classes whose instances have numbers of one kind as elements (`aot_abi::dynamic::ELEM_*`). A hint only:
    /// a program can change a global.
    pub views: Vec<(u32, String)>,
    /// Message templates by variant (`aot_abi::dynamic::MSG_*`).
    pub messages: Vec<(u32, String)>,
    /// Names can be computed at run time, so all of them are kept.
    pub reflects: bool,
    /// Functions of the module that do exactly the same as a function of the library, whatever the program changed
    /// (`ir/definitions.rs`). A method has its receiver, which is an ordinary container of the kind the method is
    /// declared for.
    pub definitions: Vec<(Intrinsic, FuncId)>,
}

impl Library {
    /// Whether one of the values of the library is the symbol `name`.
    pub(crate) fn has_symbol(&self, name: &str) -> bool { Global::has_symbol(&self.globals, name.as_bytes()) }
}

/// A kind of number.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Number {
    #[default]
    Double,
    /// 64 bits.
    Int,
    Int32,
}

/// A closed program.
#[derive(Clone, Debug, Default)]
pub struct Module {
    pub rules: Rules,
    /// What untyped operands of arithmetic usually are. Only a hint: any value works.
    pub usual: Number,
    pub functions: Vec<Function>,
    /// Module bodies in initialization order, called without arguments.
    pub init: Vec<FuncId>,
    /// Functions published as globals by name.
    pub exports: Vec<(String, FuncId)>,
    /// The program can be suspended inside an ordinary call, not only at its own suspensions.
    pub suspends: bool,
    pub library: Library,
    /// The classes whose fields are known.
    pub layouts: Vec<Layout>,
    /// How many variables have one place in the whole run, which every function reads and stores in without
    /// capturing it. They hold HOLE at first. See `ir/statics.rs`.
    pub statics: usize,
    /// The members of globals that [`Op::Intact`] answers for, with what the library declares them to be.
    pub relied: Vec<(String, String, Const)>,
}

/// Call `run` with every function, on more threads when there is much code.
fn each<'f, F: std::ops::Deref<Target = Function> + Send + 'f, R: Send>(functions: impl Iterator<Item = F>, run: impl Fn(F) -> R + Sync) -> Vec<R> {
    lumen_os::parallel::each(functions, MUCH, |f| f.code.len(), run)
}

/// How many instructions are worth a few threads.
const MUCH: usize = 5_000;

impl Module {
    /// Includes nested constants and declarations, even those which
    /// might later be trimmed. A missing spelling is no proof that an
    /// intrinsic cannot be reached through a computed key.
    pub(crate) fn mentions_intrinsic(&self, found: impl Fn(Intrinsic) -> bool + Copy) -> bool {
        let lib = &self.library;
        let has = |c: &Const| c.any_intrinsic(found);
        Global::any_intrinsic(&lib.globals, |_, id| found(id))
            || lib.methods.iter().chain(&lib.properties).any(|&(_, _, id)| found(id))
            || self.functions.iter().any(|f| f.defaults.iter().flatten().any(has)
                || f.code.iter().any(|i| match &i.op {
                    Op::Library { id, .. } => found(*id),
                    Op::Literal { value, .. } => has(value),
                    Op::Const { value, .. } | Op::NewFilled { fill: value, .. }
                    | Op::Binary { rhs: Operand::Const(value), .. } => has(value),
                    Op::NewClass { members: Some(m), .. } => m.fields.iter().chain(&m.methods).any(has),
                    _ => false,
                }))
    }

    /// The rules of the operations of `f` that carry none of their own.
    pub fn function_rules(&self, f: &Function) -> Rules { f.rules.unwrap_or(self.rules) }

    /// The rules the operation at `pc` of `f` follows: its own, else those of its function, else
    /// those of the module.
    pub fn rules_at(&self, f: &Function, pc: usize) -> Rules { f.code[pc].rules.unwrap_or_else(|| self.function_rules(f)) }

    /// Every set of rules some operation follows. The module's comes first, the others in the
    /// order of their first use.
    pub fn rule_sets(&self) -> Vec<Rules> {
        let mut sets = vec![self.rules];
        let own = self.functions.iter().flat_map(|f| f.rules.into_iter().chain(f.code.iter().filter_map(|i| i.rules)));
        for rules in own { if !sets.contains(&rules) { sets.push(rules); } }
        sets
    }

    /// Let a host call the global function `name` with `arity` numbers. Adds and exports a function that
    /// brings each number to the type the parameter is declared to have, calls the global with a NIL receiver and
    /// returns its results. Returns the name of that export. A host does not know the declared types,
    /// which every call in the module keeps to.
    pub fn export_numeric(&mut self, name: &str, arity: usize) -> Result<String, String> {
        let target = self.exports.iter().find(|(n, _)| n == name).map(|&(_, id)| &self.functions[id]);
        let mut b = Builder::new(name, arity);
        b.function().param_types = vec![Type::Num; arity];
        for reg in 0..arity {
            let to = match target.and_then(|f| f.param_types.get(reg + usize::from(f.traits.method))) {
                None | Some(Type::Any | Type::Num) => continue,
                Some(Type::Int) => abi::INT,
                Some(Type::Int32) => abi::INT32,
                Some(Type::Float32) => abi::FLOAT32,
                Some(Type::Bool) => abi::BOOL,
                Some(Type::Text | Type::Object(_)) => {
                    return Err(format!("parameter {} of {name} does not take a number", reg + 1));
                }
            };
            b.convert(reg, reg, to, Narrow::Check);
        }
        let (callee, receiver) = (b.reg(), b.reg());
        b.get_global(callee, name);
        b.constant(receiver, Const::Nil);
        b.emit(Op::Call { callee, receiver: Some(receiver), args: Args::run(0, arity), results: Results::Open });
        b.ret(Args::open(0, 0));
        // No language can spell a name with a space.
        let export = format!("host {name}");
        self.exports.push((export.clone(), self.functions.len()));
        self.functions.push(b.finish()?);
        Ok(export)
    }

    /// Take the functions of a frontend that numbers them itself. Closures, `init` and `exports`
    /// refer to them by that number.
    pub fn link(&mut self, functions: BTreeMap<FuncId, Function>) -> Result<(), String> {
        let ids: BTreeMap<FuncId, FuncId> = functions.keys().enumerate().map(|(id, &key)| (key, id)).collect();
        let place = |id: &mut FuncId| ids.get(id).map(|&at| *id = at).ok_or_else(|| format!("missing function {id}"));
        self.functions = functions.into_iter().map(|(origin, f)| Function { origin, ..f }).collect();
        for i in self.functions.iter_mut().flat_map(|f| &mut f.code) {
            if let Op::Closure { function, .. } = &mut i.op { place(function)?; }
        }
        let definitions = self.library.definitions.iter_mut().map(|d| &mut d.1);
        self.init.iter_mut().chain(self.exports.iter_mut().map(|e| &mut e.1)).chain(definitions).try_for_each(place)
    }

    /// Resolve calls against a closed library whose bindings cannot be
    /// modified by code outside this module.
    #[cfg(feature = "aot-dynamic-lowering")]
    pub fn resolve_library(&mut self) { resolve::module(self); }

    /// Drop what cannot run, check the module and simplify it.
    pub fn prepare(&mut self) -> Result<(), String> { self.simplify(true) }

    /// [`Module::prepare`] for bytecode without instructions that depend on the types of registers
    /// ([`encode::Target::one_number`]). Finding the types is most of the work.
    pub fn prepare_untyped(&mut self) -> Result<(), String> { self.simplify(false) }

    fn simplify(&mut self, typed: bool) -> Result<(), String> {
        self.check()?;
        // What is computed from constants can be the one value of another variable.
        for _ in 0..3 {
            let changed = settled::constants(self);
            let stores = |f: &Function| f.code.iter().any(|i| matches!(i.op, Op::SetCell { .. }));
            let again: Vec<FuncId> = changed.into_iter().filter(|&id| stores(&self.functions[id])).collect();
            if again.is_empty() { break; }
            for id in again { opt::function(self, id, typed)?; }
        }
        opt::module(self, typed);
        each(self.functions.iter_mut(), |f| prune::reachable(f).map(|reached| prune::function(f, &reached))).into_iter().collect()
    }

    /// [`Module::prepare`], but simplify each function with what it tells about itself alone.
    pub fn prepare_apart(&mut self) -> Result<(), String> {
        self.check()?;
        for id in 0..self.functions.len() {
            if !self.functions[id].traits.elsewhere { opt::function(self, id, true)?; }
        }
        Ok(())
    }

    /// Give variables that closures capture registers of their own where other values share these, so that what is
    /// known of a register (`ir/settled.rs`) is known of one variable. Others stay as they are: a value that nobody
    /// reads any more goes when its register gets the next one. The module must have been checked.
    #[cfg(feature = "aot-dynamic-lowering")]
    pub(crate) fn separate(&mut self) -> Result<(), String> {
        for f in &mut self.functions {
            let mut captured = std::collections::BTreeSet::new();
            for i in &f.code {
                if let Op::Closure { captures, .. } = &i.op { captured.extend(captures.iter().filter_map(|c| match c { Capture::Reg(r) => Some(*r), _ => None })); }
            }
            if captured.is_empty() { continue; }
            // Whether a cell was stored in the register, and anything.
            let mut writes: BTreeMap<Reg, [bool; 2]> = BTreeMap::new();
            let shared = f.code.iter().any(|i| {
                let (cell, mut both) = (matches!(i.op, Op::NewCell { .. }), false);
                i.op.visit(&mut |r, written| if written && captured.contains(&r) {
                    let [cells, any] = writes.entry(r).or_default();
                    both |= *any && (cell || *cells);
                    (*cells, *any) = (*cells || cell, true);
                });
                both
            });
            if !shared { continue; }
            let small = |f: &Function| f.code.len().saturating_mul(f.regs.div_ceil(64)) <= live::MAX_WORDS;
            let mut apart = f.clone();
            encode::separate(&mut apart, &captured)?;
            if small(&apart) || !small(f) { *f = apart; }
        }
        Ok(())
    }

    /// Drop what cannot run and check the module, leaving the simplifications to
    /// [`encode::Prepared::lazy`], which makes them function by function.
    pub fn check(&mut self) -> Result<(), String> {
        for f in self.functions.iter_mut().filter(|f| !f.traits.elsewhere) {
            let reached = prune::reachable(f)?;
            prune::function(f, &reached);
        }
        prune::module(self);
        verify::module(self)?;
        assigned::module(self);
        Ok(())
    }

    /// Replace each operation that `which` finds by those that `each` writes. It gets the first register
    /// that is free and gives the one after the last it used.
    fn rewrite(&mut self, which: fn(&Op) -> bool, each: impl Fn(Op, Reg, &mut Vec<Op>) -> Reg) {
        for f in &mut self.functions {
            if !f.code.iter().any(|i| which(&i.op)) { continue; }
            let free = f.regs;
            let mut places = Vec::with_capacity(f.code.len() + 1);
            let mut code = Vec::with_capacity(f.code.len());
            let mut ops = vec![];
            for inst in std::mem::take(&mut f.code) {
                places.push(code.len());
                if !which(&inst.op) {
                    code.push(inst);
                    continue;
                }
                let Inst { op, at, rules } = inst;
                f.regs = f.regs.max(each(op, free, &mut ops));
                code.extend(ops.drain(..).map(|op| Inst { op, at, rules }));
            }
            places.push(code.len());
            f.code = code;
            fit::moved(f, &places);
        }
    }

    /// Replace lookups that only a language with a cache or a host for them can do in one step, and
    /// constants that only a language with a representation of its own for them can keep.
    pub fn spell(&mut self) {
        let which = |op: &Op| matches!(op, Op::GetPath { .. } | Op::GetHostField { .. } | Op::Const { value: Const::Value(_), .. });
        self.rewrite(which, |op, free, out| {
            match op {
                Op::GetPath { dst, names } => {
                    let mut names = names.into_iter();
                    out.extend(names.next().map(|name| Op::GetGlobal { dst, name, optional: false }));
                    out.extend(names.map(|name| Op::GetField { dst, on: dst, name, called: false }));
                }
                Op::GetHostField { dst, on, name, .. } => out.push(Op::GetField { dst, on, name, called: false }),
                Op::Const { dst, value: Const::Value(value) } => return value.spell(dst, free, out),
                op => out.push(op),
            }
            free
        });
    }

    /// Make what [`Op::Literal`] holds piece by piece, and spell out other operations that stand for a
    /// few simpler ones, for a runtime that cannot do them at once.
    pub fn unfold(&mut self) {
        let which = |op: &Op| matches!(op, Op::Literal { .. } | Op::NewCopy { .. } | Op::DefineField { .. });
        self.rewrite(which, |op, free, out| match op {
            Op::Literal { dst, value, maps } => literal::pieces(dst, Arc::unwrap_or_clone(value), maps, free, &mut |op| out.push(op)),
            Op::NewCopy { dst, kind, from, room } => {
                let on = if dst == from { free } else { dst };
                let copy = if kind == crate::aot_abi::dynamic::OBJECT {
                    Op::library(free + 1, Intrinsic::CopyProperties, [on, from])
                } else {
                    Op::Extend { to: on, from }
                };
                out.extend([Op::NewSized { dst: on, kind, items: 0, keys: room }, copy]);
                out.extend((on != dst).then_some(Op::Copy { dst, src: on }));
                free + 2
            }
            Op::DefineField { on, name, src } => {
                out.extend([Op::Const { dst: free, value: name }, Op::Define { on, key: free, src, enumerable: true }]);
                free + 1
            }
            op => {
                out.push(op);
                free
            }
        });
    }

    /// Write `return f()` as a call for one value and its return, for a runtime that keeps the frame of the
    /// caller and a program in which no call gives more.
    pub fn return_calls(&mut self) {
        self.rewrite(|op| matches!(op, Op::TailCall { .. }), |op, free, out| {
            match op {
                Op::TailCall { callee, receiver, args } => out.extend([
                    Op::Call { callee, receiver, args, results: Results::To { first: callee, count: 1 } },
                    Op::Return { values: Args::one(callee) },
                ]),
                op => out.push(op),
            }
            free
        });
    }

    /// Settle what the source declares, for the native runtime. Library methods that call a known function for each
    /// element become loops. Calls and functions settle how arguments that
    /// are missing or left over arrive, and loops run the generators that only they step through. Functions get bodies for the types they
    /// expect. What classes declare is spelled out: the names of the fields, and the initializer that takes
    /// them from a table.
    pub fn declare(&mut self) {
        arguments::module(self);
        generators::module(self);
        specialize::module(self);
        let initialize = self.library.hooks.iter().find(|(hook, _)| *hook == crate::aot_abi::dynamic::Hook::Initialize).map(|(_, name)| name.clone());
        for f in &mut self.functions {
            if !f.code.iter().any(|i| matches!(i.op, Op::NewClass { members: Some(_), .. })) { continue; }
            let (key, value) = (f.regs, f.regs + 1);
            f.regs += 2;
            let mut places = Vec::with_capacity(f.code.len() + 1);
            let mut code = Vec::with_capacity(f.code.len());
            for mut inst in std::mem::take(&mut f.code) {
                places.push(code.len());
                let (at, rules) = (inst.at, inst.rules);
                let mut define = vec![];
                if let Op::NewClass { dst, members, bases, .. } = &mut inst.op {
                    if let Some(members) = members.take() {
                        let fields: Vec<&[u8]> = members.fields.iter().filter_map(|f| match f { Const::Text(t) => Some(&t[..]), _ => None }).collect();
                        let initializer = initialize.as_ref().filter(|_| bases.is_empty()).map(|name| (name.as_bytes().to_vec(), Const::Native(Intrinsic::ClassInit), true));
                        let names = (b"\0props".to_vec(), Const::Text(fields.join(&b',')), false);
                        for (name, member, enumerable) in std::iter::once(names).chain(initializer) {
                            define.push(Op::Const { dst: key, value: Const::Text(name) });
                            define.push(Op::Const { dst: value, value: member });
                            define.push(Op::Define { on: *dst, key, src: value, enumerable });
                        }
                    }
                }
                code.push(inst);
                code.extend(define.into_iter().map(|op| Inst { op, at, rules }));
            }
            places.push(code.len());
            f.code = code;
            fit::moved(f, &places);
        }
    }

    /// Put the operands of every operation behind each other, as bytecode expects them.
    pub fn fit(&mut self) { self.fit_for(false); }
    /// [`Module::fit`], but only where the services of the native runtime expect it.
    pub fn fit_native(&mut self) { self.fit_for(true); }
    fn fit_for(&mut self, native: bool) { each(self.functions.iter_mut().filter(|f| !f.traits.elsewhere), |f| fit::function(f, native)); }
}
