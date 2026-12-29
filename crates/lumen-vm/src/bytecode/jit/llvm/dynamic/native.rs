//! Ordinary calls to primitive intrinsics. The shared helper already
//! checked the callee tag. The full word identity (including method flags)
//! and actual argument tags are checked here, after the property lookup.
use super::bits;
use super::program::{Build, Refs};
use super::regions::load_length;
use super::twin::{Kind, Regs};
use crate::aot_abi::{self, dynamic::{self as abi, Intrinsic, Rules}};
use crate::bytecode::{jit::{emit, translate::math_inline}, ArithOp, MathOp};
use crate::ir::{self, Const, Global, Op};
use lumen_codegen::{BinaryOp as Bin, Block, ConvOp, FloatCC, FuncRef, FunctionBuilder, IntCC, MemKind, Signature, Type, UnaryOp, Value};
use lumen_llvm::{Import, Unwind};
use std::collections::{BTreeMap, BTreeSet};

// Separate from the program's service and host import ranges.
const MATH: u32 = (1 << 25) + 0x3000;
const BUILTIN: u32 = (1 << 27) + 0x35_0000;
/// The helpers that move the arguments come after those that copy them.
const HANDS: u32 = 16;
const MAX_FLOATS: usize = super::direct::ARGS as usize;

/// The one-argument form must have exactly the semantics of the target
/// export in src/math.rs. The compiler does not link that target library.
struct Unary {
    id: Intrinsic,
    symbol: &'static str,
    excluded: Rules,
    #[cfg(all(test, feature = "aot-number-math"))]
    target: extern "C" fn(f64) -> f64,
}

macro_rules! wrappers {
    ($($skip:expr => { $($id:ident: $name:ident),+ $(,)? }),+ $(,)?) => {
        const WRAPPERS: &[Unary] = &[$($(Unary {
            id: Intrinsic::$id,
            symbol: concat!("lumen_math_", stringify!($name)),
            excluded: $skip,
            #[cfg(all(test, feature = "aot-number-math"))]
            target: crate::math::$name,
        },)+)+];
    };
}

wrappers! {
    Rules::MATH_DOMAIN_ERRORS => {
        Sin: sin, Cos: cos, Sqrt: sqrt, Tan: tan, Asin: asin, Acos: acos, Atan: atan,
        Sinh: sinh, Cosh: cosh, Tanh: tanh, Asinh: asinh, Acosh: acosh, Atanh: atanh,
        Exp: exp, Expm1: expm1, Cbrt: cbrt, Log: log, Log2: log2, Log10: log10, Log1p: log1p,
    },
    Rules::INTEGRAL_ROUNDING => { Round: round_half_up, RoundAway: round, RoundEven: roundeven },
    Rules(0) => { Sign: sign },
}

pub(super) fn unary(id: Intrinsic, rules: Rules) -> bool {
    WRAPPERS.iter().any(|w| w.id == id && !rules.has(w.excluded))
}

fn unary_signature() -> Signature { Signature::new(vec![Type::F64], vec![Type::F64]) }

pub(super) fn import_unary(
    build: &mut Build<'_>, b: &mut FunctionBuilder<'_>, refs: &mut Refs, id: Intrinsic,
) -> Result<FuncRef, String> {
    let w = WRAPPERS.iter().find(|w| w.id == id).ok_or("unknown unary math function")?;
    import_math(build, b, refs, MATH + id as u32, w.symbol, unary_signature())
}

fn import_math(
    build: &mut Build<'_>, b: &mut FunctionBuilder<'_>, refs: &mut Refs, key: u32, symbol: &'static str, sig: Signature,
) -> Result<FuncRef, String> {
    build.reference(b, refs, key, sig, |build, sig| {
        // Rust extern "C" wrappers have no callbacks and cannot unwind into the caller.
        build.module.import(key, symbol, sig.clone(), Import { unwind: Unwind::Never, ..Default::default() })
    })
}

const PAIRS: [Intrinsic; 4] = [Intrinsic::Pow, Intrinsic::Atan2, Intrinsic::Hypot, Intrinsic::Fmod];

/// The power operator only shares a wrapper with the library when both
/// apply the same rule for an infinite exponent and base of magnitude one.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Pair { Pow, IndefinitePow, Atan2, Hypot, Fmod, ScaledHypot }

impl Pair {
    pub(super) fn power(rules: Rules) -> Self {
        if rules.has(Rules::INDEFINITE_POWER) { Self::IndefinitePow } else { Self::Pow }
    }

    /// The function that the operator `op` of two doubles needs, if it has no instruction.
    pub(super) fn operator(op: ArithOp, rules: Rules) -> Option<Self> {
        match op {
            ArithOp::Pow => Some(Self::power(rules)),
            ArithOp::Mod if !(rules.has(Rules::FLOOR_MOD) && rules.has(Rules::DOUBLE_NUMBERS)) => Some(Self::Fmod),
            _ => None,
        }
    }

    pub(super) fn intrinsic(id: Intrinsic, rules: Rules) -> Option<Self> {
        if rules.has(Rules::MATH_DOMAIN_ERRORS) { return None; }
        Some(match id {
            Intrinsic::Pow => Self::power(rules),
            Intrinsic::Atan2 => Self::Atan2,
            Intrinsic::Hypot if rules.has(Rules::SCALED_HYPOT) => Self::ScaledHypot,
            Intrinsic::Hypot => Self::Hypot,
            Intrinsic::Fmod => Self::Fmod,
            _ => return None,
        })
    }

    fn key(self) -> u32 { MATH + 0x1000 + self as u32 }

    pub(super) fn import(self, build: &mut Build<'_>, b: &mut FunctionBuilder<'_>, refs: &mut Refs) -> Result<FuncRef, String> {
        let symbol = match self {
            Self::Pow => "lumen_math_pow",
            Self::IndefinitePow => "lumen_math_pow_indefinite",
            Self::Atan2 => "lumen_math_atan2",
            Self::Hypot => "lumen_math_hypot",
            Self::ScaledHypot => "lumen_math_hypot_scaled",
            Self::Fmod => "lumen_math_fmod",
        };
        import_math(build, b, refs, self.key(), symbol, Signature::new(vec![Type::F64; 2], vec![Type::F64]))
    }

    pub(super) fn call(self, b: &mut FunctionBuilder<'_>, target: FuncRef, x: Value, y: Value) -> Value {
        let x = if self == Self::Hypot {
            // The library accumulates from zero, including signed zeros
            // and exceptional inputs. Preserve the same order of operations.
            let zero = b.f64const(0.0);
            b.call_fn(target, &[zero, x])[0]
        } else { x };
        b.call_fn(target, &[x, y])[0]
    }

}

/// Scan once per module, independently of call arity and ownership.
/// A named use justifies emitting a candidate, never skipping an identity
/// check. Computed names still have the ordinary native call path.
pub(super) struct Uses<'m> {
    globals: &'m [(String, Global)],
    names: BTreeSet<&'m [u8]>,
    literals: BTreeSet<u32>,
}

impl<'m> Uses<'m> {
    pub(super) fn of(m: &'m ir::Module) -> Self {
        let mut names = BTreeSet::new();
        let mut literals = BTreeSet::new();
        for f in &m.functions {
            let mut origins: BTreeMap<ir::Reg, &[u8]> = BTreeMap::new();
            for (pc, inst) in f.code.iter().enumerate() {
                // Only an emission hint. A same-named member of another
                // library should not pull a math wrapper into the object.
                let origin = match &inst.op {
                    Op::GetGlobal { dst, name: Const::Text(n), .. } => {
                        names.insert(n.as_slice());
                        Some((*dst, n.as_slice()))
                    }
                    Op::Copy { dst, src } => origins.get(src).copied().map(|n| (*dst, n)),
                    Op::GetField { name: Const::Text(n), on, called: true, .. } if cfg!(target_pointer_width = "64")
                        && !m.rules_at(f, pc).has(Rules::FIELD_ROLES) && origins.contains_key(on) => {
                        if let Some(id) = super::twin::namespace(m, origins[on])
                            .and_then(|root| super::twin::member(m, f, pc, root, n)) {
                            literals.insert(id as u32);
                        }
                        None
                    }
                    Op::GetField { name: Const::Text(n), .. } | Op::Method { name: Const::Text(n), .. } => {
                        names.insert(n.as_slice());
                        None
                    }
                    Op::Const { value: Const::Native(id), .. } => { literals.insert(*id as u32); None }
                    _ => None,
                };
                if !origins.is_empty() {
                    inst.op.visit(&mut |r, writes| if writes { origins.remove(&r); });
                }
                origins.extend(origin);
            }
        }
        Self { globals: &m.library.globals, names, literals }
    }

    pub(super) fn has(&self, id: Intrinsic) -> bool {
        self.literals.contains(&(id as u32))
            || Global::any_intrinsic(self.globals, |name, i| i == id && self.names.contains(name.as_bytes()))
    }

    fn unary(&self, sets: &[Rules]) -> Vec<Intrinsic> {
        WRAPPERS.iter().filter(|w| sets.iter().all(|rules| !rules.has(w.excluded)) && self.has(w.id))
            .map(|w| w.id).collect()
    }
}

/// Only an unambiguous method of the declared receiver. Property reads
/// can run code. A missing method can consult the extension table.
pub(super) fn declared_method(m: &ir::Module, receiver: u8, name: &Const) -> Option<Intrinsic> {
    let Const::Text(key) = name else { return None };
    let matches = |&(kind, ref n, _): &(u8, String, Intrinsic)| kind == receiver && n.as_bytes() == key;
    let mut methods = m.library.methods.iter().filter(|item| matches(item));
    let id = methods.next()?.2;
    (methods.next().is_none() && !m.library.properties.iter().any(matches)).then_some(id)
}

/// Check the complete callable, including the receiver convention.
/// An extended host word with a matching low id is a different target.
pub(super) fn exact_native(b: &mut FunctionBuilder<'_>, tag: Value, bits: Value, id: u64) -> Value {
    let native = b.iconst(Type::I32, i64::from(abi::NATIVE));
    let expected = b.iconst(Type::I64, id as i64);
    let callable = b.icmp(IntCC::Eq, tag, native);
    let same = b.icmp(IntCC::Eq, bits, expected);
    b.binary(Bin::Band, callable, same)
}

fn push_rules(sets: &[Rules]) -> Option<Rules> {
    let rules = *sets.first()?;
    sets.iter().all(|r| !r.has(Rules::NIL_REMOVES) && !r.has(Rules::FIELD_ROLES)
        && r.has(Rules::NIL_MUTATORS) == rules.has(Rules::NIL_MUTATORS)
        && r.has(Rules::DOUBLE_NUMBERS) == rules.has(Rules::DOUBLE_NUMBERS)).then_some(rules)
}

/// The receiver flag and the number of results of the call operand `c`, without the name of the
/// callee it can carry above them.
fn convention(b: &mut FunctionBuilder<'_>, c: Value) -> Value {
    let mask = b.iconst(Type::I32, (1 << abi::SITE_SHIFT) - 1);
    b.binary(Bin::Band, c, mask)
}

/// The caller proved the native tag and that there is no argument. The last element moves out of a
/// list whose elements compiled code may change. A hole stays for the runtime.
fn list_pop(b: &mut FunctionBuilder<'_>, callee: Value, c: Value) {
    use super::body::{borrowed, words};
    use std::mem::offset_of;
    let slow = b.create_block();
    let single = b.iconst(Type::I32, i64::from(abi::RECEIVER | 2));
    let given = convention(b, c);
    let take_result = b.icmp(IntCC::Eq, given, single);
    let bits = b.load(MemKind::I64, callee, abi::BITS_OFFSET as i32);
    let id = b.iconst(Type::I64, (abi::NATIVE_METHOD | Intrinsic::ListPop as u64) as i64);
    let pop = b.icmp(IntCC::Eq, bits, id);
    let allowed = b.binary(Bin::Band, take_result, pop);
    b.guard(allowed, slow);
    let stride = b.iconst(Type::I64, i64::from(abi::WORD_BYTES));
    let on = b.binary(Bin::Isub, callee, stride);
    let view = borrowed::view(b, on, slow);
    let (storage, n, current) = borrowed::list_bounds(b, view, slow);
    let zero = b.iconst(Type::I64, 0);
    let some = b.icmp(IntCC::Ne, n, zero);
    let ok = b.binary(Bin::Band, current, some);
    b.guard(ok, slow);
    let one = b.iconst(Type::I64, 1);
    let last = b.binary(Bin::Isub, n, one);
    let src = words::element_at(b, view, last);
    borrowed::present(b, src, slow);
    // The element gives its owner to the register, which holds the native function until then.
    let head = b.load(MemKind::I64, src, abi::TAG_OFFSET as i32);
    let bits = b.load(MemKind::I64, src, abi::BITS_OFFSET as i32);
    b.store(MemKind::I64, storage, last, abi::LIST_LENGTH_OFFSET);
    let bound = b.convert(ConvOp::Wrap, Type::I32, last);
    b.store(MemKind::I32, view, bound, offset_of!(abi::Direct, readable) as i32);
    b.store(MemKind::I32, view, bound, offset_of!(abi::Direct, writable) as i32);
    let count = b.convert(ConvOp::Wrap, Type::I32, n);
    b.store(MemKind::I32, view, count, offset_of!(abi::Direct, count) as i32);
    b.store(MemKind::I64, callee, head, abi::TAG_OFFSET as i32);
    b.store(MemKind::I64, callee, bits, abi::BITS_OFFSET as i32);
    let ok = b.iconst(Type::I32, i64::from(aot_abi::OK));
    b.ret(&[ok]);
    b.switch_to_block(slow);
}

/// The caller proved the native tag. Match the method bits, actual
/// receiver, result policy and permission to append. Capacity and size
/// come from the current allocation, including after a reallocation.
fn list_push(b: &mut FunctionBuilder<'_>, callee: Value, c: Value, tag: Value, rules: Rules) {
    use super::body::{borrowed, words};
    use crate::bytecode::jit::emit;
    let slow = b.create_block();
    let c = convention(b, c);
    let ignore = b.iconst(Type::I32, i64::from(abi::RECEIVER | 1));
    let single = b.iconst(Type::I32, i64::from(abi::RECEIVER | 2));
    let drop_result = b.icmp(IntCC::Eq, c, ignore);
    let take_result = b.icmp(IntCC::Eq, c, single);
    let fixed = b.binary(Bin::Bor, drop_result, take_result);
    let bits = b.load(MemKind::I64, callee, abi::BITS_OFFSET as i32);
    let id = b.iconst(Type::I64, (abi::NATIVE_METHOD | Intrinsic::ListPush as u64) as i64);
    let push = b.icmp(IntCC::Eq, bits, id);
    let hole = b.iconst(Type::I32, i64::from(abi::HOLE));
    let given = b.icmp(IntCC::Ne, tag, hole);
    let allowed = emit::all(b, &[push, fixed, given]);
    b.guard(allowed, slow);
    let stride = b.iconst(Type::I64, i64::from(abi::WORD_BYTES));
    let on = b.binary(Bin::Isub, callee, stride);
    let view = borrowed::view(b, on, slow);
    let (storage, n, current) = borrowed::list_bounds(b, view, slow);
    let zero = b.iconst(Type::I64, 0);
    let cap = borrowed::list_room(b, storage);
    let reserved = b.icmp(IntCC::Ult, n, cap);
    let limit = b.iconst(Type::I64, i64::from(u32::MAX - 1));
    let fits = b.icmp(IntCC::Ult, n, limit);
    let ok = emit::all(b, &[current, reserved, fits]);
    b.guard(ok, slow);
    let position = b.iconst(Type::I64, i64::from(abi::LIST_LENGTH_OFFSET));
    let length = b.binary(Bin::Iadd, storage, position);
    let src = b.binary(Bin::Iadd, callee, stride);
    let next = words::append_word(b, view, n, length, src, tag);
    let (skip, put) = (b.create_block(), b.create_block());
    b.brif(drop_result, skip, &[], put, &[]);
    b.switch_to_block(skip);
    let ok = b.iconst(Type::I32, i64::from(aot_abi::OK));
    b.ret(&[ok]);
    b.switch_to_block(put);
    let (tag, bits) = if rules.has(Rules::NIL_MUTATORS) { (abi::NIL, zero) }
        else if rules.has(Rules::DOUBLE_NUMBERS) {
            let count = b.convert(ConvOp::FromSint, Type::F64, next);
            (abi::NUM, b.convert(ConvOp::Bitcast, Type::I64, count))
        } else { (abi::INT, next) };
    let result = b.iconst(Type::I32, i64::from(tag));
    store_result(b, callee, result, bits);
    b.switch_to_block(slow);
}

/// The methods of the maps and sets of the program that [`super::program::Host::EntryMethod`] runs
/// with `count` arguments.
fn entry_methods(methods: &[(u8, String, Intrinsic)], count: usize) -> Vec<Intrinsic> {
    use Intrinsic as I;
    let known: &[I] = match count {
        1 => &[I::MapGet, I::MapHas, I::SetAdd, I::MapDelete],
        2 => &[I::MapSet],
        _ => &[],
    };
    known.iter().copied()
        .filter(|id| methods.iter().any(|(kind, _, m)| matches!(*kind, abi::ON_MAP | abi::ON_SET) && m == id)).collect()
}

/// The caller proved the native tag. One of the methods `ids` runs through `f`, without the general
/// call, unless that gives it back undone.
fn entry_method(b: &mut FunctionBuilder<'_>, f: FuncRef, ids: &[Intrinsic], ctx: Value, callee: Value, c: Value) {
    let [run, slow] = std::array::from_fn(|_| b.create_block());
    let bits = b.load(MemKind::I64, callee, abi::BITS_OFFSET as i32);
    for &id in ids {
        let expected = b.iconst(Type::I64, (abi::NATIVE_METHOD | id as u64) as i64);
        let same = b.icmp(IntCC::Eq, bits, expected);
        let next = b.create_block();
        b.brif(same, run, &[], next, &[]);
        b.switch_to_block(next);
    }
    b.jump(slow, &[]);
    b.switch_to_block(run);
    let c = convention(b, c);
    let ran = b.call_fn(f, &[ctx, callee, c])[0];
    let zero = b.iconst(Type::I32, 0);
    let ran = b.icmp(IntCC::Ne, ran, zero);
    b.guard(ran, slow);
    let ok = b.iconst(Type::I32, i64::from(aot_abi::OK));
    b.ret(&[ok]);
    b.switch_to_block(slow);
}

/// The shared call stub can serve several rule sets. Once the receiver
/// and exact nonnegative index have passed the guards, only the unit
/// representation and output tag matter. Write strictness is unrelated.
pub(super) fn text_unit_rules(sets: &[Rules]) -> Option<Rules> {
    let &first = sets.first()?;
    sets.iter().all(|r| r.index() == aot_abi::ZERO_BASED && r.units() == first.units()
        && r.has(Rules::DOUBLE_NUMBERS) == first.has(Rules::DOUBLE_NUMBERS)).then_some(first)
}

/// A single unit at a zero-based index in flat text. An ASCII hint on
/// a view only describes its root's bytes in that range. Never address a
/// view or lazy concatenation as if it owned inline bytes.
fn text_unit(b: &mut FunctionBuilder<'_>, callee: Value, c: Value, index_tag: Value, rules: Rules) {
    let slow = b.create_block();
    let c = convention(b, c);
    let want = b.iconst(Type::I32, i64::from(abi::RECEIVER | 2));
    let single = b.icmp(IntCC::Eq, c, want);
    let id = b.load(MemKind::I64, callee, abi::BITS_OFFSET as i32);
    let expected = b.iconst(Type::I64, (Intrinsic::TextUnitAt as u64 | abi::NATIVE_METHOD) as i64);
    let method = b.icmp(IntCC::Eq, id, expected);
    let valid = b.binary(Bin::Band, single, method);
    b.guard(valid, slow);
    let raw = b.load(MemKind::I64, callee, (abi::WORD_BYTES + abi::BITS_OFFSET) as i32);
    let pos = super::body::word_index(b, index_tag, raw, slow);
    let step = b.iconst(Type::I64, i64::from(abi::WORD_BYTES));
    let receiver = b.binary(Bin::Isub, callee, step);
    let unit = checked_unit(b, receiver, pos, rules, slow);
    let (tag, bits) = if rules.has(Rules::DOUBLE_NUMBERS) {
        let n = b.convert(ConvOp::FromUint, Type::F64, unit);
        (abi::NUM, b.convert(ConvOp::Bitcast, Type::I64, n))
    } else { (abi::INT, unit) };
    let tag = b.iconst(Type::I32, i64::from(tag));
    store_result(b, callee, tag, bits);
    b.switch_to_block(slow);
}

/// The caller checks the exact method, receiver convention and index
/// representation. Leave the original words intact on every miss.
pub(super) fn checked_unit(
    b: &mut FunctionBuilder<'_>, receiver: Value, pos: Value, rules: Rules, slow: Block,
) -> Value {
    let head = b.load(MemKind::I64, receiver, abi::TAG_OFFSET as i32);
    let buffer = b.load(MemKind::I64, receiver, abi::BITS_OFFSET as i32);
    word_unit(b, (head, buffer), pos, rules, slow)
}

/// [`checked_unit`] for the two halves of the word of the receiver.
pub(super) fn word_unit(
    b: &mut FunctionBuilder<'_>, (head, buffer): (Value, Value), pos: Value, rules: Rules, slow: Block,
) -> Value {
    use crate::string::{ASCII_HINT, CAP_OFFSET, CONS, DATA_OFFSET, LEN_OFFSET, VIEW};
    let tag = b.convert(ConvOp::Wrap, Type::I32, head);
    let [inline, long, done] = std::array::from_fn(|_| b.create_block());
    let unit = b.append_block_param(done, Type::I64);
    let short = b.iconst(Type::I32, i64::from(abi::SHORT));
    let immediate = b.icmp(IntCC::Eq, tag, short);
    b.brif(immediate, inline, &[], long, &[]);
    b.switch_to_block(inline);
    // The high byte gives the mode and length. All preceding bytes must
    // be ASCII outside byte mode, or byte and unit offsets can differ.
    let top = b.iconst(Type::I64, 56);
    let header = b.binary(Bin::Ushr, buffer, top);
    let mask = b.iconst(Type::I64, 15);
    let len = b.binary(Bin::Band, header, mask);
    let mode = b.binary(Bin::Isub, header, len);
    let required = b.iconst(Type::I64, i64::from(rules.units() << 4));
    let same = b.icmp(IntCC::Eq, mode, required);
    let limit = b.iconst(Type::I64, abi::SHORT_BYTES as i64);
    let fits = b.icmp(IntCC::Ule, len, limit);
    let inside = b.icmp(IntCC::Ult, pos, len);
    let mut valid = b.binary(Bin::Band, same, fits);
    valid = b.binary(Bin::Band, valid, inside);
    if rules.units() != aot_abi::BYTES {
        let high = b.iconst(Type::I64, 0x0080_8080_8080_8080);
        let non_ascii = b.binary(Bin::Band, buffer, high);
        let zero = b.iconst(Type::I64, 0);
        let ascii = b.icmp(IntCC::Eq, non_ascii, zero);
        valid = b.binary(Bin::Band, valid, ascii);
    }
    b.guard(valid, slow);
    let width = b.iconst(Type::I64, 8);
    let shift = b.binary(Bin::Imul, pos, width);
    let shifted = b.binary(Bin::Ushr, buffer, shift);
    let mask = b.iconst(Type::I64, 255);
    let byte = b.binary(Bin::Band, shifted, mask);
    b.jump(done, &[byte]);
    b.switch_to_block(long);
    let text = b.iconst(Type::I32, i64::from(abi::TEXT));
    let counted = b.icmp(IntCC::Eq, tag, text);
    let half = b.iconst(Type::I64, 32);
    let aux = b.binary(Bin::Ushr, head, half);
    let aux = b.convert(ConvOp::Wrap, Type::I32, aux);
    let mask = b.iconst(Type::I32, i64::from(abi::TEXT_MODE | abi::TEXT_SYMBOL));
    let mode = b.binary(Bin::Band, aux, mask);
    let units = b.iconst(Type::I32, i64::from(rules.units()));
    let ordinary = b.icmp(IntCC::Eq, mode, units);
    let valid = b.binary(Bin::Band, counted, ordinary);
    b.guard(valid, slow);

    let len = load_length(b, MemKind::I64U32, buffer, LEN_OFFSET as i32);
    let inside = b.icmp(IntCC::Ult, pos, len);
    let cap = b.load(MemKind::I32, buffer, CAP_OFFSET as i32);
    let needed = if rules.units() == aot_abi::BYTES { 0 } else { ASCII_HINT };
    let flags = b.iconst(Type::I32, i64::from((VIEW | CONS | needed) as i32));
    let kind = b.binary(Bin::Band, cap, flags);
    let flat = b.iconst(Type::I32, i64::from(needed as i32));
    let direct = b.icmp(IntCC::Eq, kind, flat);
    let valid = b.binary(Bin::Band, inside, direct);
    b.guard(valid, slow);
    let at = b.binary(Bin::Iadd, buffer, pos);
    let byte = b.load(MemKind::I64U8, at, DATA_OFFSET as i32);
    b.jump(done, &[byte]);
    b.switch_to_block(done);
    unit
}

/// Whether [`lower`] runs a method of this name itself for some receiver, so that a call of it goes
/// to [`helper`] first.
pub(super) fn leads(m: &ir::Module, name: &[u8]) -> bool {
    m.library.methods.iter().any(|(_, n, id)| matches!(id, Intrinsic::ListPush | Intrinsic::ListPop | Intrinsic::TextUnitAt) && n.as_bytes() == name)
}

/// The helper for calls with a receiver and `count` arguments whose callee is likely a built-in. It
/// does what [`super::direct::helper`] does, which it leaves every other callee to, but
/// keeps the operations of [`lower`] apart from the entry of a closure, which needs many registers.
pub(super) fn helper(
    build: &mut Build<'_>, b: &mut FunctionBuilder<'_>, refs: &mut Refs, count: u32, hands: bool,
) -> Result<FuncRef, String> {
    let id = BUILTIN + count + if hands { HANDS } else { 0 };
    build.reference(b, refs, id, super::direct::signature(), |build, _| define(build, count, hands, id))
}

fn define(build: &mut Build<'_>, count: u32, hands: bool, id: u32) -> Result<(), String> {
    let name = format!("builtin_call_{count}{}", if hands { "_moved" } else { "" });
    let mut f = lumen_codegen::Function::new(&name, super::direct::signature());
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    let p = b.block_params(entry).to_vec();
    let (ctx, regs, a, c, site) = (p[0], p[1], p[2], p[3], p[4]);
    let mut refs = Refs::new();
    let native = build.service(&mut b, &mut refs, abi::Service::CallNative)?;
    let direct = super::direct::helper(build, &mut b, &mut refs, count, hands, super::direct::Receiver::Copied)?;
    let word = b.iconst(Type::I64, i64::from(abi::WORD_BYTES));
    let wide = b.convert(ConvOp::Uext, Type::I64, a);
    let skip = b.binary(Bin::Imul, wide, word);
    let callee = b.binary(Bin::Iadd, regs, skip);
    let tag = b.load(MemKind::I32, callee, abi::TAG_OFFSET as i32);
    let expected = b.iconst(Type::I32, i64::from(abi::NATIVE));
    let is_native = b.icmp(IntCC::Eq, tag, expected);
    let (builtin, other) = (b.create_block(), b.create_block());
    b.brif(is_native, builtin, &[], other, &[]);
    b.switch_to_block(other);
    let status = b.call_fn(direct, &[ctx, regs, a, c, site])[0];
    b.ret(&[status]);
    b.switch_to_block(builtin);
    let tags: Vec<Value> = (1..=count)
        .map(|i| b.load(MemKind::I32, callee, (i * abi::WORD_BYTES + abi::TAG_OFFSET) as i32)).collect();
    lower(build, &mut b, &mut refs, ctx, callee, c, &tags, true)?;
    let operands = b.iconst(Type::I32, i64::from(count + 1));
    let status = b.call_fn(native, &[ctx, regs, a, operands, c, site])[0];
    b.ret(&[status]);
    b.finish();
    build.module.define_local(id, &f, &[0, 1], &[], 0, true)
}

pub(super) fn lower(
    build: &mut Build<'_>, b: &mut FunctionBuilder<'_>, refs: &mut Refs, ctx: Value, callee: Value, c: Value, tags: &[Value],
    receives: bool,
) -> Result<(), String> {
    if receives && tags.is_empty()
        && build.ir.library.methods.iter().any(|&(kind, _, id)| kind == abi::ON_LIST && id == Intrinsic::ListPop) {
        list_pop(b, callee, c);
    }
    if let (true, [tag], Some(rules)) = (receives, tags, push_rules(&build.sets)) {
        if build.ir.library.methods.iter().any(|&(kind, _, id)| kind == abi::ON_LIST && id == Intrinsic::ListPush) {
            list_push(b, callee, c, *tag, rules);
        }
    }
    if let (true, [tag], Some(rules)) = (receives, tags, text_unit_rules(&build.sets)) {
        if build.ir.library.methods.iter().any(|&(kind, _, id)| kind == abi::ON_TEXT && id == Intrinsic::TextUnitAt) {
            text_unit(b, callee, c, *tag, rules);
        }
    }
    if receives {
        let ids = entry_methods(&build.ir.library.methods, tags.len());
        if !ids.is_empty() {
            let f = build.host(b, refs, super::program::Host::EntryMethod)?;
            entry_method(b, f, &ids, ctx, callee, c);
        }
    }
    let mut imports = Vec::new();
    if tags.len() == 1 {
        for id in build.uses.unary(&build.sets) {
            imports.push((id, import_unary(build, b, refs, id)?));
        }
    }
    if tags.len() == 2 {
        for id in PAIRS {
            if !build.uses.has(id) { continue; }
            let Some(op) = build.sets.first().and_then(|&r| Pair::intrinsic(id, r)) else { continue };
            if build.sets.iter().all(|&r| Pair::intrinsic(id, r) == Some(op)) {
                imports.push((id, op.import(build, b, refs)?));
            }
        }
    }
    emit(b, callee, c, tags, &build.uses, &build.sets, &imports);
    Ok(())
}

fn emit(
    b: &mut FunctionBuilder<'_>, callee: Value, c: Value, tags: &[Value], uses: &Uses<'_>, sets: &[Rules],
    imports: &[(Intrinsic, FuncRef)],
) {
    use Intrinsic as I;
    let choices: &[Intrinsic] = match tags.len() {
        1 => &[I::Floor, I::IsInteger, I::Abs, I::Ceil, I::Truncate, I::IsFinite, I::IsNan, I::Min, I::Max],
        2 => &[I::MultiplyInt32, I::Min, I::Max, I::BigAsUintN],
        3.. => &[I::Min, I::Max],
        _ => return,
    };
    let mut ids = choices.iter().copied().filter(|&id| {
        sets.iter().all(|rules| allowed(id, *rules)) && uses.has(id)
    }).map(|id| (id, None)).chain(imports.iter().map(|&(id, f)| (id, Some(f)))).peekable();
    if ids.peek().is_none() { return; }
    // Only the single-result form. No open result pack, receiver argument,
    // implicit conversion, reference release or suspension on a hit.
    let slow = b.create_block();
    let mask = b.iconst(Type::I32, i64::from(abi::RECEIVER - 1));
    let want = b.binary(Bin::Band, c, mask);
    let two = b.iconst(Type::I32, 2);
    let one_result = b.icmp(IntCC::Eq, want, two);
    b.guard(one_result, slow);
    let id = b.load(MemKind::I64, callee, abi::BITS_OFFSET as i32);
    let done = b.create_block();
    let tag = b.append_block_param(done, Type::I32);
    let bits = b.append_block_param(done, Type::I64);
    for (intrinsic, wrapper) in ids {
        let expected = b.iconst(Type::I64, intrinsic as u32 as i64);
        let same = b.icmp(IntCC::Eq, id, expected);
        let (yes, next) = (b.create_block(), b.create_block());
        b.brif(same, yes, &[], next, &[]);
        b.switch_to_block(yes);
        // DOUBLE_NUMBERS is a module-wide data rule.
        let rules = sets.first().copied().unwrap_or_default();
        let (tag, result) = compute(b, intrinsic, callee, tags, slow, wrapper, rules);
        let t = b.iconst(Type::I32, i64::from(tag));
        b.jump(done, &[t, result]);
        b.switch_to_block(next);
    }
    b.jump(slow, &[]);
    b.switch_to_block(done);
    store_result(b, callee, tag, bits);
    b.switch_to_block(slow);
}

/// Verify the retained object and its entire call-hook lookup. The
/// caller has checked REF. A regular function record has spare zero.
pub(super) fn conversion_hook(b: &mut FunctionBuilder<'_>, stack: Value, record: Value, bits: Value, miss: Block) -> Value {
    use std::mem::offset_of;
    let function = b.load(MemKind::I64, record, offset_of!(abi::Site, function) as i32);
    let zero = b.iconst(Type::I64, 0);
    let retained = b.icmp(IntCC::Eq, function, zero);
    b.guard(retained, miss);
    let held = b.load(MemKind::I64, record, offset_of!(abi::Site, body) as i32);
    let same = b.icmp(IntCC::Eq, held, bits);
    b.guard(same, miss);
    let changes = b.load(MemKind::I64, stack, offset_of!(abi::CallStack, changes) as i32);
    let now = b.load(MemKind::I32, changes, 0);
    let then = b.load(MemKind::I32, record, offset_of!(abi::Site, size) as i32);
    let current = b.icmp(IntCC::Eq, now, then);
    b.guard(current, miss);
    b.load(MemKind::I32, record, offset_of!(abi::Site, spare) as i32)
}

/// Convert a number, boolean or null without coercion or effects.
pub(super) fn number_bits(b: &mut FunctionBuilder<'_>, id: Value, arg: Value, input: Value, miss: Block) -> Value {
    let [a, d] = [Intrinsic::ToNumber, Intrinsic::NumberOf].map(|i| {
        let expected = b.iconst(Type::I32, i as i64);
        b.icmp(IntCC::Eq, id, expected)
    });
    let convert = b.binary(Bin::Bor, a, d);
    let [num, flag, null] = [abi::NUM, abi::BOOL, abi::NULL].map(|t| b.iconst(Type::I32, i64::from(t)));
    let real = b.icmp(IntCC::Eq, arg, num);
    let boolean = b.icmp(IntCC::Eq, arg, flag);
    let empty = b.icmp(IntCC::Eq, arg, null);
    let plain = b.binary(Bin::Bor, boolean, empty);
    let supported = b.binary(Bin::Bor, plain, real);
    let exact = b.binary(Bin::Band, convert, supported);
    b.guard(exact, miss);
    let zero = b.iconst(Type::I64, 0);
    let one = b.iconst(Type::I64, 1.0f64.to_bits() as i64);
    let yes = b.icmp(IntCC::Ne, input, zero);
    let set = b.binary(Bin::Band, boolean, yes);
    let number = b.select(set, one, zero);
    b.select(real, input, number)
}

/// A numeric representation with its own conversion policy can take
/// over when the input or target is not a primitive Number conversion.
pub(super) type Conversion = fn(&mut FunctionBuilder<'_>, Value, Value, Value, Block) -> (Value, Value);

/// The call hook is mutable. Check the current identity and all tables
/// involved in lookup before inspecting the argument. Commit once.
pub(super) fn convert_call(
    b: &mut FunctionBuilder<'_>, stack: Value, record: Value, callee: Value, bits: Value, c: Value,
    arg: Value, numbers: bool, extension: Option<Conversion>, miss: Block,
) {
    let mask = b.iconst(Type::I32, i64::from(abi::RECEIVER - 1));
    let want = b.binary(Bin::Band, c, mask);
    let two = b.iconst(Type::I32, 2);
    let single = b.icmp(IntCC::Eq, want, two);
    b.guard(single, miss);
    let id = conversion_hook(b, stack, record, bits, miss);
    let input = b.load(MemKind::I64, callee, (abi::WORD_BYTES + abi::BITS_OFFSET) as i32);
    let done = b.create_block();
    let tag = b.append_block_param(done, Type::I32);
    let value = b.append_block_param(done, Type::I64);
    if numbers {
        let other = b.create_block();
        let result = number_bits(b, id, arg, input, other);
        let num = b.iconst(Type::I32, i64::from(abi::NUM));
        b.jump(done, &[num, result]);
        b.switch_to_block(other);
    }
    if let Some(other) = extension {
        let (kind, result) = other(b, id, arg, input, miss);
        b.jump(done, &[kind, result]);
    } else {
        b.jump(miss, &[]);
    }
    b.switch_to_block(done);
    super::direct::drop_shared(b, bits, miss);
    store_result(b, callee, tag, value);
}

fn store_result(b: &mut FunctionBuilder<'_>, callee: Value, tag: Value, bits: Value) {
    let zero = b.iconst(Type::I32, 0);
    b.store(MemKind::I32, callee, tag, abi::TAG_OFFSET as i32);
    b.store(MemKind::I32, callee, zero, abi::AUX_OFFSET as i32);
    b.store(MemKind::I64, callee, bits, abi::BITS_OFFSET as i32);
    let ok = b.iconst(Type::I32, i64::from(aot_abi::OK));
    b.ret(&[ok]);
}

fn compute(
    b: &mut FunctionBuilder<'_>, id: Intrinsic, callee: Value, tags: &[Value], slow: Block, wrapper: Option<FuncRef>, rules: Rules,
) -> (u32, Value) {
    use Intrinsic as I;
    let at = |i: u32| ((i + 1) * abi::WORD_BYTES + abi::BITS_OFFSET) as i32;
    if id == I::MultiplyInt32 {
        let [x, y] = [0, 1].map(|i| {
            let raw = b.load(MemKind::I64, callee, at(i));
            bits::narrow(b, tags[i as usize], raw, slow)
        });
        let result = product(b, x, y, rules);
        return if rules.has(Rules::DOUBLE_NUMBERS) {
            (abi::NUM, b.convert(ConvOp::Bitcast, Type::I64, result))
        } else {
            (abi::INT32, b.convert(ConvOp::Sext, Type::I64, result))
        };
    }
    let num = b.iconst(Type::I32, i64::from(abi::NUM));
    let float = b.icmp(IntCC::Eq, tags[0], num);
    let x = b.load(MemKind::F64, callee, at(0));
    if id == I::BigAsUintN {
        b.guard(float, slow);
        let limb = b.iconst(Type::I32, i64::from(abi::BIG_UINT));
        let fits = b.icmp(IntCC::Eq, tags[1], limb);
        b.guard(fits, slow);
        let count = super::big::width(b, x, slow);
        let bits = b.load(MemKind::I64, callee, at(1));
        return (abi::BIG_UINT, super::big::mask(b, count, bits));
    }
    if matches!(id, I::IsInteger | I::IsFinite | I::IsNan) {
        let int = b.iconst(Type::I32, i64::from(abi::INT));
        let int32 = b.iconst(Type::I32, i64::from(abi::INT32));
        let wide = b.icmp(IntCC::Eq, tags[0], int);
        let narrow = b.icmp(IntCC::Eq, tags[0], int32);
        let integer = b.binary(Bin::Bor, wide, narrow);
        let number = b.binary(Bin::Bor, float, integer);
        b.guard(number, slow);
        let test = predicate(b, id, x);
        let yes = if id == I::IsNan { b.binary(Bin::Band, float, test) } else { b.binary(Bin::Bor, integer, test) };
        return (abi::BOOL, b.convert(ConvOp::Uext, Type::I64, yes));
    }
    b.guard(float, slow);
    let result = if let Some(f) = wrapper {
        if let Some(op) = Pair::intrinsic(id, rules) {
            let other = b.icmp(IntCC::Eq, tags[1], num);
            b.guard(other, slow);
            let y = b.load(MemKind::F64, callee, at(1));
            op.call(b, f, x, y)
        } else { call_unary(b, id, f, x) }
    } else {
        let mut values = vec![x];
        for (i, &tag) in tags.iter().enumerate().skip(1) {
            let float = b.icmp(IntCC::Eq, tag, num);
            b.guard(float, slow);
            values.push(b.load(MemKind::F64, callee, at(i as u32)));
        }
        floating(b, id, &values, slow)
    };
    (abi::NUM, b.convert(ConvOp::Bitcast, Type::I64, result))
}

pub(super) fn allowed(id: Intrinsic, rules: Rules) -> bool {
    use Intrinsic as I;
    if id == I::BigAsUintN { return rules.has(Rules::DISTINCT_BIGINTS); }
    !(rules.has(Rules::INTEGRAL_ROUNDING) && matches!(id, I::Floor | I::Ceil | I::Truncate))
}

/// A pure operation whose exact identity will be checked at the twin's
/// entry. Only the single-result form with the exact primitive types qualifies.
pub(super) fn result(id: u32, rules: Rules, regs: &Regs, args: &[u32], want: u32) -> Option<Kind> {
    if want != 2 || args.len() > MAX_FLOATS { return None; }
    let kinds: Vec<Kind> = args.iter().map(|r| regs.get(r).copied()).collect::<Option<_>>()?;
    computed(Intrinsic::from_id(id)?, rules, &kinds)
}

/// What a library function gives for arguments of these kinds, when [`super::twin::Numbers`] computes it.
pub(super) fn computed(id: Intrinsic, rules: Rules, args: &[Kind]) -> Option<Kind> {
    use Intrinsic as I;
    if !allowed(id, rules) { return None; }
    let doubles = rules.has(Rules::DOUBLE_NUMBERS);
    let numeric = args.iter().all(|k| matches!(k, Kind::Num | Kind::Int | Kind::Int32));
    let floats = args.iter().all(|k| *k == Kind::Num);
    Some(match (id, args) {
        (I::BigAsUintN, [Kind::Num, Kind::Big]) => Kind::Big,
        (I::ToBig, [Kind::Num]) if rules.has(Rules::DISTINCT_BIGINTS) => Kind::Big,
        (I::NumberOf | I::ToNumber, [Kind::Big | Kind::Num]) => Kind::Num,
        (I::NumberOf | I::ToNumber, [Kind::Bool]) if rules.counts_bools() => Kind::Num,
        (I::MultiplyInt32, [_, _]) if numeric => if doubles { Kind::Num } else { Kind::Int32 },
        (I::BitCountLeadingZeros32, [_]) if numeric && doubles => Kind::Num,
        (I::IsInteger | I::IsFinite | I::IsNan, [_]) if numeric => Kind::Bool,
        (I::IsSafeInteger, [Kind::Num]) => Kind::Bool,
        (I::Floor | I::Ceil | I::Truncate | I::Abs, [Kind::Num]) => Kind::Num,
        (I::ToFloat32, [Kind::Num]) if doubles => Kind::Num,
        (I::Min | I::Max, [first @ (Kind::Num | Kind::Int | Kind::Int32), rest @ ..]) if rest.iter().all(|k| k == first) => *first,
        (_, [Kind::Num]) if unary(id, rules) => Kind::Num,
        (_, [Kind::Num, Kind::Num]) if Pair::intrinsic(id, rules).is_some() => Kind::Num,
        (I::Hypot, [_, ..]) if floats && !rules.has(Rules::MATH_DOMAIN_ERRORS) => Kind::Num,
        _ => return None,
    })
}

/// Whether [`computed`] has an answer for `count` numbers, none of which are big integers.
pub(super) fn computes(id: Intrinsic, rules: Rules, count: usize) -> bool {
    [Kind::Num, Kind::Int].iter().any(|k| !matches!(computed(id, rules, &vec![*k; count]), None | Some(Kind::Big)))
}

/// Whether the function answers a question about any value.
pub(super) fn asks(id: Intrinsic) -> bool {
    matches!(id, Intrinsic::IsNan | Intrinsic::IsFinite | Intrinsic::IsInteger | Intrinsic::IsSafeInteger | Intrinsic::IsList | Intrinsic::HasOwn)
}

/// The multiplication wraps before conversion to the language's result type.
pub(super) fn product(b: &mut FunctionBuilder<'_>, x: Value, y: Value, rules: Rules) -> Value {
    let v = b.binary(Bin::Imul, x, y);
    if rules.has(Rules::DOUBLE_NUMBERS) { b.convert(ConvOp::FromSint, Type::F64, v) } else { v }
}

pub(super) fn predicate(b: &mut FunctionBuilder<'_>, id: Intrinsic, x: Value) -> Value {
    if id == Intrinsic::IsNan { return b.fcmp(FloatCC::Ne, x, x); }
    let size = b.unary(UnaryOp::Fabs, x);
    let inf = b.f64const(f64::INFINITY);
    let finite = b.fcmp(FloatCC::Lt, size, inf);
    if id == Intrinsic::IsFinite { return finite; }
    let finite = if id == Intrinsic::IsSafeInteger {
        let limit = b.f64const(9_007_199_254_740_992.0);
        b.fcmp(FloatCC::Lt, size, limit)
    } else { finite };
    let whole = b.unary(UnaryOp::Trunc, x);
    let same = b.fcmp(FloatCC::Eq, whole, x);
    b.binary(Bin::Band, finite, same)
}

/// The smallest or largest of some numbers of one kind. A NaN among them is the result, and a negative zero is
/// below the other one.
pub(super) fn extremum(b: &mut FunctionBuilder<'_>, id: Intrinsic, values: &[Value]) -> Value {
    let min = id == Intrinsic::Min;
    let float = b.func.value_type(values[0]) == Type::F64;
    values[1..].iter().fold(values[0], |best, &v| if float {
        b.binary(if min { Bin::Fmin } else { Bin::Fmax }, best, v)
    } else {
        let keeps = b.icmp(if min { IntCC::Sle } else { IntCC::Sge }, best, v);
        b.select(keeps, best, v)
    })
}

/// The one-argument functions that take a few instructions, exactly as the wrapped ones compute them.
pub(super) fn short(b: &mut FunctionBuilder<'_>, id: Intrinsic, x: Value) -> Option<Value> {
    use Intrinsic as I;
    Some(match id {
        I::Sqrt => b.unary(UnaryOp::Sqrt, x),
        I::RoundEven => b.unary(UnaryOp::Nearest, x),
        I::Round => math_inline(b, &MathOp::<(), ()>::RoundHalfUp, x, x)?,
        I::Sign => {
            let (zero, up, down) = (b.f64const(0.0), b.f64const(1.0), b.f64const(-1.0));
            let (above, below) = (b.fcmp(FloatCC::Gt, x, zero), b.fcmp(FloatCC::Lt, x, zero));
            // A NaN and both zeros stay.
            let rest = b.select(below, down, x);
            b.select(above, up, rest)
        }
        _ => return None,
    })
}

/// A wrapped one-argument function as the runtime uses it.
pub(super) fn call_unary(b: &mut FunctionBuilder<'_>, id: Intrinsic, target: FuncRef, x: Value) -> Value {
    let y = b.call_fn(target, &[x])[0];
    if id != Intrinsic::Exp { return y; }
    // The runtime corrects the last bit of this one power.
    let (one, e) = (b.f64const(1.0), b.f64const(std::f64::consts::E));
    let first = b.fcmp(FloatCC::Eq, x, one);
    b.select(first, e, y)
}

/// The length of a vector of any number of coordinates, in the steps of the runtime: scaled by the largest
/// magnitude, with a compensated sum.
pub(super) fn length(b: &mut FunctionBuilder<'_>, values: &[Value]) -> Value {
    let (zero, inf, nan) = (b.f64const(0.0), b.f64const(f64::INFINITY), b.f64const(f64::NAN));
    let mut scale = zero;
    let mut unordered = b.iconst(Type::I32, 0);
    for &v in values {
        let size = b.unary(UnaryOp::Fabs, v);
        // False for a NaN, which leaves the scale alone.
        let more = b.fcmp(FloatCC::Gt, size, scale);
        scale = b.select(more, size, scale);
        let odd = b.fcmp(FloatCC::Ne, v, v);
        unordered = b.binary(Bin::Bor, unordered, odd);
    }
    let (mut sum, mut correction) = (zero, zero);
    for &v in values {
        let part = b.binary(Bin::Fdiv, v, scale);
        let square = b.binary(Bin::Fmul, part, part);
        let term = b.binary(Bin::Fsub, square, correction);
        let next = b.binary(Bin::Fadd, sum, term);
        let gained = b.binary(Bin::Fsub, next, sum);
        correction = b.binary(Bin::Fsub, gained, term);
        sum = next;
    }
    let root = b.unary(UnaryOp::Sqrt, sum);
    let length = b.binary(Bin::Fmul, root, scale);
    let empty = b.fcmp(FloatCC::Eq, scale, zero);
    let length = b.select(empty, zero, length);
    let length = b.select(unordered, nan, length);
    let endless = b.fcmp(FloatCC::Eq, scale, inf);
    b.select(endless, inf, length)
}

pub(super) fn floating(b: &mut FunctionBuilder<'_>, id: Intrinsic, values: &[Value], slow: Block) -> Value {
    use Intrinsic as I;
    let op: MathOp<(), ()> = match id {
        I::Floor => MathOp::Floor,
        I::Ceil => MathOp::Ceil,
        I::Truncate => MathOp::Trunc,
        I::Abs => MathOp::Abs,
        I::Min => MathOp::Min,
        I::Max => MathOp::Max,
        _ => unreachable!("intrinsic without an inline numeric implementation"),
    };
    let x = values[0];
    let apply = |b: &mut FunctionBuilder<'_>, x, y| match op {
        MathOp::WrapMul => {
            let (x, y) = (emit::to_int32(b, x), emit::to_int32(b, y));
            emit::wrapping_mul(b, x, y)
        }
        _ => math_inline(b, &op, x, y).expect("inline math operation"),
    };
    if !matches!(id, I::Min | I::Max) { return apply(b, x, x); }
    // Preserve the first NaN payload by declining before any writes.
    // Order the reduction like the language, including both signs of zero.
    let mut ordered = b.fcmp(FloatCC::Eq, x, x);
    for &v in &values[1..] {
        let valid = b.fcmp(FloatCC::Eq, v, v);
        ordered = b.binary(Bin::Band, ordered, valid);
    }
    b.guard(ordered, slow);
    values[1..].iter().fold(x, |best, &v| apply(b, best, v))
}

#[cfg(test)]
mod tests {
    use super::*;
    use abi::Word;
    use lumen_codegen::{interp::{run, BufferEnv, Env}, Function};
    use Intrinsic as I;

    #[test]
    fn retained_numeric_conversion_checks_hook_identity_epoch_and_ownership_before_writes() {
        use std::mem::offset_of;
        let mut f = Function::new("convert", Signature::new(vec![Type::I32], vec![Type::I32]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let miss = b.create_block();
        let arg = b.block_params(entry)[0];
        let [stack, record, callee, object] = [0, 512, 640, 768].map(|i| b.iconst(Type::I64, i));
        let want = b.iconst(Type::I32, 2);
        convert_call(&mut b, stack, record, callee, object, want, arg, true, None, miss);
        b.switch_to_block(miss);
        let error = b.iconst(Type::I32, 1);
        b.ret(&[error]);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let invoke = |tag: u32, payload: u64, receiver: u64, epoch: u64, id: u64, owners: u64| {
            let mut env = BufferEnv { mem: vec![0; 1024] };
            env.store(offset_of!(abi::CallStack, changes) as u64, 8, 448);
            env.store(448, 4, epoch);
            env.store(512 + offset_of!(abi::Site, body) as u64, 8, receiver);
            env.store(512 + offset_of!(abi::Site, size) as u64, 4, 17);
            env.store(512 + offset_of!(abi::Site, spare) as u64, 4, id);
            env.store(640 + u64::from(abi::TAG_OFFSET), 4, u64::from(abi::REF));
            env.store(640 + u64::from(abi::BITS_OFFSET), 8, 768);
            env.store(640 + u64::from(abi::WORD_BYTES + abi::BITS_OFFSET), 8, payload);
            env.store(768 + abi::STRONG_OFFSET as u64, 4, owners);
            let before = env.mem.clone();
            let result = run(&f, &mut env, &[u64::from(tag)]).unwrap();
            if result == [1] {
                assert_eq!(env.mem, before);
                None
            } else {
                assert_eq!(result, [u64::from(aot_abi::OK)]);
                assert_eq!(env.load(640 + u64::from(abi::TAG_OFFSET), 4), u64::from(abi::NUM));
                assert_eq!(env.load(768 + abi::STRONG_OFFSET as u64, 4), owners - 1);
                Some(env.load(640 + u64::from(abi::BITS_OFFSET), 8))
            }
        };
        let id = I::NumberOf as u64;
        for (t, input, result) in [(abi::BOOL, 0, 0.0f64), (abi::BOOL, 1, 1.0), (abi::NULL, 0, 0.0),
            (abi::NUM, (-0.0f64).to_bits(), -0.0), (abi::NUM, f64::NAN.to_bits(), f64::NAN)] {
            assert_eq!(invoke(t, input, 768, 17, id, 2), Some(result.to_bits()));
        }
        for args in [(756, 17, id, 2), (768, 18, id, 2), (768, 17, I::Abs as u64, 2),
            (768, 17, id, 1), (768, 17, id, u64::from(abi::STRONG_STICKY))] {
            assert_eq!(invoke(abi::BOOL, 1, args.0, args.1, args.2, args.3), None);
        }
        assert_eq!(invoke(abi::REF, 768, 768, 17, id, 2), None);
    }

    // Compiler-only builds still exercise the guards. With the target math
    // feature the IR interpreter can also call the very same C wrappers.
    #[cfg(feature = "aot-number-math")]
    struct Target<'a>(&'a mut BufferEnv);

    #[cfg(feature = "aot-number-math")]
    impl Env for Target<'_> {
        fn load(&mut self, addr: u64, bytes: u32) -> u64 { self.0.load(addr, bytes) }
        fn store(&mut self, addr: u64, bytes: u32, value: u64) { self.0.store(addr, bytes, value); }

        fn call(&mut self, func: &lumen_codegen::ExtFunc, sig: &Signature, args: &[u64]) -> Result<Vec<u64>, u32> {
            if let [x, y] = args {
                let (x, y) = (f64::from_bits(*x), f64::from_bits(*y));
                assert_eq!(sig, &Signature::new(vec![Type::F64; 2], vec![Type::F64]));
                let target: extern "C" fn(f64, f64) -> f64 = match func.id {
                    n if n == Pair::Pow.key() => crate::math::pow,
                    n if n == Pair::IndefinitePow.key() => crate::math::pow_indefinite,
                    n if n == Pair::ScaledHypot.key() => crate::math::hypot_scaled,
                    n if n == Pair::Hypot.key() => crate::math::hypot,
                    n if n == Pair::Atan2.key() => crate::math::atan2,
                    n if n == Pair::Fmod.key() => crate::math::fmod,
                    _ => panic!("unexpected binary wrapper"),
                };
                return Ok(vec![target(x, y).to_bits()]);
            }
            assert_eq!(sig, &unary_signature());
            let w = WRAPPERS.iter().find(|w| MATH + w.id as u32 == func.id).unwrap();
            Ok(vec![(w.target)(f64::from_bits(args[0])).to_bits()])
        }

        fn call_indirect(&mut self, sig: &Signature, callee: u64, args: &[u64]) -> Result<Vec<u64>, u32> {
            self.0.call_indirect(sig, callee, args)
        }
    }

    fn program(ids: &[Intrinsic]) -> ir::Module {
        let mut b = ir::Builder::new("lookup", 1);
        let dst = b.reg();
        let mut fields = Vec::new();
        for (i, &id) in ids.iter().enumerate() {
            let name = format!("alias{i}");
            b.emit(Op::GetField { dst, on: 0, name: Const::text(&name), called: false });
            fields.push((name, Global::Value(Const::Native(id))));
        }
        b.ret([dst]);
        let mut m = ir::Module { functions: vec![b.finish().unwrap()], ..Default::default() };
        m.library.globals.push(("table".into(), Global::Library(fields)));
        m
    }

    // Run the same branch the direct helper enters for NATIVE. A miss
    // must reach the service with every word, including its aux, intact.
    fn emitted(count: usize, ids: &[Intrinsic], rules: &[Rules]) -> Function {
        let module = program(ids);
        let mut f = Function::new("numeric", Signature::new(vec![Type::I64, Type::I32], vec![Type::I32]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let (base, c) = (b.block_params(entry)[0], b.block_params(entry)[1]);
        let tags: Vec<_> = (1..=count).map(|i| {
            b.load(MemKind::I32, base, (i as u32 * abi::WORD_BYTES + abi::TAG_OFFSET) as i32)
        }).collect();
        let mut imports = Vec::new();
        if count == 1 {
            for id in Uses::of(&module).unary(rules) {
                imports.push((id, b.func.import_function(unary_signature(), MATH + id as u32)));
            }
        }
        if count == 2 {
            for &id in ids {
                if let Some(op) = rules.first().and_then(|&r| Pair::intrinsic(id, r)) {
                    if rules.iter().all(|&r| Pair::intrinsic(id, r) == Some(op)) {
                        let sig = Signature::new(vec![Type::F64; 2], vec![Type::F64]);
                        imports.push((id, b.func.import_function(sig, op.key())));
                    }
                }
            }
        }
        emit(&mut b, base, c, &tags, &Uses::of(&module), rules, &imports);
        let miss = b.iconst(Type::I32, 99);
        b.ret(&[miss]);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        f
    }

    fn call(f: &Function, id: u64, c: u32, args: &[Word]) -> Option<Word> {
        let mut env = BufferEnv { mem: vec![0; (args.len() + 1) * abi::WORD_BYTES as usize] };
        let callee = Word { tag: abi::NATIVE, aux: 123, bits: id };
        for (i, w) in core::iter::once(&callee).chain(args).enumerate() {
            let at = i as u64 * u64::from(abi::WORD_BYTES);
            env.store(at, 4, u64::from(w.tag));
            env.store(at + 4, 4, u64::from(w.aux));
            env.store(at + 8, 8, w.bits);
        }
        let before = env.mem.clone();
        #[cfg(feature = "aot-number-math")]
        let status = run(f, &mut Target(&mut env), &[0, u64::from(c)]).unwrap();
        #[cfg(not(feature = "aot-number-math"))]
        let status = run(f, &mut env, &[0, u64::from(c)]).unwrap();
        if status[0] == 99 {
            assert_eq!(before, env.mem);
            return None;
        }
        assert_eq!(status, [u64::from(aot_abi::OK)]);
        assert_eq!(&before[16..], &env.mem[16..]);
        Some(Word { tag: env.load(0, 4) as u32, aux: env.load(4, 4) as u32, bits: env.load(8, 8) })
    }

    #[test]
    fn direct_choices_skip_unused_declarations_but_preserve_explicit_intrinsics() {
        let mut m = program(&[I::Max, I::MultiplyInt32]);
        m.library.globals.push(("unused".into(), Global::Value(Const::Native(I::Min))));
        assert!(Uses::of(&m).has(I::Max) && Uses::of(&m).has(I::MultiplyInt32));
        assert!(!Uses::of(&m).has(I::Min));
        m.functions[0].code[0].op = Op::Const { dst: 1, value: Const::Native(I::Min) };
        let uses = Uses::of(&m);
        assert!(uses.has(I::Min));
        assert!(!uses.has(I::Max));
    }

    #[test]
    fn unary_imports_need_a_use_and_compatible_rules() {
        let mut m = program(&[I::Sin, I::Round]);
        m.library.globals.push(("unused".into(), Global::Value(Const::Native(I::Cos))));
        let uses = Uses::of(&m);
        assert_eq!(uses.unary(&[]), [I::Sin, I::Round]);
        assert_eq!(uses.unary(&[Rules(0), Rules::MATH_DOMAIN_ERRORS]), [I::Round]);
        assert_eq!(uses.unary(&[Rules(0), Rules::INTEGRAL_ROUNDING]), [I::Sin]);
        let regs = Regs::from([(0, Kind::Num), (1, Kind::Int32)]);
        for (id, excluded) in [(I::Sin, Rules::MATH_DOMAIN_ERRORS), (I::Round, Rules::INTEGRAL_ROUNDING)] {
            let kind = |rules, args: &[u32], want| result(id as u32, rules, &regs, args, want);
            assert_eq!(kind(Rules(0), &[0], 2), Some(Kind::Num));
            assert_eq!(kind(excluded, &[0], 2), None);
            assert_eq!(kind(Rules(0), &[1], 2), None);
            assert_eq!(kind(Rules(0), &[0, 0], 2), None);
            assert_eq!(kind(Rules(0), &[0], 0), None);
        }
    }

    #[test]
    fn text_methods_need_an_exact_primitive_declaration() {
        let mut m = ir::Module::default();
        let name = Const::Text(b"code".to_vec());
        m.library.methods.push((abi::ON_OBJECT, "code".into(), I::TextUnitAt));
        assert_eq!(declared_method(&m, abi::ON_TEXT, &name), None);
        m.library.methods.push((abi::ON_TEXT, "code".into(), I::TextUnitAt));
        assert_eq!(declared_method(&m, abi::ON_TEXT, &name), Some(I::TextUnitAt));
        assert_eq!(declared_method(&m, abi::ON_TEXT, &Const::Text(b"cod".to_vec())), None);
        m.library.properties.push((abi::ON_TEXT, "code".into(), I::Length));
        assert_eq!(declared_method(&m, abi::ON_TEXT, &name), None);
        m.library.properties.clear();
        m.library.methods.push((abi::ON_TEXT, "code".into(), I::Length));
        assert_eq!(declared_method(&m, abi::ON_TEXT, &name), None);
    }

    #[test]
    fn text_unit_agrees_across_read_compatible_rule_sets() {
        let units = Rules(u128::from(aot_abi::UTF16) << 4).with(Rules::DOUBLE_NUMBERS);
        assert!(text_unit_rules(&[]).is_none());
        assert_eq!(text_unit_rules(&[units, units.with(Rules::IGNORED_WRITES)]), Some(units));
        assert!(text_unit_rules(&[units, Rules(0).with(Rules::DOUBLE_NUMBERS)]).is_none());
        assert!(text_unit_rules(&[units, Rules(units.0 | u128::from(aot_abi::ONE_BASED))]).is_none());
        assert!(text_unit_rules(&[units, Rules(u128::from(aot_abi::UTF16) << 4)]).is_none());
    }

    #[test]
    fn exact_namespace_function_requires_both_tag_and_complete_payload() {
        let mut f = Function::new("identity", Signature::new(vec![Type::I32, Type::I64], vec![Type::I32]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let args = b.block_params(entry);
        let (tag, bits) = (args[0], args[1]);
        let id = I::Floor as u32;
        let ok = exact_native(&mut b, tag, bits, u64::from(id));
        b.ret(&[ok]);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let mut env = BufferEnv { mem: vec![] };
        for (tag, bits, result) in [
            (abi::NATIVE, u64::from(id), 1),
            (abi::NATIVE, u64::from(id) | abi::NATIVE_METHOD, 0),
            (abi::NATIVE, u64::from(id) | (1 << 56), 0),
            (abi::INT, u64::from(id), 0),
            (abi::NATIVE, I::Ceil as u64, 0),
        ] {
            assert_eq!(run(&f, &mut env, &[u64::from(tag), bits]).unwrap(), [result]);
        }
    }

    #[test]
    fn list_push_checks_permission_capacity_and_owner_before_the_first_write() {
        use std::mem::offset_of;
        let method = abi::NATIVE_METHOD | I::ListPush as u64;
        let shape = abi::library_shape(abi::LIST, true, false);
        let one = abi::RECEIVER | 2;
        let ignored = abi::RECEIVER | 1;
        assert!(push_rules(&[Rules::NIL_REMOVES]).is_none());
        assert!(push_rules(&[Rules::DOUBLE_NUMBERS, Rules::default()]).is_none());
        assert!(push_rules(&[Rules::FIELD_ROLES]).is_none());
        assert!(push_rules(&[Rules::default(), Rules::NIL_MUTATORS]).is_none());
        for rules in [Rules::DOUBLE_NUMBERS, Rules::default(), Rules::NIL_MUTATORS] {
            let mut f = Function::new("push", Signature::new(vec![Type::I32], vec![Type::I32]));
            let mut b = FunctionBuilder::new(&mut f);
            let block = b.create_entry_block();
            let c = b.block_params(block)[0];
            let callee = b.iconst(Type::I64, 16);
            let tag = b.load(MemKind::I32, callee, 16);
            list_push(&mut b, callee, c, tag, rules);
            let miss = b.iconst(Type::I32, 99);
            b.ret(&[miss]);
            b.finish();
            lumen_codegen::verify::verify(&f).unwrap();
            assert!(super::super::regions::length_loads(&f).is_empty());
            let check = |id, arg: u32, c: u32, header, cap, layout, bound| {
                let mut env = BufferEnv { mem: vec![0; 512] };
                let (view, storage, data) = (128, 256, 320);
                let read = view + offset_of!(abi::Direct, readable) as u64;
                let write = view + offset_of!(abi::Direct, writable) as u64;
                let count = view + offset_of!(abi::Direct, count) as u64;
                let length = storage + abi::LIST_LENGTH_OFFSET as u64;
                env.store(0, 4, u64::from(abi::REF));
                env.store(8, 8, 64);
                env.store(16, 4, u64::from(abi::NATIVE));
                env.store(24, 8, id);
                env.store(32, 4, u64::from(arg));
                env.store(36, 4, 17);
                env.store(40, 8, 448);
                env.store(64 + u64::from(abi::VIEW_OFFSET), 8, view);
                env.store(view + offset_of!(abi::Direct, shape) as u64, 8, layout);
                env.store(view + offset_of!(abi::Direct, length) as u64, 8, header);
                env.store(view + offset_of!(abi::Direct, data) as u64, 8, data);
                env.store(read, 4, bound);
                env.store(write, 4, 1);
                env.store(count, 4, 2);
                env.store(storage + abi::LIST_CAPACITY_OFFSET as u64, 8, cap);
                env.store(length, 8, 1);
                env.store(448, 4, 3);
                let before = env.mem.clone();
                let status = run(&f, &mut env, &[u64::from(c)]).unwrap();
                if status == [99] {
                    assert_eq!(before, env.mem);
                    return false;
                }
                assert_eq!(status, [u64::from(aot_abi::OK)]);
                assert_eq!(env.load(length, 8), 2);
                assert_eq!((env.load(read, 4), env.load(write, 4), env.load(count, 4)), (2, 2, 3));
                assert_eq!(&env.mem[336..352], &before[32..48]);
                assert_eq!(env.load(448, 4), if arg == abi::REF { 4 } else { 3 });
                if c & 511 == 1 { assert_eq!(&env.mem[..48], &before[..48]); }
                else {
                    let result = if rules.has(Rules::NIL_MUTATORS) { (abi::NIL, 0) }
                        else if rules.has(Rules::DOUBLE_NUMBERS) { (abi::NUM, 2.0_f64.to_bits()) }
                        else { (abi::INT, 2) };
                    assert_eq!((env.load(16, 8), env.load(24, 8)), (u64::from(result.0), result.1));
                }
                true
            };
            // The name of the callee above the convention changes nothing.
            for c in [one, ignored, one | 5 << abi::SITE_SHIFT, ignored | 5 << abi::SITE_SHIFT] {
                assert!(check(method, abi::REF, c, 256, 2, shape, 1));
                assert!(check(method, abi::NIL, c, 256, 2, shape, 1));
            }
            assert!(!check(method, abi::HOLE, one, 256, 2, shape, 1));
            assert!(!check(method, abi::REF, 2, 256, 2, shape, 1));
            assert!(!check(method, abi::REF, one, 256, 1, shape, 1));
            assert!(!check(method, abi::REF, one, 256, 2, shape, 0));
            assert!(!check(method, abi::REF, one, 256, 2, abi::library_shape(abi::TUPLE, true, false), 1));
            assert!(!check(method ^ abi::NATIVE_METHOD, abi::REF, one, 256, 2, shape, 1));
            for addr in [0, 1, 257] { assert!(!check(method, abi::REF, one, addr, 2, shape, 1)); }
        }
    }

    #[test]
    fn list_pop_moves_the_last_element_or_changes_nothing() {
        use std::mem::offset_of;
        let method = abi::NATIVE_METHOD | I::ListPop as u64;
        let shape = abi::library_shape(abi::LIST, true, false);
        let one = abi::RECEIVER | 2;
        let mut f = Function::new("pop", Signature::new(vec![Type::I32], vec![Type::I32]));
        let mut b = FunctionBuilder::new(&mut f);
        let block = b.create_entry_block();
        let c = b.block_params(block)[0];
        let callee = b.iconst(Type::I64, 16);
        list_pop(&mut b, callee, c);
        let miss = b.iconst(Type::I32, 99);
        b.ret(&[miss]);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let check = |id: u64, element: u32, c: u32, header: u64, layout: u64, length: u64, bound: u64| {
            let mut env = BufferEnv { mem: vec![0; 512] };
            let (view, storage, data) = (128, 256, 320);
            let at = |field: usize| view + field as u64;
            env.store(0, 4, u64::from(abi::REF));
            env.store(8, 8, 64);
            env.store(16, 4, u64::from(abi::NATIVE));
            env.store(24, 8, id);
            env.store(64 + u64::from(abi::VIEW_OFFSET), 8, view);
            env.store(at(offset_of!(abi::Direct, shape)), 8, layout);
            env.store(at(offset_of!(abi::Direct, length)), 8, header);
            env.store(at(offset_of!(abi::Direct, data)), 8, data);
            env.store(at(offset_of!(abi::Direct, readable)), 4, bound);
            env.store(at(offset_of!(abi::Direct, writable)), 4, bound);
            env.store(at(offset_of!(abi::Direct, count)), 4, bound + 1);
            env.store(storage + abi::LIST_LENGTH_OFFSET as u64, 8, length);
            env.store(data + 16, 4, u64::from(element));
            env.store(data + 20, 4, 17);
            env.store(data + 24, 8, 448);
            env.store(448, 4, 3);
            let before = env.mem.clone();
            let status = run(&f, &mut env, &[u64::from(c)]).unwrap();
            if status == [99] {
                assert_eq!(before, env.mem);
                return false;
            }
            assert_eq!(status, [u64::from(aot_abi::OK)]);
            assert_eq!(env.load(storage + abi::LIST_LENGTH_OFFSET as u64, 8), 1);
            let seen = [offset_of!(abi::Direct, readable), offset_of!(abi::Direct, writable), offset_of!(abi::Direct, count)];
            assert_eq!(seen.map(|field| env.load(at(field), 4)), [1, 1, 2]);
            assert_eq!(&env.mem[16..32], &before[336..352]);
            assert_eq!(env.load(448, 4), 3);
            true
        };
        for element in [abi::REF, abi::NUM, abi::NIL] {
            for c in [one, one | 7 << abi::SITE_SHIFT] { assert!(check(method, element, c, 256, shape, 2, 2)); }
        }
        assert!(!check(method, abi::HOLE, one, 256, shape, 2, 2));
        assert!(!check(method, abi::REF, abi::RECEIVER | 1, 256, shape, 2, 2));
        assert!(!check(method, abi::REF, 2, 256, shape, 2, 2));
        assert!(!check(method, abi::REF, one, 256, shape, 0, 0));
        assert!(!check(method, abi::REF, one, 256, shape, 2, 1));
        assert!(!check(method, abi::REF, one, 256, shape, lumen_codegen::MemFlags::MAX_LENGTH + 2, 2));
        assert!(!check(method, abi::REF, one, 0, shape, 2, 2));
        assert!(!check(method, abi::REF, one, 256, abi::library_shape(abi::TUPLE, true, false), 2, 2));
        assert!(!check(method ^ abi::NATIVE_METHOD, abi::REF, one, 256, shape, 2, 2));
    }

    #[test]
    fn methods_of_entries_go_by_kind_and_number_of_arguments() {
        let methods = [(abi::ON_MAP, "get".to_string(), I::MapGet), (abi::ON_MAP, "set".to_string(), I::MapSet),
            (abi::ON_SET, "has".to_string(), I::MapHas), (abi::ON_LIST, "delete".to_string(), I::MapDelete)];
        assert_eq!(entry_methods(&methods, 1), [I::MapGet, I::MapHas]);
        assert_eq!(entry_methods(&methods, 2), [I::MapSet]);
        for count in [0, 3] { assert!(entry_methods(&methods, count).is_empty()); }
    }

    #[test]
    fn text_unit_checks_storage_receiver_mode_bounds_and_callee_before_writing() {
        use crate::string::{ASCII_HINT, CAP_OFFSET, CONS, DATA_OFFSET, LEN_OFFSET, ROOT, VIEW};
        let method = I::TextUnitAt as u64 | abi::NATIVE_METHOD;
        let want = abi::RECEIVER | 2;
        for (mode, tag) in [(aot_abi::UTF16, abi::NUM), (aot_abi::BYTES, abi::INT)] {
            let mut rules = Rules(u128::from(mode) << 4);
            if tag == abi::NUM { rules = rules.with(Rules::DOUBLE_NUMBERS); }
            let mut f = Function::new("text_unit", Signature::new(vec![Type::I64, Type::I32], vec![Type::I32]));
            let mut b = FunctionBuilder::new(&mut f);
            let entry = b.create_entry_block();
            let (base, c) = (b.block_params(entry)[0], b.block_params(entry)[1]);
            let index_tag = b.load(MemKind::I32, base, abi::WORD_BYTES as i32);
            text_unit(&mut b, base, c, index_tag, rules);
            let miss = b.iconst(Type::I32, 99);
            b.ret(&[miss]);
            b.finish();
            lumen_codegen::verify::verify(&f).unwrap();
            assert_eq!(super::super::regions::length_loads(&f), [(MemKind::I64U32, LEN_OFFSET as i32)]);
            let check = |callee: u64, c: u32, receiver: u32, aux: u32, cap: u32, index: Word| {
                let mut env = BufferEnv { mem: vec![0; 112] };
                let base = u64::from(abi::WORD_BYTES);
                let buf = 64;
                env.store(0, 4, u64::from(receiver));
                env.store(4, 4, u64::from(aux));
                let short = (u64::from(aux) << 60) | (3 << 56) | (113 << 16) | u64::from(cap & 255);
                env.store(8, 8, if receiver == abi::SHORT { short } else { buf });
                env.store(base, 4, u64::from(abi::NATIVE));
                env.store(base + 4, 4, 123);
                env.store(base + 8, 8, callee);
                env.store(base * 2, 4, u64::from(index.tag));
                env.store(base * 2 + 8, 8, index.bits);
                env.store(buf + LEN_OFFSET as u64, 4, 12);
                env.store(buf + CAP_OFFSET as u64, 4, u64::from(cap));
                env.store(buf + DATA_OFFSET as u64 + 11, 1, 113);
                let initial = env.mem.clone();
                let status = run(&f, &mut env, &[base, u64::from(c)]).unwrap();
                if status == [99] {
                    assert_eq!(initial, env.mem);
                    return false;
                }
                assert_eq!(status, [u64::from(aot_abi::OK)]);
                assert_eq!(&initial[..16], &env.mem[..16]);
                assert_eq!(&initial[32..], &env.mem[32..]);
                assert_eq!(env.load(base, 8), u64::from(tag));
                assert_eq!(env.load(base + 8, 8), if tag == abi::NUM { 113.0_f64.to_bits() } else { 113 });
                true
            };
            let last = Word::num(11.0);
            let cap = 12 | ASCII_HINT;
            assert!(check(method, want, abi::TEXT, mode | 256, cap, last));
            assert!(check(method, want | 9 << abi::SITE_SHIFT, abi::TEXT, mode, cap, last));
            assert!(check(method, want, abi::TEXT, mode, cap | ROOT, Word::int(11)));
            assert_eq!(check(method, want, abi::TEXT, mode, 12, last), mode == aot_abi::BYTES);
            for flag in [VIEW, CONS] { assert!(!check(method, want, abi::TEXT, mode, cap | flag, last)); }
            for bad in [2, abi::RECEIVER, abi::RECEIVER | 3] { assert!(!check(method, bad, abi::TEXT, mode, cap, last)); }
            for id in [method ^ abi::NATIVE_METHOD, method | (1 << 60), I::Length as u64 | abi::NATIVE_METHOD] {
                assert!(!check(id, want, abi::TEXT, mode, cap, last));
            }
            for bad in [Word::int(-1), Word::num(11.5), Word::num(12.0), Word::num(f64::NAN), Word::bool(true)] {
                assert!(!check(method, want, abi::TEXT, mode, cap, bad));
            }
            assert!(!check(method, want, abi::SHORT, mode, cap, last));
            assert!(check(method, want, abi::SHORT, mode, 11, Word::num(2.0)));
            assert!(!check(method, want, abi::SHORT, mode, 11, Word::num(3.0)));
            assert!(!check(method, want, abi::SHORT, mode ^ 1, 11, Word::num(2.0)));
            assert_eq!(check(method, want, abi::SHORT, mode, 255, Word::int(2)), mode == aot_abi::BYTES);
            assert!(!check(method, want, abi::TEXT, mode | abi::TEXT_SYMBOL, cap, last));
            assert!(!check(method, want, abi::TEXT, mode ^ 1, cap, last));
        }
    }

    #[test]
    fn unary_misses_preserve_all_registers() {
        let id = I::Sin as u64;
        let f = emitted(1, &[I::Sin], &[]);
        assert_eq!(f.funcs.len(), 1);
        assert_eq!(f.funcs[0].id, MATH + I::Sin as u32);
        for bad in [id | abi::NATIVE_METHOD, I::Cos as u64, id | (1 << 60)] {
            assert_eq!(call(&f, bad, 2, &[Word::num(0.5)]), None);
        }
        for word in [Word::NIL, Word::int(1), Word::int32(2), Word::float32(3.0),
                     Word::bool(true), Word { tag: abi::REF, aux: 4, bits: 77 }] {
            assert_eq!(call(&f, id, 2, &[word]), None);
        }
        for want in [0, 1, 3] { assert_eq!(call(&f, id, want, &[Word::num(0.5)]), None); }
        for count in [0, 2] {
            let f = emitted(count, &[I::Sin], &[]);
            assert_eq!(call(&f, id, 2, &vec![Word::num(1.0); count]), None);
        }
        let mixed = emitted(1, &[I::Sin], &[Rules(0), Rules::MATH_DOMAIN_ERRORS]);
        assert_eq!(call(&mixed, id, 2, &[Word::num(f64::INFINITY)]), None);
    }

    #[cfg(feature = "aot-number-math")]
    #[test]
    fn direct_unary_calls_preserve_the_result_bits_of_the_shared_functions() {
        let ids = [I::Sin, I::Cos, I::Sqrt, I::Tanh, I::Round, I::RoundEven, I::RoundAway, I::Sign];
        let f = emitted(1, &ids, &[]);
        let below_half = f64::from_bits(0.5_f64.to_bits() - 1);
        for x in [-1.5, -0.5, -0.0, 0.0, f64::from_bits(1), below_half, 0.5, 2.5,
                  1.0e180, f64::INFINITY, f64::NEG_INFINITY, f64::from_bits(0x7ff8_0000_0000_00ab)] {
            use crate::math::functions as libm;
            let results = [libm::sin(x), libm::cos(x), libm::sqrt(x), libm::tanh(x),
                lumen_common::ecma_math::round(x, libm::floor), libm::roundeven(x), libm::round(x),
                lumen_common::ecma_math::sign(x)];
            for (id, expected) in ids.into_iter().zip(results) {
                for mode in [2, abi::RECEIVER | 2] {
                    assert_eq!(call(&f, id as u64, mode, &[Word::num(x)]), Some(Word::num(expected)));
                }
            }
        }
    }

    #[test]
    fn binary_math_checks_both_inputs_and_all_rule_sets() {
        let indefinite = Rules::INDEFINITE_POWER;
        let f = emitted(2, &PAIRS, &[indefinite]);
        let id = I::Pow as u64;
        let pair = [Word::num(4.0), Word::num(2.0)];
        for bad in [id | abi::NATIVE_METHOD, id | (1 << 60), I::Abs as u64] {
            assert_eq!(call(&f, bad, 2, &pair), None);
        }
        assert_eq!(call(&f, id, 2, &[Word::int(4), pair[1]]), None);
        assert_eq!(call(&f, id, 2, &[pair[0], Word::int(2)]), None);
        assert_eq!(call(&f, id, 1, &pair), None);
        let mixed = emitted(2, &[I::Pow], &[indefinite, Rules::default()]);
        assert_eq!(call(&mixed, id, 2, &pair), None);
        for id in PAIRS {
            let f = emitted(2, &[id], &[Rules::MATH_DOMAIN_ERRORS]);
            assert_eq!(call(&f, id as u64, 2, &pair), None);
        }
    }

    #[cfg(feature = "aot-number-math")]
    #[test]
    fn binary_math_retains_argument_order_negative_zero_and_power_rules() {
        let rules = Rules::INDEFINITE_POWER.with(Rules::SCALED_HYPOT);
        let f = emitted(2, &PAIRS, &[rules]);
        for (id, x, y, expected) in [
            (I::Pow, 2.0, -3.0, 0.125_f64),
            (I::Pow, -0.0, 3.0, -0.0),
            (I::Atan2, -0.0, 3.0, -0.0),
            (I::Atan2, 1.0, 0.0, crate::math::functions::atan2(1.0, 0.0)),
            (I::Hypot, -3.0, 4.0, 5.0),
            (I::Hypot, -0.7, 0.7, 0.9899494936611666),
            (I::Hypot, f64::INFINITY, f64::NAN, f64::INFINITY),
            (I::Fmod, -7.0, 2.0, -1.0),
            (I::Fmod, -6.0, 2.0, -0.0),
        ] {
            let got = call(&f, id as u64, 2, &[Word::num(x), Word::num(y)]).unwrap();
            assert_eq!(got, Word::num(expected), "{id:?}");
        }
        let args = [Word::num(1.0), Word::num(f64::INFINITY)];
        let value = call(&f, I::Pow as u64, 2, &args).unwrap();
        assert!(f64::from_bits(value.bits).is_nan());
        let ordinary = emitted(2, &[I::Pow], &[Rules::default()]);
        assert_eq!(call(&ordinary, I::Pow as u64, 2, &args), Some(Word::num(1.0)));
    }

    #[test]
    fn exact_intrinsic_and_single_result_are_required() {
        let id = I::MultiplyInt32 as u64;
        let f = emitted(2, &[I::MultiplyInt32], &[]);
        let args = [Word::int32(3), Word::num(4.0)];
        for bad in [id | abi::NATIVE_METHOD, id | (1 << 60), id | u64::from(abi::BOUND_NATIVE), I::Min as u64] {
            assert_eq!(call(&f, bad, 2, &args), None);
        }
        for want in [0, 1, 3, abi::RECEIVER, abi::RECEIVER | 1] {
            assert_eq!(call(&f, id, want, &args), None);
        }
        for w in [Word::int(i64::MAX), Word::bool(true), Word { tag: abi::REF, aux: 0, bits: 77 },
                  Word { tag: abi::HOLE, aux: 4, bits: 0 }] {
            assert_eq!(call(&f, id, 2, &[w, args[0]]), None);
            assert_eq!(call(&f, id, 2, &[args[0], w]), None);
        }
    }

    #[cfg(feature = "aot-dynamic")]
    #[test]
    fn wrapping_product_preserves_modulo_and_signed_word() {
        let id = I::MultiplyInt32 as u64;
        let f = emitted(2, &[I::MultiplyInt32], &[]);
        let double = emitted(2, &[I::MultiplyInt32], &[Rules::DOUBLE_NUMBERS]);
        let numbers = [-0.0, -1.0, f64::from_bits(1), -22.5, 2147483648.0, 4294967295.0,
                       -4294967329.75, 9007199254740991.0, 1e28, f64::MAX, f64::INFINITY, f64::NAN];
        for x in numbers {
            for y in [Word::int32(-7), Word::int(2147483651), Word::num(x)] {
                let b = if y.tag == abi::NUM { x } else { y.bits as i64 as f64 };
                let expected = Word::int32(lumen_common::ecma_math::imul(x, b) as i32);
                for mode in [2, abi::RECEIVER | 2] {
                    assert_eq!(call(&f, id, mode, &[Word::num(x), y]), Some(expected));
                    let number = f64::from(expected.bits as i32);
                    assert_eq!(call(&double, id, mode, &[Word::num(x), y]), Some(Word::num(number)));
                }
            }
        }
    }

    /// `make` on the arguments, run.
    fn evaluated(args: &[f64], make: impl FnOnce(&mut FunctionBuilder<'_>, &[Value]) -> Value) -> f64 {
        let mut f = Function::new("numbers", Signature::new(vec![Type::F64; args.len()], vec![Type::F64]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let given = b.block_params(entry).to_vec();
        let v = make(&mut b, &given);
        b.ret(&[v]);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let bits: Vec<u64> = args.iter().map(|x| x.to_bits()).collect();
        f64::from_bits(run(&f, &mut BufferEnv { mem: vec![] }, &bits).unwrap()[0])
    }

    const ODD: [f64; 14] = [f64::NEG_INFINITY, -4503599627370497.0, -2.5, -1.0, -0.5, -0.49999999999999994, -0.0, 0.0, 5e-324, 0.49999999999999994,
        0.5, 2.5, 4503599627370497.0, f64::INFINITY];

    #[test]
    fn short_functions_and_extrema_agree_with_the_runtime() {
        use crate::numeric::Extremum;
        use lumen_common::ecma_math;
        for x in ODD {
            for (id, y) in [(I::Sqrt, x.sqrt()), (I::RoundEven, x.round_ties_even()), (I::Round, ecma_math::round(x, f64::floor)), (I::Sign, ecma_math::sign(x))] {
                let got = evaluated(&[x], |b, v| short(b, id, v[0]).unwrap());
                assert!(got.to_bits() == y.to_bits() || got.is_nan() && y.is_nan(), "{id:?} of {x}: {got} and not {y}");
            }
            for y in ODD {
                for (id, op) in [(I::Min, Extremum::Min), (I::Max, Extremum::Max)] {
                    let expected = op.ieee_f64(op.ieee_f64(x, y), 1.0);
                    let got = evaluated(&[x, y, 1.0], |b, v| extremum(b, id, v));
                    assert_eq!(got.to_bits(), expected.to_bits(), "{id:?} of {x} and {y}");
                }
            }
            for id in [I::Min, I::Max] { assert!(evaluated(&[x, f64::NAN, 1.0], |b, v| extremum(b, id, v)).is_nan()); }
        }
        for id in [I::Sqrt, I::RoundEven, I::Round, I::Sign] { assert!(evaluated(&[f64::NAN], |b, v| short(b, id, v[0]).unwrap()).is_nan()); }
    }

    #[test]
    fn a_length_of_any_dimension_follows_the_steps_of_the_runtime() {
        let (nan, inf) = (f64::NAN, f64::INFINITY);
        for xs in [&[-0.0][..], &[-3.0], &[3.0, -4.0, 12.0], &[1.0, 2.0, 3.0, 4.0], &[0.1, 0.2, 0.3], &[1e200, 1e200, 1e-200], &[5e-324; 3],
            &[0.0, -0.0, 0.0], &[nan, 1.0, 2.0], &[nan, -inf, 2.0], &[nan, 0.0, 0.0]] {
            let (got, y) = (evaluated(xs, |b, v| length(b, v)), lumen_common::ecma_math::hypot(xs, f64::sqrt));
            assert!(got.to_bits() == y.to_bits() || got.is_nan() && y.is_nan(), "{xs:?}: {got} and not {y}");
        }
    }

    #[test]
    fn only_arguments_that_registers_hold_are_computed() {
        let doubles = Rules::DOUBLE_NUMBERS;
        assert_eq!(computed(I::Min, doubles, &[Kind::Num; 12]), Some(Kind::Num));
        assert_eq!(computed(I::Max, Rules(0), &[Kind::Int, Kind::Int]), Some(Kind::Int));
        assert_eq!(computed(I::Max, Rules(0), &[Kind::Int, Kind::Num]), None);
        assert_eq!(computed(I::Min, doubles, &[]), None);
        assert_eq!(computed(I::Floor, doubles, &[Kind::Bool]), None);
        assert_eq!(computed(I::Hypot, Rules::MATH_DOMAIN_ERRORS, &[Kind::Num; 3]), None);
        assert_eq!(computed(I::ToFloat32, Rules(0), &[Kind::Num]), None);
        assert!(computes(I::Hypot, doubles, 3) && !computes(I::ToText, doubles, 1) && !computes(I::ToBig, doubles.with(Rules::DISTINCT_BIGINTS), 1));
    }

    #[test]
    fn numeric_predicates_and_rounded_result_policy() {
        let ids = [I::IsInteger, I::IsFinite, I::IsNan, I::Floor, I::Ceil, I::Truncate, I::Abs];
        let f = emitted(1, &ids, &[]);
        for x in [f64::NEG_INFINITY, -7.5, -0.0, 0.25, 4.0, 1e50, f64::INFINITY, f64::NAN] {
            let get = |id: Intrinsic| call(&f, id as u64, 2, &[Word::num(x)]);
            assert_eq!(get(I::IsFinite), Some(Word::bool(x.is_finite())));
            assert_eq!(get(I::IsNan), Some(Word::bool(x.is_nan())));
            assert_eq!(get(I::IsInteger), Some(Word::bool(x.is_finite() && x.trunc() == x)));
            if x.is_finite() {
                for (id, value) in [(I::Floor, x.floor()), (I::Ceil, x.ceil()), (I::Truncate, x.trunc()), (I::Abs, x.abs())] {
                    assert_eq!(get(id), Some(Word::num(value)));
                }
            }
        }
        let f = emitted(1, &ids, &[Rules::default(), Rules::INTEGRAL_ROUNDING]);
        assert_eq!(call(&f, I::Floor as u64, 2, &[Word::num(1.5)]), None);
        assert_eq!(call(&f, I::Abs as u64, 2, &[Word::int32(-7)]), None);
        assert_eq!(call(&f, I::IsInteger as u64, 2, &[Word::int(i64::MIN)]), Some(Word::bool(true)));
    }

    #[test]
    fn extrema_require_every_operand_and_preserve_signed_zero_at_any_position() {
        for n in 1..=MAX_FLOATS {
            let f = emitted(n, &[I::Min, I::Max], &[]);
            for i in 0..n {
                let mut args = vec![Word::num(0.0); n];
                args[i] = Word::num(-0.0);
                assert_eq!(call(&f, I::Min as u64, 2, &args), Some(Word::num(-0.0)));
                let expected = if n == 1 { -0.0 } else { 0.0 };
                assert_eq!(call(&f, I::Max as u64, 2, &args), Some(Word::num(expected)));
                args[i] = Word::num(n as f64);
                assert_eq!(call(&f, I::Max as u64, 2, &args), Some(Word::num(n as f64)));
                for miss in [Word::num(f64::NAN), Word::int(2), Word::NIL] {
                    args[i] = miss;
                    assert_eq!(call(&f, I::Min as u64, 2, &args), None);
                }
            }
        }
        let empty = emitted(0, &[I::Min, I::Max], &[]);
        assert_eq!(call(&empty, I::Min as u64, 2, &[]), None);
    }

    #[test]
    fn extrema_order_signed_zero_and_leave_nan_payloads_to_the_runtime() {
        let f = emitted(2, &[I::Min, I::Max], &[]);
        for (id, want) in [(I::Min, -0.0), (I::Max, 0.0)] {
            let get = |x, y| call(&f, id as u64, 2, &[Word::num(x), Word::num(y)]);
            assert_eq!(get(-0.0, 0.0), Some(Word::num(want)));
            assert_eq!(get(0.0, -0.0), Some(Word::num(want)));
            assert_eq!(get(f64::from_bits(0x7ff8_0000_0000_00ab), f64::NAN), None);
            assert_eq!(call(&f, id as u64, 2, &[Word::num(0.0), Word::int(1)]), None);
        }
    }
}
