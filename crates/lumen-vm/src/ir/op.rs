//! The operations.
use super::{Const, FuncId, Intrinsic, LayoutId, Reg, Type};
use crate::aot_abi::dynamic as abi;
use crate::bytecode::{ArithOp, CmpOp};
use crate::kind::Kinds;
use std::sync::Arc;

/// What a class declares before its body runs, for languages whose instances have no other members.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Members {
    /// The fields of every instance. Without an initializer of its own or an inherited one, a class
    /// takes them from a table.
    pub fields: Vec<Const>,
    pub methods: Vec<Const>,
    pub private_fields: usize,
    pub private_methods: usize,
    /// Whether other classes may derive from it.
    pub open: bool,
}

/// A member that only the code of its class can name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Private {
    /// The number of the class declaration in the program.
    pub class: u32,
    /// Its place among the private fields, or the shared private members, of that class.
    pub index: u32,
    /// The class holds it, not the instances.
    pub shared: bool,
}

impl Private {
    /// A name that no source can spell.
    pub fn key(self) -> Const { Const::Text(format!("\0{}{}:{}", if self.shared { 's' } else { 'p' }, self.class, self.index).into_bytes()) }
}

/// Tells a static from a capture where both have one number.
pub(crate) const STATIC: usize = 1 << 24;

/// A two operand operator.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum Arith {
    Add = 0,
    Sub = 1,
    Mul = 2,
    Div = 3,
    IDiv = 4,
    Mod = 5,
    Pow = 6,
    And = abi::ARITH_AND,
    Or = abi::ARITH_OR,
    Xor = abi::ARITH_XOR,
    Shl = abi::ARITH_SHL,
    Shr = abi::ARITH_SHR,
    UShr = abi::ARITH_USHR,
}

impl Arith {
    pub const ALL: [Self; 13] = [
        Self::Add, Self::Sub, Self::Mul, Self::Div, Self::IDiv, Self::Mod, Self::Pow, Self::And, Self::Or, Self::Xor,
        Self::Shl, Self::Shr, Self::UShr,
    ];
    /// The operator of an `ARITH_*` number.
    pub fn from_id(id: u32) -> Option<Self> { Self::ALL.into_iter().find(|a| *a as u32 == id) }
    /// The same operator on numbers, when it is not bitwise.
    pub fn number(self) -> Option<ArithOp> {
        Some(match self {
            Self::Add => ArithOp::Add,
            Self::Sub => ArithOp::Sub,
            Self::Mul => ArithOp::Mul,
            Self::Div => ArithOp::Div,
            Self::IDiv => ArithOp::IDiv,
            Self::Mod => ArithOp::Mod,
            Self::Pow => ArithOp::Pow,
            _ => return None,
        })
    }
}

impl From<ArithOp> for Arith {
    fn from(op: ArithOp) -> Self { Self::ALL[op as usize] }
}

/// A comparison.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum Compare {
    Eq = 0,
    Ne = 1,
    Lt = 2,
    Le = 3,
    Gt = 4,
    Ge = 5,
    /// The same object, or the same value of the same type.
    Same = abi::CMP_IDENTITY,
    /// Equal without converting either operand.
    Strict = abi::CMP_STRICT,
}

impl Compare {
    pub const ALL: [Self; 8] = [Self::Eq, Self::Ne, Self::Lt, Self::Le, Self::Gt, Self::Ge, Self::Same, Self::Strict];
    pub fn from_id(id: u32) -> Option<Self> { Self::ALL.into_iter().find(|c| *c as u32 == id) }
    /// What it does with two numbers of one type.
    pub fn number(self) -> Option<CmpOp> {
        Some(match self {
            Self::Eq | Self::Strict => CmpOp::Eq,
            Self::Ne => CmpOp::Ne,
            Self::Lt => CmpOp::Lt,
            Self::Le => CmpOp::Le,
            Self::Gt => CmpOp::Gt,
            Self::Ge => CmpOp::Ge,
            Self::Same => return None,
        })
    }
}

impl From<CmpOp> for Compare {
    fn from(op: CmpOp) -> Self { Self::ALL[op as usize] }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Operand {
    Reg(Reg),
    Const(Const),
}

impl From<Reg> for Operand {
    fn from(r: Reg) -> Self { Self::Reg(r) }
}
impl From<Const> for Operand {
    fn from(c: Const) -> Self { Self::Const(c) }
}

/// What a new closure holds: a register of its creator, or a capture of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Capture {
    Reg(Reg),
    Outer(usize),
}

/// Values passed on. With `open`, the values an operation with [`Results::Open`] left follow them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Args {
    pub regs: Vec<Reg>,
    pub open: bool,
}

impl Args {
    pub fn none() -> Self { Self::default() }
    pub fn one(r: Reg) -> Self { Self { regs: vec![r], open: false } }
    /// `count` registers from `first`.
    pub fn run(first: Reg, count: usize) -> Self { Self { regs: (first..first + count).collect(), open: false } }
    /// `count` registers from `first`, then the open values.
    pub fn open(first: Reg, count: usize) -> Self { Self { open: true, ..Self::run(first, count) } }
}

impl From<Vec<Reg>> for Args {
    fn from(regs: Vec<Reg>) -> Self { Self { regs, open: false } }
}
impl<const N: usize> From<[Reg; N]> for Args {
    fn from(regs: [Reg; N]) -> Self { Self { regs: regs.to_vec(), open: false } }
}

/// A part of the arguments of a call that gets some of them in lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    One(Reg),
    /// The elements of a list or tuple by position, whatever way to iterate it the program has given it. One that is
    /// missing is what reading it gives.
    All(Reg),
}

impl Part {
    /// The most parts of one call. A frontend puts more of them into one list.
    pub const MOST: usize = 32;

    pub fn reg(&self) -> Reg { match *self { Self::One(r) | Self::All(r) => r } }
    pub fn reg_mut(&mut self) -> &mut Reg { match self { Self::One(r) | Self::All(r) => r } }
}

/// Where the results of a call go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Results {
    /// `count` registers from `first`. Missing results are NIL.
    To { first: Reg, count: usize },
    /// All of them, for the next operation that takes open values.
    Open,
}

impl Results {
    pub const NONE: Self = Self::To { first: 0, count: 0 };
    pub fn one(dst: Reg) -> Self { Self::To { first: dst, count: 1 } }
}

/// How a value is brought into a smaller number type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Narrow {
    Wrap = 0,
    Saturate = 1,
    Check = 2,
    /// Numbers from 2^63 become the signed integer with the bits of the unsigned one.
    Unsigned = 3,
}

/// What an iterator yields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Over {
    Values = 0,
    Keys = 1,
    Pairs = 2,
    /// What the rules say iteration means.
    Default = 3,
}

/// What happens when an iterable and the registers it is unpacked into differ in length.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Spread {
    /// Missing values are NIL, extra ones are dropped.
    Pad,
    /// [`Spread::Pad`] of a list for which [`Op::StepsPlainly`] just said yes.
    Items,
    /// Any difference is an error.
    Exact,
    /// The register at this position receives a list of everything the others do not take.
    Rest(usize),
}

/// One operation. `dst` is always the register written.
///
/// Operations follow the rules of their function unless the instruction carries its own. Where an
/// operand list is given, its registers may be any registers.
#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    Nop,

    // Values.
    Const { dst: Reg, value: Const },
    Copy { dst: Reg, src: Reg },
    /// Set `count` registers from `first` to NIL.
    Clear { first: Reg, count: usize },

    // Variables that closures share.
    NewCell { dst: Reg, src: Reg },
    /// Reading a cell that holds HOLE is an error unless `unset` is allowed.
    GetCell { dst: Reg, cell: Reg, unset: bool },
    SetCell { cell: Reg, src: Reg },
    GetCapture { dst: Reg, index: usize },
    GetCapturedCell { dst: Reg, index: usize },
    SetCapturedCell { index: usize, src: Reg },
    /// Read the static `index`, see [`super::Module::statics`]. Reading one that holds HOLE is an error unless
    /// `unset` is allowed. With `once`, every later read finds what this one does.
    GetStatic { dst: Reg, index: usize, unset: bool, once: bool },
    SetStatic { index: usize, src: Reg },
    Closure { dst: Reg, function: FuncId, captures: Vec<Capture> },

    // Globals.
    /// An undefined name is an error when the rules say so, unless it is `optional`.
    GetGlobal { dst: Reg, name: Const, optional: bool },
    SetGlobal { name: Const, src: Reg },

    // Arithmetic and tests.
    /// With `in_place`, the left operand may be changed and returned.
    Binary { dst: Reg, op: Arith, lhs: Reg, rhs: Operand, in_place: bool },
    Negate { dst: Reg, src: Reg },
    /// The bitwise complement.
    Invert { dst: Reg, src: Reg },
    /// The truth of a value as a bool, inverted with `negate`.
    Truth { dst: Reg, src: Reg, negate: bool },
    Compare { dst: Reg, op: Compare, lhs: Reg, rhs: Reg },
    /// Whether the value is of one of `kinds` as a bool, inverted with `negate`. A value has one kind,
    /// the one that the library names it by.
    IsKind { dst: Reg, src: Reg, kinds: Kinds, negate: bool },
    /// `dst =` whether a call of `callee` runs the library function `id`. With `on`, `callee` is what
    /// a lookup for a call found on `on`: the function as a method, on a list, map or set without a
    /// prototype or names of its own. A method that calls `on` itself asks nothing of it.
    RunsNative { dst: Reg, callee: Reg, id: Intrinsic, on: Option<Reg> },
    /// `dst =` whether `src` is the function of a native module that [`Intrinsic::BoundFunction`] gave this index.
    RunsBound { dst: Reg, src: Reg, index: u32 },
    /// `dst =` whether every function that the library declares in a namespace is still there under its name, and
    /// every such namespace under its global: each lookup of one from here on, until other code runs, finds what was
    /// declared. With `steps` instead whether the library goes over its own values as it declares. That runs no code of the
    /// program. An output may always answer false.
    Intact { dst: Reg, steps: bool },
    /// `to` is a tag of `aot_abi::dynamic`: NUM, INT, BOOL, INT32, FLOAT32, or REF for text.
    Convert { dst: Reg, src: Reg, to: u32, narrow: Narrow },
    /// Add `by` to a number of any kind, which keeps its kind. Other values are converted to one first.
    /// By zero, that is all it does: a negative zero stays one.
    Increment { dst: Reg, src: Reg, by: i32 },
    Length { dst: Reg, src: Reg },
    /// The text of every part, joined.
    Concat { dst: Reg, parts: Vec<Reg> },
    /// The text of a value: for display, or as a literal of the language when `quoted`.
    Format { dst: Reg, src: Reg, quoted: bool, spec: Option<Reg> },

    // Access.
    GetIndex { dst: Reg, on: Reg, key: Reg },
    SetIndex { on: Reg, key: Reg, src: Reg },
    /// The global of the first name, then the field of each other name. Languages may look the whole
    /// path up ahead and keep the result while nothing on it can change.
    GetPath { dst: Reg, names: Vec<Const> },
    /// A field of a value that the source declares to be of the host's type `class`.
    GetHostField { dst: Reg, on: Reg, name: Const, class: u32 },
    /// `called` promises that the result is only called, with `on` as its receiver.
    GetField { dst: Reg, on: Reg, name: Const, called: bool },
    SetField { on: Reg, name: Const, src: Reg },
    /// Look up a method to call: `dst` receives the function and `dst + 1` the receiver, which the call
    /// passes first. Where a field can hold any function (FIELD_ROLES), the receiver is a hole for one that
    /// takes none, and the call drops it.
    Method { dst: Reg, on: Reg, name: Const },
    /// `existed` receives whether the key was there.
    Delete { on: Reg, key: Reg, existed: Reg },
    Contains { dst: Reg, item: Reg, on: Reg },
    /// A range of start, end and step. NIL selects the default of each.
    GetSlice { dst: Reg, on: Reg, range: [Reg; 3] },
    SetSlice { on: Reg, range: [Reg; 3], src: Reg },
    /// The member `name` found after the class `after`. A getter there works on `receiver`, and a method is bound to it
    /// where reading one binds it ([`Rules::BINDS_METHODS`]).
    GetParent { dst: Reg, receiver: Reg, after: Reg, name: Const },
    /// A private member of `on`, which must be an instance of `class`. Shared members can also be
    /// reached through that class and those derived from it.
    GetPrivate { dst: Reg, on: Reg, class: Reg, member: Private },
    SetPrivate { on: Reg, class: Reg, member: Private, src: Reg },
    /// Give an object a property of its own, without running setters or looking at its prototypes.
    Define { on: Reg, key: Reg, src: Reg, enumerable: bool },
    /// [`Op::Define`] of a visible property with a fixed name, on an object that is still being made: it
    /// has only what operations of its literal put there.
    DefineField { on: Reg, name: Const, src: Reg },
    /// Define a computed property: a getter, or a setter.
    Accessor { on: Reg, key: Reg, function: Reg, setter: bool, enumerable: bool },

    // Containers and objects. `kind` is a table kind of `aot_abi::dynamic`.
    /// Kinds with keys take alternating keys and values.
    New { dst: Reg, kind: u32, items: Vec<Reg> },
    /// A new container with everything the constant holds, or a new regular expression. Its maps are of the
    /// table kind `maps`, its lists of kind LIST, and the containers inside it are new as well.
    Literal { dst: Reg, value: Arc<Const>, maps: u32 },
    /// An empty list or map with room for items and keys that are expected to follow.
    NewSized { dst: Reg, kind: u32, items: u32, keys: u32 },
    /// A new container with everything that `from` holds, and room for the keys that are expected to
    /// follow. Nil holds nothing.
    NewCopy { dst: Reg, kind: u32, from: Reg, room: u32 },
    NewObject { dst: Reg, kind: u32, proto: Reg },
    NewClass { dst: Reg, name: Const, bases: Vec<Reg>, members: Option<Box<Members>> },
    /// Instances of `class` hold their fields as the layout says, each nil until stored.
    UseLayout { class: Reg, layout: LayoutId },
    /// A list of `count` copies of a constant.
    NewFilled { dst: Reg, count: Reg, fill: Const },
    NewRepeated { dst: Reg, kind: u32, count: Reg, fill: Reg },
    Append { to: Reg, items: Args },
    /// Append everything the iterable yields, or merge a map.
    Extend { to: Reg, from: Reg },
    /// Store items at consecutive positions from `at`, without hooks. NIL is skipped.
    SetRun { on: Reg, at: u32, items: Args },
    /// Copy a value type. Anything else is shared.
    CopyValue { dst: Reg, src: Reg },
    GetPrototype { dst: Reg, src: Reg },
    SetPrototype { on: Reg, proto: Reg },
    /// `class` may be a tuple of classes.
    InstanceOf { dst: Reg, src: Reg, class: Reg },

    // Calls.
    /// `receiver` is passed first to a function with [`super::Traits::method`].
    Call { callee: Reg, receiver: Option<Reg>, args: Args, results: Results },
    /// Return what the callee returns. In bytecode the callee takes the place of this function's frame, at
    /// the latest after [`TAIL_NEST`](crate::bytecode::Lang::TAIL_NEST) such calls, if that is not 0.
    TailCall { callee: Reg, receiver: Option<Reg>, args: Args },
    /// Everything that iterating `src` yields now, as a list that only one operation after it reads, once, as a
    /// [`Part::All`]. One that did nothing ([`Op::InitializeList`]) did not read it. An output can leave out the list
    /// where nobody can tell. `dst` is not `src`.
    Expand { dst: Reg, src: Reg },
    /// Call with arguments of which some are in lists, and named ones in a map.
    CallList { dst: Reg, callee: Reg, receiver: Option<Reg>, parts: Vec<Part>, names: Option<Reg> },
    Construct { dst: Reg, class: Reg, args: Vec<Reg> },
    /// [`Op::Construct`] with arguments of which some are in lists.
    ConstructList { dst: Reg, class: Reg, parts: Vec<Part> },
    /// A new list of the values in `parts`, of which some are in lists.
    NewList { dst: Reg, parts: Vec<Part> },
    /// Make the instance that [`Op::Construct`] of `class` makes first, and put the function that then initializes it in
    /// `init`, for a call with the instance as its receiver. Both are nil, and nothing happened, where that is not all
    /// that a construction does, or, without `asks`, where that function asks for the class: whoever calls it has to
    /// tell it then. An output may always answer nil.
    Instance { dst: Reg, init: Reg, class: Reg, asks: bool },
    /// Try the store-only construction at `other`, ending `span` instructions later.
    /// Fall through only if the current initializer adds the fields from `values`
    /// to a fresh plain instance without running any other code. Keep the actual
    /// prototype in a fresh temporary for paths which need the object after all.
    /// An implementation may always jump to `other`, which leads there without a branch.
    GuardInstance { dst: Reg, class: Reg, values: Vec<Reg>, span: usize, other: usize },
    /// A new plain object whose prototype is `proto` and whose fields are the pairs of a name, which is a constant
    /// text, and a value in `items`.
    NewInstance { dst: Reg, proto: Reg, items: Vec<Reg> },
    /// What the read of `name` that `other` leads to gives for an object with the prototype `proto` that has no such
    /// field of its own, for a call with that object as its receiver. An output may always continue at `other`,
    /// where the object is made and asked itself. Only [`Op::Jump`] and what makes objects may be on the way there.
    GetInherited { dst: Reg, proto: Reg, name: Const, other: usize },
    /// Whether [`Op::FindAccessor`] gives a closure of `function`, as a bool. An output may always answer false.
    HasAccessor { dst: Reg, on: Reg, name: Const, setter: bool, function: FuncId },
    /// The function that [`Op::Initialize`] of `class` and `member` runs, for a call with the object as its receiver.
    /// Nil where nothing is known, or where it asks for the class, unless `asks` says that the caller will tell it. An
    /// output may always answer nil.
    FindInitializer { dst: Reg, class: Reg, member: Const, asks: bool },
    /// The function that reading the field `name` of `on` calls, or with `setter` storing in it, for a call with `on` as
    /// its receiver. Nil where that calls none, or where nothing is known. An output may always answer nil.
    FindAccessor { dst: Reg, on: Reg, name: Const, setter: bool },
    /// Run the function that `class` itself holds under `member` with `object` as its receiver, as a part of
    /// constructing `target`. `ran` receives whether that happened, and `object` what the function returned when that
    /// is an object. Where it did not happen nothing did: an output may always answer false, and one without calls of
    /// this kind does.
    Initialize { ran: Reg, class: Reg, member: Const, object: Reg, target: Reg, args: Vec<Reg> },
    /// [`Op::Initialize`] with arguments of which some are in lists.
    InitializeList { ran: Reg, class: Reg, member: Const, object: Reg, target: Reg, parts: Vec<Part> },
    Return { values: Args },
    /// The arguments after the parameters.
    Varargs { results: Results },
    RestList { dst: Reg, tuple: bool },
    ArgCount { dst: Reg },
    /// The number of arguments after the parameters, as [`Op::Length`] gives it for [`Op::RestList`].
    RestCount { dst: Reg },
    /// The class whose construction called the running function, or NIL for an ordinary call.
    NewTarget { dst: Reg },
    /// The function that runs: the value that was called.
    Running { dst: Reg },
    /// Whether `src` holds a closure of the function `function` as [`Op::Closure`] makes it, as a bool. An output may
    /// always answer false.
    IsClosure { dst: Reg, src: Reg, function: FuncId },
    /// Whether an [`Op::Iterate`] of `src` steps through the elements of a list by position, up to its length at each
    /// step, without a look for other ways to iterate it. An output may always answer false.
    StepsPlainly { dst: Reg, src: Reg },
    /// What the closure in `closure`, which [`Op::IsClosure`] said is one of `function`, captured in place of `index`:
    /// the value, or with `cell` the cell itself.
    CaptureOf { dst: Reg, closure: Reg, function: FuncId, index: usize, cell: bool },

    // Types.
    /// From here on, the value in `reg` has this type. Without `proven` that is checked.
    Typed { reg: Reg, ty: Type, proven: bool },

    // Loops.
    /// Prepare a counting loop over limit, step and index in three registers from `at`.
    ForPrep { at: Reg, exit: usize },
    ForLoop { at: Reg, body: usize },
    /// Prepare a loop over generator, state and control in three registers from `at`.
    ForInPrep { at: Reg, to: usize },
    /// The next `count` values, from register `at + 3`.
    ForInNext { at: Reg, count: usize },
    ForInLoop { at: Reg, body: usize },
    Iterate { dst: Reg, src: Reg, over: Over },
    /// `has` receives whether there was a value.
    Next { dst: Reg, iterator: Reg, has: Reg },
    Unpack { first: Reg, count: usize, src: Reg, how: Spread },
    /// Tell an unfinished iterator that the loop is over. `result` receives what that returned, and
    /// whether anything was called.
    CloseIterator { iterator: Reg, result: Option<(Reg, Reg)> },
    /// Like `Iterate`, `Next` and `CloseIterator` for values that take time to arrive. They suspend the
    /// function. An iterable without an asynchronous iterator gives its ordinary values, awaited.
    IterateAsync { dst: Reg, src: Reg },
    NextAsync { dst: Reg, iterator: Reg, has: Reg },
    CloseAsync { iterator: Reg },

    // Errors.
    Throw { value: Reg, keeps_frames: bool },
    /// Fail when the variable `name`, which lives in `src`, is unset: when `src` holds a hole.
    CheckSet { src: Reg, name: Const },
    /// The value in `src`, which nothing reads again, goes now, and so does what its going runs (a
    /// finalizer). `src` holds NIL after it.
    Release { src: Reg },
    /// Raise a runtime error by its code.
    Fail { code: u32 },
    /// Until the matching [`Op::Leave`], an error continues at `handler` with the exception in
    /// `value`. A handler for `cleanup` also runs when a suspended function is closed.
    Enter { handler: usize, value: Reg, cleanup: bool },
    Leave,

    // Suspension.
    Yield { values: Args, results: Results },
    Await { dst: Reg, src: Reg },
    /// Yield everything another iterator yields, and hand it every value, error and close the function
    /// is sent meanwhile. `dst` receives the value it ends with. In an asynchronous generator the
    /// iterator is that of `IterateAsync`, and what it answers is awaited.
    Delegate { dst: Reg, src: Reg },

    /// Call a library function.
    Library { dst: Reg, id: Intrinsic, args: Vec<Reg> },
    /// Do what a call of the library function `id` as a method of `on` with `args` does, and go on with its
    /// result in `dst`. Or do nothing at all and continue at `other`, which only this leads to: when `on` is
    /// not of `kinds`, has names or a prototype of its own, or needs more than this operation does. With
    /// `callee`, what an earlier lookup found, also when that is not the function as a method. See
    /// [`attempted`] for what `id` can be. `dst` is not read after a miss.
    Attempt { dst: Reg, id: Intrinsic, on: Reg, kinds: Kinds, callee: Option<Reg>, args: Vec<Reg>, other: usize },
    /// The code here ran, for hosts that count which parts of a program do.
    Reached,
    /// Record the source position for error messages.
    Line { line: u32, chunk: Const },

    // Control.
    Jump { to: usize },
    Branch { test: Reg, when: bool, to: usize },
    /// Continue at `to` when `test` is NIL, or also NULL with `empty`.
    BranchNil { test: Reg, when: bool, empty: bool, to: usize },
    BranchCompare { op: Compare, lhs: Reg, rhs: Reg, when: bool, to: usize },
    /// Continue at `to` when the caller supplied this parameter. Needs
    /// [`super::Traits::marks_missing`].
    BranchGiven { param: Reg, to: usize },
}

/// How many arguments [`Op::Attempt`] takes for a library function at least and at most. None for one that it cannot do.
pub fn attempted(id: Intrinsic) -> Option<core::ops::RangeInclusive<usize>> {
    use Intrinsic as I;
    match id {
        I::ListPop | I::ListShift | I::ListReverse | I::MapClear | I::TextLower | I::TextUpper | I::TextTrim | I::TextTrimStart
        | I::TextTrimEnd => Some(0..=0),
        I::TextCharAt | I::TextJoin | I::NumberToRadix | I::NumberToFixed => Some(0..=1),
        I::TextSlice | I::TextBetween => Some(0..=2),
        I::ListPush | I::TextConcat | I::TextUnitAt | I::TextCodePointAt | I::TextFind | I::TextFindLast | I::TextContains | I::TextStartsWith | I::TextEndsWith
        | I::TextCollate | I::TextAt | I::TextRepeat | I::PatternSplit | I::PatternTest | I::PatternExec | I::MapGet | I::MapHas | I::MapDelete | I::SetAdd => Some(1..=1),
        I::TextSubstringBack | I::TextPadStart | I::TextPadEnd => Some(1..=2),
        I::MapSet | I::PatternReplace | I::PatternReplaceAll => Some(2..=2),
        _ => None,
    }
}

/// The function of the library that [`Op::Attempt`] with `id` does the work of for values of `kind`: one for a list goes
/// by the name of the one for a text, as a program does not tell which it means.
pub fn attempted_as(id: Intrinsic, kind: u8) -> Intrinsic { if kind == abi::ON_LIST { id.for_lists() } else { id } }

/// What [`Op::Attempt`] with `id` leaves in its result for a receiver of one of `kinds`, where that is always the same.
/// `count` is the type of a number of things.
pub fn attempt_gives(id: Intrinsic, kinds: Kinds, count: Type) -> Type {
    use Intrinsic as I;
    match id {
        I::ListPush | I::TextUnitAt | I::TextCodePointAt | I::TextFind | I::TextFindLast | I::TextCollate => count,
        I::MapHas | I::MapDelete | I::TextContains | I::TextStartsWith | I::TextEndsWith | I::PatternTest => Type::Bool,
        I::TextLower | I::TextUpper | I::TextTrim | I::TextTrimStart | I::TextTrimEnd | I::TextCharAt | I::TextBetween | I::TextRepeat
        | I::TextSubstringBack | I::TextPadStart | I::TextPadEnd | I::PatternReplace | I::PatternReplaceAll | I::TextJoin
        | I::NumberToRadix | I::NumberToFixed => Type::Text,
        I::TextSlice | I::TextConcat if !kinds.has(abi::ON_LIST) => Type::Text,
        _ => Type::Any,
    }
}

impl Op {
    pub fn text(dst: Reg, s: &str) -> Self { Self::Const { dst, value: Const::text(s) } }
    pub fn library(dst: Reg, id: Intrinsic, args: impl Into<Args>) -> Self { Self::Library { dst, id, args: args.into().regs } }

    /// Whether control never continues with the next instruction.
    pub fn ends(&self) -> bool {
        matches!(self, Self::Jump { .. } | Self::Return { .. } | Self::TailCall { .. } | Self::Throw { .. } | Self::Fail { .. }
            | Self::ForInPrep { .. })
    }

    /// Where ordinary control can continue other than at the next instruction. The handler of
    /// [`Op::Enter`] is not one of them.
    pub fn target(&self) -> Option<usize> {
        Some(match self {
            Self::Jump { to } | Self::Branch { to, .. } | Self::BranchNil { to, .. } | Self::BranchCompare { to, .. }
            | Self::ForInPrep { to, .. } | Self::BranchGiven { to, .. } => *to,
            Self::ForPrep { exit, .. } => *exit,
            Self::Attempt { other, .. } | Self::GuardInstance { other, .. } | Self::GetInherited { other, .. } => *other,
            Self::ForLoop { body, .. } | Self::ForInLoop { body, .. } => *body,
            _ => return None,
        })
    }

    /// The reference to another instruction, also of a handler.
    pub fn target_mut(&mut self) -> Option<&mut usize> {
        Some(match self {
            Self::Jump { to } | Self::Branch { to, .. } | Self::BranchNil { to, .. } | Self::BranchCompare { to, .. }
            | Self::ForInPrep { to, .. } | Self::BranchGiven { to, .. } => to,
            Self::ForPrep { exit, .. } => exit,
            Self::Attempt { other, .. } | Self::GuardInstance { other, .. } | Self::GetInherited { other, .. } => other,
            Self::ForLoop { body, .. } | Self::ForInLoop { body, .. } => body,
            Self::Enter { handler, .. } => handler,
            _ => return None,
        })
    }

    /// The register that a read of a captured cell or a static fills, which of them it reads (a static with
    /// [`STATIC`]), and whether that may be unset.
    pub(crate) fn reads_variable(&self) -> Option<(Reg, usize, bool)> {
        match *self {
            Self::GetCapturedCell { dst, index } => Some((dst, index, false)),
            Self::GetStatic { dst, index, unset, .. } => Some((dst, index | STATIC, unset)),
            _ => None,
        }
    }

    /// The captured cell or static that the operation stores in, as [`Op::reads_variable`] names it, and the register
    /// with the value.
    pub(crate) fn stores_variable(&self) -> Option<(usize, Reg)> {
        match *self {
            Self::SetCapturedCell { index, src } => Some((index, src)),
            Self::SetStatic { index, src } => Some((index | STATIC, src)),
            _ => None,
        }
    }

    pub(crate) fn writes(&self, r: Reg) -> bool {
        let mut found = false;
        self.visit(&mut |x, written| found |= written && x == r);
        found
    }

    /// Call `f` with every register operand, and whether it is written.
    pub fn visit(&self, f: &mut dyn FnMut(Reg, bool)) {
        fn all(f: &mut dyn FnMut(Reg, bool), rs: &[Reg]) { rs.iter().for_each(|&r| f(r, false)); }
        fn results(f: &mut dyn FnMut(Reg, bool), r: &Results) {
            if let Results::To { first, count } = r { (*first..first + count).for_each(|r| f(r, true)); }
        }
        match self {
            Self::Nop | Self::Reached | Self::Leave | Self::Fail { .. } | Self::Line { .. } | Self::Jump { .. } => {}
            Self::Const { dst, .. } | Self::Literal { dst, .. } | Self::GetCapture { dst, .. } | Self::GetCapturedCell { dst, .. } | Self::GetStatic { dst, .. }
            | Self::NewSized { dst, .. } | Self::GetPath { dst, .. } | Self::GetGlobal { dst, .. } | Self::RestList { dst, .. } | Self::ArgCount { dst } | Self::RestCount { dst } | Self::NewTarget { dst } | Self::Intact { dst, .. }
            | Self::Running { dst } => f(*dst, true),
            Self::Copy { dst, src } | Self::NewCell { dst, src } | Self::Negate { dst, src } | Self::Invert { dst, src }
            | Self::Truth { dst, src, .. } | Self::IsKind { dst, src, .. } | Self::Convert { dst, src, .. } | Self::Length { dst, src }
            | Self::CopyValue { dst, src } | Self::GetPrototype { dst, src } | Self::Iterate { dst, src, .. }
            | Self::Await { dst, src } | Self::Delegate { dst, src } | Self::Increment { dst, src, .. } | Self::IterateAsync { dst, src } | Self::Expand { dst, src }
            | Self::GetCell { dst, cell: src, .. } | Self::IsClosure { dst, src, .. } | Self::StepsPlainly { dst, src } | Self::RunsBound { dst, src, .. } | Self::CaptureOf { dst, closure: src, .. }
            | Self::GetField { dst, on: src, .. } | Self::GetHostField { dst, on: src, .. } | Self::NewFilled { dst, count: src, .. }
            | Self::NewObject { dst, proto: src, .. } | Self::NewCopy { dst, from: src, .. } | Self::GetInherited { dst, proto: src, .. } => { f(*src, false); f(*dst, true); }
            Self::NewInstance { dst, proto, items } => { f(*proto, false); all(f, items); f(*dst, true); }
            Self::Clear { first, count } => (*first..first + count).for_each(|r| f(r, true)),
            Self::SetCell { cell, src } => all(f, &[*cell, *src]),
            Self::SetCapturedCell { src, .. } | Self::SetStatic { src, .. } | Self::SetGlobal { src, .. } => f(*src, false),
            Self::RunsNative { dst, callee, on, .. } => {
                f(*callee, false);
                on.iter().for_each(|&r| f(r, false));
                f(*dst, true);
            }
            Self::Attempt { dst, on, callee, args, .. } => {
                f(*on, false);
                callee.iter().for_each(|&r| f(r, false));
                all(f, args);
                f(*dst, true);
            }
            Self::Closure { dst, captures, .. } => {
                for c in captures { if let Capture::Reg(r) = c { f(*r, false); } }
                f(*dst, true);
            }
            Self::Binary { dst, lhs, rhs, .. } => {
                f(*lhs, false);
                if let Operand::Reg(r) = rhs { f(*r, false); }
                f(*dst, true);
            }
            Self::Compare { dst, lhs, rhs, .. } => { all(f, &[*lhs, *rhs]); f(*dst, true); }
            Self::Concat { dst, parts } => { all(f, parts); f(*dst, true); }
            Self::Format { dst, src, spec, .. } => { f(*src, false); spec.iter().for_each(|&r| f(r, false)); f(*dst, true); }
            Self::GetIndex { dst, on, key } | Self::Contains { dst, item: key, on } => { all(f, &[*on, *key]); f(*dst, true); }
            Self::SetIndex { on, key, src } | Self::Accessor { on, key, function: src, .. } | Self::Define { on, key, src, .. } => all(f, &[*on, *key, *src]),
            // Written too, so that no other register shares its place through a copy.
            Self::Release { src } => { f(*src, false); f(*src, true); }
            Self::CheckSet { src: r, .. } | Self::UseLayout { class: r, .. } | Self::Typed { reg: r, .. } | Self::CloseAsync { iterator: r } | Self::BranchGiven { param: r, .. } => f(*r, false),
            Self::SetField { on, src, .. } | Self::DefineField { on, src, .. } | Self::SetPrototype { on, proto: src } | Self::Extend { to: on, from: src } => all(f, &[*on, *src]),
            Self::Method { dst, on, .. } => { f(*on, false); f(*dst, true); f(dst + 1, true); }
            Self::Delete { on, key, existed } => { all(f, &[*on, *key]); f(*existed, true); }
            Self::GetSlice { dst, on, range } => { f(*on, false); all(f, range); f(*dst, true); }
            Self::SetSlice { on, range, src } => { all(f, &[*on, *src]); all(f, range); }
            Self::GetParent { dst, receiver, after, .. } => { all(f, &[*receiver, *after]); f(*dst, true); }
            Self::New { dst, items, .. } | Self::NewClass { dst, bases: items, .. } | Self::Library { dst, args: items, .. } => {
                all(f, items);
                f(*dst, true);
            }
            Self::NewRepeated { dst, count, fill, .. } => { all(f, &[*count, *fill]); f(*dst, true); }
            Self::Append { to, items } | Self::SetRun { on: to, items, .. } => { f(*to, false); all(f, &items.regs); }
            Self::GetPrivate { dst, on, class, .. } => { all(f, &[*on, *class]); f(*dst, true); }
            Self::SetPrivate { on, class, src, .. } => all(f, &[*on, *class, *src]),
            Self::InstanceOf { dst, src, class } => { all(f, &[*src, *class]); f(*dst, true); }
            Self::Call { callee, receiver, args, results: r } => {
                f(*callee, false);
                receiver.iter().for_each(|&r| f(r, false));
                all(f, &args.regs);
                results(f, r);
            }
            Self::TailCall { callee, receiver, args } => {
                f(*callee, false);
                receiver.iter().for_each(|&r| f(r, false));
                all(f, &args.regs);
            }
            Self::CallList { dst, callee, receiver, parts, names } => {
                f(*callee, false);
                receiver.iter().for_each(|&r| f(r, false));
                parts.iter().for_each(|p| f(p.reg(), false));
                names.iter().for_each(|&r| f(r, false));
                f(*dst, true);
            }
            Self::ConstructList { dst, class, parts } => { f(*class, false); parts.iter().for_each(|p| f(p.reg(), false)); f(*dst, true); }
            Self::NewList { dst, parts } => { parts.iter().for_each(|p| f(p.reg(), false)); f(*dst, true); }
            Self::Construct { dst, class, args } => { f(*class, false); all(f, args); f(*dst, true); }
            Self::FindInitializer { dst, class, .. } => { f(*class, false); f(*dst, true); }
            Self::Instance { dst, init, class, .. } => { f(*class, false); f(*dst, true); f(*init, true); }
            Self::GuardInstance { dst, class, values, .. } => { f(*class, false); all(f, values); f(*dst, true); }
            Self::FindAccessor { dst, on, .. } | Self::HasAccessor { dst, on, .. } => { f(*on, false); f(*dst, true); }
            Self::Initialize { ran, class, object, target, args, .. } => {
                all(f, &[*class, *object, *target]);
                all(f, args);
                f(*object, true);
                f(*ran, true);
            }
            Self::InitializeList { ran, class, object, target, parts, .. } => {
                all(f, &[*class, *object, *target]);
                parts.iter().for_each(|p| f(p.reg(), false));
                f(*object, true);
                f(*ran, true);
            }
            Self::Return { values } => all(f, &values.regs),
            Self::Varargs { results: r } => results(f, r),
            Self::ForPrep { at, .. } | Self::ForLoop { at, .. } | Self::ForInPrep { at, .. } => {
                all(f, &[*at, at + 1, at + 2]);
                (*at..at + 3).for_each(|r| f(r, true));
            }
            Self::ForInNext { at, count } => { all(f, &[*at, at + 1, at + 2]); (at + 3..at + 3 + count).for_each(|r| f(r, true)); }
            Self::ForInLoop { at, .. } => { f(at + 3, false); f(at + 2, true); }
            Self::Next { dst, iterator, has } | Self::NextAsync { dst, iterator, has } => { f(*iterator, false); f(*dst, true); f(*has, true); }
            Self::Unpack { first, count, src, .. } => { f(*src, false); (*first..first + count).for_each(|r| f(r, true)); }
            Self::CloseIterator { iterator, result } => {
                f(*iterator, false);
                if let Some((a, b)) = result { f(*a, true); f(*b, true); }
            }
            Self::Throw { value, .. } => f(*value, false),
            Self::Enter { value, .. } => f(*value, true),
            Self::Yield { values, results: r } => { all(f, &values.regs); results(f, r); }
            Self::Branch { test, .. } | Self::BranchNil { test, .. } => f(*test, false),
            Self::BranchCompare { lhs, rhs, .. } => all(f, &[*lhs, *rhs]),
        }
    }

    /// The open values it takes or leaves: `(takes, leaves)`.
    pub fn open(&self) -> (bool, bool) {
        match self {
            Self::Call { args, results, .. } | Self::Yield { values: args, results } => (args.open, *results == Results::Open),
            Self::TailCall { args, .. } | Self::Return { values: args } | Self::Append { items: args, .. } | Self::SetRun { items: args, .. } =>
                (args.open, false),
            Self::Varargs { results } => (false, *results == Results::Open),
            _ => (false, false),
        }
    }
}
