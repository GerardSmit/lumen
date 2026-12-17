//! Lumen IR: the one program format between a language frontend and everything after it.
//!
//! A frontend turns its source into a [`Module`]. Lowering, checking and printing read only the
//! module, so they work for every language and cannot tell which one a program came from. What a
//! language decides is written down in the module: in the operations, in their operands and in the
//! [`Rules`] of the module.
//!
//! The format is described in `docs/lumen-ir.md`.

mod build;
pub(crate) mod fit;
mod flow;
pub mod import;
mod op;
mod print;
mod prune;
#[cfg(test)]
mod tests;
mod verify;

pub use build::{Builder, Label};
pub use flow::{successors, Flow, Handler, Node};
pub use op::{Args, Arith, Capture, Compare, Narrow, Op, Operand, Over, Results, Spread};

pub use crate::aot_abi::dynamic::{Hook, Intrinsic, NumberFormat, Rules};
use std::collections::BTreeMap;
use std::rc::Rc;

/// A virtual register of a function. There is no upper limit.
pub type Reg = usize;

/// A function of the module.
pub type FuncId = usize;

/// `count` registers from `first`.
pub fn run(first: Reg, count: usize) -> Vec<Reg> { (first..first + count).collect() }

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
}

impl Const {
    pub fn text(s: &str) -> Self { Self::Text(s.as_bytes().to_vec()) }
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
}

/// How a function is called and what its body may do.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Traits {
    /// Extra arguments are kept, see [`Op::Varargs`] and [`Op::RestList`].
    pub variadic: bool,
    pub generator: bool,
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
}

/// A variable as the source names it, for error messages and debuggers.
#[derive(Clone, Debug)]
pub struct Local {
    pub name: Rc<str>,
    pub reg: Reg,
    /// The instructions it is visible in.
    pub from: usize,
    pub to: usize,
}

#[derive(Clone, Debug, Default)]
pub struct Function {
    pub name: String,
    pub traits: Traits,
    /// Parameters arrive in the first registers.
    pub params: usize,
    /// How many of them a caller must supply.
    pub required: usize,
    /// Parameter names for calls with named arguments. Empty when the language has none.
    pub names: Vec<String>,
    pub captures: usize,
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
    /// Message templates by variant (`aot_abi::dynamic::MSG_*`).
    pub messages: Vec<(u32, String)>,
    /// Names can be computed at run time, so all of them are kept.
    pub reflects: bool,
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
}

impl Module {
    /// Take the functions of a frontend that numbers them itself. Closures, `init` and `exports`
    /// refer to them by that number.
    pub fn link(&mut self, functions: BTreeMap<FuncId, Function>) -> Result<(), String> {
        let ids: BTreeMap<FuncId, FuncId> = functions.keys().enumerate().map(|(id, &key)| (key, id)).collect();
        let place = |id: &mut FuncId| ids.get(id).map(|&at| *id = at).ok_or_else(|| format!("missing function {id}"));
        self.functions = functions.into_values().collect();
        for i in self.functions.iter_mut().flat_map(|f| &mut f.code) {
            if let Op::Closure { function, .. } = &mut i.op { place(function)?; }
        }
        self.init.iter_mut().chain(self.exports.iter_mut().map(|e| &mut e.1)).try_for_each(place)
    }

    /// Drop what cannot run, check the module and bring it into the form lowering reads.
    pub fn prepare(&mut self) -> Result<(), String> {
        for f in &mut self.functions {
            let reached = prune::reachable(f)?;
            prune::function(f, &reached);
        }
        prune::module(self);
        verify::module(self)?;
        self.functions.iter_mut().for_each(fit::function);
        Ok(())
    }
}
