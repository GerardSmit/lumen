//! Lowering for the dynamic tier (see [`crate::aot_abi::dynamic`]).
//!
//! Every core opcode has one lowering here, for every language. A frontend
//! supplies an [`Adapter`]: its [`Rules`], how its constants translate, which
//! intrinsic each library name denotes and what its extension opcodes do in
//! terms of [`Step`]s. It never matches instruction sequences, names of a
//! program or expected results.
use crate::aot_abi::dynamic::{Hook, Intrinsic, Rules, Service};
use crate::bytecode::{Insn, Lang, Proto};
use std::rc::Rc;

mod body;
mod image;
mod program;
mod twin;

/// A constant in the module image. Equal constants are stored once.
#[derive(Clone, Debug, PartialEq)]
pub enum Const {
    Nil,
    Null,
    Hole,
    Bool(bool),
    Int(i64),
    Num(f64),
    Int32(i32),
    Float32(f32),
    Native(Intrinsic),
    /// Valid spelling of the module's unit mode: UTF-8, or raw bytes.
    Text(Vec<u8>),
    /// An integer of any size: sign and little endian magnitude. The runtime needs `aot-bigint`.
    Big { negative: bool, magnitude: Vec<u8> },
    /// Immutable bytes. The runtime needs `aot-buffer`.
    Bytes(Vec<u8>),
    /// Shared immutable composites of other constants, made once at load.
    List(Vec<Const>),
    Tuple(Vec<Const>),
    Set(Vec<Const>),
    FrozenSet(Vec<Const>),
    Map(Vec<(Const, Const)>),
}

/// The `imm` operand of a service.
#[derive(Clone, Debug)]
pub enum Imm {
    Raw(u32),
    Const(Const),
    /// The child prototype with this index.
    Child(usize),
    /// A separately compiled function, resolved by [`Adapter::function`].
    Function(u64),
}

/// One action of an extension opcode. Steps run in order.
#[derive(Clone, Debug)]
pub enum Step {
    Service { service: Service, a: u32, b: u32, c: u32, imm: Imm },
    Load { dst: usize, value: Const },
    /// Call an intrinsic on `count` registers from `first`.
    Intrinsic { dst: usize, id: Intrinsic, first: usize, count: usize },
    /// Continue at `target` when the truth of `test` equals `when`.
    Branch { test: usize, when: bool, target: usize },
    /// Continue at `target` when `test` is NIL, or also NULL (`empty`).
    BranchNil { test: usize, when: bool, empty: bool, target: usize },
    Jump { target: usize },
    /// Return this register, or nothing.
    Return { src: Option<usize> },
    /// Park with the value in `src`. The resume value arrives in `dst`.
    Yield { dst: usize, src: usize },
    Await { dst: usize, src: usize },
    Delegate { dst: usize, src: usize },
    /// Leave the open result window starting at this register.
    OpenPack { first: usize },
    /// Lower this core instruction here.
    Core(Insn),
}

impl Step {
    pub fn service(service: Service, a: usize, b: usize, c: usize, imm: u32) -> Self {
        Self::Service { service, a: a as u32, b: b as u32, c: c as u32, imm: Imm::Raw(imm) }
    }
    pub fn named(service: Service, a: usize, b: usize, c: usize, name: Const) -> Self {
        Self::Service { service, a: a as u32, b: b as u32, c: c as u32, imm: Imm::Const(name) }
    }
}

/// Image flags and arity of one function. `registers` beyond the prototype's
/// own are private temporaries for [`Step`]s, starting at `max_stack`.
#[derive(Clone, Debug, Default)]
pub struct FunctionFacts {
    pub flags: u32,
    /// Declared parameters when they differ from the prototype's.
    pub parameters: Option<usize>,
    /// Parameters a caller must supply.
    pub required: usize,
    /// Parameter names for keyword calls. Empty when the language has none.
    pub names: Vec<String>,
    pub temporaries: usize,
}

/// Everything the shared lowering needs to know about a language.
pub trait Adapter<L: Lang> {
    fn rules(&self) -> Rules;
    /// None rejects the constant with its location.
    fn constant(&self, value: &L::Value) -> Option<Const>;
    /// Facts of a prototype. The default is a plain function.
    fn facts(&self, p: &Proto<L>) -> FunctionFacts {
        FunctionFacts { required: usize::from(p.nparams), ..Default::default() }
    }
    /// Whether the core arithmetic instruction at `pc` may change its left operand
    /// ([`abi::IN_PLACE`]).
    fn in_place(&self, _: &Proto<L>, _: usize) -> bool { false }
    /// Translate one extension instruction. `pc` is its word index. Branch
    /// targets are word indices of `p`. An error names the missing operation.
    fn extension(&self, p: &Proto<L>, pc: usize, i: &Insn) -> Result<Vec<Step>, String>;
    /// Replace the shared lowering of a core instruction whose language
    /// semantics differ. None keeps the shared one.
    fn core(&self, p: &Proto<L>, pc: usize, i: &Insn) -> Result<Option<Vec<Step>>, String> {
        let _ = (p, pc, i);
        Ok(None)
    }
    /// A function named by [`Imm::Function`].
    fn function(&self, key: u64) -> Result<Rc<Proto<L>>, String> {
        Err(format!("unresolved function {key:#x}"))
    }
    /// Library globals. Tables of functions are nested lists.
    fn globals(&self) -> Vec<(String, Global)>;
    /// `(receiver kind, name, intrinsic)`, kinds from `aot_abi::dynamic::ON_*`.
    fn methods(&self) -> Vec<(u8, &'static str, Intrinsic)>;
    /// This language's spelling of each hook it has.
    fn hooks(&self) -> Vec<(Hook, &'static str)> { vec![] }
    /// Type names as the language prints them.
    fn kind_names(&self) -> Vec<(u8, &'static str)> { vec![] }
    /// Global classes that represent runtime errors, by error code.
    fn errors(&self) -> Vec<(u32, &'static str)> { vec![] }
    /// Message templates by variant (`aot_abi::dynamic::MSG_*`).
    fn messages(&self) -> Vec<(u32, &'static str)> { vec![] }
    /// Like [`Self::methods`], evaluated when the field is read.
    fn properties(&self) -> Vec<(u8, &'static str, Intrinsic)> { vec![] }
    /// The program can park inside an ordinary call, not only at its own
    /// suspension steps.
    fn suspends(&self) -> bool { false }
    /// Whether the handler entered at `pc` also runs while a fiber is being
    /// closed, as cleanup code does.
    fn cleanup(&self, p: &Proto<L>, pc: usize) -> bool {
        let _ = (p, pc);
        true
    }
    /// Library names can be computed at run time, so keep all of them.
    fn reflects(&self) -> bool { false }
}

/// The initial value of a global.
#[derive(Clone, Debug)]
pub enum Global {
    Value(Const),
    /// A map from names to values, such as a `math` library.
    Library(Vec<(String, Global)>),
    /// An error class, deriving from another global class when named.
    ErrorClass { base: Option<String> },
    /// A library that can also be called, and constructed when `construct`
    /// is set. The intrinsics receive the arguments only.
    Callable { call: Intrinsic, construct: Option<Intrinsic>, fields: Vec<(String, Global)> },
}

/// A closed program: module bodies run in order, then exports by name.
pub struct Program<'a, L: Lang> {
    pub lang: &'a L,
    pub adapter: &'a dyn Adapter<L>,
    /// Module bodies in initialization order, called without arguments.
    pub roots: Vec<Rc<Proto<L>>>,
    /// Functions reachable only through exports, such as static methods:
    /// `(exported name, key for Adapter::function)`.
    pub entries: Vec<(String, u64)>,
}
