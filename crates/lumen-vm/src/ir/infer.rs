//! Finds the types of registers, for every output.
//!
//! A forward data-flow analysis over the paths of `ir/flow.rs`. It knows constants, what operations
//! produce under the rules, [`Op::Typed`], the declared parameter and result types, the fields of
//! layouts, and what a branch on a test of a type or a class tells about the tested register. Where
//! paths meet it keeps what all of them agree on; handlers receive what held anywhere inside the
//! region they guard.
//!
//! Calls carry types across functions through a closure's original register and through
//! a singly assigned global when the global object does not escape. A function that is only
//! called like that gets the join of its arguments as parameter types; any other use of its value
//! makes its parameters unknown. Calls that cannot return yet are treated as not returning, which
//! lets a recursive function find the type of its own result.
//!
//! The library that the module declares is followed too (`ir/spaces.rs`): its namespaces, functions and
//! constants, through registers, through variables that closures share and through globals that are stored
//! once. A name holds what it was declared to hold as long as nothing is stored under it, and a namespace
//! is known as long as it is only read and stored to by constant names, called, constructed, tested and
//! compared. Any other use of it could change any of its names, so from then on none of them is known.
//! [`Types::library`] says which operations read or run something that is known.
//!
//! The analysis is exact about nothing it does not say: a register without an entry holds any value.
use super::settled::Cell;
use super::spaces::{gives_globals, hides_globals, Member, SpaceId, Spaces, GLOBALS};
use super::{Arith, Capture, Compare, Const, FuncId, Function, Handler, Kinds, LayoutId, Module, Op, Operand, Reg, Results, Type};
use crate::aot_abi::dynamic::{self as abi, Intrinsic, Rules};
use crate::bytecode::{ArithOp, CmpOp};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;

/// Functions with more instructions get no types.
const MAX_CODE: usize = 100_000;
/// Work, in registers visited, one function may cost before it gets no types.
const BUDGET: u64 = 400_000_000;
/// How often a function is analyzed from its start because what it depends on changed.
const MAX_ROUNDS: u32 = 64;
/// Facts about tests that are kept at once.
const MAX_TESTS: usize = 16;

/// The types that hold whenever a function runs.
///
/// Types are stored for the registers an instruction names, read or written, and describe them
/// before the instruction runs. Other registers, and instructions that no path reaches, are `Any`.
#[derive(Clone, Debug, Default)]
pub struct Types {
    /// `starts[at]..starts[at + 1]` are the entries of instruction `at`, ordered by register.
    starts: Vec<u32>,
    known: Vec<(u32, Type)>,
    /// What the function returns as its first value.
    pub result: Type,
    /// One bit per register that never holds a reference anywhere in the function.
    plain: Vec<u64>,
    /// The instructions, with a register they write, that may leave a reference in it, in order.
    leaves: Vec<(u32, u32)>,
    /// Whether the function was analyzed: without that every write may leave a reference.
    analyzed: bool,
    /// The calls of a known function, in order: `(instruction, function)`.
    callees: Vec<(u32, FuncId)>,
    /// The operations that read or run a known part of the library, in order.
    library: Vec<(u32, Found)>,
    /// What registers are expected to hold: `(instruction, twice the register and one for after the instruction,
    /// type)`, in order.
    expected: Vec<(u32, u32, Type)>,
    /// What the elements of the containers in registers are expected to be, for instructions that read the register.
    elements: Vec<(u32, u32, Elements)>,
    /// The registers in which instructions are expected to leave an object: `(instruction, register)`, in order.
    objects: Vec<(u32, u32)>,
    /// What the cells that the function captures hold, by capture.
    cells: Vec<Type>,
    /// What the statics of the module hold.
    statics: std::sync::Arc<[Type]>,
}

/// What a container keeps by position.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Elements {
    /// Any values, as a list does.
    Words,
    /// Numbers of one of these kinds, with a bit for each `ELEM_*` code.
    Numbers(u32),
}

/// What an operation does with a part of the library that the program cannot have changed.
#[derive(Clone, Debug, PartialEq)]
pub enum Found {
    /// It reads something that is there, and does nothing else.
    Read,
    /// It reads this constant, and does nothing else.
    Value(Const),
    /// It calls or constructs, which runs this function with the arguments.
    Runs(Intrinsic),
}

impl Types {
    /// The type of `reg` before instruction `at`, when that instruction names the register.
    pub fn get(&self, at: usize, reg: Reg) -> Type {
        let (Some(&from), Some(&to)) = (self.starts.get(at), self.starts.get(at + 1)) else { return Type::Any };
        let part = &self.known[from as usize..to as usize];
        part.binary_search_by_key(&(reg as u32), |e| e.0).map_or(Type::Any, |i| part[i].1)
    }

    /// The type `reg` is expected to have before instruction `at`, which reads it. It is a promise only where
    /// [`Types::get`] says the same: whoever uses it has to test the value, which can also be nil or anything else.
    /// `Any` when nothing is expected.
    pub fn expected(&self, at: usize, reg: Reg) -> Type {
        match self.get(at, reg) { Type::Any => self.hint(at, 2 * reg), t => t }
    }

    /// [`Types::expected`] for what instruction `at` leaves in `reg`, which it writes.
    pub fn expected_after(&self, at: usize, reg: Reg) -> Type { self.hint(at, 2 * reg + 1) }

    fn hint(&self, at: usize, place: usize) -> Type {
        self.expected.binary_search_by_key(&(at as u32, place as u32), |e| (e.0, e.1)).map_or(Type::Any, |i| self.expected[i].2)
    }

    /// What the elements of the container in `reg` are expected to be before instruction `at`, which reads it. The
    /// same holds for its use as for [`Types::expected`].
    pub fn elements(&self, at: usize, reg: Reg) -> Option<Elements> {
        self.elements.binary_search_by_key(&(at as u32, reg as u32), |e| (e.0, e.1)).ok().map(|i| self.elements[i].2)
    }

    /// Whether instruction `at` is expected to leave an object in `reg`, which it writes: anything that a program refers
    /// to, but no text. The same holds for its use as for [`Types::expected`].
    pub fn object_after(&self, at: usize, reg: Reg) -> bool { self.objects.binary_search(&(at as u32, reg as u32)).is_ok() }

    /// Set what `ir/expect.rs` found.
    #[cfg(feature = "aot-dynamic-lowering")]
    pub(super) fn expect(&mut self, expected: Vec<(u32, u32, Type)>, elements: Vec<(u32, u32, Elements)>, objects: Vec<(u32, u32)>) {
        (self.expected, self.elements, self.objects) = (expected, elements, objects);
    }

    /// The type of everything that is ever in the cell that the capture `index` is, but for nil before anything can
    /// read it, or in a static, by its number with [`super::STATIC`]. `Any` when something else can be there, or a hole,
    /// which a store has to report.
    pub fn cell(&self, index: usize) -> Type {
        let all = if index & super::STATIC != 0 { &self.statics[..] } else { &self.cells[..] };
        all.get(index & !super::STATIC).copied().unwrap_or_default()
    }

    /// The function that the call at instruction `at` runs, unless its callee is none.
    pub fn callee(&self, at: usize) -> Option<FuncId> {
        self.callees.binary_search_by_key(&(at as u32), |c| c.0).ok().map(|i| self.callees[i].1)
    }

    /// What is known of the operations that use the library, by instruction.
    pub fn library(&self) -> &[(u32, Found)] { &self.library }

    /// Whether `reg` never holds a reference: the function only ever stores nil, bools and numbers in
    /// it, and it starts as nil or as a parameter of such a type.
    pub fn plain(&self, reg: Reg) -> bool {
        self.plain.get(reg / 64).is_some_and(|w| w & (1 << (reg % 64)) != 0)
    }

    /// Whether instruction `at` may leave a reference in `reg`, which it writes.
    pub fn leaves_reference(&self, at: usize, reg: Reg) -> bool {
        !self.analyzed || self.leaves.binary_search(&(at as u32, reg as u32)).is_ok()
    }

    /// The registers instruction `at` names whose type is known, with their types.
    pub fn at(&self, at: usize) -> impl Iterator<Item = (Reg, Type)> + '_ {
        let range = match (self.starts.get(at), self.starts.get(at + 1)) {
            (Some(&from), Some(&to)) => from as usize..to as usize,
            _ => 0..0,
        };
        self.known[range].iter().map(|&(r, t)| (r as Reg, t))
    }
}

/// The types in every function of a prepared module.
pub fn module(m: &Module) -> Vec<Types> {
    infer_module(m).0
}

fn infer_module(m: &Module) -> (Vec<Types>, Option<Readers>) {
    run(m, false).or_else(|| run(m, true)).unwrap_or_else(|| (nothing(m), None))
}

/// A closed global namespace can still be read through aliases. Preserve the
/// names discovered by the same fixed point that follows those aliases.
/// Escapes, reflection and isolated fallback leave the set unknown.
#[cfg(feature = "aot-dynamic-lowering")]
pub(crate) fn module_with_globals(m: &Module) -> (Vec<Types>, Option<BTreeSet<Vec<u8>>>) {
    let (types, readers) = infer_module(m);
    let globals = readers.map(|reads| reads.into_keys()
        .filter_map(|(space, name)| (space == GLOBALS).then_some(name)).collect());
    (types, globals)
}

/// The types in function `id` alone, as if anything could call it and nothing were known of the others.
pub fn function(m: &Module, id: FuncId) -> Types {
    let cx = Cx::new(m, true);
    analyze(&cx, id, None).and_then(|found| found.types).unwrap_or_else(|| Types { result: m.functions[id].result, ..Types::default() })
}

fn nothing(m: &Module) -> Vec<Types> { m.functions.iter().map(|f| Types { result: f.result, ..Types::default() }).collect() }

// What numbers do. These rules are shared with the lowering that keeps numbers in machine registers.

/// The type of a constant, when it has one.
pub fn const_type(value: &Const) -> Option<Type> {
    Some(match value {
        Const::Bool(_) => Type::Bool,
        Const::Int(_) => Type::Int,
        Const::Int32(_) => Type::Int32,
        Const::Float32(_) => Type::Float32,
        Const::Num(_) => Type::Num,
        Const::Text(_) => Type::Text,
        _ => return None,
    })
}

/// The kind of the values of this type, see [`Op::IsKind`].
pub(super) fn type_kind(ty: Type) -> Option<u8> {
    Some(match ty {
        Type::Bool => abi::ON_BOOL,
        Type::Int | Type::Int32 => abi::ON_INTEGER,
        Type::Num | Type::Float32 => abi::ON_NUMBER,
        Type::Text => abi::ON_TEXT,
        Type::Any | Type::Object(_) => return None,
    })
}

pub(super) fn const_kind(value: &Const) -> Option<u8> {
    match value {
        Const::Nil | Const::Hole => Some(abi::ON_NIL),
        Const::Null => Some(abi::ON_NULL),
        value => type_kind(const_type(value)?),
    }
}

/// What an operation on two numbers produces, when the numbers compute it themselves. Whether
/// integers can overflow is not a question of types and not considered here.
pub fn arith_type(rules: Rules, op: ArithOp, x: Type, y: Type) -> Option<Type> {
    let true_division = op == ArithOp::Div && rules.has(Rules::TRUE_DIVISION);
    if op == ArithOp::Pow { return None; }
    Some(match (x, y) {
        (Type::Int, Type::Int) if true_division => Type::Num,
        (Type::Int32, Type::Int32) if true_division => return None,
        (Type::Int, Type::Int) => Type::Int,
        (Type::Int32, Type::Int32) => Type::Int32,
        (Type::Num, Type::Num) | (Type::Num, Type::Int) | (Type::Int, Type::Num) => Type::Num,
        _ => return None,
    })
}

/// Whether two types compare as machine values, with the same result as the general comparison.
pub fn comparable(op: CmpOp, x: Type, y: Type) -> bool {
    match (x, y) {
        (Type::Bool, Type::Bool) => matches!(op, CmpOp::Eq | CmpOp::Ne),
        (Type::Num, Type::Num) | (Type::Int | Type::Int32, Type::Int | Type::Int32) => true,
        _ => false,
    }
}

/// Whether a value of one type converts to a number of another.
pub fn converts(from: Type, to: Type) -> bool {
    matches!(from, Type::Num | Type::Int | Type::Int32 | Type::Bool) && matches!(to, Type::Num | Type::Int | Type::Int32)
}

/// The type of a counted loop whose limit, step and index have these types.
pub fn counter_type(types: [Option<Type>; 3]) -> Option<Type> {
    let kind = types[0].filter(|k| matches!(k, Type::Num | Type::Int))?;
    types[1..].iter().all(|t| *t == Some(kind)).then_some(kind)
}

fn scalar(t: Type) -> bool { matches!(t, Type::Bool | Type::Int32 | Type::Int | Type::Float32 | Type::Num | Type::Text) }

/// Whether values of this type hold no reference.
fn unreferenced(t: Type) -> bool { matches!(t, Type::Bool | Type::Int32 | Type::Int | Type::Float32 | Type::Num) }

/// Whether this constant holds no reference.
fn unreferenced_const(c: &Const) -> bool {
    matches!(c, Const::Nil | Const::Null | Const::Hole | Const::Bool(_) | Const::Int(_) | Const::Num(_) | Const::Int32(_) | Const::Float32(_))
}

/// What `x op y` is, for operands of known types. `Any` when it can be anything, including the
/// big integer that an overflow becomes under the rules that promote.
pub fn binary_type(rules: Rules, op: Arith, x: Type, y: Type) -> Type {
    let integer = |t: Type| matches!(t, Type::Int | Type::Int32);
    if let Some(n) = op.number() {
        if op == Arith::Add && rules.has(Rules::ADD_TEXT) {
            let texts = x == Type::Text && y == Type::Text;
            let formats = rules.has(Rules::ADD_FORMATS) && (x == Type::Text && scalar(y) || y == Type::Text && scalar(x));
            if texts || formats { return Type::Text; }
        }
        return match arith_type(rules, n, x, y) {
            Some(t) if integer(t) && rules.has(Rules::PROMOTE_INTEGERS) => Type::Any,
            Some(t) => t,
            None => Type::Any,
        };
    }
    match bitwise_type(rules, x, y) {
        Some(Type::Int) if op == Arith::Shl && rules.has(Rules::PROMOTE_INTEGERS) => Type::Any,
        Some(t) => t,
        None => Type::Any,
    }
}

/// The result on success, before any possible promotion of a wide left shift.
/// Coercing rules select 32-bit operands independently of their storage tags.
pub(crate) fn bitwise_type(rules: Rules, x: Type, y: Type) -> Option<Type> {
    let numeric = |t| matches!(t, Type::Int | Type::Int32 | Type::Num | Type::Float32);
    if rules.number_bits() { return (numeric(x) && numeric(y)).then_some(Type::Num); }
    (x == y && matches!(x, Type::Int | Type::Int32)).then_some(x)
}

/// Without number coercion, complement preserves an integer's representation
/// even under the unsigned rule for binary operations.
pub(crate) fn invert_type(rules: Rules, input: Type) -> Option<Type> {
    if !rules.has(Rules::COERCES_TO_NUMBER) && matches!(input, Type::Int | Type::Int32) { return Some(input); }
    bitwise_type(rules, input, input)
}

/// What negating or incrementing a value of this type gives.
fn unary_type(rules: Rules, t: Type) -> Type {
    match t {
        Type::Num => Type::Num,
        Type::Int | Type::Int32 if !rules.has(Rules::PROMOTE_INTEGERS) => t,
        _ => Type::Any,
    }
}

/// What a library function gives for arguments of these types, when it succeeds.
pub fn library_type(rules: Rules, id: Intrinsic, args: &[Type]) -> Type {
    use Intrinsic as I;
    let doubles = rules.has(Rules::DOUBLE_NUMBERS);
    let count = if doubles { Type::Num } else { Type::Int };
    let first = args.first().copied().unwrap_or(Type::Any);
    let whole = matches!(first, Type::Int | Type::Int32);
    match id {
        I::IsNan | I::IsFinite | I::IsInfinite | I::IsInteger | I::IsSafeInteger | I::IsList | I::HasAttribute | I::HasOwn | I::ToBool => Type::Bool,
        I::Sqrt | I::Sin | I::Cos | I::Tan | I::Asin | I::Acos | I::Atan | I::Sinh | I::Cosh | I::Tanh | I::Asinh | I::Acosh | I::Atanh
        | I::Exp | I::Expm1 | I::Cbrt | I::Log | I::Log2 | I::Log10 | I::Log1p | I::Pow | I::Atan2 | I::Hypot | I::Fmod => Type::Num,
        I::ClockEpoch | I::ClockMonotonic => Type::Num,
        I::RandomNext if args.is_empty() => Type::Num,
        I::ToFloat32 => if doubles { Type::Num } else { Type::Float32 },
        I::MultiplyInt32 => if doubles { Type::Num } else { Type::Int32 },
        I::BitCountLeadingZeros32 | I::Length => count,
        // More arguments can ask for a number of digits.
        I::Floor | I::Ceil | I::Truncate | I::Round | I::RoundEven | I::RoundAway if args.len() == 1 => match first {
            Type::Num if !rules.has(Rules::INTEGRAL_ROUNDING) => Type::Num,
            _ if whole => first,
            _ => Type::Any,
        },
        I::Abs | I::Sign if first == Type::Num => Type::Num,
        I::Min | I::Max if (first == Type::Num || whole) && args.iter().all(|t| *t == first) => first,
        I::ToDouble => Type::Num,
        I::NumberOf | I::ToNumber if args.len() == 1 && (first == Type::Num || first == Type::Bool && rules.counts_bools()) => Type::Num,
        I::ToText if args.len() == 1 && scalar(first) => Type::Text,
        I::TextCharAt | I::TextSlice | I::TextBetween | I::TextSubstring | I::TextSubstringBack | I::TextLower | I::TextUpper | I::TextTrim
        | I::TextTrimStart | I::TextTrimEnd | I::TextRepeat | I::TextPadStart | I::TextPadEnd | I::TextConcat if first == Type::Text => Type::Text,
        I::NumberToRadix | I::NumberToFixed if first == Type::Num => Type::Text,
        // The pattern can be a function or an object that does this itself.
        I::PatternReplace | I::PatternReplaceAll if first == Type::Text && args.get(1) == Some(&Type::Text) => Type::Text,
        _ => Type::Any,
    }
}

/// Whether a library function only computes something from arguments of these types, and always succeeds.
pub(super) fn library_computes(rules: Rules, id: Intrinsic, args: &[Type]) -> bool {
    use Intrinsic as I;
    let numbers = !args.is_empty() && args.iter().all(|t| *t == Type::Num);
    match id {
        I::IsNan | I::IsFinite | I::IsInteger | I::IsSafeInteger | I::Abs | I::Sign | I::Min | I::Max | I::ToFloat32 | I::MultiplyInt32
        | I::BitCountLeadingZeros32 => numbers,
        I::Floor | I::Ceil | I::Truncate | I::Round | I::RoundEven | I::RoundAway =>
            numbers && args.len() == 1 && !rules.has(Rules::INTEGRAL_ROUNDING),
        I::Sqrt | I::Sin | I::Cos | I::Tan | I::Asin | I::Acos | I::Atan | I::Sinh | I::Cosh | I::Tanh | I::Asinh | I::Acosh | I::Atanh
        | I::Exp | I::Expm1 | I::Cbrt | I::Log | I::Log2 | I::Log10 | I::Log1p | I::Pow | I::Atan2 | I::Hypot | I::Fmod =>
            numbers && !rules.has(Rules::MATH_DOMAIN_ERRORS),
        I::IsList => args.len() == 1,
        I::NumberOf => numbers || matches!(args, [Type::Bool]) && rules.counts_bools(),
        _ => false,
    }
}

/// The type a conversion to this tag produces.
pub(super) fn convert_type(to: u32) -> Type {
    match to {
        abi::NUM => Type::Num,
        abi::INT => Type::Int,
        abi::BOOL => Type::Bool,
        abi::INT32 => Type::Int32,
        abi::FLOAT32 => Type::Float32,
        abi::REF => Type::Text,
        _ => Type::Any,
    }
}

/// Whether every value of the type is a property key as it is, see [`Intrinsic::ToKey`].
pub(super) fn is_key(ty: Type) -> bool { matches!(ty, Type::Int | Type::Int32 | Type::Num | Type::Float32 | Type::Text) }

/// The type a tag number stands for, see [`Intrinsic::TagOf`].
fn tag_type(c: &Const) -> Option<Type> {
    let n = match c {
        Const::Int(n) => *n,
        Const::Int32(n) => i64::from(*n),
        Const::Num(n) if n.fract() == 0.0 && n.abs() < 1e9 => *n as i64,
        _ => return None,
    };
    Some(match u32::try_from(n).ok()? {
        abi::BOOL => Type::Bool,
        abi::INT => Type::Int,
        abi::NUM => Type::Num,
        abi::INT32 => Type::Int32,
        abi::FLOAT32 => Type::Float32,
        t if t == abi::REF + 1 + u32::from(abi::ON_TEXT) => Type::Text,
        _ => return None,
    })
}

/// The tag number of the values of this type, when one number tells them: what [`tag_type`] reads.
pub(super) fn type_tag(ty: Type) -> Option<u32> {
    Some(match ty {
        Type::Bool => abi::BOOL,
        Type::Int => abi::INT,
        Type::Num => abi::NUM,
        Type::Int32 => abi::INT32,
        Type::Float32 => abi::FLOAT32,
        Type::Text => abi::REF + 1 + u32::from(abi::ON_TEXT),
        Type::Any | Type::Object(_) => return None,
    })
}

/// Texts a program uses for anything but reading, storing or calling by that name. Such a text can
/// reach a global through reflection.
pub(crate) fn mentions(m: &Module) -> BTreeSet<Vec<u8>> {
    fn add(value: &Const, out: &mut BTreeSet<Vec<u8>>) {
        match value {
            Const::Text(t) => { out.insert(t.clone()); }
            Const::List(v) | Const::Tuple(v) | Const::Set(v) | Const::FrozenSet(v) => v.iter().for_each(|c| add(c, out)),
            Const::Map(v) => v.iter().for_each(|(k, c)| { add(k, out); add(c, out); }),
            Const::Spelled(text) => if let Some(value) = Const::spelled(text) { add(&value, out) },
            Const::Regex { source, flags } => out.extend([source.clone(), flags.clone()]),
            _ => {}
        }
    }
    let mut out = BTreeSet::new();
    for i in m.functions.iter().flat_map(|f| &f.code) {
        match &i.op {
            Op::Literal { value, .. } => add(value, &mut out),
            Op::Const { value, .. } | Op::SetField { name: value, .. } | Op::DefineField { name: value, .. } | Op::GetParent { name: value, .. }
            | Op::NewFilled { fill: value, .. } | Op::Binary { rhs: Operand::Const(value), .. } => add(value, &mut out),
            _ => {}
        }
    }
    out
}

// What is known at one point.

#[derive(Clone, PartialEq)]
enum Slot {
    Is(Type),
    /// A number or bool with its value.
    Value(Const),
    /// The function a closure was made of, or a global holds.
    Func(FuncId),
    /// A class whose instances have a layout.
    Class(LayoutId),
    /// A namespace of the library.
    Space(SpaceId),
    /// A library function.
    Native(Intrinsic),
    /// What the program stored under a name of a namespace.
    Member(SpaceId, Arc<[u8]>),
    /// The table of the globals or something else.
    Maybe,
}

impl Slot {
    fn ty(&self) -> Type {
        match self {
            Self::Is(t) => *t,
            Self::Value(c) => const_type(c).unwrap_or(Type::Any),
            _ => Type::Any,
        }
    }

    /// What the program can do more with once it has this value where nobody follows it.
    fn leak(&self) -> Option<Leak> {
        match self {
            Self::Func(f) => Some(Leak::Func(*f)),
            Self::Space(s) => Some(Leak::Space(*s)),
            Self::Maybe => Some(Leak::Space(GLOBALS)),
            Self::Native(id) if gives_globals(*id) => Some(Leak::Space(GLOBALS)),
            _ => None,
        }
    }

    /// What is followed of it through the variables that closures share. Constants are the task of
    /// [`super::settled::constants`], and functions that of [`super::settled::Settled::capture`].
    fn carried(self) -> Option<Self> {
        match self {
            Self::Space(_) | Self::Native(_) | Self::Maybe => Some(self),
            Self::Is(_) | Self::Value(_) => Some(self.ty()).filter(|t| *t != Type::Any).map(Self::Is),
            _ => None,
        }
    }
}

/// Something that got to a place where nobody follows it.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Leak {
    /// Its callers are no longer known.
    Func(FuncId),
    /// What its names hold is no longer known.
    Space(SpaceId),
}

/// What got lost where paths meet: the instruction there and the register it was in.
type Lost = BTreeSet<(usize, Reg, Leak)>;

/// What a register that holds a bool or a tag says about another one.
#[derive(Clone, Copy, PartialEq)]
enum Test {
    /// The tag of the register, see [`Intrinsic::TagOf`].
    Tag(Reg),
    /// True when the register has this type, or when it has not with `same` unset.
    Is { reg: Reg, ty: Type, same: bool },
}

/// How many registers a [`Regs`] keeps together.
const ROW: usize = 16;

type Row = [Option<Slot>; ROW];

/// What is known of the registers. States are copied at every branch and compared where paths meet, and
/// little changes in between, so copies share the rows that are the same.
#[derive(Clone, Default)]
struct Regs {
    rows: Vec<Option<Arc<Row>>>,
    known: usize,
    /// The registers written since a handler last received this state.
    written: Vec<Reg>,
}

impl Regs {
    fn get(&self, r: &Reg) -> Option<&Slot> { self.rows.get(r / ROW)?.as_ref()?[r % ROW].as_ref() }
    fn insert(&mut self, r: Reg, s: Slot) {
        if self.rows.len() <= r / ROW { self.rows.resize(r / ROW + 1, None); }
        self.written.push(r);
        let row = Arc::make_mut(self.rows[r / ROW].get_or_insert_default());
        self.known += usize::from(row[r % ROW].replace(s).is_none());
    }
    fn remove(&mut self, r: &Reg) {
        if self.get(r).is_none() { return; }
        if let Some(Some(row)) = self.rows.get_mut(r / ROW) {
            Arc::make_mut(row)[r % ROW] = None;
            self.known -= 1;
            self.written.push(*r);
        }
    }
    fn len(&self) -> usize { self.known }
    /// The registers whose rows differ in the two, with what each has for them.
    fn unlike<'a>(&'a self, other: &'a Self) -> impl Iterator<Item = (Reg, Option<&'a Slot>, Option<&'a Slot>)> {
        (0..self.rows.len().max(other.rows.len())).filter_map(move |k| {
            let row = |x: &'a Self| x.rows.get(k).and_then(|r| r.as_ref());
            let (a, b) = (row(self), row(other));
            let same = match (a, b) { (Some(a), Some(b)) => Arc::ptr_eq(a, b), (None, None) => true, _ => false };
            (!same).then_some((k, a, b))
        }).flat_map(|(k, a, b)| (0..ROW).map(move |i| (k * ROW + i, a.and_then(|a| a[i].as_ref()), b.and_then(|b| b[i].as_ref()))))
    }
}

#[derive(Clone, Default)]
struct State {
    regs: Regs,
    tests: Vec<(Reg, Test)>,
}

impl State {
    fn ty(&self, r: Reg) -> Type { self.regs.get(&r).map_or(Type::Any, Slot::ty) }
    fn value(&self, r: Reg) -> Option<&Const> {
        match self.regs.get(&r) { Some(Slot::Value(c)) => Some(c), _ => None }
    }
    /// Forget everything about a register that is written.
    fn forget(&mut self, r: Reg) {
        self.regs.remove(&r);
        if !self.tests.is_empty() {
            self.tests.retain(|&(d, t)| d != r && match t { Test::Tag(x) => x != r, Test::Is { reg, .. } => reg != r });
        }
    }
    fn test(&mut self, dst: Reg, t: Test) {
        if self.tests.len() >= MAX_TESTS { self.tests.remove(0); }
        self.tests.push((dst, t));
    }
    /// Keep what both states say. True when this one lost something.
    fn join(&mut self, other: &State, m: &Module, at: usize, lost: &mut Lost) -> bool {
        let mut changes: Vec<(Reg, Option<Slot>)> = Vec::new();
        for (r, a, b) in self.regs.unlike(&other.regs) {
            let Some(a) = a else { continue };
            let joined = b.and_then(|b| join_slot(m, a, b));
            if joined.as_ref() != Some(a) {
                lost.extend(a.leak().map(|l| (at, r, l)));
                changes.push((r, joined));
            }
        }
        let mut changed = !changes.is_empty();
        for (r, slot) in changes {
            match slot {
                Some(s) => { self.regs.insert(r, s); }
                None => { self.regs.remove(&r); }
            }
        }
        for (r, a, b) in self.regs.unlike(&other.regs) {
            if a != b { lost.extend(b.and_then(Slot::leak).map(|l| (at, r, l))); }
        }
        changed |= self.join_tests(other);
        changed
    }
    /// [`State::join`] with a state that differs in nothing but `written` from one that this one was
    /// joined with before.
    fn rejoin(&mut self, other: &State, written: &[Reg], m: &Module, at: usize, lost: &mut Lost) -> bool {
        let mut changed = false;
        for &r in written {
            let b = other.regs.get(&r);
            let a = self.regs.get(&r);
            if a == b { continue; }
            lost.extend(b.and_then(Slot::leak).map(|l| (at, r, l)));
            let Some(a) = a else { continue };
            let joined = b.and_then(|b| join_slot(m, a, b));
            if joined.as_ref() == Some(a) { continue; }
            lost.extend(a.leak().map(|l| (at, r, l)));
            match joined {
                Some(s) => self.regs.insert(r, s),
                None => self.regs.remove(&r),
            }
            changed = true;
        }
        changed | self.join_tests(other)
    }
    fn join_tests(&mut self, other: &State) -> bool {
        let before = self.tests.len();
        self.tests.retain(|t| other.tests.contains(t));
        self.tests.len() != before
    }
}

/// Whether every value of type `a` has type `b`.
pub(crate) fn fits(m: &Module, a: Type, b: Type) -> bool {
    b == Type::Any || a == b || matches!((a, b), (Type::Object(x), Type::Object(y)) if extends(m, x, y))
}

fn extends(m: &Module, mut a: LayoutId, b: LayoutId) -> bool {
    for _ in 0..=m.layouts.len() {
        if a == b { return true; }
        match m.layouts.get(a).and_then(|l| l.base) {
            Some(base) => a = base,
            None => return false,
        }
    }
    false
}

/// The nearest layout both extend.
fn common(m: &Module, a: LayoutId, b: LayoutId) -> Option<LayoutId> {
    let mut at = Some(a);
    for _ in 0..=m.layouts.len() {
        let c = at?;
        if extends(m, b, c) { return Some(c); }
        at = m.layouts.get(c).and_then(|l| l.base);
    }
    None
}

pub(crate) fn join_type(m: &Module, a: Type, b: Type) -> Type {
    match (a, b) {
        _ if a == b => a,
        (Type::Object(x), Type::Object(y)) => common(m, x, y).map_or(Type::Any, Type::Object),
        _ => Type::Any,
    }
}

fn join_slot(m: &Module, a: &Slot, b: &Slot) -> Option<Slot> {
    if a == b { return Some(a.clone()); }
    match join_type(m, a.ty(), b.ty()) {
        Type::Any => None,
        t => Some(Slot::Is(t)),
    }
}

fn const_slot(value: &Const) -> Option<Slot> {
    match value {
        Const::Bool(_) | Const::Int(_) | Const::Int32(_) => Some(Slot::Value(value.clone())),
        Const::Num(n) if n.is_finite() => Some(Slot::Value(value.clone())),
        Const::Native(id) => Some(Slot::Native(*id)),
        _ => const_type(value).map(Slot::Is),
    }
}

/// A comparison of a tag with a constant tag: the tested register, the type, and whether equal
/// means that it has the type.
fn tag_test(st: &State, op: Compare, lhs: Reg, rhs: Reg) -> Option<(Reg, Type, bool)> {
    if !matches!(op, Compare::Eq | Compare::Ne | Compare::Strict) { return None; }
    let tag_of = |r: Reg| st.tests.iter().find_map(|&(d, t)| match t { Test::Tag(x) if d == r => Some(x), _ => None });
    for (a, b) in [(lhs, rhs), (rhs, lhs)] {
        if let (Some(x), Some(c)) = (tag_of(a), st.value(b)) {
            if let Some(ty) = tag_type(c) { return Some((x, ty, op != Compare::Ne)); }
        }
    }
    None
}

// What is known about functions and globals.

#[derive(Clone, Copy, PartialEq)]
enum Bound {
    Func(FuncId),
    /// The program stores this namespace there and nothing else.
    Space(SpaceId),
    /// What the library declares.
    Library,
    Other,
}

/// What a store puts under a name.
#[derive(Clone, Copy)]
enum Stored { Func(FuncId), Space(SpaceId), Other }

/// All that is stored under a name of a namespace.
#[derive(Default)]
struct Kept { functions: BTreeSet<FuncId>, other: bool }

/// What a variable that closures share holds, or a capture: nothing yet, something known, or anything.
#[derive(Clone, Default)]
enum Held { #[default] Unseen, Is(Slot), Any }

impl Held {
    fn slot(&self) -> Option<Slot> { match self { Self::Is(s) => Some(s.clone()), _ => None } }

    /// Add a value. Returns whether readers see something else now, and what nobody follows any more.
    fn join(&mut self, m: &Module, new: Option<Slot>) -> (bool, Vec<Leak>) {
        let old = self.slot();
        let kept = match self {
            Self::Unseen => new.clone(),
            Self::Is(old) => new.as_ref().and_then(|new| join_slot(m, old, new)),
            Self::Any => None,
        }.and_then(Slot::carried);
        let lost = [&old, &new].into_iter().flatten().filter(|s| kept.as_ref() != Some(*s)).filter_map(Slot::leak).collect();
        let changed = match self { Self::Unseen => true, Self::Is(_) => old != kept, Self::Any => false };
        *self = kept.map_or(Self::Any, Self::Is);
        (changed, lost)
    }
}

#[derive(Clone, Default)]
struct Summary {
    /// Callers that are not known: the parameters are the declared ones.
    open: bool,
    called: bool,
    /// The join of the arguments of every known call.
    params: Vec<Type>,
    /// None until a return is found.
    result: Option<Type>,
    /// The function whose closures it returns, once a return is found.
    gives: Option<Gives>,
    callers: BTreeSet<FuncId>,
}

/// What all returns of a function give: closures of one function, or anything.
#[derive(Clone, Copy, PartialEq)]
enum Gives { One(FuncId), Other }

/// How often a function is analyzed with the types in captured variables, each of which can change a few times.
const MAX_VARIABLE_ROUNDS: u32 = 16;

struct Cx<'a> {
    m: &'a Module,
    /// Nothing is known across functions.
    isolated: bool,
    summaries: Vec<Summary>,
    globals: BTreeMap<Vec<u8>, Bound>,
    hostile: BTreeSet<Vec<u8>>,
    settled: super::settled::Settled,
    spaces: Spaces,
    /// By namespace: whether what its names hold is not known.
    unsettled: Vec<bool>,
    /// What the program stores in namespaces other than the globals.
    kept: BTreeMap<(SpaceId, Vec<u8>), Kept>,
    /// By function and capture.
    captures: Vec<Vec<Held>>,
    /// The join of all that is stored in each captured cell, by [`Cell::variable`].
    cells: Vec<Held>,
    /// By variable: whether something reads the cell and nobody follows what it gets.
    loose: Vec<bool>,
    /// Functions analyzed too often to follow captured variables any longer.
    tired: Vec<bool>,
    /// By function: whether a receiver it is called with goes nowhere.
    ignores: Vec<bool>,
}

/// Whether the code of the function never reads the receiver.
fn ignores_receiver(f: &Function) -> bool {
    let mut read = f.traits.elsewhere;
    if f.traits.method && !read { for i in &f.code { i.op.visit(&mut |r, written| read |= r == 0 && !written); } }
    !read
}

/// Whether the function only looks at its first argument, without giving it to code of the program.
fn inspects(id: Intrinsic) -> bool {
    matches!(id, Intrinsic::TagOf | Intrinsic::TypeName | Intrinsic::IsList | Intrinsic::IsCallable | Intrinsic::HasOwn)
}

/// Whether reading a field of a namespace finds what it holds under that name.
fn plain_fields(rules: Rules) -> bool { rules.has(Rules::FIELDS_ARE_KEYS) && !rules.has(Rules::FIELD_ROLES) }

/// Whether the program may have globals that no operation names, because it can reach the table of them.
/// What the analysis knows of the globals is more precise.
pub(crate) fn exposes_globals(m: &Module) -> bool {
    m.library.reflects || m.mentions_intrinsic(|id| matches!(id, Intrinsic::Globals | Intrinsic::NilToGlobals))
}

impl<'a> Cx<'a> {
    fn new(m: &'a Module, isolated: bool) -> Self {
        let n = m.functions.len();
        let mut summaries = vec![Summary::default(); n];
        let mut globals = BTreeMap::new();
        let mut hostile = BTreeSet::new();
        if isolated {
            summaries.iter_mut().for_each(|s| s.open = true);
        } else {
            for id in super::prune::roots(m) { if let Some(s) = summaries.get_mut(id) { s.open = true; } }
            hostile = mentions(m);
            hostile.extend(m.library.hooks.iter().map(|(_, name)| name.as_bytes().to_vec()));
            for (name, _) in &m.library.globals { globals.insert(name.as_bytes().to_vec(), Bound::Library); }
            // It stores under a name that it is given as a text.
            if m.functions.iter().any(|f| f.code.iter().any(|i| matches!(i.op, Op::Library { id: Intrinsic::DeclareFunction, .. }))) {
                for name in &hostile { if let Some(bound) = globals.get_mut(name) { *bound = Bound::Other; } }
            }
            for (name, id) in &m.exports {
                let key = name.as_bytes().to_vec();
                let bound = if globals.contains_key(&key) || hostile.contains(&key) { Bound::Other } else { Bound::Func(*id) };
                globals.insert(key, bound);
            }
        }
        let settled = if isolated { Default::default() } else { super::settled::module(m) };
        let spaces = Spaces::of(m);
        let unsettled = vec![isolated || m.library.reflects || hides_globals(m); spaces.len()];
        let captures = if isolated { Vec::new() } else {
            m.functions.iter().enumerate().map(|(id, f)| vec![if settled.sealed(id) { Held::Unseen } else { Held::Any }; f.captures]).collect()
        };
        let ignores = if isolated { Vec::new() } else { m.functions.iter().map(ignores_receiver).collect() };
        let (cells, loose, tired) = (vec![Held::Unseen; settled.variables], vec![false; settled.variables], vec![false; n]);
        // Whoever finds a name that holds something else may still get what was declared.
        let replaced = globals.iter().filter(|(_, bound)| !matches!(bound, Bound::Library));
        let lost: Vec<SpaceId> = replaced.filter_map(|(name, _)| m.library.globals.iter().position(|(n, _)| n.as_bytes() == &name[..]))
            .flat_map(|at| spaces.declared(&m.library.globals[at].0)).collect();
        let mut cx = Self { m, isolated, summaries, globals, hostile, settled, spaces, unsettled, kept: BTreeMap::new(), captures, cells, loose, tired, ignores };
        for s in lost { cx.unsettle(s); }
        cx
    }

    /// Whether the names of a namespace hold what was declared and stored by name.
    fn settled(&self, s: SpaceId) -> bool { self.unsettled.get(s as usize) == Some(&false) }

    /// What a read of a global gives, and what it lets out because nobody follows the result.
    fn global(&self, name: &Const, optional: bool, rules: Rules) -> (Option<Slot>, Option<Leak>) {
        let Const::Text(t) = name else { return (None, None) };
        if !self.settled(GLOBALS) { return (None, None); }
        match self.globals.get(t) {
            Some(Bound::Func(f)) => (Some(Slot::Func(*f)), None),
            Some(Bound::Library) => (self.declared(GLOBALS, t), None),
            // A read that fails before the store finds the namespace or nothing.
            Some(Bound::Space(s)) if !optional && rules.has(Rules::UNBOUND_NAMES_THROW) => (Some(Slot::Space(*s)), None),
            Some(Bound::Space(GLOBALS)) => (Some(Slot::Maybe), None),
            Some(Bound::Space(s)) => (None, Some(Leak::Space(*s))),
            Some(Bound::Other) | None => (None, None),
        }
    }

    fn declared(&self, s: SpaceId, name: &[u8]) -> Option<Slot> {
        match self.spaces.member(s, name)? {
            Member::Space(s) => Some(Slot::Space(*s)),
            Member::Native(id) => Some(Slot::Native(*id)),
            Member::Const(value) => const_slot(value),
            Member::Other => None,
        }
    }

    /// What a read of a field gives, and what it lets out.
    fn field(&self, on: Option<&Slot>, name: &Const, called: bool, rules: Rules) -> (Option<Slot>, Option<Leak>) {
        let Some(on) = on else { return (None, None) };
        let (Const::Text(t), true) = (name, plain_fields(rules)) else { return (None, on.leak()) };
        // A library method that is read and not called keeps its receiver.
        let bound = || (!called && self.m.library.methods.iter().any(|(_, n, _)| n.as_bytes() == &t[..])).then(|| on.leak()).flatten();
        match on {
            Slot::Space(GLOBALS) if self.globals.contains_key(t) => self.global(name, true, rules),
            Slot::Space(s) if !self.settled(*s) => (None, None),
            Slot::Space(s) if self.kept.contains_key(&(*s, t.clone())) => (Some(Slot::Member(*s, Arc::from(&t[..]))), None),
            Slot::Space(s) if self.spaces.member(*s, t).is_some() => (self.declared(*s, t), None),
            Slot::Space(_) => (None, bound()),
            Slot::Maybe if self.globals.get(t) == Some(&Bound::Space(GLOBALS)) => (Some(Slot::Maybe), None),
            Slot::Maybe => {
                let there = match self.globals.get(t) {
                    Some(Bound::Func(f)) => Some(Leak::Func(*f)),
                    Some(Bound::Space(s)) => Some(Leak::Space(*s)),
                    Some(Bound::Library) => self.spaces.member(GLOBALS, t).and_then(Member::leads).map(Leak::Space),
                    Some(Bound::Other) => None,
                    None => bound(),
                };
                (None, there)
            }
            on => (None, on.leak()),
        }
    }

    /// What is there under a declared name, when reading it finds just that.
    fn found(&self, s: SpaceId, name: &Const) -> Option<Found> {
        let Const::Text(t) = name else { return None };
        let same = if s == GLOBALS { self.globals.get(t) == Some(&Bound::Library) } else { !self.kept.contains_key(&(s, t.clone())) };
        if !same || !self.settled(s) { return None; }
        Some(match self.spaces.member(s, t)? {
            Member::Const(value) => Found::Value(value.clone()),
            Member::Native(id) => Found::Value(Const::Native(*id)),
            _ => Found::Read,
        })
    }

    /// The library function that a call runs.
    fn runs(&self, callee: Option<&Slot>) -> Option<Intrinsic> {
        match callee? {
            Slot::Native(id) => Some(*id),
            Slot::Space(s) => self.hooked(*s, self.spaces.call(*s)),
            _ => None,
        }
    }

    fn constructs(&self, class: Option<&Slot>) -> Option<Intrinsic> {
        let Some(Slot::Space(s)) = class else { return None };
        self.hooked(*s, self.spaces.construct(*s))
    }

    fn hooked(&self, s: SpaceId, hook: Option<(Intrinsic, &[u8])>) -> Option<Intrinsic> {
        let (id, name) = hook?;
        (self.settled(s) && !self.kept.contains_key(&(s, name.to_vec()))).then_some(id)
    }

    /// Whether the receiver of a call goes nowhere.
    fn drops_receiver(&self, callee: Option<&Slot>) -> bool {
        let ignores = |f: &FuncId| self.ignores.get(*f) == Some(&true);
        match callee {
            Some(Slot::Native(_) | Slot::Space(_)) => true,
            Some(Slot::Func(f)) => ignores(f),
            Some(Slot::Member(s, name)) => self.kept.get(&(*s, name.to_vec())).is_some_and(|k| !k.other && k.functions.iter().all(ignores)),
            _ => false,
        }
    }

    fn captured(&self, f: FuncId, index: usize) -> Option<&Held> { self.captures.get(f)?.get(index) }

    fn param_types(&self, id: FuncId) -> Vec<Type> {
        let f = &self.m.functions[id];
        let s = &self.summaries[id];
        (0..f.params).map(|i| {
            let declared = f.param_types.get(i).copied().unwrap_or(Type::Any);
            if declared != Type::Any { declared }
            else if s.open || self.isolated { Type::Any }
            else { s.params.get(i).copied().unwrap_or(Type::Any) }
        }).collect()
    }

    /// Fold the arguments of a call into the parameters. True when they changed.
    fn bind(&mut self, id: FuncId, args: &[Type]) -> bool {
        let m = self.m;
        let s = &mut self.summaries[id];
        if s.open { return false; }
        if !s.called {
            s.called = true;
            s.params = args.to_vec();
            return true;
        }
        let mut changed = false;
        for (old, new) in s.params.iter_mut().zip(args) {
            let joined = join_type(m, *old, *new);
            changed |= joined != *old;
            *old = joined;
        }
        changed
    }

    /// Give up what is known about the callers of a function. True when that is new.
    fn open(&mut self, id: FuncId) -> bool { !std::mem::replace(&mut self.summaries[id].open, true) }

    /// Record a store to a global. Returns whether what readers see changed, and what nobody follows any more.
    fn store(&mut self, name: &[u8], value: Stored) -> (bool, Vec<Leak>) {
        let old = self.globals.get(name).copied();
        let now = match (old, value) {
            (None, Stored::Func(f)) => Bound::Func(f),
            (None, Stored::Space(s)) => Bound::Space(s),
            (Some(Bound::Func(old)), Stored::Func(f)) if old == f => return (false, vec![]),
            (Some(Bound::Space(old)), Stored::Space(s)) if old == s => return (false, vec![]),
            _ => Bound::Other,
        };
        let mut lost = Vec::new();
        if now == Bound::Other {
            lost.extend(match old {
                Some(Bound::Func(f)) => Some(Leak::Func(f)),
                Some(Bound::Space(s)) => Some(Leak::Space(s)),
                Some(Bound::Library) => self.spaces.member(GLOBALS, name).and_then(Member::leads).map(Leak::Space),
                Some(Bound::Other) | None => None,
            });
            lost.extend(match value {
                Stored::Func(f) => Some(Leak::Func(f)),
                Stored::Space(s) => Some(Leak::Space(s)),
                Stored::Other => None,
            });
        }
        let changed = self.globals.insert(name.to_vec(), now) != Some(now);
        (changed, lost)
    }

    /// [`Cx::store`] for a name of another namespace, where `value` is the function that is stored.
    fn keep(&mut self, s: SpaceId, name: &[u8], value: Option<FuncId>) -> (bool, Option<Leak>) {
        let at = (s, name.to_vec());
        let first = !self.kept.contains_key(&at);
        let lost = if first { self.spaces.member(s, name).and_then(Member::leads).map(Leak::Space) } else { None };
        let kept = self.kept.entry(at).or_default();
        let changed = match value {
            Some(f) => kept.functions.insert(f),
            None => !std::mem::replace(&mut kept.other, true),
        };
        (first || changed, lost)
    }

    /// Give up what the names of a namespace hold. Returns the namespaces that is new for, and the functions
    /// that lost a name only their callers had.
    fn unsettle(&mut self, s: SpaceId) -> (Vec<SpaceId>, Vec<FuncId>) {
        let (mut work, mut new, mut functions) = (vec![s], Vec::new(), Vec::new());
        while let Some(s) = work.pop() {
            if std::mem::replace(&mut self.unsettled[s as usize], true) { continue; }
            new.push(s);
            work.extend(self.spaces.leads(s));
            if s == GLOBALS {
                work.extend(1..self.unsettled.len() as SpaceId);
                functions.extend(self.globals.values().filter_map(|b| match b { Bound::Func(f) => Some(*f), _ => None }));
            }
        }
        (new, functions)
    }
}

/// The functions to analyze.
struct Queue {
    work: VecDeque<FuncId>,
    queued: Vec<bool>,
    /// The functions of which the analysis starts over.
    over: Vec<bool>,
}

impl Queue {
    fn new(n: usize) -> Self { Self { work: VecDeque::new(), queued: vec![false; n], over: vec![true; n] } }
    fn add(&mut self, id: FuncId) {
        self.over[id] = true;
        self.wake(id);
    }
    /// Nothing changed for the function, except that functions it waits for return.
    fn wake(&mut self, id: FuncId) { if !std::mem::replace(&mut self.queued[id], true) { self.work.push_back(id); } }
}

/// The functions that read a name of a namespace.
type Readers = BTreeMap<(SpaceId, Vec<u8>), BTreeSet<FuncId>>;

/// Give up what is known because everything of this kind was followed.
fn let_out(cx: &mut Cx<'_>, leak: Leak, readers: &Readers, queue: &mut Queue) {
    match leak {
        Leak::Func(f) => if cx.open(f) { queue.add(f); },
        Leak::Space(s) => {
            let (spaces, functions) = cx.unsettle(s);
            for f in functions { if cx.open(f) { queue.add(f); } }
            for s in spaces {
                for (_, ids) in readers.range((s, Vec::new())..(s + 1, Vec::new())) { ids.iter().for_each(|&id| queue.add(id)); }
            }
        }
    }
}

/// What the analysis of one function tells the others.
#[derive(Default)]
struct Effects {
    result: Option<Type>,
    calls: Vec<(FuncId, Vec<Type>)>,
    escapes: BTreeSet<Leak>,
    /// Stores to globals, and to names of other namespaces.
    stores: Vec<(Vec<u8>, Stored)>,
    kept: Vec<(SpaceId, Vec<u8>, Option<FuncId>)>,
    reads: BTreeSet<(SpaceId, Vec<u8>)>,
    /// What closures capture, by function and capture.
    captures: Vec<(FuncId, usize, Option<Slot>)>,
    gives: Option<Gives>,
    /// What it stores in captured cells, by the number of the variable.
    stored: BTreeMap<usize, Held>,
    /// The variables whose cells it reads, and those where it does not follow what it gets.
    variables: BTreeSet<usize>,
    loose: BTreeSet<usize>,
    /// The other functions whose captures it reads out of their closures.
    outside: BTreeSet<FuncId>,
}

fn joined_result(m: &Module, old: Option<Type>, new: Type) -> Option<Type> {
    Some(old.map_or(new, |old| join_type(m, old, new)))
}

/// Whether a call of the function runs its body and gives what that returns.
fn returns_directly(f: &Function) -> bool { !(f.traits.generator || f.traits.asynchronous || f.traits.promise) }

fn summary_result(f: &Function, inferred: Option<Type>) -> Option<Type> {
    if !returns_directly(f) { return Some(Type::Any); }
    if f.result != Type::Any { return Some(f.result); }
    inferred
}

/// The types of the parameters of `target` when called like this.
fn bind(target: &Function, receiver: Option<Type>, args: &[Type]) -> Vec<Type> {
    let mut given: Vec<Type> = Vec::new();
    if target.traits.method {
        match receiver {
            Some(t) => given.push(t),
            None => return vec![Type::Any; target.params],
        }
    }
    given.extend_from_slice(args);
    let named = target.params.saturating_sub(target.only_named);
    (0..target.params).map(|i| if i >= named { Type::Any } else { given.get(i).copied().unwrap_or(Type::Any) }).collect()
}

fn run(m: &Module, isolated: bool) -> Option<(Vec<Types>, Option<Readers>)> {
    let n = m.functions.len();
    let mut cx = Cx::new(m, isolated);
    let mut out = nothing(m);
    let mut queue = Queue::new(n);
    let mut kept: Vec<Option<Visited>> = (0..n).map(|_| None).collect();
    let mut rounds = vec![0u32; n];
    let mut readers = Readers::new();
    let mut variable_readers: BTreeMap<usize, BTreeSet<FuncId>> = BTreeMap::new();
    let mut capture_readers: BTreeMap<FuncId, BTreeSet<FuncId>> = BTreeMap::new();
    for id in 0..n { if cx.summaries[id].open { queue.add(id); } }
    while !queue.work.is_empty() {
        // The functions of a round see what the rounds before found.
        let mut round = Vec::with_capacity(queue.work.len());
        for id in std::mem::take(&mut queue.work) {
            queue.queued[id] = false;
            let s = &cx.summaries[id];
            if !(s.open || s.called) { continue; }
            if !std::mem::take(&mut queue.over[id]) {
                round.push(id);
                continue;
            }
            if let Some(kept) = &mut kept[id] { kept.reached = None; }
            rounds[id] += 1;
            if rounds[id] > MAX_VARIABLE_ROUNDS && !std::mem::replace(&mut cx.tired[id], true) {
                let lost: Vec<Leak> = cx.captures.get_mut(id).into_iter().flatten()
                    .filter_map(|held| std::mem::replace(held, Held::Any).slot()?.leak()).collect();
                for leak in lost { let_out(&mut cx, leak, &readers, &mut queue); }
                for &r in capture_readers.get(&id).into_iter().flatten() { queue.add(r); }
            }
            if rounds[id] > MAX_ROUNDS {
                if super::logging() { eprintln!("[ir] types across functions: gave up, {} changed too often", m.functions[id].name); }
                return None;
            }
            round.push(id);
        }
        let work: Vec<(FuncId, Option<Visited>)> = round.iter().map(|&id| (id, kept[id].take())).collect();
        let found = lumen_os::parallel::each(work, super::MUCH, |(id, kept)| weight(&m.functions[*id], kept), |(id, kept)| analyze(&cx, id, kept));
        let mut effects = Vec::with_capacity(round.len());
        for (id, found) in round.into_iter().zip(found) {
            let Some(Analyzed { types, effects: fx, kept: left }) = found else {
                if isolated { continue; }
                if super::logging() { eprintln!("[ir] types across functions: gave up, {} is too large to follow", m.functions[id].name); }
                return None;
            };
            kept[id] = Some(left);
            if let Some(types) = types { out[id] = types; }
            if isolated { continue; }
            // What a function saw may change by another one of the same round.
            for name in &fx.reads { readers.entry(name.clone()).or_default().insert(id); }
            for &variable in &fx.variables { variable_readers.entry(variable).or_default().insert(id); }
            for (callee, _) in &fx.calls { cx.summaries[*callee].callers.insert(id); }
            for &function in &fx.outside { capture_readers.entry(function).or_default().insert(id); }
            effects.push((id, fx));
        }
        for (id, fx) in effects {
            let result = summary_result(&m.functions[id], fx.result);
            let mut lost: Vec<Leak> = fx.escapes.into_iter().collect();
            let gives = match (cx.summaries[id].gives, fx.gives) {
                (Some(Gives::One(a)), Some(Gives::One(b))) if a != b => {
                    lost.extend([Leak::Func(a), Leak::Func(b)]);
                    Some(Gives::Other)
                }
                // Who saw the closure before may have let it out of sight since.
                (Some(Gives::One(g)), Some(Gives::Other)) | (Some(Gives::Other), Some(Gives::One(g))) => {
                    lost.push(Leak::Func(g));
                    Some(Gives::Other)
                }
                (old, new) => new.or(old),
            };
            let before = &cx.summaries[id];
            if before.result != result || before.gives != gives {
                // Every path of a caller ended at the call until now.
                let first = before.result.is_none() && before.gives.is_none() && summary_result(&m.functions[id], None).is_none();
                (cx.summaries[id].result, cx.summaries[id].gives) = (result, gives);
                for caller in cx.summaries[id].callers.clone() { if first { queue.wake(caller) } else { queue.add(caller) } }
            }
            out[id].result = result.unwrap_or(Type::Any);
            for (callee, args) in fx.calls { if cx.bind(callee, &args) { queue.add(callee); } }
            for (name, value) in fx.stores {
                let (changed, gone) = cx.store(&name, value);
                lost.extend(gone);
                if changed { for &r in readers.get(&(GLOBALS, name)).into_iter().flatten() { queue.add(r); } }
            }
            for (s, name, value) in fx.kept {
                let (changed, gone) = cx.keep(s, &name, value);
                lost.extend(gone);
                if changed { for &r in readers.get(&(s, name)).into_iter().flatten() { queue.add(r); } }
            }
            for (function, index, value) in fx.captures {
                let Some(held) = cx.captures.get_mut(function).and_then(|c| c.get_mut(index)) else { continue };
                let (changed, gone) = held.join(m, value);
                lost.extend(gone);
                if changed {
                    queue.add(function);
                    for &r in capture_readers.get(&function).into_iter().flatten() { queue.add(r); }
                }
            }
            for (variable, held) in fx.stored {
                let (changed, gone) = cx.cells[variable].join(m, held.slot());
                lost.extend(gone);
                if cx.loose[variable] { lost.extend(cx.cells[variable].slot().and_then(|s| s.leak())); }
                if changed { for &r in variable_readers.get(&variable).into_iter().flatten() { queue.add(r); } }
            }
            for variable in fx.loose {
                cx.loose[variable] = true;
                lost.extend(cx.cells[variable].slot().and_then(|s| s.leak()));
            }
            for leak in lost {
                if let (Leak::Space(s), true) = (leak, super::logging()) {
                    if cx.settled(s) { eprintln!("[ir] namespace {s}: let out by function {id} {}", m.functions[id].name); }
                }
                let_out(&mut cx, leak, &readers, &mut queue);
            }
        }
    }
    let partial = kept.into_iter().enumerate().filter_map(|(id, kept)| Some((id, kept.filter(|k| k.partial)?)));
    let whole = lumen_os::parallel::each(partial, super::MUCH, |(id, _)| m.functions[*id].code.len(), |(id, kept)| Some((id, types(&cx, id, kept)?)));
    for (id, types) in whole.into_iter().flatten() { out[id] = Types { result: out[id].result, ..types }; }
    let held = |id, index| {
        let cell = cx.settled.cell(id, index).filter(|cell| !cell.hole);
        match cell.and_then(|cell| cx.cells[cell.variable].slot()) { Some(Slot::Is(t)) => t, _ => Type::Any }
    };
    let statics: std::sync::Arc<[Type]> = (0..m.statics).map(|index| held(0, index | super::STATIC)).collect();
    for (id, types) in out.iter_mut().enumerate() {
        types.cells = (0..m.functions[id].captures).map(|index| held(id, index)).collect();
        types.statics = statics.clone();
    }
    Some((out, cx.settled(GLOBALS).then_some(readers)))
}

/// What the analysis of a function leaves for the next one.
struct Visited {
    /// The handlers that can receive control from each instruction.
    pads: Vec<Vec<Handler>>,
    leader: Vec<bool>,
    /// How far it came, unless it starts over.
    reached: Option<Reached>,
    /// The types are not known yet.
    partial: bool,
}

/// The states where every path either ended or got to a call that does not return yet.
struct Reached {
    entry: Vec<Option<State>>,
    waits: BTreeSet<(usize, FuncId)>,
    lost: Lost,
    /// [`super::live::liveness`], once something needs it.
    live: Option<Vec<u64>>,
    stored: BTreeMap<usize, Held>,
    result: Option<Type>,
    gives: Option<Gives>,
}

struct Analyzed {
    /// None when paths wait for a call to return. [`types`] finds them at the end.
    types: Option<Types>,
    effects: Effects,
    kept: Visited,
}

impl Visited {
    fn new(f: &Function) -> Option<Self> {
        let n = f.code.len();
        if n > MAX_CODE { return None; }
        let flow = super::Flow::of(f).ok()?;
        let mut pads: Vec<Vec<Handler>> = vec![Vec::new(); n];
        for &((state, pc), out) in &flow.nodes {
            for h in flow.handlers(state).iter().chain(flow.handlers(out)) {
                if !pads[pc].contains(h) { pads[pc].push(*h); }
            }
        }
        let mut leader = vec![false; n];
        if n > 0 { leader[0] = true; }
        for i in &f.code {
            if let Some(to) = i.op.target() { if to < n { leader[to] = true; } }
            if let Op::Enter { handler, .. } = i.op { if handler < n { leader[handler] = true; } }
        }
        if let Some(h) = f.frame_handler { if h.at < n { leader[h.at] = true; } }
        Some(Self { pads, leader, reached: None, partial: false })
    }
}

/// How much work the next analysis of `f` is, in instructions.
fn weight(f: &Function, kept: &Option<Visited>) -> usize {
    let goes_on = kept.as_ref().is_some_and(|k| k.reached.is_some());
    f.code.len() / if goes_on { 16 } else { 1 }
}

fn analyze(cx: &Cx<'_>, id: FuncId, kept: Option<Visited>) -> Option<Analyzed> {
    let f = &cx.m.functions[id];
    let n = f.code.len();
    let mut kept = match kept { Some(kept) => kept, None => Visited::new(f)? };
    let again = kept.reached.is_some();
    let reached = kept.reached.take().unwrap_or_else(|| {
        let mut st = State::default();
        for (r, &t) in cx.param_types(id).iter().enumerate() {
            if t != Type::Any && r < f.regs { st.regs.insert(r, Slot::Is(t)); }
        }
        let mut entry = vec![None; n];
        if let Some(first) = entry.first_mut() { *first = Some(st); }
        Reached { entry, waits: BTreeSet::new(), lost: Lost::new(), live: None, stored: BTreeMap::new(), result: None, gives: None }
    });
    let Reached { entry, waits, lost, mut live, stored, result, gives } = reached;
    let mut fun = Fun::new(cx, id, &kept.pads, std::mem::take(&mut kept.leader), entry);
    (fun.lost, fun.fx.stored, fun.fx.result, fun.fx.gives) = (lost, stored, result, gives);
    if again {
        let (ready, waits) = waits.into_iter().partition(|&(_, g)| fun.returns(g).is_some());
        fun.waits = waits;
        fun.work = ready.into_iter().map(|(at, _)| at).collect();
    } else if n > 0 {
        fun.work.push(0);
    }
    let mut touched = BTreeSet::new();
    while let Some(pc) = fun.work.pop() {
        let Some(st) = fun.entry[pc].clone() else { continue };
        touched.insert(pc);
        fun.block(pc, st)?;
    }
    fun.replay = true;
    if !again && fun.waits.is_empty() { fun.record(); }
    for pc in touched {
        let st = if fun.typed { fun.entry[pc].take() } else { fun.entry[pc].clone() };
        if let Some(st) = st { fun.block(pc, st)?; }
    }
    // Nobody can do anything with a namespace in a register that is not read again.
    let words = f.regs.div_ceil(64).max(1);
    let known = fun.lost.iter().any(|l| matches!(l.2, Leak::Space(_))) && n.saturating_mul(words) <= super::live::MAX_WORDS;
    if known && live.is_none() {
        let flow = super::Flow::of(f).ok()?;
        live = Some(super::live::liveness(f, &super::live::pads(f, &flow), words));
    }
    let escapes = fun.lost.iter().filter(|(at, r, leak)| match (leak, &live) {
        (Leak::Space(_), Some(live)) => super::live::bit(&live[at * words..(at + 1) * words], *r),
        _ => true,
    }).map(|l| l.2);
    fun.fx.escapes.extend(escapes);
    let types = fun.typed.then(|| fun.types());
    let Fun { leader, entry, waits, lost, fx: effects, .. } = fun;
    kept.leader = leader;
    kept.partial = types.is_none();
    if kept.partial {
        kept.reached = Some(Reached { entry, waits, lost, live, stored: effects.stored.clone(), result: effects.result, gives: effects.gives });
    }
    Some(Analyzed { types, effects, kept })
}

/// The types in a function whose states are final.
fn types(cx: &Cx<'_>, id: FuncId, mut kept: Visited) -> Option<Types> {
    let reached = kept.reached.take()?;
    let mut fun = Fun::new(cx, id, &kept.pads, kept.leader, reached.entry);
    fun.fx.stored = reached.stored;
    fun.replay = true;
    fun.record();
    for pc in 0..fun.entry.len() {
        if let Some(st) = fun.entry[pc].take() { fun.block(pc, st)?; }
    }
    Some(fun.types())
}

/// The analysis of one function.
struct Fun<'a> {
    cx: &'a Cx<'a>,
    id: FuncId,
    f: &'a Function,
    pads: &'a [Vec<Handler>],
    /// Where control can arrive from elsewhere, or continues once a call returns.
    leader: Vec<bool>,
    entry: Vec<Option<State>>,
    work: Vec<usize>,
    /// The calls that do not return yet, with the function.
    waits: BTreeSet<(usize, FuncId)>,
    lost: Lost,
    budget: u64,
    /// The states are final: record effects.
    replay: bool,
    /// Record types too.
    typed: bool,
    seen: Vec<(u32, u32, Type)>,
    fx: Effects,
    /// Buffers of [`Fun::step`], kept between instructions.
    out: Vec<(Reg, Slot)>,
    tests: Vec<(Reg, Test)>,
    /// By register: whether it may hold a reference somewhere.
    held: Vec<bool>,
    /// Copies whose source was not known to be plain where they ran: `(dst, src)`.
    copies: Vec<(Reg, Reg)>,
    /// The writes that may leave a reference: `(pc, reg)`.
    leaves: Vec<(u32, u32)>,
    callees: Vec<(u32, FuncId)>,
    library: Vec<(u32, Found)>,
}

impl<'a> Fun<'a> {
    fn new(cx: &'a Cx<'a>, id: FuncId, pads: &'a [Vec<Handler>], leader: Vec<bool>, entry: Vec<Option<State>>) -> Self {
        Self {
            cx, id, f: &cx.m.functions[id], pads, leader, entry, work: Vec::new(), waits: BTreeSet::new(), lost: Lost::new(), budget: BUDGET,
            replay: false, typed: false, seen: Vec::new(), fx: Effects::default(), out: Vec::new(), tests: Vec::new(),
            held: Vec::new(), copies: Vec::new(), leaves: Vec::new(), callees: Vec::new(), library: Vec::new(),
        }
    }

    /// Record types from here on.
    fn record(&mut self) {
        self.typed = true;
        // Registers start as nil, the parameters and the values handlers receive excepted. Open values
        // are no registers.
        self.held = vec![false; self.f.regs];
        let params = self.cx.param_types(self.id);
        for r in 0..super::live::inputs(self.f) {
            if !params.get(r).is_some_and(|&t| unreferenced(t)) { self.held[r] = true; }
        }
        for h in self.pads.iter().flatten().chain(self.f.frame_handler.iter()) {
            if let Some(r) = self.held.get_mut(h.value) { *r = true; }
        }
    }

    /// What was recorded about the types.
    fn types(&mut self) -> Types {
        let (f, n) = (self.f, self.f.code.len());
        let (mut seen, mut held, mut leaves) = (std::mem::take(&mut self.seen), std::mem::take(&mut self.held), std::mem::take(&mut self.leaves));
        let (mut callees, mut library) = (std::mem::take(&mut self.callees), std::mem::take(&mut self.library));
        library.sort_by_key(|l| l.0);
        library.dedup_by_key(|l| l.0);
        callees.sort_unstable();
        callees.dedup();
        leaves.sort_unstable();
        leaves.dedup();
        // A copy holds a reference when its source ever does.
        let mut changed = true;
        while changed {
            changed = false;
            for &(dst, src) in &self.copies {
                if held.get(src).is_none_or(|&h| h) && !held[dst] { held[dst] = true; changed = true; }
            }
        }
        let mut plain = vec![0u64; f.regs.div_ceil(64)];
        for (r, _) in held.iter().enumerate().filter(|(_, h)| !**h) { plain[r / 64] |= 1 << (r % 64); }
        seen.sort_unstable_by_key(|&(pc, r, _)| (pc, r));
        seen.dedup_by_key(|e| (e.0, e.1));
        let mut starts = vec![0u32; n + 1];
        let mut known = Vec::with_capacity(seen.len());
        let mut next = 0;
        for pc in 0..n {
            starts[pc] = known.len() as u32;
            while next < seen.len() && seen[next].0 as usize == pc {
                known.push((seen[next].1, seen[next].2));
                next += 1;
            }
        }
        starts[n] = known.len() as u32;
        Types { starts, known, result: f.result, plain, leaves, analyzed: true, callees, library, expected: Vec::new(), elements: Vec::new(), objects: Vec::new(), cells: Vec::new(), statics: Default::default() }
    }

    /// Run the instructions from a point where control can arrive from elsewhere.
    fn block(&mut self, start: usize, mut st: State) -> Option<()> {
        let f = self.f;
        let n = f.code.len();
        let mut pc = start;
        // The instruction whose handlers have this state, except for what was written since.
        let mut gave: Option<usize> = None;
        loop {
            let i = &f.code[pc];
            let cost = st.regs.len().div_ceil(ROW) as u64 + 8;
            if self.budget < cost { return None; }
            self.budget -= cost;
            let rules = i.rules.or(f.rules).unwrap_or(self.cx.m.rules);
            if self.replay {
                if self.typed { self.note(pc, &i.op, rules, &st); }
                self.reads(&i.op, rules, &st);
            } else {
                if let Some(g) = self.stuck(&i.op, &st) {
                    // The path continues from here once the function returns.
                    if pc != start {
                        self.leader[pc] = true;
                        self.merge(pc, st);
                        return Some(());
                    }
                    self.waits.insert((pc, g));
                }
                self.to_pads(pc, &mut st, gave);
            }
            self.stores(pc, &i.op, &st);
            if !self.step(&i.op, rules, &mut st) { return Some(()); }
            if self.typed { self.wrote(pc, &i.op, &st); }
            if !self.replay { self.to_pads(pc, &mut st, Some(pc)); }
            gave = Some(pc);
            let mut fall = st;
            if let Some(to) = i.op.target() {
                let (taken, fell) = self.split(&i.op, fall, !self.replay);
                if let Some(taken) = taken { self.merge(to, taken); }
                fall = fell;
            }
            if i.op.ends() || pc + 1 >= n { return Some(()); }
            pc += 1;
            if self.leader[pc] {
                self.merge(pc, fall);
                return Some(());
            }
            st = fall;
        }
    }

    fn merge(&mut self, at: usize, st: State) {
        if self.replay { return; }
        let m = self.cx.m;
        if let Some(old) = self.entry[at].as_mut() {
            if old.join(&st, m, at, &mut self.lost) { self.work.push(at); }
        } else {
            self.entry[at] = Some(st);
            self.work.push(at);
        }
    }

    /// Whatever held before or after an instruction may be what a handler starts from.
    fn to_pads(&mut self, pc: usize, st: &mut State, gave: Option<usize>) {
        let written = std::mem::take(&mut st.regs.written);
        let pads = self.pads;
        let again = gave.is_some_and(|at| at == pc || pads[at] == pads[pc]);
        for &h in &pads[pc] {
            let m = self.cx.m;
            match self.entry[h.at].as_mut() {
                Some(old) => {
                    let mut changed = if again { old.rejoin(st, &written, m, h.at, &mut self.lost) } else { old.join(st, m, h.at, &mut self.lost) };
                    // The exception takes the place of what was in its register.
                    if !self.lost.is_empty() { self.lost.retain(|l| (l.0, l.1) != (h.at, h.value) || matches!(l.2, Leak::Func(_))); }
                    if let Some(Slot::Func(f)) = old.regs.get(&h.value) { self.lost.insert((h.at, h.value, Leak::Func(*f))); }
                    let before = (old.regs.len(), old.tests.len());
                    old.forget(h.value);
                    changed |= before != (old.regs.len(), old.tests.len());
                    old.regs.written.clear();
                    if changed { self.work.push(h.at); }
                }
                None => {
                    let mut s = st.clone();
                    s.forget(h.value);
                    s.regs.written.clear();
                    self.entry[h.at] = Some(s);
                    self.work.push(h.at);
                }
            }
        }
        st.regs.written = written;
        st.regs.written.clear();
    }

    fn note(&mut self, pc: usize, op: &Op, rules: Rules, st: &State) {
        let (cx, slot) = (self.cx, |r: &Reg| st.regs.get(r));
        let found = match op {
            Op::GetGlobal { name, .. } => cx.found(GLOBALS, name),
            Op::GetField { on, name, .. } if plain_fields(rules) => match slot(on) { Some(Slot::Space(s)) => cx.found(*s, name), _ => None },
            Op::Call { callee, args, results: Results::To { count: 0 | 1, .. }, .. } if !args.open => cx.runs(slot(callee)).map(Found::Runs),
            Op::Construct { class, .. } => cx.constructs(slot(class)).map(Found::Runs),
            _ => None,
        };
        self.library.extend(found.map(|f| (pc as u32, f)));
        if let Op::Call { callee, .. } | Op::TailCall { callee, .. } = op {
            if let Some(Slot::Func(g)) = st.regs.get(callee) { self.callees.push((pc as u32, *g)); }
        }
        let seen = &mut self.seen;
        op.visit(&mut |r, _| {
            let t = st.ty(r);
            if t != Type::Any { seen.push((pc as u32, r as u32, t)); }
        });
    }

    /// Note which registers `op` may have left a reference in, from the state after it.
    fn wrote(&mut self, pc: usize, op: &Op, st: &State) {
        let plain = |r: Reg| match st.regs.get(&r) {
            Some(Slot::Is(t)) => unreferenced(*t),
            Some(Slot::Value(c)) => unreferenced_const(c),
            _ => false,
        };
        let at = pc as u32;
        match op {
            Op::Clear { .. } => {}
            Op::Const { value, .. } if unreferenced_const(value) => {}
            // The exception arrives where the handler starts.
            Op::Enter { value, .. } => {
                if let Some(h) = self.held.get_mut(*value) { *h = true; }
                self.leaves.push((at, *value as u32));
            }
            Op::Copy { dst, src } | Op::CopyValue { dst, src } if !plain(*dst) => {
                self.copies.push((*dst, *src));
                self.leaves.push((at, *dst as u32));
            }
            _ => {
                let (held, leaves) = (&mut self.held, &mut self.leaves);
                op.visit(&mut |r, written| {
                    if written && !plain(r) {
                        if let Some(h) = held.get_mut(r) { *h = true; }
                        leaves.push((at, r as u32));
                    }
                });
            }
        }
    }

    fn escape(&mut self, f: Option<FuncId>) { self.leak(f.map(Leak::Func)); }

    fn leak(&mut self, leak: Option<Leak>) { self.fx.escapes.extend(leak); }

    /// Record what a closure captures in place of `index` of its function.
    fn capture(&mut self, function: FuncId, index: usize, value: Option<Slot>) {
        if self.cx.settled.sealed(function) { self.fx.captures.push((function, index, value)); }
        else { self.leak(value.as_ref().and_then(Slot::leak)); }
    }

    /// Record a read of a cell. What it gets is not followed when the cell can be unset, or not any longer.
    fn reads_cell(&mut self, cell: Cell, unset: bool) {
        let loose = unset && cell.hole || self.cx.tired[self.id];
        if loose { self.fx.loose.insert(cell.variable); } else { self.fx.variables.insert(cell.variable); }
    }

    /// Record the read of a name of what is in `on`.
    fn names(&mut self, on: Option<&Slot>, name: &Const) {
        let s = match on { Some(Slot::Space(s)) => *s, Some(Slot::Maybe) => GLOBALS, _ => return };
        if let Const::Text(t) = name { self.fx.reads.insert((s, t.clone())); }
    }

    /// Record a call or a construction: what it is passed, and that it depends on what the callee runs.
    fn passes(&mut self, callee: Option<&Slot>, receiver: Option<Reg>, args: &[Reg], st: &State) {
        for r in args { self.leak(st.regs.get(r).and_then(Slot::leak)); }
        let receiver = receiver.and_then(|r| st.regs.get(&r)).and_then(Slot::leak);
        self.leak(receiver.filter(|l| matches!(l, Leak::Func(_)) || !self.cx.drops_receiver(callee)));
        match callee {
            Some(Slot::Space(s)) => {
                for (_, name) in self.cx.spaces.call(*s).into_iter().chain(self.cx.spaces.construct(*s)) { self.fx.reads.insert((*s, name.to_vec())); }
            }
            Some(Slot::Member(s, name)) => { self.fx.reads.insert((*s, name.to_vec())); }
            _ => {}
        }
    }

    /// Record how the operation uses functions and namespaces: calls pass arguments on, anything that is not
    /// followed lets them out of sight.
    fn reads(&mut self, op: &Op, rules: Rules, st: &State) {
        let cx = self.cx;
        let func = |r: Reg| match st.regs.get(&r) { Some(Slot::Func(g)) => Some(*g), _ => None };
        let slot = |r: Reg| st.regs.get(&r);
        let leaks = |r: Reg| slot(r).and_then(Slot::leak);
        // The value for places that follow functions by themselves.
        let other = |r: Reg| slot(r).filter(|s| !matches!(s, Slot::Func(_))).cloned();
        match op {
            Op::Copy { .. } => {}
            // What a settled variable holds is known to all that read it.
            Op::NewCell { dst: cell, src } | Op::SetCell { cell, src } => {
                if cx.settled.register(self.id, *cell).is_none() { self.escape(func(*src)); }
                if cx.settled.cell_register(self.id, *cell).is_none() { self.leak(other(*src).as_ref().and_then(Slot::leak)); }
            }
            Op::SetCapturedCell { .. } | Op::SetStatic { .. } => if let Some((index, src)) = op.stores_variable() {
                if cx.settled.capture(self.id, index).is_none() { self.escape(func(src)); }
                if cx.settled.cell(self.id, index).is_none() { self.leak(other(src).as_ref().and_then(Slot::leak)); }
            },
            Op::GetCell { cell, unset, .. } => {
                self.escape(func(*cell));
                if let Some(cell) = cx.settled.cell_register(self.id, *cell) { self.reads_cell(cell, *unset); }
            }
            Op::GetCapturedCell { .. } | Op::GetStatic { .. } => if let Some((_, index, unset)) = op.reads_variable() {
                if let Some(cell) = cx.settled.cell(self.id, index) { self.reads_cell(cell, unset); }
            },
            Op::Closure { function, captures, .. } => for (index, c) in captures.iter().enumerate() {
                match c {
                    Capture::Reg(r) => {
                        if cx.settled.capture(*function, index).is_none() { self.escape(func(*r)); }
                        self.capture(*function, index, other(*r));
                    }
                    Capture::Outer(i) => match cx.captured(self.id, *i) {
                        None | Some(Held::Unseen) => {}
                        Some(held) => self.capture(*function, index, held.slot()),
                    },
                }
            },
            // Whoever asks which function it is only calls it, and what is found on a value gives nothing of it away.
            Op::IsClosure { .. } | Op::StepsPlainly { .. } | Op::RunsBound { .. } | Op::FindAccessor { .. } | Op::HasAccessor { .. } => {}
            Op::CaptureOf { function, cell, .. } => if !cell { self.fx.outside.insert(*function); },
            // Tests and comparisons by identity give nothing away. A function counts as let out anyway.
            Op::Truth { src: r, .. } | Op::IsKind { src: r, .. } | Op::Branch { test: r, .. } | Op::BranchNil { test: r, .. }
            | Op::CheckSet { src: r, .. } | Op::Release { src: r } | Op::Typed { reg: r, .. } => self.escape(func(*r)),
            Op::RunsNative { callee, on, .. } => {
                self.escape(func(*callee));
                if let Some(on) = on { self.escape(func(*on)); }
            }
            Op::Attempt { on, callee, args, .. } => {
                if let Some(callee) = callee { self.escape(func(*callee)); }
                for r in std::iter::once(on).chain(args) { self.leak(leaks(*r)); }
            }
            Op::Compare { op: Compare::Strict | Compare::Same, lhs, rhs, .. } | Op::BranchCompare { op: Compare::Strict | Compare::Same, lhs, rhs, .. } => {
                self.escape(func(*lhs));
                self.escape(func(*rhs));
            }
            Op::Contains { item: r, on: known, .. } | Op::InstanceOf { src: r, class: known, .. } => {
                self.leak(leaks(*r));
                self.escape(func(*known));
            }
            Op::GetPath { names, .. } => if let Some(name) = names.first() {
                self.names(Some(&Slot::Maybe), name);
                self.leak(cx.field(Some(&Slot::Maybe), name, true, rules).1);
            },
            Op::GetField { on, name, called, .. } => {
                self.names(slot(*on), name);
                self.leak(cx.field(slot(*on), name, *called, rules).1);
            }
            Op::Method { on, name, .. } => {
                self.names(slot(*on), name);
                self.leak(cx.field(slot(*on), name, true, rules).1);
            }
            Op::SetField { on, name, src } => match (slot(*on), name) {
                (Some(Slot::Space(GLOBALS)), Const::Text(t)) if plain_fields(rules) => {
                    let value = match slot(*src) { Some(Slot::Space(s)) => Stored::Space(*s), _ => Stored::Other };
                    if matches!(value, Stored::Other) { self.leak(leaks(*src)); }
                    self.fx.stores.push((t.clone(), value));
                }
                (Some(Slot::Maybe), Const::Text(t)) if plain_fields(rules) => {
                    self.leak(leaks(*src));
                    self.fx.stores.push((t.clone(), Stored::Other));
                }
                (Some(Slot::Space(s)), Const::Text(t)) if plain_fields(rules) => {
                    self.leak(leaks(*src));
                    self.fx.kept.push((*s, t.clone(), func(*src)));
                }
                _ => {
                    self.leak(leaks(*on));
                    self.leak(leaks(*src));
                }
            },
            Op::Construct { class, args, .. } => {
                self.passes(slot(*class), None, args, st);
                if cx.constructs(slot(*class)).is_none() { self.leak(leaks(*class)); }
            }
            Op::Library { id, args, .. } => for (i, r) in args.iter().enumerate() {
                if i == 0 && inspects(*id) { self.escape(func(*r)); } else { self.leak(leaks(*r)); }
            },
            Op::Call { callee, receiver, args, results } => {
                if *results == Results::Open {
                    if let Some(Gives::One(g)) = func(*callee).and_then(|f| self.gives(f)) { self.escape(Some(g)); }
                }
                self.passes(slot(*callee), *receiver, &args.regs, st);
                if func(*callee).is_none() && cx.runs(slot(*callee)).is_none() { self.leak(leaks(*callee)); }
                let types: Vec<Type> = args.regs.iter().map(|&r| st.ty(r)).collect();
                self.call(func(*callee), receiver.map(|r| st.ty(r)), &types);
            }
            Op::TailCall { callee, receiver, args } => {
                self.passes(slot(*callee), *receiver, &args.regs, st);
                let runs = cx.runs(slot(*callee));
                if func(*callee).is_none() && runs.is_none() { self.leak(leaks(*callee)); }
                if runs.is_some_and(gives_globals) { self.leak(Some(Leak::Space(GLOBALS))); }
                let types: Vec<Type> = args.regs.iter().map(|&r| st.ty(r)).collect();
                let known = func(*callee);
                self.call(known, receiver.map(|r| st.ty(r)), &types);
                let result = match known.filter(|_| !self.cx.isolated) {
                    Some(g) => summary_result(&self.cx.m.functions[g], self.cx.summaries[g].result),
                    None => Some(Type::Any),
                };
                if let Some(t) = result { self.fx.result = joined_result(self.cx.m, self.fx.result, t); }
                match known.filter(|_| !self.cx.isolated) {
                    // What does not return yet gives nothing yet.
                    Some(g) if self.returns(g).is_none() => {}
                    Some(g) => {
                        let given = match self.gives(g) { Some(Gives::One(given)) => Some(given), _ => None };
                        self.give(given);
                    }
                    None => self.give(None),
                }
            }
            Op::Return { values } => {
                if values.regs.len() == 1 && !values.open {
                    self.leak(other(values.regs[0]).as_ref().and_then(Slot::leak));
                    self.give(func(values.regs[0]));
                } else {
                    for r in &values.regs { self.leak(leaks(*r)); }
                    self.give(None);
                }
                let t = match values.regs.first() { Some(&r) if !values.open => st.ty(r), _ => Type::Any };
                self.fx.result = joined_result(self.cx.m, self.fx.result, t);
            }
            Op::SetGlobal { name: Const::Text(name), src } => {
                let named = cx.settled(GLOBALS) && !cx.hostile.contains(name);
                let value = match slot(*src) {
                    Some(Slot::Func(f)) if named => Stored::Func(*f),
                    Some(Slot::Space(s)) => Stored::Space(*s),
                    _ => Stored::Other,
                };
                if matches!(value, Stored::Other) { self.leak(leaks(*src)); }
                self.fx.stores.push((name.clone(), value));
            }
            Op::GetGlobal { name: name @ Const::Text(t), optional, .. } => {
                self.fx.reads.insert((GLOBALS, t.clone()));
                self.leak(cx.global(name, *optional, rules).1);
            }
            _ => {
                let escapes = &mut self.fx.escapes;
                op.visit(&mut |r, written| if !written { escapes.extend(leaks(r)); });
            }
        }
    }

    /// The function returns a closure of `g`, or something else. Callers that are not known can do anything with it.
    fn give(&mut self, g: Option<FuncId>) {
        let hidden = self.cx.isolated || self.cx.summaries[self.id].open || !returns_directly(self.f);
        let new = match g { Some(g) if !hidden => Gives::One(g), _ => Gives::Other };
        if new == Gives::Other { self.escape(g); }
        self.fx.gives = Some(match self.fx.gives {
            None => new,
            Some(old) if old == new => new,
            Some(old) => {
                for x in [old, new] { if let Gives::One(g) = x { self.escape(Some(g)); } }
                Gives::Other
            }
        });
    }

    /// What a call of the function `g` gives.
    fn gives(&self, g: FuncId) -> Option<Gives> {
        if self.cx.isolated || !returns_directly(&self.cx.m.functions[g]) { return None; }
        self.cx.summaries[g].gives
    }

    /// Record what the operation at `pc` stores in a captured cell.
    fn stores(&mut self, pc: usize, op: &Op, st: &State) {
        let settled = &self.cx.settled;
        let (cell, src) = match op {
            Op::NewCell { dst: cell, src } | Op::SetCell { cell, src } => (settled.cell_register(self.id, *cell), *src),
            op => match op.stores_variable() { Some((index, src)) => (settled.cell(self.id, index), src), None => return },
        };
        let Some(cell) = cell.filter(|_| !settled.empties(self.id, pc)) else { return };
        let (_, lost) = self.fx.stored.entry(cell.variable).or_default().join(self.cx.m, st.regs.get(&src).cloned());
        // A function in the cell is followed in another way, see `reads`.
        self.fx.escapes.extend(lost.into_iter().filter(|l| matches!(l, Leak::Space(_))));
    }

    /// What a cell holds.
    fn variable(&self, cell: Cell) -> Held {
        if self.cx.tired[self.id] { return Held::Any; }
        let mut held = self.cx.cells[cell.variable].clone();
        if let Some(own) = self.fx.stored.get(&cell.variable) { held.join(self.cx.m, own.slot()); }
        held
    }

    fn call(&mut self, callee: Option<FuncId>, receiver: Option<Type>, args: &[Type]) {
        let Some(g) = callee.filter(|_| !self.cx.isolated) else { return };
        let bound = bind(&self.cx.m.functions[g], receiver, args);
        self.fx.calls.push((g, bound));
    }

    /// The function that `op` calls, when it does not return yet.
    fn stuck(&self, op: &Op, st: &State) -> Option<FuncId> {
        let (Op::Call { callee, .. } | Op::TailCall { callee, .. }) = op else { return None };
        match st.regs.get(callee) {
            Some(Slot::Func(g)) if !self.cx.isolated && self.returns(*g).is_none() => Some(*g),
            _ => None,
        }
    }

    /// The type of the first result of a call of a known function. None when it cannot return yet.
    fn returns(&self, g: FuncId) -> Option<Type> {
        summary_result(&self.cx.m.functions[g], self.cx.summaries[g].result)
    }

    fn refine(&self, st: &mut State, x: Reg, ty: Type) {
        if ty == Type::Any { return; }
        let slot = match st.regs.get(&x) {
            Some(Slot::Value(c)) if const_type(c) == Some(ty) => return,
            Some(Slot::Func(_) | Slot::Class(_) | Slot::Space(_) | Slot::Native(_) | Slot::Member(..) | Slot::Maybe) => return,
            Some(Slot::Is(Type::Object(old))) => match ty {
                Type::Object(new) if extends(self.cx.m, *old, new) => return,
                _ => Slot::Is(ty),
            },
            _ => Slot::Is(ty),
        };
        st.regs.insert(x, slot);
    }

    /// What a branch on a register that stands for a test tells, when the register is `truth`.
    fn narrow(&self, st: &mut State, test: Reg, truth: bool) {
        let found = st.tests.iter().find_map(|&(d, t)| match t {
            Test::Is { reg, ty, same } if d == test && same == truth => Some((reg, ty)),
            _ => None,
        });
        if let Some((x, ty)) = found { self.refine(st, x, ty); }
    }

    /// The states on the edge to the target, when `taken` asks for it, and on the one that falls
    /// through.
    fn split(&self, op: &Op, st: State, taken: bool) -> (Option<State>, State) {
        let test = match op { Op::BranchCompare { op: c, lhs, rhs, .. } => tag_test(&st, *c, *lhs, *rhs), _ => None };
        let (mut taken, mut fell) = (taken.then(|| st.clone()), st);
        match op {
            Op::Branch { test, when, .. } => {
                if let Some(taken) = &mut taken { self.narrow(taken, *test, *when); }
                self.narrow(&mut fell, *test, !*when);
            }
            Op::BranchCompare { when, .. } => {
                if let Some((x, ty, same)) = test {
                    if same == *when { if let Some(taken) = &mut taken { self.refine(taken, x, ty); } }
                    if same != *when { self.refine(&mut fell, x, ty); }
                }
            }
            // After a miss the register still holds what it held before.
            Op::Attempt { dst, .. } => if let Some(taken) = &mut taken { taken.forget(*dst); }
            _ => {}
        }
        (taken, fell)
    }

    fn layout_field(&self, layout: LayoutId, name: &[u8]) -> Option<Type> {
        let m = self.cx.m;
        let mut at = Some(layout);
        for _ in 0..=m.layouts.len() {
            let l = m.layouts.get(at?)?;
            if let Some((_, t)) = l.fields.iter().find(|(n, _)| n.as_bytes() == name) {
                return Some(*t).filter(|t| *t != Type::Any);
            }
            at = l.base;
        }
        None
    }

    /// What a library function gives.
    fn answers(&self, id: Intrinsic, args: &[Reg], rules: Rules, st: &State) -> Option<Slot> {
        match id {
            Intrinsic::Globals => Some(Slot::Space(GLOBALS)),
            Intrinsic::NilToGlobals => Some(match args.first().map(|&r| st.ty(r)) {
                // What is never nil stays what it is.
                Some(t) if scalar(t) => Slot::Is(t),
                _ => Slot::Maybe,
            }),
            _ => {
                let types: Vec<Type> = args.iter().map(|&r| st.ty(r)).collect();
                Some(library_type(rules, id, &types)).filter(|t| *t != Type::Any).map(Slot::Is)
            }
        }
    }

    /// Apply an instruction to what is known. False when control cannot continue after it.
    fn step(&mut self, op: &Op, rules: Rules, st: &mut State) -> bool {
        match op {
            Op::Typed { reg, ty, .. } => {
                self.refine(st, *reg, *ty);
                return true;
            }
            Op::UseLayout { class, layout } => {
                st.regs.insert(*class, Slot::Class(*layout));
                return true;
            }
            // The register of the exception is set where the handler starts.
            Op::Enter { .. } => return true,
            _ => {}
        }
        let count = if rules.has(Rules::DOUBLE_NUMBERS) { Type::Num } else { Type::Int };
        let has_hook = |role| self.cx.m.library.hooks.iter().any(|(h, _)| *h == role);
        let mut out = std::mem::take(&mut self.out);
        let mut tests = std::mem::take(&mut self.tests);
        out.clear();
        tests.clear();
        match op {
            Op::Const { dst, value } => out.extend(const_slot(value).map(|s| (*dst, s))),
            Op::Copy { dst, src } | Op::CopyValue { dst, src } => out.extend(st.regs.get(src).map(|s| (*dst, s.clone()))),
            Op::Closure { dst, function, .. } => out.push((*dst, Slot::Func(*function))),
            Op::GetCapture { dst, index } => {
                let held = self.cx.settled.capture(self.id, *index).map(Slot::Func)
                    .or_else(|| self.cx.captured(self.id, *index).and_then(Held::slot));
                out.extend(held.map(|s| (*dst, s)));
            }
            Op::CaptureOf { dst, function, index, cell: false, .. } => {
                let held = self.cx.settled.capture(*function, *index).map(Slot::Func)
                    .or_else(|| self.cx.captured(*function, *index).and_then(Held::slot));
                out.extend(held.map(|s| (*dst, s)));
            }
            Op::GetCapturedCell { .. } | Op::GetStatic { .. } => if let Some((dst, index, unset)) = op.reads_variable() {
                if let Some(g) = self.cx.settled.capture(self.id, index) {
                    out.push((dst, Slot::Func(g)));
                } else if let Some(cell) = self.cx.settled.cell(self.id, index).filter(|c| !(unset && c.hole)) {
                    // Reading a hole is an error, so control only continues with something that was stored.
                    match self.variable(cell) {
                        Held::Unseen => return false,
                        held => out.extend(held.slot().map(|s| (dst, s))),
                    }
                }
            },
            Op::GetCell { dst, cell, unset } => {
                if let Some(g) = self.cx.settled.register(self.id, *cell) {
                    out.push((*dst, Slot::Func(g)));
                } else if let Some(cell) = self.cx.settled.cell_register(self.id, *cell).filter(|c| !(*unset && c.hole)) {
                    match self.variable(cell) {
                        Held::Unseen => return false,
                        held => out.extend(held.slot().map(|s| (*dst, s))),
                    }
                }
            }
            Op::Running { dst } => out.push((*dst, Slot::Func(self.id))),
            Op::GetGlobal { dst, name, optional } => out.extend(self.cx.global(name, *optional, rules).0.map(|s| (*dst, s))),
            Op::Binary { dst, op: arith, lhs, rhs, .. } => {
                let y = match rhs { Operand::Reg(r) => st.ty(*r), Operand::Const(c) => const_type(c).unwrap_or(Type::Any) };
                out.push((*dst, Slot::Is(binary_type(rules, *arith, st.ty(*lhs), y))));
            }
            Op::Negate { dst, src } | Op::Increment { dst, src, .. } => out.push((*dst, Slot::Is(unary_type(rules, st.ty(*src))))),
            Op::Invert { dst, src } => {
                if let Some(t) = invert_type(rules, st.ty(*src)) { out.push((*dst, Slot::Is(t))); }
            }
            Op::Truth { dst, .. } | Op::Contains { dst, .. } | Op::RunsNative { dst, .. } | Op::IsClosure { dst, .. } | Op::StepsPlainly { dst, .. } | Op::RunsBound { dst, .. } | Op::HasAccessor { dst, .. } | Op::Intact { dst, .. } => out.push((*dst, Slot::Is(Type::Bool))),
            Op::IsKind { dst, src, kinds, negate } => {
                out.push((*dst, Slot::Is(Type::Bool)));
                let ty = [Type::Bool, Type::Text].into_iter().find(|t| type_kind(*t).is_some_and(|k| *kinds == Kinds::of(&[k])));
                if let (Some(ty), true) = (ty, src != dst) { tests.push((*dst, Test::Is { reg: *src, ty, same: !negate })); }
            }
            Op::Compare { dst, op: c, lhs, rhs } => {
                if matches!(c, Compare::Same | Compare::Strict) || scalar(st.ty(*lhs)) && scalar(st.ty(*rhs)) { out.push((*dst, Slot::Is(Type::Bool))); }
                if let Some((x, ty, same)) = tag_test(st, *c, *lhs, *rhs) {
                    if x != *dst { tests.push((*dst, Test::Is { reg: x, ty, same })); }
                }
            }
            Op::InstanceOf { dst, src, class } => {
                out.push((*dst, Slot::Is(Type::Bool)));
                if let (Some(Slot::Class(l)), true) = (st.regs.get(class), src != dst) {
                    tests.push((*dst, Test::Is { reg: *src, ty: Type::Object(*l), same: true }));
                }
            }
            Op::Convert { dst, to, .. } => out.push((*dst, Slot::Is(convert_type(*to)))),
            // A length hook can return an arbitrary value. Text length bypasses hooks.
            Op::Length { dst, src } => {
                if st.ty(*src) == Type::Text || !has_hook(abi::Hook::Len) {
                    out.push((*dst, Slot::Is(count)));
                }
            }
            Op::ArgCount { dst } | Op::RestCount { dst } => out.push((*dst, Slot::Is(count))),
            Op::Concat { dst, parts } => {
                // concat_all passes a single object through unchanged. For longer
                // inputs, a hook on either operand can return an arbitrary value.
                let joins = parts.len() != 1 && !has_hook(abi::Hook::Concat);
                if joins || parts.iter().all(|&r| scalar(st.ty(r))) {
                    out.push((*dst, Slot::Is(Type::Text)));
                }
            }
            Op::Format { dst, .. } => out.push((*dst, Slot::Is(Type::Text))),
            Op::Delete { existed, .. } | Op::Initialize { ran: existed, .. } | Op::InitializeList { ran: existed, .. } => out.push((*existed, Slot::Is(Type::Bool))),
            Op::Next { has, .. } | Op::NextAsync { has, .. } => out.push((*has, Slot::Is(Type::Bool))),
            Op::CloseIterator { result: Some((_, called)), .. } => out.push((*called, Slot::Is(Type::Bool))),
            Op::GetField { dst, on, name, called } => {
                if let (Type::Object(l), Const::Text(name)) = (st.ty(*on), name) {
                    out.extend(self.layout_field(l, name).map(|t| (*dst, Slot::Is(t))));
                } else {
                    out.extend(self.cx.field(st.regs.get(on), name, *called, rules).0.map(|s| (*dst, s)));
                }
            }
            Op::Method { dst, on, name } if plain_fields(rules) => {
                out.extend(self.cx.field(st.regs.get(on), name, true, rules).0.map(|s| (*dst, s)));
                out.extend(st.regs.get(on).map(|s| (*dst + 1, s.clone())));
            }
            Op::NewObject { dst, proto, .. } => {
                if let Some(Slot::Class(l)) = st.regs.get(proto) { out.push((*dst, Slot::Is(Type::Object(*l)))); }
            }
            Op::Construct { dst, class, .. } if !rules.has(Rules::CONSTRUCTOR_RESULT) => {
                if let Some(Slot::Class(l)) = st.regs.get(class) { out.push((*dst, Slot::Is(Type::Object(*l)))); }
            }
            Op::Library { dst, id, args } => match id {
                Intrinsic::ToKey if args.len() == 1 && is_key(st.ty(args[0])) => out.push((*dst, Slot::Is(st.ty(args[0])))),
                Intrinsic::TagOf if args.len() == 1 => {
                    out.push((*dst, Slot::Is(count)));
                    if args[0] != *dst { tests.push((*dst, Test::Tag(args[0]))); }
                }
                id => out.extend(self.answers(*id, args, rules, st).map(|s| (*dst, s))),
            },
            Op::Attempt { dst, id, kinds, .. } => {
                let given = super::attempt_gives(*id, *kinds, count);
                if given != Type::Any { out.push((*dst, Slot::Is(given))); }
            }
            Op::ForPrep { at, .. } | Op::ForLoop { at, .. } => {
                let types = [*at, at + 1, at + 2].map(|r| st.regs.get(&r).map(Slot::ty));
                if let Some(t) = counter_type(types) { out.extend((*at..at + 3).map(|r| (r, Slot::Is(t)))); }
            }
            Op::Call { callee, args, results, .. } => {
                let known = match st.regs.get(callee) { Some(Slot::Func(g)) if !self.cx.isolated => Some(*g), _ => None };
                if let (Some(id), Results::To { first, count: 1.. }, false) = (self.cx.runs(st.regs.get(callee)), results, args.open) {
                    out.extend(self.answers(id, &args.regs, rules, st).map(|s| (*first, s)));
                }
                if let Some(g) = known {
                    let Some(t) = self.returns(g) else { return false };
                    if let (Results::To { first, count }, true) = (results, t != Type::Any) {
                        if *count >= 1 { out.push((*first, Slot::Is(t))); }
                    }
                    if let (Results::To { first, count: 1.. }, Some(Gives::One(given))) = (results, self.gives(g)) {
                        out.push((*first, Slot::Func(given)));
                    }
                }
            }
            _ => {}
        }
        op.visit(&mut |r, written| if written { st.forget(r) });
        for (r, s) in out.drain(..) { st.regs.insert(r, s); }
        for (d, t) in tests.drain(..) { st.test(d, t); }
        self.out = out;
        self.tests = tests;
        true
    }
}
