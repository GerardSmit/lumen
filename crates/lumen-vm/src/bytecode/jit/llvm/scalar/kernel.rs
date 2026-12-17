//! Typed memory and calls alongside the scalar control-flow translator.
//! No address is converted to a number visible to the source program.
use super::{body, scalar, step, Arg, Bin, Function, FunctionBuilder, Insn, Lang, MemKind, Op, Regs, Signature, Type, Value};
use super::super::{Kernel, KernelOp, KernelType};

const MAX_FRAME: u32 = 16 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Address(u32),
    Target(usize),
    #[cfg(feature = "aot-output")]
    Output(u32, Type),
    #[cfg(feature = "aot-output")]
    Nil,
    #[cfg(feature = "aot-fnptr")]
    FunctionPointer(usize),
}

pub(super) struct Lower<'a, L: Lang> {
    item: &'a Kernel<L>,
    prior: &'a [Kernel<L>],
    kinds: Vec<Kind>,
    frame: Option<Value>,
    used: u32,
    output: Option<Value>,
}

fn width(lanes: &[Type]) -> u32 {
    lanes.iter().map(|t| t.bits() / 8).sum()
}

pub(in crate::bytecode::jit) fn repr<L: Lang>(t: Type) -> Result<(u8, MemKind), String> {
    use crate::bytecode::op::RegType;
    let r = match t {
        Type::I32 => RegType::I32,
        Type::I64 => RegType::I64,
        Type::F32 => RegType::F32,
        Type::F64 => RegType::F64,
        Type::V128 => return Err("unsupported storage lane".into()),
    };
    super::translate::scalar_repr::<L>(r).ok_or_else(|| format!("no scalar representation for {t:?}"))
}

pub(super) fn number<L: Lang>(b: &FunctionBuilder<'_>, regs: &Regs, reg: usize, ty: Type) -> Result<Value, String> {
    let x = scalar(regs, reg)?;
    if x.tag != repr::<L>(ty)?.0 || b.func.value_type(x.v) != ty {
        return Err(format!("expected {ty:?} in register {reg}"));
    }
    Ok(x.v)
}

fn load<L: Lang>(b: &mut FunctionBuilder<'_>, address: Value, lanes: &[Type]) -> Result<Vec<Value>, String> {
    let mut offset = 0;
    let mut out = Vec::with_capacity(lanes.len());
    for &lane in lanes {
        out.push(b.load(repr::<L>(lane)?.1, address, offset));
        offset += (lane.bits() / 8) as i32;
    }
    Ok(out)
}

fn store<L: Lang>(b: &mut FunctionBuilder<'_>, address: Value, values: &[Value]) -> Result<(), String> {
    let mut offset = 0;
    for &v in values {
        let t = b.func.value_type(v);
        b.store(repr::<L>(t)?.1, address, v, offset);
        offset += (t.bits() / 8) as i32;
    }
    Ok(())
}

pub(super) fn add(b: &mut FunctionBuilder<'_>, base: Value, bytes: u32) -> Value {
    if bytes == 0 {
        return base;
    }
    let displacement = b.iconst(Type::I64, i64::from(bytes));
    b.binary(Bin::Iadd, base, displacement)
}

// Read every word before the first write. This preserves bit patterns,
// self-assignment and overlapping destinations, even on big-endian targets.
fn copy(b: &mut FunctionBuilder<'_>, dst: Value, src: Option<Value>, bytes: u32) -> Result<(), String> {
    if bytes > MAX_FRAME || bytes % 4 != 0 {
        return Err(format!("unsupported aggregate size {bytes}"));
    }
    let offsets = (0..bytes as i32).step_by(4);
    if let Some(src) = src {
        let values = offsets.clone().map(|i| b.load(MemKind::I32, src, i)).collect::<Vec<_>>();
        for (i, v) in offsets.zip(values) {
            b.store(MemKind::I32, dst, v, i);
        }
    } else {
        let zero = b.iconst(Type::I32, 0);
        for i in offsets {
            b.store(MemKind::I32, dst, zero, i);
        }
    }
    Ok(())
}

pub(in crate::bytecode::jit::llvm) fn lower<L: Lang>(
    lang: &L,
    item: &Kernel<L>,
    prior: &[Kernel<L>],
    signature: &Signature,
    public: bool,
) -> Result<(Function, u32), String> {
    let needs_frame = item.params.iter().any(|t| matches!(t, KernelType::Value(_)))
        || item.ops.values().any(|op| match op {
            KernelOp::Frame(_) => true,
            KernelOp::Target(id) => matches!(prior.get(*id).and_then(|k| k.result.as_ref()), Some(KernelType::Value(_))),
            _ => false,
        });
    let mut sig = signature.clone();
    if needs_frame {
        sig.params.push(Type::I64);
    }
    let mut f = Function::new(&*item.proto.name, sig);
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    let mut args = b.block_params(entry).to_vec();
    let frame = if needs_frame { args.pop() } else { None };
    let output = if public && matches!(&item.result, Some(KernelType::Value(_))) {
        args.pop()
    } else {
        None
    };
    let mut state = Lower { item, prior, kinds: Vec::new(), frame, used: 0, output };
    let mut regs = [None; 256];
    let mut args = args.into_iter();
    for (r, param) in item.params.iter().enumerate() {
        #[cfg(feature = "aot-output")]
        if matches!(param, KernelType::Unused) {
            continue;
        }
        let v = args.next().ok_or("missing argument")?;
        regs[r] = Some(match param {
            KernelType::Scalar(t) => Arg { v, tag: repr::<L>(*t)?.0 },
            #[cfg(feature = "aot-output")]
            KernelType::Unused => unreachable!(),
            KernelType::Borrow(fields) => state.bind(v, Kind::Address(width(fields)))?,
            KernelType::Value(fields) => {
                let lanes = if public {
                    load::<L>(&mut b, v, fields)?
                } else {
                    std::iter::once(v).chain(args.by_ref().take(fields.len() - 1)).collect()
                };
                let adr = state.allocate(&mut b, width(fields))?;
                store::<L>(&mut b, adr.v, &lanes)?;
                adr
            }
        });
    }
    body(lang, &item.proto, b, regs, None, super::Strategy::Kernel(&mut state))?;
    let bytes = if needs_frame { state.used.max(8) } else { 0 };
    Ok((f, bytes))
}

impl<L: Lang> Lower<'_, L> {
    pub(super) fn op(&self, pc: usize) -> Option<KernelOp> {
        self.item.ops.get(&pc).copied()
    }

    fn bind(&mut self, v: Value, kind: Kind) -> Result<Arg, String> {
        let index = if let Some(i) = self.kinds.iter().position(|k| *k == kind) {
            i
        } else {
            let i = self.kinds.len();
            if i + 64 >= usize::from(super::RECORD) {
                return Err("too many distinct address extents and function references".into());
            }
            self.kinds.push(kind);
            i
        };
        Ok(Arg { v, tag: 64 + index as u8 })
    }

    fn kind(&self, regs: &Regs, r: usize) -> Option<(Value, Kind)> {
        let arg = regs.get(r).copied().flatten()?;
        let i = arg.tag.checked_sub(64)?;
        Some((arg.v, *self.kinds.get(usize::from(i))?))
    }

    fn address(&self, regs: &Regs, r: usize, offset: u32, bytes: u32) -> Result<(Value, u32), String> {
        let Some((v, Kind::Address(size))) = self.kind(regs, r) else {
            return Err(format!("expected a numeric storage address in register {r}"));
        };
        let left = size.checked_sub(offset).filter(|n| *n >= bytes)
            .ok_or_else(|| format!("access at offset {offset} of {bytes} bytes exceeds {size} bytes"))?;
        Ok((v, left))
    }

    fn allocate(&mut self, b: &mut FunctionBuilder<'_>, bytes: u32) -> Result<Arg, String> {
        let frame = self.frame.ok_or("missing local frame")?;
        let offset = (self.used + 7) & !7;
        self.used = offset.checked_add(bytes).filter(|n| *n <= MAX_FRAME)
            .ok_or("numeric local frame exceeds 16 KiB")?;
        self.bind(add(b, frame, offset), Kind::Address(bytes))
    }

    fn call(&mut self, b: &mut FunctionBuilder<'_>, regs: &mut Regs, i: &Insn) -> Result<bool, String> {
        let r = i.a();
        #[cfg(feature = "aot-output")]
        if let Some((_, Kind::Output(id, ty))) = self.kind(regs, r) {
            if i.op() != Some(Op::Call) || i.b() != 2 || !matches!(i.c(), 1 | 2) || r + 1 >= regs.len() {
                return Err("output requires exactly one integer argument".into());
            }
            let arg = number::<L>(b, regs, r + 1, ty)?;
            let sig = super::numeric::ImportKind::Output(ty).signature();
            let native = b.func.import_function(sig, id);
            b.call_fn(native, &[arg]);
            regs[r..].fill(None);
            if i.c() == 2 {
                // A dynamic frontend can move the void result to a dead
                // expression register. It cannot consume it as a number.
                regs[r] = Some(self.bind(b.iconst(Type::I32, 0), Kind::Nil)?);
            }
            return Ok(false);
        }
        let Some((_, Kind::Target(id))) = self.kind(regs, r) else {
            return Err("an indirect or managed call needs the runtime".into());
        };
        let target = self.prior.get(id).ok_or("invalid or recursive call target")?;
        let tail = i.op() == Some(Op::TailCall);
        if tail {
            if i.c() != 0 {
                return Err("pinned tail call requires the runtime".into());
            }
            if self.item.result != target.result {
                return Err("tail call result does not match the caller".into());
            }
        } else if i.c() != usize::from(target.result.is_some()) + 1 {
            return Err("call result does not match the direct target".into());
        }
        if i.b() != target.params.len() + 1 || r + i.b() > regs.len() {
            return Err("call window does not match the direct target".into());
        }
        let mut args = Vec::new();
        for (n, param) in target.params.iter().enumerate() {
            let reg = r + n + 1;
            match param {
                KernelType::Scalar(t) => args.push(number::<L>(b, regs, reg, *t)?),
                #[cfg(feature = "aot-output")]
                KernelType::Unused => return Err("hidden argument on a private call".into()),
                KernelType::Borrow(fields) => args.push(self.address(regs, reg, 0, width(fields))?.0),
                KernelType::Value(fields) => {
                    let p = self.address(regs, reg, 0, width(fields))?.0;
                    args.extend(load::<L>(b, p, fields)?);
                }
            }
        }
        let function = b.func.import_function(target.abi(false)?.sig, id as u32);
        let values = b.call_fn(function, &args);
        if tail {
            // The graph is acyclic. Forward all returned lanes without
            // allocating a temporary, including at a public C entry point.
            self.return_values(b, &values)?;
            return Ok(true);
        }
        regs[r..].fill(None);
        regs[r] = match &target.result {
            None => None,
            Some(KernelType::Scalar(t)) => Some(Arg { v: values[0], tag: repr::<L>(*t)?.0 }),
            Some(KernelType::Value(lanes)) => {
                let dst = self.allocate(b, width(lanes))?;
                store::<L>(b, dst.v, &values)?;
                Some(dst)
            }
            Some(KernelType::Borrow(_)) => return Err("a borrowed address cannot escape".into()),
            #[cfg(feature = "aot-output")]
            Some(KernelType::Unused) => unreachable!(),
        };
        Ok(false)
    }

    fn return_values(&self, b: &mut FunctionBuilder<'_>, values: &[Value]) -> Result<(), String> {
        if let Some(out) = self.output {
            store::<L>(b, out, values)?;
            b.ret(&[]);
        } else {
            b.ret(values);
        }
        Ok(())
    }

    pub(super) fn ret(&self, b: &mut FunctionBuilder<'_>, regs: &Regs, _pc: usize, i: &Insn) -> Result<(), String> {
        match &self.item.result {
            None if i.b() == 1 => b.ret(&[]),
            #[cfg(feature = "aot-output")]
            None if i.b() == 2 && matches!(self.op(_pc), Some(KernelOp::VoidReturn)) => b.ret(&[]),
            Some(KernelType::Scalar(ty)) if i.b() == 2 => {
                let v = number::<L>(b, regs, i.a(), *ty)?;
                b.ret(&[v]);
            }
            Some(KernelType::Value(fields)) if i.b() == 2 => {
                let p = self.address(regs, i.a(), 0, width(fields))?.0;
                let values = load::<L>(b, p, fields)?;
                self.return_values(b, &values)?;
            }
            _ => return Err("return does not match declared result".into()),
        }
        Ok(())
    }

    pub(super) fn instruction(
        &mut self,
        b: &mut FunctionBuilder<'_>,
        regs: &mut Regs,
        pc: usize,
        i: &Insn,
    ) -> Result<bool, String> {
        let (a, x) = (i.a(), i.b());
        let Some(op) = self.op(pc) else {
            if matches!(i.op(), Some(Op::Call | Op::TailCall)) {
                return self.call(b, regs, i);
            }
            step::<L>(b, &self.item.proto, regs, i)?;
            return Ok(false);
        };
        use KernelOp::*;
        match op {
            Frame(bytes) => {
                let p = self.allocate(b, bytes)?;
                copy(b, p.v, None, bytes)?;
                regs[a] = Some(p);
            }
            Address(offset) => {
                let (base, left) = self.address(regs, x, offset, 0)?;
                regs[a] = Some(self.bind(add(b, base, offset), Kind::Address(left))?);
            }
            Load(t, offset) => {
                let (tag, mem) = repr::<L>(t)?;
                let (base, _) = self.address(regs, x, offset, mem.bytes())?;
                regs[a] = Some(Arg { v: b.load(mem, base, offset as i32), tag });
            }
            Store(t, offset) => {
                let mem = repr::<L>(t)?.1;
                let (base, _) = self.address(regs, a, offset, mem.bytes())?;
                let v = number::<L>(b, regs, x, t)?;
                b.store(mem, base, v, offset as i32);
            }
            Copy(bytes) => {
                let (src, _) = self.address(regs, x, 0, bytes)?;
                let (dst, _) = self.address(regs, a, 0, bytes)?;
                copy(b, dst, Some(src), bytes)?;
            }
            Zero(bytes) => {
                let (dst, _) = self.address(regs, a, 0, bytes)?;
                copy(b, dst, None, bytes)?;
            }
            ReturnValue(bytes) => {
                let (src, _) = self.address(regs, x, 0, bytes)?;
                regs[a] = Some(self.bind(src, Kind::Address(bytes))?);
            }
            EndFrame | NonNull => {
                self.address(regs, a, 0, 0)?;
            }
            #[cfg(feature = "aot-output")]
            Output { id, ty } => {
                let v = b.iconst(Type::I32, i64::from(id));
                regs[a] = Some(self.bind(v, Kind::Output(id, ty))?);
            }
            #[cfg(feature = "aot-output")]
            VoidReturn => return Err("void return requires a return instruction".into()),
            #[cfg(feature = "aot-fnptr")]
            FunctionPointer(id) => {
                if id >= self.prior.len() {
                    return Err("unresolved or recursive function pointer".into());
                }
                regs[a] = Some(self.bind(b.iconst(Type::I32, id as i64), Kind::FunctionPointer(id))?);
            }
            #[cfg(feature = "aot-fnptr")]
            ResolveI32 { arity } => {
                let Some((v, Kind::FunctionPointer(id))) = self.kind(regs, x) else {
                    return Err("function pointer identity is unknown".into());
                };
                let target = &self.prior[id];
                let lane = KernelType::Scalar(Type::I32);
                if target.params.len() != arity || target.params.iter().any(|t| t != &lane)
                    || target.result.as_ref() != Some(&lane)
                {
                    return Err("function pointer does not match the call site".into());
                }
                regs[a] = Some(self.bind(v, Kind::Target(id))?);
            }
            Target(id) => {
                if id >= self.prior.len() {
                    return Err("unresolved or recursive function".into());
                }
                let v = b.iconst(Type::I32, id as i64);
                regs[a] = Some(self.bind(v, Kind::Target(id))?);
            }
        }
        Ok(false)
    }
}
