//! IR-to-IR rewrites that run before lowering, so emitters only see operations the target has a
//! direct pattern for.
//!
//! Expansions that need control flow (unsigned 64-bit conversions, saturating truncations) split
//! the block and join through a block parameter, so the register allocator sees every temporary
//! instead of emitters needing hidden scratch registers.

use crate::ir::*;

/// Which operations the target implements natively.
#[derive(Clone, Copy, Debug)]
pub struct Legal {
    /// `FromUint` from I64.
    pub from_u64: bool,
    /// `ToUint` (unchecked).
    pub to_uint: bool,
    /// Saturating float → int conversions.
    pub to_int_sat: bool,
    /// `srem` defined for `MIN % -1` (x64 `idiv` faults on it).
    pub srem_min_neg1: bool,
    pub fcopysign: bool,
    pub js_to_i32: bool,
    /// `ToSint` gives the least integer out of range and for NaN.
    pub least_out_of_range: bool,
    pub checked_i32: bool,
    /// CheckedBinary add / sub on I64.
    pub checked_i64: bool,
    /// Products of 64 bits, which cost less than a division, and [`BinaryOp::UmulHigh`].
    pub wide_products: bool,
}

/// Where instructions go that are made before the one they replace.
struct Before<'a> {
    func: &'a mut Function,
    block: usize,
}

impl Before<'_> {
    fn put(&mut self, data: InstData) -> Value {
        append(self.func, Block(self.block as u32), data).expect("a value")
    }

    fn binary(&mut self, op: BinaryOp, a: Value, b: Value) -> Value {
        self.put(InstData::Binary { op, args: [a, b] })
    }

    fn int(&mut self, ty: Type, imm: i64) -> Value {
        self.put(InstData::Iconst { ty, imm })
    }

    fn float(&mut self, x: f64) -> Value {
        self.put(InstData::F64const { bits: x.to_bits() })
    }

    fn convert(&mut self, op: ConvOp, to: Type, arg: Value) -> Value {
        self.put(InstData::Convert { op, to, arg })
    }
}

/// Replace each binary operation that is `wanted` by what `make` does with it.
fn replace_binary(func: &mut Function, wanted: impl Fn(&Function, BinaryOp, [Value; 2]) -> bool, make: impl Fn(&mut Before, BinaryOp, [Value; 2]) -> InstData) {
    let of = |func: &Function, i: Inst| match *func.inst(i) {
        InstData::Binary { op, args } if wanted(func, op, args) => Some((op, args)),
        _ => None,
    };
    for k in 0..func.layout.len() {
        let block = func.layout[k].index();
        if !func.blocks[block].insts.iter().any(|&i| of(func, i).is_some()) {
            continue;
        }
        for i in std::mem::take(&mut func.blocks[block].insts) {
            if let Some((op, args)) = of(func, i) {
                let data = make(&mut Before { func: &mut *func, block }, op, args);
                func.insts[i.index()] = data;
            }
            func.blocks[block].insts.push(i);
        }
    }
}

/// Compute each [`BinaryOp::Frem`] with operations that every target has.
pub fn expand_remainders(func: &mut Function) {
    replace_binary(func, |_, op, _| op == BinaryOp::Frem, |b, _, [x, k]| {
        let left = left_over(b, x, k);
        InstData::Binary { op: BinaryOp::Fcopysign, args: [left, x] }
    });
}

/// [`BinaryOp::Frem`] of `x` and `k`, but for its sign.
fn left_over(b: &mut Before, x: Value, k: Value) -> Value {
    use BinaryOp::*;
    let Some(size) = b.func.const_bits(k).map(f64::from_bits) else { return left_over_any(b, x, k) };
    if !(1.0..=BinaryOp::MOST_DIVISOR).contains(&size) {
        return x;
    }
    // A division by a power of two is exact, also of dividends that are not the integer they were made of.
    let exact = size.to_bits() << 12 == 0;
    if let Some(n) = b.func.i64_source(x).filter(|_| !exact) {
        let by = b.int(Type::I64, size as i64);
        let left = b.binary(Srem, n, by);
        return b.convert(ConvOp::FromSint, Type::F64, left);
    }
    let a = b.put(InstData::Unary { op: UnaryOp::Fabs, arg: x });
    let part = b.float(size.recip());
    let quotient = b.binary(Fmul, a, part);
    // The product is at most a third from the exact quotient, so the whole number nearest to it is less than one
    // from that: what is left is less than the divisor, of either sign. It is exact, as the multiple is none or at most
    // twice the dividend.
    let n = b.put(InstData::Unary { op: if exact { UnaryOp::Trunc } else { UnaryOp::Nearest }, arg: quotient });
    let multiple = b.binary(Fmul, n, k);
    let left = b.binary(Fsub, a, multiple);
    if exact {
        return left;
    }
    let zero = b.float(0.0);
    let below = b.put(InstData::FloatCmp { cc: FloatCC::Lt, args: [left, zero] });
    let more = b.binary(Fadd, left, k);
    b.put(InstData::Select { cond: below, if_true: more, if_false: left })
}

/// [`left_over`] by a divisor that is no constant.
fn left_over_any(b: &mut Before, x: Value, k: Value) -> Value {
    use BinaryOp::*;
    let a = b.put(InstData::Unary { op: UnaryOp::Fabs, arg: x });
    // The quotient is less than one from the exact one, so it may have been rounded up to the next whole number.
    // The multiple is exact, and so is what is left.
    let quotient = b.binary(Fdiv, a, k);
    let n = b.put(InstData::Unary { op: UnaryOp::Trunc, arg: quotient });
    let multiple = b.binary(Fmul, n, k);
    let left = b.binary(Fsub, a, multiple);
    let zero = b.float(0.0);
    let below = b.put(InstData::FloatCmp { cc: FloatCC::Lt, args: [left, zero] });
    let more = b.binary(Fadd, left, k);
    b.put(InstData::Select { cond: below, if_true: more, if_false: left })
}

/// Compute each [`BinaryOp::UmulHigh`] with products of 64 bits.
pub fn expand_high_products(func: &mut Function) {
    use BinaryOp::*;
    replace_binary(func, |_, op, _| op == UmulHigh, |b, _, args| {
        let (half, low) = (b.int(Type::I64, 32), b.int(Type::I64, 0xffff_ffff));
        let [x, y] = args.map(|v| (b.binary(Band, v, low), b.binary(Ushr, v, half)));
        let least = b.binary(Imul, x.0, y.0);
        let least = b.binary(Ushr, least, half);
        let one = b.binary(Imul, x.1, y.0);
        let one = b.binary(Iadd, one, least);
        let other = b.binary(Imul, x.0, y.1);
        let part = b.binary(Band, one, low);
        let other = b.binary(Iadd, other, part);
        let (one, other) = (b.binary(Ushr, one, half), b.binary(Ushr, other, half));
        let most = b.binary(Imul, x.1, y.1);
        let most = b.binary(Iadd, most, one);
        InstData::Binary { op: Iadd, args: [most, other] }
    });
}

/// The constant that an I32 is divided by, when [`crate::divmagic`] has a multiplier for it.
fn short_divisor(func: &Function, op: BinaryOp, by: Value) -> Option<i64> {
    use BinaryOp::*;
    let bits = func.const_bits(by).filter(|_| func.value_type(by) == Type::I32)? as u32;
    match op {
        Udiv | Urem => Some(i64::from(bits)).filter(|_| bits != 0 && !bits.is_power_of_two()),
        Sdiv | Srem => Some(i64::from(bits as i32)).filter(|&d| !matches!(d, -1..=1) && d != i64::from(i32::MIN)),
        _ => None,
    }
}

/// Divide I32s by constants with products of 64 bits, see [`crate::divmagic`].
fn multiply_short_divisions(func: &mut Function) {
    use BinaryOp::*;
    replace_binary(func, |f, op, [_, by]| short_divisor(f, op, by).is_some(), |b, op, [n, by]| {
        let d = short_divisor(b.func, op, by).expect("a constant divisor");
        let size = d.unsigned_abs() as u32;
        let signed = matches!(op, Sdiv | Srem);
        let wide = b.convert(if signed { ConvOp::Sext } else { ConvOp::Uext }, Type::I64, n);
        let (m, add, s) = if signed {
            let (m, s) = crate::divmagic::signed32(size as i32);
            (m as u32, false, s)
        } else {
            crate::divmagic::unsigned32(size)
        };
        let m = b.int(Type::I64, m.into());
        let product = b.binary(Imul, wide, m);
        let quotient = if add {
            let (half, one, more) = (b.int(Type::I64, 32), b.int(Type::I64, 1), b.int(Type::I64, i64::from(s) - 1));
            let q = b.binary(Ushr, product, half);
            let left = b.binary(Isub, wide, q);
            let left = b.binary(Ushr, left, one);
            let q = b.binary(Iadd, left, q);
            b.binary(Ushr, q, more)
        } else {
            let by = b.int(Type::I64, i64::from(s) + 32);
            b.binary(if signed { Sshr } else { Ushr }, product, by)
        };
        let mut last = InstData::Convert { op: ConvOp::Wrap, to: Type::I32, arg: quotient };
        if signed {
            // One more for what is below zero, which was rounded down.
            let (q, top) = (b.put(last), b.int(Type::I32, 31));
            let below = b.binary(Ushr, n, top);
            last = InstData::Binary { op: Iadd, args: [q, below] };
        }
        let args = match op {
            Srem | Urem => {
                let (q, size) = (b.put(last), b.int(Type::I32, i64::from(size as i32)));
                [n, b.binary(Imul, q, size)]
            }
            Sdiv if d < 0 => [b.int(Type::I32, 0), b.put(last)],
            _ => return last,
        };
        InstData::Binary { op: Isub, args }
    });
}

pub fn legalize(func: &mut Function, legal: Legal) {
    expand_remainders(func);
    if legal.wide_products {
        multiply_short_divisions(func);
    } else {
        expand_high_products(func);
    }
    if legal.least_out_of_range && !legal.js_to_i32 {
        convert_for_tests(func);
    }
    for k in 0..func.layout.len() {
        for n in 0..func.blocks[func.layout[k].index()].insts.len() {
            let i = func.blocks[func.layout[k].index()].insts[n];
            // (A register holds an I32 with its upper half zero.)
            if let InstData::Convert { op: ConvOp::Sext, to, arg } = *func.inst(i) {
                if never_negative(func, arg) {
                    func.insts[i.index()] = InstData::Convert { op: ConvOp::Uext, to, arg };
                }
            }
        }
    }
    // Work over a snapshot of placed instructions; expansions queue what they create.
    let mut work: Vec<Inst> = Vec::with_capacity(func.insts.len());
    for &b in &func.layout {
        work.extend_from_slice(&func.blocks[b.index()].insts);
    }
    work.reverse();
    // The block each placed instruction was in (a hint: expansions move instructions, which
    // `locate` then finds by a full scan).
    let mut home: Vec<Option<Block>> = vec![None; func.insts.len()];
    for &b in &func.layout {
        for &i in &func.blocks[b.index()].insts {
            home[i.index()] = Some(b);
        }
    }
    while let Some(inst) = work.pop() {
        if !needs_rewrite(func, func.inst(inst), legal) {
            continue;
        }
        let data = func.inst(inst).clone();
        let hint = home.get(inst.index()).copied().flatten();
        let Some((block, pos)) = locate(func, inst, hint) else {
            continue;
        };
        match data {
            InstData::CheckedBinary { op, args: [a, b] } if func.value_type(a) == Type::I64 => {
                // Overflow when the result's sign differs from both addends' (or, for a
                // difference, from the minuend's when the operands' signs differ).
                let results = func.results(inst).to_vec();
                let mut p = pos;
                let mut ins = |func: &mut Function, data| {
                    let value = insert(func, block, p, data);
                    p += 1;
                    value
                };
                let bin = |op, x, y| InstData::Binary { op, args: [x, y] };
                let konst = |func: &Function, v: Value| match func.values[v.index()].def {
                    ValueDef::Result(i, 0) => match func.inst(i) {
                        InstData::Iconst { imm, .. } => Some(*imm),
                        _ => None,
                    },
                    _ => None,
                };
                // A constant operand fixes the direction: x + c (c > 0) overflowed exactly
                // when the result is below x, and so on: one compare.
                let (x, k) = match (konst(func, a), konst(func, b)) {
                    (_, Some(k)) => (a, Some(k)),
                    (Some(k), _) if op == CheckedOp::IaddOv => (b, Some(k)),
                    _ => (a, None),
                };
                if let Some(k) = k.filter(|&k| k != 0) {
                    let z = if op == CheckedOp::IaddOv {
                        ins(func, bin(BinaryOp::Iadd, a, b))
                    } else {
                        ins(func, bin(BinaryOp::Isub, a, b))
                    };
                    let grows = (k > 0) == (op == CheckedOp::IaddOv);
                    let cc = if grows { IntCC::Slt } else { IntCC::Sgt };
                    let overflow = ins(func, InstData::IntCmp { cc, args: [z, x] });
                    func.replace_uses(results[0], z);
                    func.replace_uses(results[1], overflow);
                    func.blocks[block.index()].insts.retain(|&i| i != inst);
                    continue;
                }
                let (z, x, y) = if op == CheckedOp::IaddOv {
                    let z = ins(func, bin(BinaryOp::Iadd, a, b));
                    let x = ins(func, bin(BinaryOp::Bxor, a, z));
                    (z, x, ins(func, bin(BinaryOp::Bxor, b, z)))
                } else {
                    let z = ins(func, bin(BinaryOp::Isub, a, b));
                    let x = ins(func, bin(BinaryOp::Bxor, a, b));
                    (z, x, ins(func, bin(BinaryOp::Bxor, a, z)))
                };
                let sign = ins(func, bin(BinaryOp::Band, x, y));
                let zero = ins(func, InstData::Iconst { ty: Type::I64, imm: 0 });
                let overflow = ins(
                    func,
                    InstData::IntCmp {
                        cc: IntCC::Slt,
                        args: [sign, zero],
                    },
                );
                func.replace_uses(results[0], z);
                func.replace_uses(results[1], overflow);
                func.blocks[block.index()].insts.retain(|&i| i != inst);
            }
            InstData::CheckedBinary { op, args: [a, b] } => {
                let results = func.results(inst).to_vec();
                let mut p = pos;
                let mut ins = |func: &mut Function, data| {
                    let value = insert(func, block, p, data);
                    p += 1;
                    value
                };
                let a = ins(
                    func,
                    InstData::Convert {
                        op: ConvOp::Sext,
                        to: Type::I64,
                        arg: a,
                    },
                );
                let b = ins(
                    func,
                    InstData::Convert {
                        op: ConvOp::Sext,
                        to: Type::I64,
                        arg: b,
                    },
                );
                let op = match op {
                    CheckedOp::IaddOv => BinaryOp::Iadd,
                    CheckedOp::IsubOv => BinaryOp::Isub,
                    CheckedOp::ImulOv => BinaryOp::Imul,
                };
                let wide = ins(func, InstData::Binary { op, args: [a, b] });
                let value = ins(
                    func,
                    InstData::Convert {
                        op: ConvOp::Wrap,
                        to: Type::I32,
                        arg: wide,
                    },
                );
                let back = ins(
                    func,
                    InstData::Convert {
                        op: ConvOp::Sext,
                        to: Type::I64,
                        arg: value,
                    },
                );
                let overflow = ins(
                    func,
                    InstData::IntCmp {
                        cc: IntCC::Ne,
                        args: [wide, back],
                    },
                );
                func.replace_uses(results[0], value);
                func.replace_uses(results[1], overflow);
                func.blocks[block.index()].insts.retain(|&i| i != inst);
            }
            InstData::Unary {
                op: UnaryOp::Eqz,
                arg,
            } => {
                let ty = func.value_type(arg);
                let zero = insert(func, block, pos, InstData::Iconst { ty, imm: 0 });
                func.insts[inst.index()] = InstData::IntCmp {
                    cc: IntCC::Eq,
                    args: [arg, zero],
                };
            }
            InstData::Binary {
                op: BinaryOp::Srem,
                args: [a, b],
            } if !legal.srem_min_neg1 && !other_than_minus_one(func, b) => {
                // x % -1 == x % 1 == 0, and a divisor of 1 cannot fault.
                let ty = func.value_type(b);
                let m1 = insert(func, block, pos, InstData::Iconst { ty, imm: -1 });
                let one = insert(func, block, pos + 1, InstData::Iconst { ty, imm: 1 });
                let is = insert(
                    func,
                    block,
                    pos + 2,
                    InstData::IntCmp {
                        cc: IntCC::Eq,
                        args: [b, m1],
                    },
                );
                let safe = insert(
                    func,
                    block,
                    pos + 3,
                    InstData::Select {
                        cond: is,
                        if_true: one,
                        if_false: b,
                    },
                );
                func.insts[inst.index()] = InstData::Binary {
                    op: BinaryOp::Srem,
                    args: [a, safe],
                };
            }
            InstData::Binary {
                op: BinaryOp::Fcopysign,
                args: [a, b],
            } if !legal.fcopysign => {
                let fty = func.value_type(a);
                let ity = if fty == Type::F32 {
                    Type::I32
                } else {
                    Type::I64
                };
                let sign: i64 = if fty == Type::F32 {
                    0x8000_0000u32 as i32 as i64
                } else {
                    i64::MIN
                };
                let mut p = pos;
                let mut ins = |func: &mut Function, d: InstData| {
                    let v = insert(func, block, p, d);
                    p += 1;
                    v
                };
                let ai = ins(
                    func,
                    InstData::Convert {
                        op: ConvOp::Bitcast,
                        to: ity,
                        arg: a,
                    },
                );
                let bi = ins(
                    func,
                    InstData::Convert {
                        op: ConvOp::Bitcast,
                        to: ity,
                        arg: b,
                    },
                );
                let s = ins(func, InstData::Iconst { ty: ity, imm: sign });
                let ns = ins(
                    func,
                    InstData::Iconst {
                        ty: ity,
                        imm: !sign,
                    },
                );
                let am = ins(
                    func,
                    InstData::Binary {
                        op: BinaryOp::Band,
                        args: [ai, ns],
                    },
                );
                let bm = ins(
                    func,
                    InstData::Binary {
                        op: BinaryOp::Band,
                        args: [bi, s],
                    },
                );
                let r = ins(
                    func,
                    InstData::Binary {
                        op: BinaryOp::Bor,
                        args: [am, bm],
                    },
                );
                func.insts[inst.index()] = InstData::Convert {
                    op: ConvOp::Bitcast,
                    to: fty,
                    arg: r,
                };
            }
            InstData::Convert {
                op: ConvOp::FromUint,
                to,
                arg,
            } if !legal.from_u64 => {
                if func.value_type(arg) == Type::I32 {
                    let wide = insert(
                        func,
                        block,
                        pos,
                        InstData::Convert {
                            op: ConvOp::Uext,
                            to: Type::I64,
                            arg,
                        },
                    );
                    func.insts[inst.index()] = InstData::Convert {
                        op: ConvOp::FromSint,
                        to,
                        arg: wide,
                    };
                } else {
                    expand_from_u64(func, block, pos, inst, to, arg);
                }
            }
            InstData::Convert {
                op: ConvOp::ToUint,
                to,
                arg,
            } if !legal.to_uint => {
                if to == Type::I32 {
                    let wide = insert(
                        func,
                        block,
                        pos,
                        InstData::Convert {
                            op: ConvOp::ToSint,
                            to: Type::I64,
                            arg,
                        },
                    );
                    func.insts[inst.index()] = InstData::Convert {
                        op: ConvOp::Wrap,
                        to: Type::I32,
                        arg: wide,
                    };
                } else {
                    expand_to_u64(func, block, pos, inst, arg);
                }
            }
            InstData::Convert {
                op: ConvOp::ToInt32Modulo,
                arg,
                ..
            } if !legal.js_to_i32 && func.value_type(arg) == Type::F64 => {
                let created = expand_js_to_i32(func, block, pos, inst, arg, legal);
                work.push(created);
            }
            InstData::Convert {
                op: ConvOp::ToInt32Modulo,
                arg,
                ..
            } if !legal.js_to_i32 => {
                let x = insert(
                    func,
                    block,
                    pos,
                    InstData::Unary {
                        op: UnaryOp::Trunc,
                        arg,
                    },
                );
                let scale = insert(
                    func,
                    block,
                    pos + 1,
                    InstData::F64const {
                        bits: 4294967296.0f64.to_bits(),
                    },
                );
                let quotient = insert(
                    func,
                    block,
                    pos + 2,
                    InstData::Binary {
                        op: BinaryOp::Fdiv,
                        args: [x, scale],
                    },
                );
                let quotient = insert(
                    func,
                    block,
                    pos + 3,
                    InstData::Unary {
                        op: UnaryOp::Floor,
                        arg: quotient,
                    },
                );
                let multiple = insert(
                    func,
                    block,
                    pos + 4,
                    InstData::Binary {
                        op: BinaryOp::Fmul,
                        args: [quotient, scale],
                    },
                );
                let reduced = insert(
                    func,
                    block,
                    pos + 5,
                    InstData::Binary {
                        op: BinaryOp::Fsub,
                        args: [x, multiple],
                    },
                );
                func.insts[inst.index()] = InstData::Convert {
                    op: ConvOp::ToUintSat,
                    to: Type::I32,
                    arg: reduced,
                };
                work.push(inst);
            }
            InstData::Convert {
                op: op @ (ConvOp::ToSintSat | ConvOp::ToUintSat),
                to,
                arg,
            } if !legal.to_int_sat => {
                let created = expand_sat(func, block, pos, inst, op == ConvOp::ToSintSat, to, arg);
                work.extend(created);
            }
            _ => {}
        }
    }
    func.resolve_aliases();
}

/// Whether `v` is an integer constant other than -1: a remainder by it cannot fault.
fn other_than_minus_one(func: &Function, v: Value) -> bool {
    match func.values[func.resolve(v).index()].def {
        ValueDef::Result(i, 0) => match *func.inst(i) {
            InstData::Iconst { ty, imm } => crate::eval::iconst(ty, imm) != crate::eval::iconst(ty, -1),
            _ => false,
        },
        _ => false,
    }
}

/// Whether `legalize` rewrites an instruction of this shape (its match arms' patterns).
fn needs_rewrite(func: &Function, data: &InstData, legal: Legal) -> bool {
    match data {
        InstData::CheckedBinary { args, .. } if func.value_type(args[0]) == Type::I64 => {
            !legal.checked_i64
        }
        InstData::CheckedBinary { .. } => !legal.checked_i32,
        InstData::Unary {
            op: UnaryOp::Eqz, ..
        } => true,
        InstData::Binary {
            op: BinaryOp::Srem,
            args: [_, b],
        } => !legal.srem_min_neg1 && !other_than_minus_one(func, *b),
        InstData::Binary {
            op: BinaryOp::Fcopysign,
            ..
        } => !legal.fcopysign,
        InstData::Convert {
            op: ConvOp::FromUint,
            ..
        } => !legal.from_u64,
        InstData::Convert {
            op: ConvOp::ToUint, ..
        } => !legal.to_uint,
        InstData::Convert {
            op: ConvOp::ToSintSat | ConvOp::ToUintSat,
            ..
        } => !legal.to_int_sat,
        InstData::Convert {
            op: ConvOp::ToInt32Modulo,
            ..
        } => !legal.js_to_i32,
        _ => false,
    }
}

fn locate(func: &Function, inst: Inst, hint: Option<Block>) -> Option<(Block, usize)> {
    if let Some(b) = hint {
        if let Some(p) = func.blocks[b.index()].insts.iter().position(|&i| i == inst) {
            return Some((b, p));
        }
    }
    for &b in &func.layout {
        if let Some(p) = func.blocks[b.index()].insts.iter().position(|&i| i == inst) {
            return Some((b, p));
        }
    }
    None
}

/// Insert a single-result instruction at `pos` in `block`.
fn insert(func: &mut Function, block: Block, pos: usize, data: InstData) -> Value {
    let inst = func.make_inst(data);
    func.blocks[block.index()].insts.insert(pos, inst);
    func.results(inst)[0]
}

fn append(func: &mut Function, block: Block, data: InstData) -> Option<Value> {
    let inst = func.make_inst(data);
    func.blocks[block.index()].insts.push(inst);
    func.results(inst).first().copied()
}

fn new_block_after(func: &mut Function, after: Block) -> Block {
    let b = func.create_block();
    let at = func.layout.iter().position(|&x| x == after).unwrap();
    func.layout.insert(at + 1, b);
    b
}

/// Split `block` before instruction index `pos`: the instructions from `pos` on (which must start
/// with `inst`, removed) move to a new join block whose single parameter replaces `inst`'s result.
/// Returns `(join, param)`; `block` is left unterminated.
fn split_at(func: &mut Function, block: Block, pos: usize, inst: Inst, ty: Type) -> (Block, Value) {
    let join = new_block_after(func, block);
    let tail = func.blocks[block.index()].insts.split_off(pos);
    debug_assert_eq!(tail[0], inst);
    func.blocks[join.index()].insts = tail[1..].into();
    let p = func.append_block_param(join, ty);
    let r = func.results(inst)[0];
    func.replace_uses(r, p);
    (join, p)
}

fn jump(func: &mut Function, from: Block, to: Block, args: Vec<Value>) {
    append(
        func,
        from,
        InstData::Jump {
            dest: BlockCall { block: to, args: args.into() },
        },
    );
}

fn brif(func: &mut Function, from: Block, cond: Value, then: Block, else_: Block) {
    append(
        func,
        from,
        InstData::Brif {
            cond,
            then: BlockCall {
                block: then,
                args: ValueList::new(),
            },
            else_: BlockCall {
                block: else_,
                args: ValueList::new(),
            },
            odds: Odds::default(),
        },
    );
}

fn fconst(ty: Type, v: f64) -> InstData {
    if ty == Type::F32 {
        InstData::F32const {
            bits: (v as f32).to_bits(),
        }
    } else {
        InstData::F64const { bits: v.to_bits() }
    }
}

/// `u64 → float`: values below 2^63 convert signed; larger ones are halved (keeping the low bit
/// for correct rounding), converted, and doubled.
fn expand_from_u64(func: &mut Function, block: Block, pos: usize, inst: Inst, to: Type, x: Value) {
    let (join, _) = split_at(func, block, pos, inst, to);
    let small = new_block_after(func, block);
    let big = new_block_after(func, small);
    let zero = append(
        func,
        block,
        InstData::Iconst {
            ty: Type::I64,
            imm: 0,
        },
    )
    .unwrap();
    let neg = append(
        func,
        block,
        InstData::IntCmp {
            cc: IntCC::Slt,
            args: [x, zero],
        },
    )
    .unwrap();
    brif(func, block, neg, big, small);

    let r1 = append(
        func,
        small,
        InstData::Convert {
            op: ConvOp::FromSint,
            to,
            arg: x,
        },
    )
    .unwrap();
    jump(func, small, join, vec![r1]);

    let one = append(
        func,
        big,
        InstData::Iconst {
            ty: Type::I64,
            imm: 1,
        },
    )
    .unwrap();
    let h = append(
        func,
        big,
        InstData::Binary {
            op: BinaryOp::Ushr,
            args: [x, one],
        },
    )
    .unwrap();
    let l = append(
        func,
        big,
        InstData::Binary {
            op: BinaryOp::Band,
            args: [x, one],
        },
    )
    .unwrap();
    let t = append(
        func,
        big,
        InstData::Binary {
            op: BinaryOp::Bor,
            args: [h, l],
        },
    )
    .unwrap();
    let f = append(
        func,
        big,
        InstData::Convert {
            op: ConvOp::FromSint,
            to,
            arg: t,
        },
    )
    .unwrap();
    let r2 = append(
        func,
        big,
        InstData::Binary {
            op: BinaryOp::Fadd,
            args: [f, f],
        },
    )
    .unwrap();
    jump(func, big, join, vec![r2]);
}

/// Unchecked `float → u64` for inputs in `[0, 2^64)`.
fn expand_to_u64(func: &mut Function, block: Block, pos: usize, inst: Inst, x: Value) {
    let fty = func.value_type(x);
    let (join, _) = split_at(func, block, pos, inst, Type::I64);
    let small = new_block_after(func, block);
    let big = new_block_after(func, small);
    let c = append(func, block, fconst(fty, 9223372036854775808.0)).unwrap();
    let ge = append(
        func,
        block,
        InstData::FloatCmp {
            cc: FloatCC::Ge,
            args: [x, c],
        },
    )
    .unwrap();
    brif(func, block, ge, big, small);

    let r1 = append(
        func,
        small,
        InstData::Convert {
            op: ConvOp::ToSint,
            to: Type::I64,
            arg: x,
        },
    )
    .unwrap();
    jump(func, small, join, vec![r1]);

    let d = append(
        func,
        big,
        InstData::Binary {
            op: BinaryOp::Fsub,
            args: [x, c],
        },
    )
    .unwrap();
    let t = append(
        func,
        big,
        InstData::Convert {
            op: ConvOp::ToSint,
            to: Type::I64,
            arg: d,
        },
    )
    .unwrap();
    let m = append(
        func,
        big,
        InstData::Iconst {
            ty: Type::I64,
            imm: i64::MIN,
        },
    )
    .unwrap();
    let r2 = append(
        func,
        big,
        InstData::Binary {
            op: BinaryOp::Bxor,
            args: [t, m],
        },
    )
    .unwrap();
    jump(func, big, join, vec![r2]);
}

/// `ToInt32` of a double: below 2^63 in magnitude the truncation to 64 bits is exact and its low
/// half is the result; NaN, the infinities and larger magnitudes take the reduction modulo 2^32
/// in a cold block. Returns the saturating conversion there, which may need legalizing itself.
fn expand_js_to_i32(func: &mut Function, block: Block, pos: usize, inst: Inst, x: Value, legal: Legal) -> Inst {
    let join = new_block_after(func, block);
    let tail = func.blocks[block.index()].insts.split_off(pos);
    func.blocks[join.index()].insts = tail;
    let all = func.append_block_param(join, Type::I64);
    func.insts[inst.index()] = InstData::Convert { op: ConvOp::Wrap, to: Type::I32, arg: all };
    let fast = new_block_after(func, block);
    let slow = new_block_after(func, fast);
    func.blocks[slow.index()].cold = true;
    let wide = if legal.least_out_of_range {
        let wide = append(func, block, InstData::Convert { op: ConvOp::ToSint, to: Type::I64, arg: x }).unwrap();
        let least = append(func, block, InstData::Iconst { ty: Type::I64, imm: i64::MIN }).unwrap();
        let small = append(func, block, InstData::IntCmp { cc: IntCC::Ne, args: [wide, least] }).unwrap();
        brif(func, block, small, fast, slow);
        wide
    } else {
        let size = append(func, block, InstData::Unary { op: UnaryOp::Fabs, arg: x }).unwrap();
        let limit = append(func, block, fconst(Type::F64, 9223372036854775808.0)).unwrap();
        let small = append(func, block, InstData::FloatCmp { cc: FloatCC::Lt, args: [size, limit] }).unwrap();
        brif(func, block, small, fast, slow);
        append(func, fast, InstData::Convert { op: ConvOp::ToSint, to: Type::I64, arg: x }).unwrap()
    };
    jump(func, fast, join, vec![wide]);
    let (conv, r) = reduced(func, slow, x);
    jump(func, slow, join, vec![r]);
    conv
}

/// `x` modulo 2^32 at the end of `slow`, wherever it is, and the conversion there that may need legalizing.
fn reduced(func: &mut Function, slow: Block, x: Value) -> (Inst, Value) {
    let t = append(func, slow, InstData::Unary { op: UnaryOp::Trunc, arg: x }).unwrap();
    let scale = append(func, slow, fconst(Type::F64, 4294967296.0)).unwrap();
    let q = append(func, slow, InstData::Binary { op: BinaryOp::Fdiv, args: [t, scale] }).unwrap();
    let q = append(func, slow, InstData::Unary { op: UnaryOp::Floor, arg: q }).unwrap();
    let m = append(func, slow, InstData::Binary { op: BinaryOp::Fmul, args: [q, scale] }).unwrap();
    let reduced = append(func, slow, InstData::Binary { op: BinaryOp::Fsub, args: [t, m] }).unwrap();
    let conv = func.make_inst(InstData::Convert { op: ConvOp::ToUintSat, to: Type::I32, arg: reduced });
    func.blocks[slow.index()].insts.push(conv);
    let r = append(func, slow, InstData::Convert { op: ConvOp::Uext, to: Type::I64, arg: func.results(conv)[0] }).unwrap();
    (conv, r)
}

/// How far behind the test of a number its conversion is looked for.
const NEAR: usize = 6;

/// A branch on whether numbers are any, in rare code when they are not, before their `ToInt32`: the
/// conversion to 64 bits fails for those that are none as for the ones out of range, so that it is the test.
fn convert_for_tests(func: &mut Function) {
    func.resolve_aliases();
    let mut into = vec![0u32; func.blocks.len()];
    let mut uses = vec![0u32; func.values.len()];
    let mut any = false;
    for &b in &func.layout {
        for &i in &func.blocks[b.index()].insts {
            func.inst(i).for_each_arg(|a| uses[a.index()] += 1);
            any |= matches!(func.inst(i), InstData::Convert { op: ConvOp::ToInt32Modulo, .. });
        }
        func.successors(b).for_each(|s| into[s.index()] += 1);
    }
    if !any {
        return;
    }
    for b in func.layout.clone() {
        let Some(t) = func.terminator(b) else { continue };
        let InstData::Brif { cond, then, else_, .. } = func.inst(t).clone() else { continue };
        if func.blocks[b.index()].cold || !func.blocks[else_.block.index()].cold || into[then.block.index()] != 1 {
            continue;
        }
        let mut tests = Vec::new();
        let Some(tested) = numbers_tested(func, cond, &uses, &mut tests) else { continue };
        // The conversions on the usual way.
        let mut found: Vec<(Value, Vec<Inst>)> = Vec::new();
        let mut at = then.block;
        for _ in 0..NEAR {
            for &i in &func.blocks[at.index()].insts {
                let InstData::Convert { op: ConvOp::ToInt32Modulo, arg, .. } = *func.inst(i) else { continue };
                if tested.contains(&arg) {
                    match found.iter_mut().find(|f| f.0 == arg) {
                        Some(f) => f.1.push(i),
                        None => found.push((arg, vec![i])),
                    }
                }
            }
            let mut usual = func.successors(at).filter(|s| !func.blocks[s.index()].cold);
            let (Some(next), None) = (usual.next(), usual.next()) else { break };
            if into[next.index()] != 1 {
                break;
            }
            at = next;
        }
        // One compare tests two of them.
        let left: Vec<Value> = tested.iter().copied().filter(|x| !found.iter().any(|f| f.0 == *x)).collect();
        if left.len().div_ceil(2) >= tested.len().div_ceil(2) {
            continue;
        }
        func.blocks[b.index()].insts.retain(|i| *i != t && !tests.contains(i));
        let number = |func: &mut Function, b: Block, x: Value| append(func, b, InstData::FloatCmp { cc: FloatCC::Eq, args: [x, x] }).unwrap();
        let mut from = b;
        if !left.is_empty() {
            let mut all = number(func, from, left[0]);
            for &x in &left[1..] {
                let one = number(func, from, x);
                all = append(func, from, InstData::Binary { op: BinaryOp::Band, args: [all, one] }).unwrap();
            }
            let next = new_block_after(func, from);
            let data = InstData::Brif { cond: all, then: BlockCall { block: next, args: ValueList::new() }, else_: else_.clone(), odds: Odds::default() };
            append(func, from, data);
            from = next;
        }
        for (x, all) in found {
            let wide = append(func, from, InstData::Convert { op: ConvOp::ToSint, to: Type::I64, arg: x }).unwrap();
            let least = append(func, from, InstData::Iconst { ty: Type::I64, imm: i64::MIN }).unwrap();
            let small = append(func, from, InstData::IntCmp { cc: IntCC::Ne, args: [wide, least] }).unwrap();
            let fast = new_block_after(func, from);
            let join = new_block_after(func, fast);
            let odd = new_block_after(func, join);
            let slow = new_block_after(func, odd);
            func.blocks[odd.index()].cold = true;
            func.blocks[slow.index()].cold = true;
            brif(func, from, small, fast, odd);
            jump(func, fast, join, vec![wide]);
            let is = number(func, odd, x);
            append(func, odd, InstData::Brif { cond: is, then: BlockCall { block: slow, args: ValueList::new() }, else_: else_.clone(), odds: Odds::default() });
            let r = reduced(func, slow, x).1;
            jump(func, slow, join, vec![r]);
            let one = func.append_block_param(join, Type::I64);
            for i in all {
                func.insts[i.index()] = InstData::Convert { op: ConvOp::Wrap, to: Type::I32, arg: one };
            }
            from = join;
        }
        append(func, from, InstData::Jump { dest: then });
    }
}

/// The values that `cond`, only made for one branch, says of that they are numbers, when that is all it says,
/// and the instructions it does that with.
fn numbers_tested(func: &Function, cond: Value, uses: &[u32], by: &mut Vec<Inst>) -> Option<Vec<Value>> {
    if uses[cond.index()] != 1 {
        return None;
    }
    let ValueDef::Result(i, 0) = func.values[cond.index()].def else { return None };
    by.push(i);
    match *func.inst(i) {
        InstData::FloatCmp { cc: FloatCC::Eq, args: [x, y] } if func.value_type(x) == Type::F64 => Some(if x == y { vec![x] } else { return None }),
        InstData::Binary { op: BinaryOp::Band, args: [a, b] } => {
            let mut all = numbers_tested(func, a, uses, by)?;
            all.extend(numbers_tested(func, b, uses, by)?);
            Some(all)
        }
        _ => None,
    }
}

/// Saturating truncation: NaN → 0, below range → MIN, above → MAX, else the unchecked form.
/// Returns created instructions that may need legalizing themselves.
fn expand_sat(
    func: &mut Function,
    block: Block,
    pos: usize,
    inst: Inst,
    signed: bool,
    to: Type,
    x: Value,
) -> Vec<Inst> {
    let fty = func.value_type(x);
    // Exclusive bounds: in range iff lo < x < hi (see the wasm translator's `trunc`).
    let (lo, hi): (f64, f64) = match (to, signed, fty) {
        (Type::I32, true, Type::F64) => (-2147483649.0, 2147483648.0),
        (Type::I32, true, _) => (-2147483904.0, 2147483648.0),
        (Type::I32, false, _) => (-1.0, 4294967296.0),
        (Type::I64, true, Type::F64) => (-9223372036854777856.0, 9223372036854775808.0),
        (Type::I64, true, _) => (-9223373136366403584.0, 9223372036854775808.0),
        (Type::I64, false, _) => (-1.0, 18446744073709551616.0),
        _ => unreachable!(),
    };
    let (min, max): (i64, i64) = match (to, signed) {
        (Type::I32, true) => (i32::MIN as i64, i32::MAX as i64),
        (Type::I32, false) => (0, u32::MAX as i32 as i64),
        (Type::I64, true) => (i64::MIN, i64::MAX),
        (Type::I64, false) => (0, -1),
        _ => unreachable!(),
    };
    let (join, _) = split_at(func, block, pos, inst, to);
    let nan_b = new_block_after(func, block);
    let lo_b = new_block_after(func, nan_b);
    let min_b = new_block_after(func, lo_b);
    let hi_b = new_block_after(func, min_b);
    let max_b = new_block_after(func, hi_b);
    let conv_b = new_block_after(func, max_b);

    let nan = append(
        func,
        block,
        InstData::FloatCmp {
            cc: FloatCC::Ne,
            args: [x, x],
        },
    )
    .unwrap();
    brif(func, block, nan, nan_b, lo_b);
    let z = append(func, nan_b, InstData::Iconst { ty: to, imm: 0 }).unwrap();
    jump(func, nan_b, join, vec![z]);

    let lc = append(func, lo_b, fconst(fty, lo)).unwrap();
    let below = append(
        func,
        lo_b,
        InstData::FloatCmp {
            cc: FloatCC::Le,
            args: [x, lc],
        },
    )
    .unwrap();
    brif(func, lo_b, below, min_b, hi_b);
    let mv = append(func, min_b, InstData::Iconst { ty: to, imm: min }).unwrap();
    jump(func, min_b, join, vec![mv]);

    let hc = append(func, hi_b, fconst(fty, hi)).unwrap();
    let above = append(
        func,
        hi_b,
        InstData::FloatCmp {
            cc: FloatCC::Ge,
            args: [x, hc],
        },
    )
    .unwrap();
    brif(func, hi_b, above, max_b, conv_b);
    let xv = append(func, max_b, InstData::Iconst { ty: to, imm: max }).unwrap();
    jump(func, max_b, join, vec![xv]);

    let op = if signed {
        ConvOp::ToSint
    } else {
        ConvOp::ToUint
    };
    let conv = func.make_inst(InstData::Convert { op, to, arg: x });
    func.blocks[conv_b.index()].insts.push(conv);
    let r = func.results(conv)[0];
    jump(func, conv_b, join, vec![r]);
    vec![conv]
}

/// Split every critical edge that carries block arguments, so parallel moves for block
/// parameters always sit before an unconditional jump. The new block is placed right after its
/// source, which keeps a loop latch's back edge a single taken jump.
pub fn split_critical_edges(func: &mut Function) {
    split_edges(func, |_, _| true);
}

/// Split only the edges with arguments that share both their branch and their target with
/// another edge, so every block passes one set of arguments to each successor. A block with
/// thousands of argument edges keeps them direct, which LLVM would otherwise fold one by one.
pub fn split_parallel_edges(func: &mut Function) {
    split_edges(func, |edges, slot| {
        edges.iter().enumerate().any(|(i, e)| i != slot && e.block == edges[slot].block)
    });
}

fn split_edges(func: &mut Function, wanted: impl Fn(&Successors<'_>, usize) -> bool) {
    // The new layout: each split block right after its branch's block (and any earlier split
    // blocks of the same branch), built in one pass.
    let layout = std::mem::take(&mut func.layout);
    let mut out = Vec::with_capacity(layout.len());
    for b in layout {
        out.push(b);
        let Some(term) = func.terminator(b) else {
            continue;
        };
        let nsucc = func.inst(term).successors().len();
        if nsucc < 2 {
            continue;
        }
        for slot in 0..nsucc {
            let edges = func.inst(term).successors();
            let call = edges[slot].clone();
            if call.args.is_empty() || !wanted(&edges, slot) {
                continue;
            }
            let s = func.create_block();
            func.as_rare_as(s, call.block);
            out.push(s);
            let j = func.make_inst(InstData::Jump { dest: call });
            func.blocks[s.index()].insts.push(j);
            *func.insts[term.index()].successor_mut(slot) = BlockCall {
                block: s,
                args: ValueList::new(),
            };
        }
    }
    func.layout = out;
}

/// Whether the sign bit of the I32 `v` is clear, as its instruction shows.
fn never_negative(func: &Function, v: Value) -> bool {
    let ValueDef::Result(i, 0) = func.values[func.resolve(v).index()].def else { return false };
    let small = |k: Value| crate::opt::const_of(func, k);
    match *func.inst(i) {
        InstData::Load { kind, .. } => matches!(kind, MemKind::I32U8 | MemKind::I32U16),
        InstData::IntCmp { .. } | InstData::FloatCmp { .. } => true,
        InstData::Binary { op: BinaryOp::Band, args } => args.iter().any(|&a| small(a).is_some_and(|m| m <= i32::MAX as u64)),
        InstData::Binary { op: BinaryOp::Ushr, args: [_, n] } => small(n).is_some_and(|n| n & 31 != 0),
        _ => false,
    }
}
