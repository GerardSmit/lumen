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
//! The analysis is exact about nothing it does not say: a register without an entry holds any value.
use super::{Arith, Compare, Const, FuncId, Function, Handler, Kinds, LayoutId, Module, Op, Operand, Reg, Results, Type};
use crate::aot_abi::dynamic::{self as abi, Intrinsic, Rules};
use crate::bytecode::{ArithOp, CmpOp};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::rc::Rc;

/// Functions with more instructions get no types.
const MAX_CODE: usize = 100_000;
/// Work, in registers visited, one function may cost before it gets no types.
const BUDGET: u64 = 400_000_000;
/// How often a function is analyzed again because what it depends on changed.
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
}

impl Types {
    /// The type of `reg` before instruction `at`, when that instruction names the register.
    pub fn get(&self, at: usize, reg: Reg) -> Type {
        let (Some(&from), Some(&to)) = (self.starts.get(at), self.starts.get(at + 1)) else { return Type::Any };
        let part = &self.known[from as usize..to as usize];
        part.binary_search_by_key(&(reg as u32), |e| e.0).map_or(Type::Any, |i| part[i].1)
    }

    /// The function that the call at instruction `at` runs, unless its callee is none.
    pub fn callee(&self, at: usize) -> Option<FuncId> {
        self.callees.binary_search_by_key(&(at as u32), |c| c.0).ok().map(|i| self.callees[i].1)
    }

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
    run(m, false).or_else(|| run(m, true)).unwrap_or_else(|| nothing(m))
}

/// The types in function `id` alone, as if anything could call it and nothing were known of the others.
pub fn function(m: &Module, id: FuncId) -> Types {
    let cx = Cx::new(m, true);
    analyze(&cx, id).map_or_else(|| Types { result: m.functions[id].result, ..Types::default() }, |(types, _)| types)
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
}

impl Slot {
    fn ty(&self) -> Type {
        match self {
            Self::Is(t) => *t,
            Self::Value(c) => const_type(c).unwrap_or(Type::Any),
            Self::Func(_) | Self::Class(_) => Type::Any,
        }
    }
}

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
    rows: Vec<Option<Rc<Row>>>,
    known: usize,
    /// The registers written since a handler last received this state.
    written: Vec<Reg>,
}

impl Regs {
    fn get(&self, r: &Reg) -> Option<&Slot> { self.rows.get(r / ROW)?.as_ref()?[r % ROW].as_ref() }
    fn insert(&mut self, r: Reg, s: Slot) {
        if self.rows.len() <= r / ROW { self.rows.resize(r / ROW + 1, None); }
        self.written.push(r);
        let row = Rc::make_mut(self.rows[r / ROW].get_or_insert_default());
        self.known += usize::from(row[r % ROW].replace(s).is_none());
    }
    fn remove(&mut self, r: &Reg) {
        if self.get(r).is_none() { return; }
        if let Some(Some(row)) = self.rows.get_mut(r / ROW) {
            Rc::make_mut(row)[r % ROW] = None;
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
            let same = match (a, b) { (Some(a), Some(b)) => Rc::ptr_eq(a, b), (None, None) => true, _ => false };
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
    fn join(&mut self, other: &State, m: &Module, lost: &mut BTreeSet<FuncId>) -> bool {
        let mut changes: Vec<(Reg, Option<Slot>)> = Vec::new();
        for (r, a, b) in self.regs.unlike(&other.regs) {
            let Some(a) = a else { continue };
            let joined = b.and_then(|b| join_slot(m, a, b));
            if joined.as_ref() != Some(a) {
                if let Slot::Func(f) = a { lost.insert(*f); }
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
        for (_, a, b) in self.regs.unlike(&other.regs) {
            if let Some(Slot::Func(g)) = b { if a != b { lost.insert(*g); } }
        }
        changed |= self.join_tests(other);
        changed
    }
    /// [`State::join`] with a state that differs in nothing but `written` from one that this one was
    /// joined with before.
    fn rejoin(&mut self, other: &State, written: &[Reg], m: &Module, lost: &mut BTreeSet<FuncId>) -> bool {
        let mut changed = false;
        for &r in written {
            let b = other.regs.get(&r);
            let a = self.regs.get(&r);
            if a == b { continue; }
            if let Some(Slot::Func(g)) = b { lost.insert(*g); }
            let Some(a) = a else { continue };
            let joined = b.and_then(|b| join_slot(m, a, b));
            if joined.as_ref() == Some(a) { continue; }
            if let Slot::Func(f) = a { lost.insert(*f); }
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
    match (a, b) {
        (Slot::Func(_) | Slot::Class(_), _) | (_, Slot::Func(_) | Slot::Class(_)) => None,
        _ => match join_type(m, a.ty(), b.ty()) {
            Type::Any => None,
            t => Some(Slot::Is(t)),
        },
    }
}

fn const_slot(value: &Const) -> Option<Slot> {
    match value {
        Const::Bool(_) | Const::Int(_) | Const::Int32(_) => Some(Slot::Value(value.clone())),
        Const::Num(n) if n.is_finite() => Some(Slot::Value(value.clone())),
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
enum Bound { Func(FuncId), Other }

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
    reflects: bool,
    summaries: Vec<Summary>,
    globals: BTreeMap<Vec<u8>, Bound>,
    hostile: BTreeSet<Vec<u8>>,
    settled: super::settled::Settled,
    /// The join of all that is stored in each captured cell, by [`super::settled::Cell::variable`]. None until a
    /// store is found.
    cells: Vec<Option<Type>>,
    /// The types of what the closures of a function capture by value, once one is made.
    captured: Vec<Option<Vec<Type>>>,
    /// Functions analyzed too often to follow captured variables any longer.
    tired: Vec<bool>,
}

/// The guest can replace a global with a computed key when the globals
/// object is reachable, even if the spelling never occurs as a literal.
/// This affects proofs, independently of library trimming at link time.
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
            for &id in &m.init { if let Some(s) = summaries.get_mut(id) { s.open = true; } }
            for (_, id) in &m.exports { if let Some(s) = summaries.get_mut(*id) { s.open = true; } }
            hostile = mentions(m);
            hostile.extend(m.library.hooks.iter().map(|(_, name)| name.as_bytes().to_vec()));
            for (name, _) in &m.library.globals { globals.insert(name.as_bytes().to_vec(), Bound::Other); }
            for (name, id) in &m.exports {
                let key = name.as_bytes().to_vec();
                let bound = if globals.contains_key(&key) || hostile.contains(&key) { Bound::Other } else { Bound::Func(*id) };
                globals.insert(key, bound);
            }
        }
        let settled = if isolated { Default::default() } else { super::settled::module(m) };
        let (cells, captured, tired) = (vec![None; settled.variables], vec![None; n], vec![false; n]);
        Self { m, isolated, reflects: !isolated && exposes_globals(m), summaries, globals, hostile, settled, cells, captured, tired }
    }

    /// The type of the capture `index` of `id` where it is a value.
    fn captured(&self, id: FuncId, index: usize) -> Type {
        if self.tired[id] || !self.settled.sealed(id) { return Type::Any; }
        self.captured[id].as_ref().and_then(|types| types.get(index)).copied().unwrap_or(Type::Any)
    }

    /// Join what the closures of `id` that an operation makes capture. True when that changed.
    fn capture(&mut self, id: FuncId, types: &[Type]) -> bool {
        let m = self.m;
        let first = self.captured[id].is_none();
        let old = self.captured[id].get_or_insert_with(|| types.to_vec());
        if first { return true; }
        let mut changed = old.len() > types.len();
        old.truncate(types.len());
        for (old, new) in old.iter_mut().zip(types) {
            let joined = join_type(m, *old, *new);
            changed |= joined != *old;
            *old = joined;
        }
        changed
    }

    fn global(&self, name: &Const) -> Option<FuncId> {
        if self.isolated || self.reflects { return None; }
        let Const::Text(t) = name else { return None };
        match self.globals.get(t) { Some(Bound::Func(f)) => Some(*f), _ => None }
    }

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

    /// Record a store to a global. Returns the functions whose callers are no longer all known, and
    /// whether what readers see changed.
    fn store(&mut self, name: &[u8], value: Option<FuncId>) -> (bool, Vec<FuncId>) {
        let now = match (self.globals.get(name).copied(), value) {
            (None, Some(f)) => Bound::Func(f),
            (Some(Bound::Func(old)), Some(f)) if old == f => return (false, vec![]),
            _ => Bound::Other,
        };
        let mut opened = Vec::new();
        if now == Bound::Other {
            if let Some(Bound::Func(old)) = self.globals.get(name) { opened.push(*old); }
            opened.extend(value);
        }
        let changed = self.globals.insert(name.to_vec(), now) != Some(now);
        (changed, opened)
    }
}

/// What the analysis of one function tells the others.
#[derive(Default)]
struct Effects {
    result: Option<Type>,
    calls: Vec<(FuncId, Vec<Type>)>,
    escapes: BTreeSet<FuncId>,
    stores: Vec<(Vec<u8>, Option<FuncId>)>,
    reads: BTreeSet<Vec<u8>>,
    gives: Option<Gives>,
    /// What it stores in captured cells, by the number of the variable, and those that it reads.
    stored: BTreeMap<usize, Type>,
    variables: BTreeSet<usize>,
    /// The closures it makes, with the types of what they capture.
    made: Vec<(FuncId, Vec<Type>)>,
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

fn run(m: &Module, isolated: bool) -> Option<Vec<Types>> {
    let n = m.functions.len();
    let mut cx = Cx::new(m, isolated);
    let mut out = nothing(m);
    let mut work: VecDeque<FuncId> = VecDeque::new();
    let mut queued = vec![false; n];
    let mut rounds = vec![0u32; n];
    let mut readers: BTreeMap<Vec<u8>, BTreeSet<FuncId>> = BTreeMap::new();
    let mut variable_readers: BTreeMap<usize, BTreeSet<FuncId>> = BTreeMap::new();
    fn enqueue(work: &mut VecDeque<FuncId>, queued: &mut [bool], id: FuncId) {
        if !std::mem::replace(&mut queued[id], true) { work.push_back(id); }
    }
    for id in 0..n { if cx.summaries[id].open { enqueue(&mut work, &mut queued, id); } }
    while !work.is_empty() {
        // The functions of a round see what the rounds before found.
        let mut round = Vec::with_capacity(work.len());
        for id in work.drain(..) {
            queued[id] = false;
            let s = &cx.summaries[id];
            if !(s.open || s.called) { continue; }
            rounds[id] += 1;
            if rounds[id] > MAX_VARIABLE_ROUNDS { cx.tired[id] = true; }
            if rounds[id] > MAX_ROUNDS {
                if super::logging() { eprintln!("[ir] types across functions: gave up, {} changed too often", m.functions[id].name); }
                return None;
            }
            round.push(id);
        }
        let found = lumen_os::parallel::each(round.iter().copied(), super::MUCH, |&id| m.functions[id].code.len(), |id| analyze(&cx, id));
        let mut effects = Vec::with_capacity(round.len());
        for (id, found) in round.into_iter().zip(found) {
            let Some((types, fx)) = found else {
                if isolated { continue; }
                if super::logging() { eprintln!("[ir] types across functions: gave up, {} is too large to follow", m.functions[id].name); }
                return None;
            };
            out[id] = types;
            if isolated { continue; }
            // What a function saw may change by another one of the same round.
            for name in &fx.reads { readers.entry(name.clone()).or_default().insert(id); }
            for &variable in &fx.variables { variable_readers.entry(variable).or_default().insert(id); }
            for (callee, _) in &fx.calls { cx.summaries[*callee].callers.insert(id); }
            effects.push((id, fx));
        }
        for (id, fx) in effects {
            let result = summary_result(&m.functions[id], fx.result);
            let gives = match (cx.summaries[id].gives, fx.gives) {
                (Some(Gives::One(a)), Some(Gives::One(b))) if a != b => {
                    for g in [a, b] { if cx.open(g) { enqueue(&mut work, &mut queued, g); } }
                    Some(Gives::Other)
                }
                // Who saw the closure before may have let it out of sight since.
                (Some(Gives::One(g)), Some(Gives::Other)) | (Some(Gives::Other), Some(Gives::One(g))) => {
                    if cx.open(g) { enqueue(&mut work, &mut queued, g); }
                    Some(Gives::Other)
                }
                (old, new) => new.or(old),
            };
            if cx.summaries[id].result != result || cx.summaries[id].gives != gives {
                (cx.summaries[id].result, cx.summaries[id].gives) = (result, gives);
                for caller in cx.summaries[id].callers.clone() { enqueue(&mut work, &mut queued, caller); }
            }
            out[id].result = result.unwrap_or(Type::Any);
            for (callee, args) in fx.calls { if cx.bind(callee, &args) { enqueue(&mut work, &mut queued, callee); } }
            for g in fx.escapes { if cx.open(g) { enqueue(&mut work, &mut queued, g); } }
            for (g, types) in fx.made { if cx.capture(g, &types) { enqueue(&mut work, &mut queued, g); } }
            for (variable, ty) in fx.stored {
                let joined = cx.cells[variable].map_or(ty, |old| join_type(m, old, ty));
                if cx.cells[variable] == Some(joined) { continue; }
                cx.cells[variable] = Some(joined);
                for r in variable_readers.get(&variable).cloned().unwrap_or_default() { enqueue(&mut work, &mut queued, r); }
            }
            for (name, value) in fx.stores {
                let (changed, opened) = cx.store(&name, value);
                for g in opened { if cx.open(g) { enqueue(&mut work, &mut queued, g); } }
                if changed {
                    for r in readers.get(&name).cloned().unwrap_or_default() { enqueue(&mut work, &mut queued, r); }
                }
            }
        }
    }
    Some(out)
}

fn analyze(cx: &Cx<'_>, id: FuncId) -> Option<(Types, Effects)> {
    let f = &cx.m.functions[id];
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
    // Registers start as nil, the parameters and the values handlers receive excepted. Open values
    // are no registers.
    let mut held = vec![false; f.regs];
    let params = cx.param_types(id);
    for r in 0..super::live::inputs(f) {
        if !params.get(r).is_some_and(|&t| unreferenced(t)) { held[r] = true; }
    }
    for h in pads.iter().flatten().chain(f.frame_handler.iter()) {
        if let Some(r) = held.get_mut(h.value) { *r = true; }
    }
    let mut fun = Fun {
        cx, id, f, pads, leader, entry: vec![None; n], work: Vec::new(), lost: BTreeSet::new(), budget: BUDGET,
        replay: false, seen: Vec::new(), fx: Effects::default(), out: Vec::new(), tests: Vec::new(),
        held, copies: Vec::new(), leaves: Vec::new(), callees: Vec::new(),
    };
    if n > 0 {
        let mut st = State::default();
        for (r, &t) in params.iter().enumerate() {
            if t != Type::Any && r < f.regs { st.regs.insert(r, Slot::Is(t)); }
        }
        fun.entry[0] = Some(st);
        fun.work.push(0);
        while let Some(pc) = fun.work.pop() {
            let Some(st) = fun.entry[pc].clone() else { continue };
            fun.block(pc, st)?;
        }
        fun.replay = true;
        for pc in 0..n {
            if !fun.leader[pc] { continue; }
            let Some(st) = fun.entry[pc].take() else { continue };
            fun.block(pc, st)?;
        }
    }
    let Fun { lost, mut seen, mut fx, mut held, copies, mut leaves, mut callees, .. } = fun;
    callees.sort_unstable();
    callees.dedup();
    leaves.sort_unstable();
    leaves.dedup();
    fx.escapes.extend(lost);
    // A copy holds a reference when its source ever does.
    let mut changed = true;
    while changed {
        changed = false;
        for &(dst, src) in &copies {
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
    Some((Types { starts, known, result: f.result, plain, leaves, analyzed: true, callees }, fx))
}

/// The analysis of one function.
struct Fun<'a> {
    cx: &'a Cx<'a>,
    id: FuncId,
    f: &'a Function,
    /// The handlers that can receive control from each instruction.
    pads: Vec<Vec<Handler>>,
    leader: Vec<bool>,
    entry: Vec<Option<State>>,
    work: Vec<usize>,
    /// Functions whose value was joined with another one.
    lost: BTreeSet<FuncId>,
    budget: u64,
    /// The states are final: record types and effects.
    replay: bool,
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
}

impl Fun<'_> {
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
            if self.replay {
                self.note(pc, &i.op, &st);
                self.reads(&i.op, &st);
            } else {
                self.to_pads(pc, &mut st, gave);
            }
            self.stores(pc, &i.op, &st);
            let rules = i.rules.or(f.rules).unwrap_or(self.cx.m.rules);
            if !self.step(&i.op, rules, &mut st) { return Some(()); }
            if self.replay { self.wrote(pc, &i.op, &st); }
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
            if old.join(&st, m, &mut self.lost) { self.work.push(at); }
        } else {
            self.entry[at] = Some(st);
            self.work.push(at);
        }
    }

    /// Whatever held before or after an instruction may be what a handler starts from.
    fn to_pads(&mut self, pc: usize, st: &mut State, gave: Option<usize>) {
        let written = std::mem::take(&mut st.regs.written);
        let again = gave.is_some_and(|at| at == pc || self.pads[at] == self.pads[pc]);
        for k in 0..self.pads[pc].len() {
            let h = self.pads[pc][k];
            let m = self.cx.m;
            match self.entry[h.at].as_mut() {
                Some(old) => {
                    let mut changed = if again { old.rejoin(st, &written, m, &mut self.lost) } else { old.join(st, m, &mut self.lost) };
                    if let Some(Slot::Func(f)) = old.regs.get(&h.value) { self.lost.insert(*f); }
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

    fn note(&mut self, pc: usize, op: &Op, st: &State) {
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

    fn escape(&mut self, f: Option<FuncId>) { if let Some(f) = f { self.fx.escapes.insert(f); } }

    /// Record how the operation uses functions: calls pass arguments on, anything else lets the
    /// function out of sight.
    fn reads(&mut self, op: &Op, st: &State) {
        let func = |r: Reg| match st.regs.get(&r) { Some(Slot::Func(g)) => Some(*g), _ => None };
        match op {
            Op::Copy { .. } => {}
            // What a settled variable holds is known to all that read it.
            Op::NewCell { dst: cell, src } | Op::SetCell { cell, src } => {
                if self.cx.settled.register(self.id, *cell).is_none() { self.escape(func(*src)); }
            }
            Op::SetCapturedCell { index, src } => {
                if self.cx.settled.capture(self.id, *index).is_none() { self.escape(func(*src)); }
            }
            Op::Closure { function, captures, .. } => {
                let mut types = Vec::with_capacity(captures.len());
                for (index, c) in captures.iter().enumerate() {
                    match c {
                        super::Capture::Reg(r) => {
                            if self.cx.settled.capture(*function, index).is_none() { self.escape(func(*r)); }
                            types.push(st.ty(*r));
                        }
                        super::Capture::Outer(i) => types.push(self.cx.captured(self.id, *i)),
                    }
                }
                if !self.cx.isolated { self.fx.made.push((*function, types)); }
            }
            Op::Call { callee, receiver, args, results } => {
                for r in receiver.iter().chain(&args.regs) { self.escape(func(*r)); }
                if *results == Results::Open {
                    if let Some(Gives::One(g)) = func(*callee).and_then(|f| self.gives(f)) { self.escape(Some(g)); }
                }
                let types: Vec<Type> = args.regs.iter().map(|&r| st.ty(r)).collect();
                self.call(func(*callee), receiver.map(|r| st.ty(r)), &types);
            }
            Op::TailCall { callee, receiver, args } => {
                for r in receiver.iter().chain(&args.regs) { self.escape(func(*r)); }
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
                    self.give(func(values.regs[0]));
                } else {
                    for r in &values.regs { self.escape(func(*r)); }
                    self.give(None);
                }
                let t = match values.regs.first() { Some(&r) if !values.open => st.ty(r), _ => Type::Any };
                self.fx.result = joined_result(self.cx.m, self.fx.result, t);
            }
            Op::SetGlobal { name: Const::Text(name), src } => {
                let value = func(*src);
                if self.cx.isolated || self.cx.reflects || self.cx.hostile.contains(name) {
                    self.escape(value);
                } else {
                    self.fx.stores.push((name.clone(), value));
                }
            }
            Op::GetCapturedCell { index, .. } => {
                let cell = self.cx.settled.cell(self.id, *index);
                if !self.cx.tired[self.id] { self.fx.variables.extend(cell.map(|c| c.variable)); }
            }
            Op::GetCell { cell, .. } => {
                self.escape(func(*cell));
                let cell = self.cx.settled.cell_register(self.id, *cell);
                if !self.cx.tired[self.id] { self.fx.variables.extend(cell.map(|c| c.variable)); }
            }
            Op::GetGlobal { name: Const::Text(name), .. } => { if !self.fx.reads.contains(name) { self.fx.reads.insert(name.clone()); } }
            _ => {
                let escapes = &mut self.fx.escapes;
                op.visit(&mut |r, written| if !written { if let Some(g) = func(r) { escapes.insert(g); } });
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
            Op::SetCapturedCell { index, src } => (settled.cell(self.id, *index), *src),
            _ => return,
        };
        let Some(cell) = cell.filter(|_| !settled.empties(self.id, pc)) else { return };
        let (m, ty) = (self.cx.m, st.ty(src));
        self.fx.stored.entry(cell.variable).and_modify(|old| *old = join_type(m, *old, ty)).or_insert(ty);
    }

    /// The type of what a cell holds. None when nothing was stored in it yet.
    fn variable(&self, cell: super::settled::Cell) -> Option<Type> {
        if self.cx.tired[self.id] { return Some(Type::Any); }
        match (self.cx.cells[cell.variable], self.fx.stored.get(&cell.variable).copied()) {
            (Some(a), Some(b)) => Some(join_type(self.cx.m, a, b)),
            (a, b) => a.or(b),
        }
    }

    fn call(&mut self, callee: Option<FuncId>, receiver: Option<Type>, args: &[Type]) {
        let Some(g) = callee.filter(|_| !self.cx.isolated) else { return };
        let bound = bind(&self.cx.m.functions[g], receiver, args);
        self.fx.calls.push((g, bound));
    }

    /// The type of the first result of a call of a known function. None when it cannot return yet.
    fn returns(&self, g: FuncId) -> Option<Type> {
        summary_result(&self.cx.m.functions[g], self.cx.summaries[g].result)
    }

    fn refine(&self, st: &mut State, x: Reg, ty: Type) {
        if ty == Type::Any { return; }
        let slot = match st.regs.get(&x) {
            Some(Slot::Value(c)) if const_type(c) == Some(ty) => return,
            Some(Slot::Func(_) | Slot::Class(_)) => return,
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
            _ => {}
        }
        (taken, fell)
    }

    fn field(&self, layout: LayoutId, name: &[u8]) -> Option<Type> {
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
                let slot = self.cx.settled.capture(self.id, *index).map_or_else(|| Slot::Is(self.cx.captured(self.id, *index)), Slot::Func);
                out.push((*dst, slot));
            }
            Op::GetCapturedCell { dst, index } => {
                if let Some(g) = self.cx.settled.capture(self.id, *index) {
                    out.push((*dst, Slot::Func(g)));
                } else if let Some(cell) = self.cx.settled.cell(self.id, *index) {
                    // Reading a hole is an error, so control only continues with something that was stored.
                    let Some(t) = self.variable(cell) else { return false };
                    out.push((*dst, Slot::Is(t)));
                }
            }
            Op::GetCell { dst, cell, unset } => {
                if let Some(g) = self.cx.settled.register(self.id, *cell) {
                    out.push((*dst, Slot::Func(g)));
                } else if let Some(cell) = self.cx.settled.cell_register(self.id, *cell).filter(|c| !(*unset && c.hole)) {
                    let Some(t) = self.variable(cell) else { return false };
                    out.push((*dst, Slot::Is(t)));
                }
            }
            Op::Running { dst } => out.push((*dst, Slot::Func(self.id))),
            Op::GetGlobal { dst, name, .. } => out.extend(self.cx.global(name).map(|g| (*dst, Slot::Func(g)))),
            Op::Binary { dst, op: arith, lhs, rhs, .. } => {
                let y = match rhs { Operand::Reg(r) => st.ty(*r), Operand::Const(c) => const_type(c).unwrap_or(Type::Any) };
                out.push((*dst, Slot::Is(binary_type(rules, *arith, st.ty(*lhs), y))));
            }
            Op::Negate { dst, src } | Op::Increment { dst, src, .. } => out.push((*dst, Slot::Is(unary_type(rules, st.ty(*src))))),
            Op::Invert { dst, src } => {
                if let Some(t) = invert_type(rules, st.ty(*src)) { out.push((*dst, Slot::Is(t))); }
            }
            Op::Truth { dst, .. } | Op::Contains { dst, .. } => out.push((*dst, Slot::Is(Type::Bool))),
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
            Op::Delete { existed, .. } => out.push((*existed, Slot::Is(Type::Bool))),
            Op::Next { has, .. } | Op::NextAsync { has, .. } => out.push((*has, Slot::Is(Type::Bool))),
            Op::CloseIterator { result: Some((_, called)), .. } => out.push((*called, Slot::Is(Type::Bool))),
            Op::GetField { dst, on, name: Const::Text(name), .. } => {
                if let Type::Object(l) = st.ty(*on) {
                    out.extend(self.field(l, name).map(|t| (*dst, Slot::Is(t))));
                }
            }
            Op::NewObject { dst, proto, .. } => {
                if let Some(Slot::Class(l)) = st.regs.get(proto) { out.push((*dst, Slot::Is(Type::Object(*l)))); }
            }
            Op::Construct { dst, class, .. } if !rules.has(Rules::CONSTRUCTOR_RESULT) => {
                if let Some(Slot::Class(l)) = st.regs.get(class) { out.push((*dst, Slot::Is(Type::Object(*l)))); }
            }
            Op::Library { dst, id, args } => match id {
                Intrinsic::Length => out.push((*dst, Slot::Is(count))),
                Intrinsic::ToKey if args.len() == 1 && is_key(st.ty(args[0])) => out.push((*dst, Slot::Is(st.ty(args[0])))),
                Intrinsic::TagOf if args.len() == 1 => {
                    out.push((*dst, Slot::Is(count)));
                    if args[0] != *dst { tests.push((*dst, Test::Tag(args[0]))); }
                }
                _ => {}
            },
            Op::ForPrep { at, .. } | Op::ForLoop { at, .. } => {
                let types = [*at, at + 1, at + 2].map(|r| st.regs.get(&r).map(Slot::ty));
                if let Some(t) = counter_type(types) { out.extend((*at..at + 3).map(|r| (r, Slot::Is(t)))); }
            }
            Op::Call { callee, args: _, results, .. } => {
                let known = match st.regs.get(callee) { Some(Slot::Func(g)) if !self.cx.isolated => Some(*g), _ => None };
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
