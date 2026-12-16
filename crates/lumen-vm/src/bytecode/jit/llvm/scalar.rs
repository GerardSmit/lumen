//! Explicit C ABI exports of numeric leaf functions. No frame, helpers,
//! allocation, exits or assumptions about a target's pointer size. Reject an
//! operation unless the types of its operands prove the scalar fast path.
use super::{aot, hint, record::Binding, translate, RecordOp};
use crate::bytecode::jit::{
    analyze::Analysis, ExtJit, F32Op, I32Op, Int32Op, Int64Op, IntOperand, IntWidth, ScalarOp,
    Truth,
};
use crate::bytecode::{ArithOp, CmpOp, Insn, Lang, Op, Proto, CMP_NEGATE};
use crate::value::VmValue;
use lumen_codegen::{
    BinaryOp as Bin, Block, ConvOp, FloatCC, Function, FunctionBuilder, IntCC, MemKind, Signature,
    Type, UnaryOp, Value,
};

#[derive(Clone, Copy)]
struct Arg {
    v: Value,
    tag: u8,
}

type Regs = [Option<Arg>; 256];

// Scalar tags are bit indices in a u64 guard. The distinct address tag
// can pass through moves and block arguments, but never a scalar operation,
// return, condition, comparison or extension that interprets a language tag.
const RECORD: u8 = u8::MAX;

fn scalar(regs: &Regs, r: usize) -> Result<Arg, String> {
    regs[r]
        .filter(|x| x.tag != RECORD)
        .ok_or_else(|| format!("read of non-scalar register {r}"))
}

fn access_record<L: Lang>(
    b: &mut FunctionBuilder<'_>,
    regs: &mut Regs,
    binding: &Binding<'_>,
    op: RecordOp,
) -> Result<bool, String> {
    let base = match op {
        RecordOp::Load { base, .. }
        | RecordOp::Store { base, .. }
        | RecordOp::Borrow { base, .. } => base,
    };
    let address = regs
        .get(base)
        .copied()
        .flatten()
        .filter(|x| x.tag == RECORD)
        .ok_or_else(|| "record access requires the borrowed parameter".to_string())?;
    let num = L::JIT.unwrap().num_tag;
    match op {
        RecordOp::Load { dst, field, .. } => {
            let v = b.load(MemKind::F64, address.v, binding.layout.offset(field)?);
            *regs.get_mut(dst).ok_or("invalid field destination")? = Some(Arg { v, tag: num });
        }
        RecordOp::Store { src, field, .. } => {
            let x = regs
                .get(src)
                .copied()
                .flatten()
                .filter(|x| x.tag == num)
                .ok_or("record stores require a double")?;
            b.store(MemKind::F64, address.v, x.v, binding.layout.offset(field)?);
        }
        RecordOp::Borrow { dst, .. } => {
            *regs.get_mut(dst).ok_or("invalid borrow destination")? = Some(address);
            return Ok(false);
        }
    }
    Ok(true)
}

fn param<L: Lang>(mask: u64) -> Result<(Type, u8), String> {
    let spec = L::JIT.ok_or("no JIT spec")?;
    if mask.count_ones() == 1 {
        let t = mask.trailing_zeros() as u8;
        let ty = if t == spec.num_tag {
            Type::F64
        } else if Some(t) == spec.int_tag {
            Type::I64
        } else if Some(t) == L::JIT_I32 || t == L::Value::BOOL_TAG {
            Type::I32
        } else if Some(t) == L::JIT_F32 {
            Type::F32
        } else {
            return Err("non-scalar parameter".into());
        };
        return Ok((ty, t));
    }
    Err("expected one numeric or boolean type per parameter".into())
}

pub(super) fn lower<L: Lang>(
    lang: &L,
    p: &Proto<L>,
    user: std::ops::Range<usize>,
    requested: Option<&[Type]>,
    record: Option<&Binding<'_>>,
) -> Result<Function, String> {
    let spec = L::JIT.ok_or("no JIT spec")?;
    if p.max_stack > 256 || p.vararg {
        return Err("requires a fixed-arity function with at most 256 registers".into());
    }
    let masks = p.param_guards();
    let hidden = user.start;
    if user.start > user.end || user.end > usize::from(p.nparams) {
        return Err("invalid parameter range".into());
    }
    let mut params = Vec::with_capacity(user.len());
    let mut remaining = user;
    if let Some(binding) = record {
        for i in 1..=binding.layout.params {
            let reg = remaining.next().ok_or("missing record parameter")?;
            let mask = masks.get(reg).copied().unwrap_or(0);
            if mask != 0 && mask != binding.mask {
                return Err(format!("record conflicts with parameter {i}'s type"));
            }
            params.push((Type::I64, RECORD));
        }
    }
    if let Some(types) = requested {
        if types.len() != remaining.len() {
            return Err(format!(
                "expected {} parameter types, got {}",
                remaining.len(),
                types.len()
            ));
        }
    } else if !remaining.is_empty() && masks.len() < remaining.end {
        return Err("function has no declared scalar parameter types".into());
    }
    for (i, reg) in remaining.enumerate() {
        let mask = masks.get(reg).copied().unwrap_or(0);
        let ty = requested.map(|types| types[i]);
        // A dynamic call can supply a double directly. Never infer a
        // fixed-width integer, override a guard or mutate the VM prototype.
        let arg = if mask == 0 && L::DYNAMIC_NUMBER_PARAMS && ty == Some(Type::F64) {
            (Type::F64, spec.num_tag)
        } else {
            param::<L>(mask)?
        };
        if ty.is_some_and(|t| t != arg.0) {
            return Err(format!(
                "parameter {} requires {:?}",
                reg - hidden + 1,
                arg.0
            ));
        }
        params.push(arg);
    }
    let sig = Signature::new(params.iter().map(|p| p.0).collect(), vec![]);
    let mut f = Function::new(&*p.name, sig);
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    let mut regs = [None; 256];
    for (r, (&v, &(_, tag))) in b.block_params(entry).iter().zip(&params).enumerate() {
        regs[hidden + r] = Some(Arg { v, tag });
    }

    // Reuse the shared translator's control-flow and liveness analysis. Only
    // values live at a block boundary become arguments. Each incoming edge
    // must supply exactly the same representation, including loop backedges.
    let values = hint::entry_regs(p);
    let (a, ..) = translate::assumed(p, &spec, &aot::hints(lang, p, &values))?;
    let mut flow = Flow {
        a: &a,
        blocks: vec![None; a.insns.len()],
        work: vec![],
    };
    let (first, args) = flow.edge(&mut b, 0, &regs)?;
    b.jump(first, &args);
    let mut result = None;
    let mut used_record = false;
    while let Some(mut k) = flow.work.pop() {
        let (block, inputs) = flow.blocks[k].as_ref().unwrap();
        b.switch_to_block(*block);
        regs.fill(None);
        for &(r, x) in inputs {
            regs[r] = Some(x);
        }
        loop {
            let (pc, i) = a.insns[k];
            let next = pc + i.len as usize;
            let get = |r: usize| scalar(&regs, r).map_err(|why| format!("{why} at pc {pc}"));
            let op = i.op();
            if op == Some(Op::Return) {
                if i.b() != 2 {
                    return Err("expected exactly one return value".into());
                }
                let x = get(i.a())?;
                if result.replace(x.tag).is_some_and(|t| t != x.tag) {
                    return Err("different return types".into());
                }
                b.func.sig.results = vec![b.func.value_type(x.v)];
                b.ret(&[x.v]);
                break;
            }
            if let Some(target) = i.target(pc) {
                let mut dest = target;
                let mut fall = next;
                let cond = match op.unwrap() {
                    Op::Jump | Op::JumpBack | Op::JumpX => None,
                    Op::LoadBool => {
                        regs[i.a()] = Some(Arg {
                            v: b.iconst(Type::I32, i64::from(i.b() != 0)),
                            tag: L::Value::BOOL_TAG,
                        });
                        None
                    }
                    Op::JumpIf | Op::JumpIfNot => {
                        if op == Some(Op::JumpIfNot) {
                            std::mem::swap(&mut dest, &mut fall);
                        }
                        Some(truth::<L>(&mut b, get(i.a())?)?)
                    }
                    Op::ForNPrep | Op::ForNLoop => {
                        let r = i.a();
                        let (limit, step, idx) = (get(r)?, get(r + 1)?, get(r + 2)?);
                        if [limit, step, idx].iter().any(|x| x.tag != spec.num_tag) {
                            return Err("numeric for requires floating point operands".into());
                        }
                        let prep = op == Some(Op::ForNPrep);
                        let n = if prep {
                            // Prep jumps past the loop when the first index is out of range.
                            std::mem::swap(&mut dest, &mut fall);
                            idx.v
                        } else {
                            b.binary(Bin::Fadd, idx.v, step.v)
                        };
                        let zero = b.f64const(0.0);
                        let ascending = b.fcmp(FloatCC::Gt, step.v, zero);
                        let up = b.fcmp(FloatCC::Le, n, limit.v);
                        let down = b.fcmp(FloatCC::Ge, n, limit.v);
                        let within = b.select(ascending, up, down);
                        if !prep {
                            // The VM only commits the new index on the backedge.
                            regs[r + 2] = Some(Arg {
                                v: b.select(within, n, idx.v),
                                ..idx
                            });
                        }
                        Some(within)
                    }
                    op if CmpOp::of(op).is_some() => {
                        if i.aux & CMP_NEGATE != 0 {
                            std::mem::swap(&mut dest, &mut fall);
                        }
                        Some(compare::<L>(
                            &mut b,
                            CmpOp::of(op).unwrap(),
                            get(i.a())?,
                            get((i.aux & 255) as usize)?,
                        )?)
                    }
                    _ => return Err(format!("unsupported scalar branch {op:?} at pc {pc}")),
                };
                let (yes, y) = flow.edge(&mut b, dest, &regs)?;
                if let Some(c) = cond {
                    let (no, n) = flow.edge(&mut b, fall, &regs)?;
                    b.brif(c, yes, &y, no, &n);
                } else {
                    b.jump(yes, &y);
                }
                break;
            }
            if let Some((binding, access)) =
                record.and_then(|r| (r.access)(&i, r.layout).map(|op| (r, op)))
            {
                used_record |= access_record::<L>(&mut b, &mut regs, binding, access)
                    .map_err(|why| format!("pc {pc}: {why}"))?;
            } else {
                step::<L>(&mut b, p, &mut regs, &i).map_err(|why| format!("pc {pc}: {why}"))?;
            }
            k += 1;
            if a.leader.get(k).copied().unwrap_or(true) {
                let (to, args) = flow.edge(&mut b, next, &regs)?;
                b.jump(to, &args);
                break;
            }
        }
    }
    if record.is_some() && !used_record {
        return Err("no supported field access on the record parameter".into());
    }
    if result.is_none() {
        return Err("no reachable return".into());
    }
    b.finish();
    Ok(f)
}

type Label = (Block, Vec<(usize, Arg)>);
struct Flow<'a> {
    a: &'a Analysis,
    blocks: Vec<Option<Label>>,
    work: Vec<usize>,
}

impl Flow<'_> {
    fn edge(
        &mut self,
        b: &mut FunctionBuilder<'_>,
        pc: usize,
        regs: &Regs,
    ) -> Result<(Block, Vec<Value>), String> {
        let k = *self.a.at.get(pc).ok_or("invalid scalar branch target")? as usize;
        let label = self
            .blocks
            .get_mut(k)
            .ok_or("invalid scalar branch target")?;
        let (block, inputs) = label.get_or_insert_with(|| {
            self.work.push(k);
            let block = b.create_block();
            let inputs = self.a.live_in[k]
                .iter()
                .filter_map(|r| {
                    let x = regs[r]?;
                    let v = b.append_block_param(block, b.func.value_type(x.v));
                    Some((r, Arg { v, tag: x.tag }))
                })
                .collect();
            (block, inputs)
        });
        let mut args = Vec::with_capacity(inputs.len());
        for &(r, expected) in inputs.iter() {
            let x = regs[r]
                .filter(|x| x.tag == expected.tag)
                .ok_or_else(|| format!("different register types at pc {pc}"))?;
            args.push(x.v);
        }
        Ok((*block, args))
    }
}

fn truth<L: Lang>(b: &mut FunctionBuilder<'_>, x: Arg) -> Result<Value, String> {
    // Lang::JIT_I32 guarantees a nonzero test independently of the boxed
    // truth table. Comparison instructions also produce this integer tag.
    let rule = if L::JIT_I32 == Some(x.tag) {
        Truth::Nonzero
    } else {
        L::JIT.unwrap().truth_of(x.tag)
    };
    Ok(match rule {
        Truth::Bool => x.v,
        Truth::True => b.iconst(Type::I32, 1),
        Truth::False => b.iconst(Type::I32, 0),
        Truth::Nonzero if b.func.value_type(x.v).is_int() => {
            let zero = b.iconst(b.func.value_type(x.v), 0);
            b.icmp(IntCC::Ne, x.v, zero)
        }
        test @ (Truth::Nonzero | Truth::NonzeroNotNan) if b.func.value_type(x.v) == Type::F64 => {
            let zero = b.f64const(0.0);
            let nz = b.fcmp(FloatCC::Ne, x.v, zero);
            if matches!(test, Truth::NonzeroNotNan) {
                let valid = b.fcmp(FloatCC::Eq, x.v, x.v);
                b.binary(Bin::Band, nz, valid)
            } else {
                nz
            }
        }
        _ => return Err("truth test requires the runtime".into()),
    })
}

fn compare<L: Lang>(
    b: &mut FunctionBuilder<'_>,
    cmp: CmpOp,
    x: Arg,
    y: Arg,
) -> Result<Value, String> {
    if x.tag != y.tag || (x.tag == L::Value::BOOL_TAG && !matches!(cmp, CmpOp::Eq | CmpOp::Ne)) {
        return Err("requires matching numeric operands".into());
    }
    Ok(if b.func.value_type(x.v).is_float() {
        b.fcmp(translate::fcc(cmp), x.v, y.v)
    } else {
        b.icmp(translate::icc(cmp), x.v, y.v)
    })
}

fn constant<L: Lang>(b: &mut FunctionBuilder<'_>, value: &L::Value) -> Result<Arg, String> {
    let spec = L::JIT.unwrap();
    let (v, tag) = if let Some(n) = L::num(value) {
        (b.f64const(n), spec.num_tag)
    } else if let (Some(t), Some(i)) = (spec.int_tag, L::int(value)) {
        (b.iconst(Type::I64, i), t)
    } else if let (Some(t), Some(i)) = (L::JIT_I32, L::int32(value)) {
        (b.iconst(Type::I32, i.into()), t)
    } else if let (Some(t), Some(n)) = (L::JIT_F32, L::float32(value)) {
        (b.f32const(n), t)
    } else {
        return Err("non-numeric constant".into());
    };
    Ok(Arg { v, tag })
}

fn step<L: Lang>(
    b: &mut FunctionBuilder<'_>,
    p: &Proto<L>,
    regs: &mut Regs,
    i: &Insn,
) -> Result<(), String> {
    let get = |r: usize| scalar(regs, r);
    let (dst, x, y) = (i.a(), i.b(), i.c());
    let arg = match i.op() {
        Some(Op::Nop) => return Ok(()),
        Some(Op::LoadNil) => {
            regs[dst..=dst + x].fill(None);
            return Ok(());
        }
        Some(Op::LoadBool) => Arg {
            v: b.iconst(Type::I32, i64::from(x != 0)),
            tag: L::Value::BOOL_TAG,
        },
        Some(Op::Move) => regs[x].ok_or_else(|| format!("read of unbound register {x}"))?,
        Some(Op::LoadInt) => constant::<L>(b, &L::from_int(i.d() as i64))?,
        Some(Op::LoadK | Op::LoadKX) => {
            let k = if i.op() == Some(Op::LoadK) {
                i.du()
            } else {
                i.aux as usize
            };
            // Frontends may initialize dead locals with a hole or nil. Such
            // values cannot be read, returned, or passed as scalar arguments.
            regs[dst] = constant::<L>(b, &p.consts[k]).ok();
            return Ok(());
        }
        Some(op) if ArithOp::of(op).is_some() => {
            let left = get(x)?;
            let right = if matches!(
                op,
                Op::AddK | Op::SubK | Op::MulK | Op::DivK | Op::IDivK | Op::ModK | Op::PowK
            ) {
                constant::<L>(b, &p.consts[y])?
            } else {
                get(y)?
            };
            let arith = ArithOp::of(op).unwrap();
            let ty = b.func.value_type(left.v);
            if left.tag != right.tag
                || left.tag == L::Value::BOOL_TAG
                || (ty == Type::F64 && !L::JIT.unwrap().is_ieee(arith))
                || (ty != Type::F64 && !L::TYPED_ARITH)
            {
                return Err("arithmetic requires dynamic dispatch".into());
            }
            let op = match (ty.is_float(), arith) {
                (true, ArithOp::Add) => Bin::Fadd,
                (true, ArithOp::Sub) => Bin::Fsub,
                (true, ArithOp::Mul) => Bin::Fmul,
                (true, ArithOp::Div) => Bin::Fdiv,
                (false, ArithOp::Add) => Bin::Iadd,
                (false, ArithOp::Sub) => Bin::Isub,
                (false, ArithOp::Mul) => Bin::Imul,
                _ => return Err("arithmetic may require a runtime exception".into()),
            };
            Arg {
                v: b.binary(op, left.v, right.v),
                tag: left.tag,
            }
        }
        Some(op) if CmpOp::of(op).is_some() => {
            let v = compare::<L>(b, CmpOp::of(op).unwrap(), get(x)?, get(y)?)?;
            Arg {
                v,
                tag: L::Value::BOOL_TAG,
            }
        }
        Some(Op::Neg) if b.func.value_type(get(x)?.v).is_float() => {
            let arg = get(x)?;
            Arg {
                v: b.unary(UnaryOp::Fneg, arg.v),
                ..arg
            }
        }
        Some(Op::Not) => {
            let test = truth::<L>(b, get(x)?)?;
            Arg {
                v: b.unary(UnaryOp::Eqz, test),
                tag: L::Value::BOOL_TAG,
            }
        }
        None => {
            let (r, value) = extension::<L>(b, i, regs)?;
            regs[r] = value;
            return Ok(());
        }
        other => return Err(format!("unsupported scalar operation {other:?}")),
    };
    regs[dst] = Some(arg);
    Ok(())
}

fn extension<L: Lang>(
    b: &mut FunctionBuilder<'_>,
    i: &Insn,
    regs: &Regs,
) -> Result<(usize, Option<Arg>), String> {
    let get = |r: u8| scalar(regs, r as usize);
    let spec = L::JIT.unwrap();
    let (dst, arg) = match L::jit_ext(i) {
        ExtJit::Move { dst, src, deny } if deny & (1 << get(src)?.tag) == 0 => (dst, get(src)?),
        ExtJit::Pass { reg, tags, .. } if tags & (1 << get(reg)?.tag) != 0 => (reg, get(reg)?),
        ExtJit::Clear { reg, poll: None } => return Ok((reg as usize, None)),
        ExtJit::ToNum { dst, src } => {
            let x = get(src)?;
            let v = if Some(x.tag) == spec.int_tag {
                b.convert(ConvOp::FromSint, Type::F64, x.v)
            } else if x.tag == spec.num_tag {
                x.v
            } else {
                return Err("conversion requires a runtime helper".into());
            };
            (
                dst,
                Arg {
                    v,
                    tag: spec.num_tag,
                },
            )
        }
        ExtJit::Int32 { op, dst, x, y }
            if get(x)?.tag == spec.num_tag && get(y)?.tag == spec.num_tag =>
        {
            let a = b.convert(ConvOp::ToJsInt32, Type::I32, get(x)?.v);
            let c = b.convert(ConvOp::ToJsInt32, Type::I32, get(y)?.v);
            let v = b.binary(translate::int32_binary(op), a, c);
            let conv = if op == Int32Op::UShr {
                ConvOp::FromUint
            } else {
                ConvOp::FromSint
            };
            (
                dst,
                Arg {
                    v: b.convert(conv, Type::F64, v),
                    tag: spec.num_tag,
                },
            )
        }
        ExtJit::Equal {
            dst,
            x,
            y,
            negate,
            identity,
            ..
        } if get(x)?.tag == get(y)?.tag && identity & (1 << get(x)?.tag) != 0 => {
            let cmp = if negate { CmpOp::Ne } else { CmpOp::Eq };
            let v = compare::<L>(b, cmp, get(x)?, get(y)?)?;
            (
                dst,
                Arg {
                    v,
                    tag: L::Value::BOOL_TAG,
                },
            )
        }
        ExtJit::Int64 { op, dst, x, y }
            if Some(get(x)?.tag) == spec.int_tag && Some(get(y)?.tag) == spec.int_tag =>
        {
            let (a, c) = (get(x)?, get(y)?);
            let v = match op {
                Int64Op::And => b.binary(Bin::Band, a.v, c.v),
                Int64Op::Or => b.binary(Bin::Bor, a.v, c.v),
                Int64Op::Xor => b.binary(Bin::Bxor, a.v, c.v),
                Int64Op::Narrow(IntWidth::Pointer) => return Err("pointer conversion".into()),
                Int64Op::Narrow(w) => translate::narrow64(b, a.v, w),
                Int64Op::Shl | Int64Op::Shr => return Err("shift may require the runtime".into()),
            };
            (dst, Arg { v, ..a })
        }
        ExtJit::I32 { op, dst, x, y, .. }
            if Some(get(x)?.tag) == L::JIT_I32 && Some(get(y)?.tag) == L::JIT_I32 =>
        {
            let (a, c) = (get(x)?, get(y)?);
            let v = match op {
                I32Op::Shl => b.binary(Bin::Ishl, a.v, c.v),
                I32Op::Shr => b.binary(Bin::Sshr, a.v, c.v),
                I32Op::ShrUn => b.binary(Bin::Ushr, a.v, c.v),
                I32Op::Div | I32Op::DivUn | I32Op::Rem | I32Op::RemUn => {
                    return Err("division may throw".into())
                }
                other => match translate::int_binary(other) {
                    Some(op) => b.binary(op, a.v, c.v),
                    None => b.icmp(translate::int_cc(other), a.v, c.v),
                },
            };
            (dst, Arg { v, tag: a.tag })
        }
        _ => {
            let Some(op) = L::jit_scalar(i) else {
                return Err(format!("extension {} needs the runtime", i.opcode()));
            };
            let x = get(i.b() as u8)?;
            let y = || get(i.c() as u8);
            (i.a() as u8, scalar_op::<L>(b, op, x, y)?)
        }
    };
    Ok((dst as usize, Some(arg)))
}

fn int_type<L: Lang>(operand: IntOperand) -> Result<Type, String> {
    match (operand.width, Some(operand.tag)) {
        (IntWidth::I64, tag) if tag == L::JIT.unwrap().int_tag => Ok(Type::I64),
        (IntWidth::I64 | IntWidth::Pointer, _) => Err("non-portable integer operand".into()),
        (_, tag) if tag == L::JIT_I32 => Ok(Type::I32),
        _ => Err("unsupported integer operand".into()),
    }
}

fn int_source<L: Lang>(
    b: &mut FunctionBuilder<'_>,
    x: Arg,
    from: IntOperand,
    ty: Type,
) -> Result<Value, String> {
    if x.tag != from.tag {
        return Err("integer operand type mismatch".into());
    }
    if b.func.value_type(x.v) != int_type::<L>(from)? {
        return Err("integer width mismatch".into());
    }
    Ok(translate::int_cast(b, x.v, from.width, ty))
}

fn scalar_op<L: Lang>(
    b: &mut FunctionBuilder<'_>,
    op: ScalarOp,
    x: Arg,
    y: impl FnOnce() -> Result<Arg, String>,
) -> Result<Arg, String> {
    let i32_tag = || L::JIT_I32.ok_or("no i32 representation");
    let f32_tag = || L::JIT_F32.ok_or("no f32 representation");
    let (tag, v) = match op {
        ScalarOp::Neg { ty }
            if translate::scalar_repr::<L>(ty).is_some_and(|(t, _)| t == x.tag) =>
        {
            (x.tag, translate::negate(b, x.v))
        }
        ScalarOp::IntConvert { from, to } => {
            let arg = int_source::<L>(b, x, from, int_type::<L>(to)?)?;
            (to.tag, translate::int_result(b, arg, to.width).1)
        }
        ScalarOp::Int {
            op,
            x: left,
            y: right,
            to,
        } => {
            let ty = int_type::<L>(to)?;
            let left = int_source::<L>(b, x, left, ty)?;
            let right = int_source::<L>(b, y()?, right, ty)?;
            let z = b.binary(
                translate::int_binary(op).ok_or("integer operation may throw")?,
                left,
                right,
            );
            (to.tag, translate::int_result(b, z, to.width).1)
        }
        ScalarOp::IntCompare {
            op,
            x: left,
            y: right,
        } => {
            let ty = if int_type::<L>(left)? == Type::I64 || int_type::<L>(right)? == Type::I64 {
                Type::I64
            } else {
                Type::I32
            };
            let left = int_source::<L>(b, x, left, ty)?;
            let right = int_source::<L>(b, y()?, right, ty)?;
            (i32_tag()?, b.icmp(translate::int_cc(op), left, right))
        }
        ScalarOp::I32ToF32 { unsigned } if x.tag == i32_tag()? => {
            let conv = if unsigned {
                ConvOp::FromUint
            } else {
                ConvOp::FromSint
            };
            (f32_tag()?, b.convert(conv, Type::F32, x.v))
        }
        ScalarOp::F32ToI32 { unsigned } if x.tag == f32_tag()? => {
            let conv = if unsigned {
                ConvOp::ToUintSat
            } else {
                ConvOp::ToSintSat
            };
            (i32_tag()?, b.convert(conv, Type::I32, x.v))
        }
        ScalarOp::F32Compare { op: cmp, negate } | ScalarOp::F64Compare { op: cmp, negate } => {
            let tag = if matches!(op, ScalarOp::F64Compare { .. }) {
                L::JIT.unwrap().num_tag
            } else {
                f32_tag()?
            };
            let y = y()?;
            if x.tag != tag || y.tag != tag {
                return Err("floating-point comparison type mismatch".into());
            }
            (
                i32_tag()?,
                translate::float_compare(b, cmp, negate, x.v, y.v),
            )
        }
        ScalarOp::F32 { op } if x.tag == f32_tag()? => {
            let y = if op.binary() { y()? } else { x };
            if x.tag != y.tag || matches!(op, F32Op::Min | F32Op::Max) {
                return Err("float operation needs a runtime guard".into());
            }
            (
                x.tag,
                translate::math_inline(b, &op, x.v, y.v).ok_or("float helper call")?,
            )
        }
        _ => return Err("operation needs a runtime guard".into()),
    };
    Ok(Arg { v, tag })
}
