//! Explicit C ABI exports of numeric functions without a VM frame, hosted
//! helpers, allocation, exits or target-specific pointers. Reject an
//! operation unless the types of its operands prove the scalar fast path.
use super::{aot, hint, record::Binding, translate, RecordOp};
use crate::bytecode::jit::{
    analyze::{self, Analysis, RegSet}, ExtJit, I32Op, Int32Op, Int64Op, IntOperand, IntWidth, ScalarOp,
    Truth,
};
use crate::bytecode::{ArithOp, CmpOp, Insn, Lang, Op, Proto, CMP_NEGATE};
use crate::value::VmValue;
use lumen_codegen::{
    BinaryOp as Bin, Block, ConvOp, FloatCC, Function, FunctionBuilder, IntCC, MemKind, Signature,
    Type, UnaryOp, Value,
};
use std::collections::BTreeMap;

pub(in crate::bytecode::jit) mod kernel;
#[cfg(feature = "aot-lowering")]
pub(super) mod managed;
pub(super) mod numeric;
#[cfg(feature = "aot-integers")]
pub(super) mod integer;
#[cfg(feature = "aot-stream")]
pub(super) mod stream;

#[derive(Clone, Copy)]
struct Arg {
    v: Value,
    tag: u8,
}

type Regs = [Option<Arg>; 256];

// Scalar tags are bit indices in a u64 guard. Kernel and record tags
// can pass through moves and block arguments, but never a scalar operation,
// return, condition, comparison or extension that interprets a language tag.
const RECORD: u8 = u8::MAX;

fn scalar(regs: &Regs, r: usize) -> Result<Arg, String> {
    regs[r]
        .filter(|x| x.tag < 64)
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

fn parameters<L: Lang>(
    p: &Proto<L>,
    user: std::ops::Range<usize>,
    requested: Option<&[Type]>,
    record: Option<&Binding<'_>>,
    accepts_double: bool,
) -> Result<Vec<(Type, u8)>, String> {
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
        let arg = if mask == 0 && accepts_double && ty == Some(Type::F64) {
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
    Ok(params)
}

pub(super) fn lower<L: Lang>(
    lang: &L,
    p: &Proto<L>,
    user: std::ops::Range<usize>,
    requested: Option<&[Type]>,
    record: Option<&Binding<'_>>,
    mut numeric: Option<&mut numeric::Lower<'_>>,
) -> Result<Function, String> {
    let hidden = user.start;
    let params = parameters(p, user, requested, record, L::DYNAMIC_NUMBER_PARAMS)?;
    let mut sig = Signature::new(params.iter().map(|p| p.0).collect(), vec![]);
    if numeric.as_ref().is_some_and(|n| n.recursive) {
        sig.params.push(Type::I32);
    }
    let mut f = Function::new(&*p.name, sig);
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    let mut regs = [None; 256];
    for (r, (&v, &(_, tag))) in b.block_params(entry).iter().zip(&params).enumerate() {
        regs[hidden + r] = Some(Arg { v, tag });
    }

    if let Some(n) = numeric.as_deref_mut().filter(|n| n.recursive) {
        n.depth = b.block_params(entry).last().copied();
    }
    body(lang, p, b, regs, record, Strategy::Scalar(numeric))?;
    Ok(f)
}

enum Strategy<'a, 'b, L: Lang> {
    Scalar(Option<&'a mut numeric::Lower<'b>>),
    Kernel(&'a mut kernel::Lower<'b, L>),
    #[cfg(feature = "aot-lowering")]
    Managed(&'a mut managed::Region<'b>),
}

fn body<L: Lang>(
    lang: &L,
    p: &Proto<L>,
    mut b: FunctionBuilder<'_>,
    mut regs: Regs,
    record: Option<&Binding<'_>>,
    strategy: Strategy<'_, '_, L>,
) -> Result<(), String> {
    let mut kernel = None;
    let mut numeric = None;
    #[cfg(feature = "aot-lowering")]
    let mut managed = None;
    match strategy {
        Strategy::Scalar(plan) => numeric = plan,
        Strategy::Kernel(plan) => kernel = Some(plan),
        #[cfg(feature = "aot-lowering")]
        Strategy::Managed(plan) => managed = Some(plan),
    }
    let spec = L::JIT.ok_or("no JIT spec")?;
    // Reuse the shared translator's control-flow and liveness analysis. Only
    // values live at a block boundary become arguments. Each incoming edge
    // must supply exactly the same representation, including loop backedges.
    let values = hint::entry_regs(p);
    // Managed extensions describe where they *may* write. The closed
    // operations below always define their destination on success. A stale
    // pointer or comparison scratch value must not become a loop input if
    // its next use is preceded by a fresh definition on every path.
    let effects = |pc, i: &Insn| {
        use super::KernelOp::*;
        let mut reads = RegSet::default();
        let mut defs = RegSet::default();
        #[cfg(feature = "aot-lowering")]
        if let Some(effects) = managed.as_deref().and_then(|m| m.effects(pc)) {
            return Some(effects);
        }
        if let Some(effects) = numeric.as_deref().and_then(|n| n.effects(pc, i)) {
            return Some(effects);
        }
        if let Some(op) = kernel.as_deref().and_then(|k| k.op(pc)) {
            match op {
                Frame(_) | Target(_) => defs.insert(i.a()),
                #[cfg(feature = "aot-output")]
                Output { .. } => defs.insert(i.a()),
                #[cfg(feature = "aot-output")]
                VoidReturn => {}
                #[cfg(feature = "aot-fnptr")]
                FunctionPointer(_) => defs.insert(i.a()),
                #[cfg(feature = "aot-fnptr")]
                ResolveI32 { .. } => {
                    reads.insert(i.b());
                    defs.insert(i.a());
                }
                Load(..) | Address(_) | ReturnValue(_) => {
                    reads.insert(i.b());
                    defs.insert(i.a());
                }
                Store(..) | Copy(_) => {
                    reads.insert(i.a());
                    reads.insert(i.b());
                }
                Zero(_) | EndFrame | NonNull => reads.insert(i.a()),
            }
        } else if let Some(op) = record.and_then(|r| (r.access)(i, r.layout)) {
            match op {
                RecordOp::Load { dst, base, .. } | RecordOp::Borrow { dst, base } => {
                    reads.insert(base);
                    defs.insert(dst);
                }
                RecordOp::Store { src, base, .. } => {
                    reads.insert(base);
                    reads.insert(src);
                }
            }
        } else if i.is_ext() && L::jit_scalar(i).is_some()
            && matches!(L::jit_ext(i), ExtJit::Leaf { .. } | ExtJit::Call { .. } | ExtJit::Deopt)
        {
            reads = analyze::op_uses(p, i, p.max_stack as usize);
            defs.insert(i.a());
        } else {
            return None;
        }
        Some((reads, defs))
    };
    let effects = analyze::Effects {
        registers: &effects,
        #[cfg(feature = "aot-control")]
        landing: &|pc| managed.as_deref().and_then(|m| m.exception_edge(pc)),
    };
    let (a, ..) = translate::assumed(p, &spec, &aot::hints(lang, p, &values), Some(&effects))?;
    let mut flow = Flow {
        a: &a,
        blocks: vec![None; a.insns.len()],
        work: vec![],
        promotions: BTreeMap::new(),
    };
    // A block can start with in-place conversions that normalize the
    // evaluation stack. Move only proven, non-throwing f32 promotions to
    // the incoming edges, so even the first edge declares an f64 parameter.
    // The original conversions become identities in the block. Stop at
    // any intervening operation or language-specific lowering.
    if let Some(single) = L::JIT_F32 {
        let mut prefix = None;
        for (k, &(pc, i)) in a.insns.iter().enumerate() {
            if a.leader[k] {
                prefix = Some(k);
            }
            let Some(start) = prefix else { continue };
            if i.is_ext() && i.a() == i.b()
                && matches!(L::jit_ext(&i), ExtJit::ToNum { dst, src } if dst == src && dst as usize == i.a())
                && matches!(L::jit_scalar(&i), Some(ScalarOp::FloatConvert { to_double: true }))
                && (effects.registers)(pc, &i).is_none()
            {
                flow.promotions.entry(start).or_default().push((i.a(), single, spec.num_tag));
            } else {
                prefix = None;
            }
        }
    }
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
            let source = p.line_at(pc);
            b.set_source(source, 0);
            let at = |why: String| if source == 0 { format!("pc {pc}: {why}") }
                else { format!("line {source}, pc {pc}: {why}") };
            let next = pc + i.len as usize;
            let op = i.op();
            #[cfg(feature = "aot-control")]
            if let Some(abi) = managed.as_deref_mut() {
                if let Some(terminal) = abi.control::<L>(&mut b, &mut regs, &mut flow, pc, &i).map_err(at)? {
                    if terminal {
                        result = Some(0);
                        break;
                    }
                    // Calls may split blocks. Resume with the exact normal
                    // successor, even for PushHandler's exceptional target.
                    let resume = if op == Some(Op::NewClosure) {
                        next + usize::from(p.protos[i.du()].nupvals)
                    } else { next };
                    let (to, args) = flow.edge(&mut b, resume, &regs)?;
                    b.jump(to, &args);
                    break;
                }
            }
            let get = |r: usize| scalar(&regs, r).map_err(|why| format!("{why} at pc {pc}"));
            if op == Some(Op::Return) {
                #[cfg(feature = "aot-lowering")]
                if let Some(abi) = managed.as_deref_mut() {
                    abi.ret::<L>(&mut b, &regs, &i).map_err(at)?;
                    result = Some(0);
                    break;
                }
                if let Some(abi) = kernel.as_deref_mut() {
                    abi.ret(&mut b, &regs, pc, &i).map_err(at)?;
                    result = Some(0);
                    break;
                }
                if i.b() != 2 && !(i.b() == 0 && numeric.as_deref().is_some_and(|n| n.open_return(pc, i.a()))) {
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
                    _ => return Err(at(format!("unsupported scalar branch {op:?}"))),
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
                    .map_err(at)?;
            } else if let Some(plan) = numeric.as_deref_mut() {
                if plan.instruction::<L>(&mut b, p, &mut regs, pc, &i)
                    .map_err(at)?
                {
                    result = Some(spec.num_tag);
                    break;
                }
            } else if let Some(abi) = kernel.as_deref_mut() {
                if abi.instruction(&mut b, &mut regs, pc, &i).map_err(at)? {
                    result = Some(0);
                    break;
                }
            } else {
                #[cfg(feature = "aot-lowering")]
                let handled = if let Some(abi) = managed.as_deref_mut() {
                    abi.instruction::<L>(&mut b, p, &mut regs, pc).map_err(at)?
                } else { false };
                #[cfg(not(feature = "aot-lowering"))]
                let handled = false;
                if !handled { step::<L>(&mut b, p, &mut regs, &i).map_err(at)?; }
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
    Ok(())
}

type Label = (Block, Vec<(usize, Arg)>);
struct Flow<'a> {
    a: &'a Analysis,
    blocks: Vec<Option<Label>>,
    work: Vec<usize>,
    /// Leader index to (register, single tag, double tag).
    promotions: BTreeMap<usize, Vec<(usize, u8, u8)>>,
}

impl Flow<'_> {
    fn edge(
        &mut self,
        b: &mut FunctionBuilder<'_>,
        pc: usize,
        regs: &Regs,
    ) -> Result<(Block, Vec<Value>), String> {
        let k = *self.a.at.get(pc).ok_or("invalid scalar branch target")? as usize;
        // Never change the predecessor's registers. Its other successor
        // may still require the original single-precision value.
        let mut widened = Vec::new();
        for &(r, single, double) in self.promotions.get(&k).into_iter().flatten() {
            if let Some(x) = regs[r].filter(|x| x.tag == single) {
                if b.func.value_type(x.v) != Type::F32 {
                    return Err(format!("invalid single-precision input for r{r} at pc {pc}"));
                }
                let v = b.convert(ConvOp::Promote, Type::F64, x.v);
                widened.push((r, Arg { v, tag: double }));
            }
        }
        let read = |r: usize| widened.iter().find_map(|&(reg, x)| (reg == r).then_some(x)).or(regs[r]);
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
                    let x = read(r)?;
                    let v = b.append_block_param(block, b.func.value_type(x.v));
                    Some((r, Arg { v, tag: x.tag }))
                })
                .collect();
            (block, inputs)
        });
        let mut args = Vec::with_capacity(inputs.len());
        for &(r, expected) in inputs.iter() {
            let x = read(r)
                .filter(|x| x.tag == expected.tag)
                .ok_or_else(|| format!("different register types for r{r} at pc {pc}"))?;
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
            let right = if op.arithmetic_constant() {
                constant::<L>(b, &p.consts[y])?
            } else {
                get(y)?
            };
            let arith = ArithOp::of(op).unwrap();
            let ty = b.func.value_type(left.v);
            let fixed_divisor = L::CONSTANT_FLOAT_DIVISION && arith == ArithOp::Div
                && ty == Type::F64 && match b.func.values[right.v.index()].def {
                    lumen_codegen::ValueDef::Result(inst, _) => matches!(
                        *b.func.inst(inst), lumen_codegen::InstData::F64const { bits }
                            if f64::from_bits(bits).is_finite() && f64::from_bits(bits) != 0.0
                    ),
                    _ => false,
                };
            if left.tag != right.tag
                || left.tag == L::Value::BOOL_TAG
                || (ty == Type::F64 && !L::JIT.unwrap().is_ieee(arith) && !fixed_divisor)
                || (ty != Type::F64 && !L::TYPED_ARITH)
            {
                return Err("arithmetic requires dynamic dispatch".into());
            }
            #[cfg(feature = "aot-integers")]
            if L::WRAPPING_I64 && ty == Type::I64 && L::JIT.unwrap().int_div.is_some_and(|d| d.covers(op)) {
                let v = integer::divide::<L>(b, left.v, right.v, arith)?;
                regs[dst] = Some(Arg { v, ..left });
                return Ok(());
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
        #[cfg(feature = "aot-integers")]
        Some(Op::Neg) if L::WRAPPING_I64 && Some(get(x)?.tag) == L::JIT.unwrap().int_tag => {
            let arg = get(x)?;
            Arg { v: integer::negate(b, arg.v), ..arg }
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
    #[cfg(feature = "aot-integers")]
    if L::WRAPPING_I64 {
        if let Some(op) = L::wrapping_op(i) {
            let arg = integer::extension::<L>(b, regs, i, op)?;
            return Ok((i.a(), Some(arg)));
        }
    }
    let (dst, arg) = match L::jit_ext(i) {
        ExtJit::Move { dst, src, deny } if deny & (1 << get(src)?.tag) == 0 => (dst, get(src)?),
        ExtJit::Pass { reg, tags, .. } if tags & (1 << get(reg)?.tag) != 0 => (reg, get(reg)?),
        ExtJit::Clear { reg, poll: None } => return Ok((reg as usize, None)),
        ExtJit::ToNum { dst, src } => {
            let x = get(src)?;
            // The typed int32 lane (e.g. CIL string lengths) and the
            // wider boxed integer both use signed ToNum.
            let v = if Some(x.tag) == spec.int_tag || Some(x.tag) == L::JIT_I32 {
                b.convert(ConvOp::FromSint, Type::F64, x.v)
            } else if x.tag == spec.num_tag {
                x.v
            } else if Some(x.tag) == L::JIT_F32 && matches!(
                L::jit_scalar(i), Some(ScalarOp::FloatConvert { to_double: true })
            ) {
                float_convert::<L>(b, x, true)?.v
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
                #[cfg(feature = "aot-integers")]
                Int64Op::Shl if L::WRAPPING_I64 => integer::shift(b, Bin::Ishl, a.v, c.v),
                Int64Op::Shl | Int64Op::Shr => return Err("shift may require the runtime".into()),
            };
            (dst, Arg { v, ..a })
        }
        ExtJit::I32 { op, dst, x, y, .. }
            if Some(get(x)?.tag) == L::JIT_I32 && Some(get(y)?.tag) == L::JIT_I32 =>
        {
            let (a, c) = (get(x)?, get(y)?);
            let v = match op {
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

/// Identity preserves every bit, including the signaling NaN bit. Only
/// change precision when the tag and the SSA representation agree.
fn float_convert<L: Lang>(
    b: &mut FunctionBuilder<'_>, x: Arg, to_double: bool,
) -> Result<Arg, String> {
    let single = L::JIT_F32.ok_or("no f32 representation")?;
    let double = L::JIT.ok_or("no JIT spec")?.num_tag;
    let (tag, v) = match (x.tag, b.func.value_type(x.v), to_double) {
        (t, Type::F32, true) if t == single => (double, b.convert(ConvOp::Promote, Type::F64, x.v)),
        (t, Type::F64, false) if t == double => (single, b.convert(ConvOp::Demote, Type::F32, x.v)),
        (t, Type::F32, false) if t == single => return Ok(x),
        (t, Type::F64, true) if t == double => return Ok(x),
        _ => return Err("float conversion source type mismatch".into()),
    };
    Ok(Arg { v, tag })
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
        ScalarOp::Bitcast { from } => {
            let (src, mem) = translate::scalar_repr::<L>(from).ok_or("bitcast source")?;
            if src != x.tag || b.func.value_type(x.v) != mem.ty() {
                return Err("bitcast source type mismatch".into());
            }
            let (tag, kind) = translate::scalar_repr::<L>(translate::bitcast_target(from)).ok_or("bitcast result")?;
            (tag, b.convert(ConvOp::Bitcast, kind.ty(), x.v))
        }
        ScalarOp::FloatConvert { to_double } => return float_convert::<L>(b, x, to_double),
        ScalarOp::IsNaN { double } => {
            let tag = if double { L::JIT.unwrap().num_tag } else { f32_tag()? };
            if x.tag != tag { return Err("IsNaN argument type mismatch".into()); }
            (i32_tag()?, b.fcmp(FloatCC::Ne, x.v, x.v))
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
            if x.tag != y.tag { return Err("float operand type mismatch".into()); }
            (x.tag, translate::scalar_math(b, &op, x.v, y.v).ok_or("float helper call")?)
        }
        ScalarOp::F64 { op } if x.tag == L::JIT.unwrap().num_tag => {
            let y = if op.binary() { y()? } else { x };
            if x.tag != y.tag { return Err("double operand type mismatch".into()); }
            (x.tag, translate::scalar_math(b, &op, x.v, y.v).ok_or("double helper call")?)
        }
        _ => return Err("operation needs a runtime guard".into()),
    };
    Ok(Arg { v, tag })
}
