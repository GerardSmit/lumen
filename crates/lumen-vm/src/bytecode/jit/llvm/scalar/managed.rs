//! Ownership-aware lowering over the same bytecode graph, liveness analysis
//! and scalar rules as direct AOT exports. Each allocation site has a native
//! owner slot, initially null. Every exit cleans up in reverse acquisition
//! order, including branches that did not execute all allocation sites.
use super::{kernel, Arg, Insn, Lang, Op, Proto, Regs, RegSet};
use crate::aot_abi::{self, AbiType, Helper, Shape};
use crate::bytecode::jit::llvm::Compiler;
use lumen_codegen::llvm::{Import, Module, Unwind};
use lumen_codegen::{ConvOp, FuncRef, Function, FunctionBuilder, InstData, IntCC, MemKind, Signature, Type, Value, ValueDef};
use std::collections::{BTreeMap, BTreeSet};

#[cfg(any(feature = "aot-control", feature = "aot-delegation"))]
mod order;
#[cfg(any(feature = "aot-control", feature = "aot-delegation"))]
use order::{Order, MAX_BODIES};

#[cfg(feature = "aot-control")]
mod control;
#[cfg(feature = "aot-suspension")]
mod suspension;
#[cfg(feature = "aot-suspension")]
pub use suspension::{ResumeBody, ResumeOp};
#[cfg(feature = "aot-control")]
pub use control::{CaughtReturn, ManagedBody, ControlOp};
#[cfg(feature = "aot-map-lowering")]
mod number_map;
#[cfg(feature = "aot-map-lowering")]
pub use number_map::{MapMethod, MapOp};
#[cfg(feature = "aot-list-lowering")]
mod list;
#[cfg(feature = "aot-list-lowering")]
pub use list::ListOp;
use std::ops::Range;

/// Resolved by a language adapter. Only dense lists whose accesses are
/// statically in bounds can share the fixed-vector ABI. An adapter keeps
/// dynamic dispatch, holes, arbitrary keys and resizing out of this proof.
#[derive(Clone, Debug)]
pub enum ManagedOp {
    #[cfg(feature = "aot-control")]
    Control(ControlOp),
    #[cfg(feature = "aot-map-lowering")]
    NumberMap(MapOp),
    #[cfg(feature = "aot-list-lowering")]
    List(ListOp),
    New { dst: usize, length: usize },
    Dense { dst: usize, count: usize, first: Option<usize>, policy: u32, integer_only: bool },
    Fill { array: usize, first: usize, count: usize, offset: usize },
    /// The frontend can retain the original numeric key for a compound
    /// access exactly when conversion cannot call user code or grow a list.
    IndexKey { array: usize, index: usize },
    Read { dst: usize, array: usize, index: usize },
    Write { array: usize, index: usize, src: usize },
    Element { dst: usize, array: usize, index: usize },
    Load { dst: usize, byref: usize },
    Store { byref: usize, src: usize },
    Dictionary { dst: usize, capacity: usize, first: Option<usize> },
    Key { dst: usize, bytes: Vec<u8> },
    Lookup { dst: usize, map: usize, key: Vec<u8> },
    Insert { map: usize, key: Vec<u8>, src: usize },
    /// Closed modules can name one exact class. The compiler tracks
    /// that token independently of the object returned by construction.
    Class { dst: usize },
    Record { dst: usize, class: Option<usize>, shape: Shape },
    GetField { dst: usize, base: usize, shape: Shape, field: u32 },
    SetField { base: usize, shape: Shape, field: u32, src: usize },
    Text { dst: usize, mode: u32, bytes: Vec<u8> },
    Length { dst: usize, base: usize },
    /// A sealed builtin. The tag must still be present on every incoming
    /// path when the one-argument call consumes this register.
    LengthFunction { dst: usize },
    CallLength { dst: usize, integer: bool },
    NonNullText { base: usize },
    Alias { dst: usize, src: usize },
    /// A frontend-proved pure, empty constructor call on a fresh instance.
    Initialized { base: usize },
    /// Equivalent core arithmetic on proven numeric operands.
    Arithmetic { dst: usize, left: usize, right: usize, op: Op },
}

impl ManagedOp {
    /// Decode both constant instructions once for all adapters.
    pub fn literal(i: &Insn) -> Option<usize> {
        match i.op()? {
            Op::LoadK => Some(i.du()),
            Op::LoadKX => Some(i.aux as usize),
            _ => None,
        }
    }

    /// Fixed window, no dynamic argument expansion or additional results.
    pub fn length_call(i: &Insn, integer: bool) -> Option<Self> {
        (i.op() == Some(Op::Call) && i.b() == 2 && i.c() == 2 && i.a() < 255)
            .then(|| Self::CallLength { dst: i.a(), integer })
    }

    fn allocates(&self) -> bool {
        #[cfg(feature = "aot-control")]
        if let Self::Control(op) = self { return op.allocates(); }
        #[cfg(feature = "aot-map-lowering")]
        if let Self::NumberMap(op) = self { return matches!(op, MapOp::New { .. }); }
        matches!(self, Self::New { .. } | Self::Dense { .. } | Self::Record { .. }
            | Self::Dictionary { .. } | Self::Text { .. })
    }

    fn effects(&self) -> (RegSet, RegSet) {
        use ManagedOp::*;
        let (mut uses, mut defs) = (RegSet::default(), RegSet::default());
        let mut read = |reg| uses.insert(reg);
        let mut write = |reg| defs.insert(reg);
        match *self {
            New { dst, length } => { read(length); write(dst); }
            Dense { dst, first, count, .. } | Dictionary { dst, first, capacity: count } => {
                if let Some(first) = first {
                    let n = if matches!(self, Dictionary { .. }) { 2 * count } else { count };
                    for r in first..first+n { read(r); }
                }
                write(dst);
            }
            Fill { array, first, count, .. } => {
                read(array);
                for r in first..first+count { read(r); }
            }
            Read { dst, array, index } | Element { dst, array, index }
            | Arithmetic { dst, left: array, right: index, .. } => {
                read(array); read(index); write(dst);
            }
            IndexKey { array, index } => { read(array); read(index); }
            Write { array, index, src } => { read(array); read(index); read(src); }
            Store { byref, src } | SetField { base: byref, src, .. } | Insert { map: byref, src, .. } => {
                read(byref); read(src);
            }
            Load { dst, byref } | GetField { dst, base: byref, .. }
            | Length { dst, base: byref } | Lookup { dst, map: byref, .. }
            | Alias { dst, src: byref } => { read(byref); write(dst); }
            Key { dst, .. } | Text { dst, .. } | Class { dst } => write(dst),
            Record { dst, class, .. } => {
                if let Some(reg) = class { read(reg); }
                write(dst);
            }
            LengthFunction { dst } => write(dst),
            CallLength { dst, .. } => { read(dst); read(dst + 1); write(dst); }
            Initialized { base } | NonNullText { base } => read(base),
            #[cfg(feature = "aot-control")]
            Control(ref op) => op.effects(read, write),
            #[cfg(feature = "aot-map-lowering")]
            NumberMap(op) => op.effects(read, write),
            #[cfg(feature = "aot-list-lowering")]
            List(op) => op.effects(read, write),
        }
        (uses, defs)
    }
}

fn register(regs: &Regs, r: usize) -> Result<Arg, String> {
    regs.get(r).copied().flatten().ok_or_else(|| format!("unbound register {r}"))
}

fn repr(t: AbiType) -> Option<Type> {
    match t {
        AbiType::U32 | AbiType::Status => Some(Type::I32),
        AbiType::F64 => Some(Type::F64),
        AbiType::Void => None,
        AbiType::Context | AbiType::Borrow | AbiType::BorrowMut | AbiType::Owner | AbiType::OutOwner
        | AbiType::Callback | AbiType::ResumeEntry | AbiType::Methods | AbiType::Slot | AbiType::OutF64 | AbiType::OutU32 | AbiType::Bytes => Some(Type::I64),
    }
}

// These tags are local evidence. No managed reference can be passed
// through an arithmetic instruction as a scalar. All aliases borrow one
// explicit owner until the region exits.
const ARRAY: u8 = 64;
const ELEMENT: u8 = 65;
const MAP: u8 = 66;
const KEY: u8 = 67;
const OBJECT: u8 = 68;
const TEXT: u8 = 69;
const TEXT_LENGTH: u8 = 70;
const CLASS: u8 = TEXT_LENGTH + 1;
const DENSE: u8 = CLASS + 1;
const MAX_OWNERS: usize = 16;

/// Shared by the local bodies and the exported root. A helper is declared
/// at most once in the module, and each literal has its own relocation.
#[derive(Default)]
struct Services {
    declared: BTreeSet<u32>,
    next_literal: u32,
}

pub(super) struct Region<'a> {
    services: &'a mut Services,
    #[cfg(feature = "aot-control")]
    plan: Option<control::Plan>,
    module: &'a mut Module,
    imports: BTreeMap<u32, FuncRef>,
    ctx: Value,
    output: Value,
    scratch: Value,
    owners: BTreeMap<usize, Value>,
    dense: Vec<(usize, u32, bool)>,
    #[cfg(feature = "aot-list-lowering")]
    list_limits: BTreeMap<u8, usize>,
    keys: BTreeMap<Vec<u8>, u32>,
    #[cfg(feature = "aot-map-lowering")]
    number_keys: Vec<(Value, Value)>,
    ops: BTreeMap<usize, ManagedOp>,
    observe: bool,
}

impl<'a> Region<'a> {
    fn new(
        module: &'a mut Module, services: &'a mut Services, ctx: Value, output: Value, scratch: Value,
    ) -> Self {
        Self {
            module, services, ctx, output, scratch,
            #[cfg(feature = "aot-control")]
            plan: None,
            imports: BTreeMap::new(), owners: BTreeMap::new(), ops: BTreeMap::new(),
            dense: vec![], keys: BTreeMap::new(), observe: false,
            #[cfg(feature = "aot-list-lowering")]
            list_limits: BTreeMap::new(),
            #[cfg(feature = "aot-map-lowering")]
            number_keys: vec![],
        }
    }

    pub(super) fn effects(&self, pc: usize) -> Option<(RegSet, RegSet)> {
        self.ops.get(&pc).map(ManagedOp::effects)
    }

    fn call(&mut self, b: &mut FunctionBuilder<'_>, helper: Helper, args: &[Value]) -> Result<Vec<Value>, String> {
        let id = (1 << 25) + helper as u32;
        let d = helper.descriptor();
        let target = if let Some(&target) = self.imports.get(&id) {
            target
        } else {
            let sig = Signature::new(d.args.iter().copied().filter_map(repr).collect(),
                                     repr(d.result).into_iter().collect());
            let pointers: Vec<_> = sig.params.iter().enumerate()
                .filter_map(|(i, &t)| (t == Type::I64).then_some((i, 1))).collect();
            if self.services.declared.insert(id) {
                self.module.import(id, d.name, sig.clone(), Import {
                    pointers: &pointers,
                    pointer_result: (repr(d.result) == Some(Type::I64)).then_some(1),
                    // Do not infer e.g. nounwind across an observer or a destructor.
                    unwind: Unwind::May,
                })?;
            }
            let target = b.func.import_function(sig, id);
            self.imports.insert(id, target);
            target
        };
        if args.len() != d.args.len() || args.iter().zip(d.args).any(|(&v, &ty)| Some(b.func.value_type(v)) != repr(ty)) {
            return Err(format!("invalid managed argument for {}", d.name));
        }
        Ok(b.call_fn(target, args))
    }

    fn release(&mut self, b: &mut FunctionBuilder<'_>) -> Result<(), String> {
        // The activation environment, if present, is initialized before
        // all bytecode allocation sites and must be released last.
        let slots: Vec<_> = self.owners.range(..usize::MAX).rev().map(|(_, v)| *v)
            .chain(self.owners.get(&usize::MAX).copied()).collect();
        for slot in slots { self.release_slot(b, slot)?; }
        Ok(())
    }

    fn release_slot(&mut self, b: &mut FunctionBuilder<'_>, slot: Value) -> Result<(), String> {
        let owner = self.call(b, Helper::BorrowSlot, &[slot])?[0];
        let empty = b.iconst(Type::I64, 0);
        b.store(MemKind::I64, slot, empty, 0);
        self.call(b, Helper::Release, &[self.ctx, owner])?;
        Ok(())
    }

    fn acquire(&mut self, b: &mut FunctionBuilder<'_>, pc: usize, helper: Helper,
               args: &[Value], tag: u8) -> Result<Arg, String> {
        let slot = self.owners[&pc];
        let mut operands = vec![self.ctx];
        operands.extend_from_slice(args);
        operands.push(slot);
        self.checked(b, helper, &operands)?;
        Ok(Arg { v: self.call(b, Helper::BorrowSlot, &[slot])?[0], tag })
    }

    fn single_array(&mut self, b: &mut FunctionBuilder<'_>) -> Result<Value, String> {
        if self.owners.len() != 1 {
            return Err("element byref requires one unambiguous owner".into());
        }
        let slot = *self.owners.values().next().unwrap();
        Ok(self.call(b, Helper::BorrowSlot, &[slot])?[0])
    }

    fn checked(&mut self, b: &mut FunctionBuilder<'_>, helper: Helper, args: &[Value]) -> Result<(), String> {
        let status = self.call(b, helper, args)?[0];
        self.require_ok(b, status)
    }

    fn require_ok(&mut self, b: &mut FunctionBuilder<'_>, status: Value) -> Result<(), String> {
        let ok = b.iconst(Type::I32, 0);
        let success = b.icmp(IntCC::Eq, status, ok);
        let next = b.create_block();
        let cleanup = b.create_block();
        b.brif(success, next, &[], cleanup, &[]);
        b.switch_to_block(cleanup);
        // Release only owners already acquired on this path. Never inspect
        // or reset the pending exception while unwinding.
        self.release(b)?;
        b.ret(&[status]);
        b.switch_to_block(next);
        Ok(())
    }

    fn read(&mut self, b: &mut FunctionBuilder<'_>, owner: Value, index: Value) -> Result<Value, String> {
        self.checked(b, Helper::ArrayGet, &[self.ctx, owner, index, self.scratch])?;
        Ok(b.load(MemKind::F64, self.scratch, 0))
    }

    fn write(&mut self, b: &mut FunctionBuilder<'_>, owner: Value, index: Value, value: Value) -> Result<(), String> {
        self.checked(b, Helper::ArraySet, &[self.ctx, owner, index, value])?;
        self.observe_write(b, owner)
    }

    fn observe_write(&mut self, b: &mut FunctionBuilder<'_>, owner: Value) -> Result<(), String> {
        if std::mem::take(&mut self.observe) {
            self.checked(b, Helper::Observe, &[self.ctx, owner])?;
        }
        Ok(())
    }

    fn pos<L: Lang>(&self, b: &mut FunctionBuilder<'_>, array: Arg, idx: Arg) -> Result<Value, String> {
        use crate::value::VmValue;
        if idx.tag >= 64 || idx.tag == L::Value::BOOL_TAG { return Err("non-numeric index".into()); }
        if array.tag == ARRAY && b.func.value_type(idx.v) == Type::I32 && Some(idx.tag) == L::JIT_I32 {
            return Ok(idx.v);
        }
        let (length, policy, integer_only) = self.layout(array)?;
        // A dynamic array write could create a property, a hole, invoke a
        // metamethod or resize its owner. Accept only proven dense indices.
        let ValueDef::Result(inst, _) = b.func.values[idx.v.index()].def else {
            return Err("unproved dynamic index".into());
        };
        let index = match *b.func.inst(inst) {
            InstData::Iconst { imm, .. } => i32::try_from(imm).ok(),
            InstData::F64const { bits } if !integer_only => {
                let v = f64::from_bits(bits);
                ((v as i32) as f64 == v).then_some(v as i32)
            }
            _ => None,
        }.ok_or("expected an integral literal index")?;
        let pos = aot_abi::position(policy, index as u32, length as u32)
            .ok_or("index outside proven dense storage")?;
        Ok(b.iconst(Type::I32, pos as i64))
    }

    fn layout(&self, a: Arg) -> Result<(usize, u32, bool), String> {
        a.tag.checked_sub(DENSE).and_then(|i| self.dense.get(i as usize).copied())
            .ok_or_else(|| "expected a proven dense list".into())
    }

    fn fill<L: Lang>(&mut self, b: &mut FunctionBuilder<'_>, regs: &Regs, array: Arg,
                     first: usize, count: usize, offset: usize) -> Result<(), String> {
        let (n, ..) = self.layout(array)?;
        if offset.checked_add(count).is_none_or(|end| end > n) { return Err("list growth".into()); }
        for i in 0..count {
            let idx = b.iconst(Type::I32, (i + offset) as i64);
            let value = kernel::number::<L>(b, regs, first + i, Type::F64)?;
            self.write(b, array.v, idx, value)?;
        }
        Ok(())
    }

    /// Equal literal keys share one identity even when a frontend duplicated
    /// constant pool entries. Dynamic keys require their language slow path.
    fn key(&mut self, b: &mut FunctionBuilder<'_>, bytes: Vec<u8>) -> Value {
        let next = self.keys.len() as u32;
        let id = *self.keys.entry(bytes).or_insert(next);
        b.iconst(Type::I32, id as i64)
    }

    fn lookup(&mut self, b: &mut FunctionBuilder<'_>, map: Value, key: Value) -> Result<Value, String> {
        self.checked(b, Helper::MapGet, &[self.ctx, map, key, self.scratch])?;
        Ok(b.load(MemKind::F64, self.scratch, 0))
    }

    fn insert(&mut self, b: &mut FunctionBuilder<'_>, map: Value, key: Value, value: Value) -> Result<(), String> {
        self.checked(b, Helper::MapSet, &[self.ctx, map, key, value])?;
        self.observe_write(b, map)
    }

    pub(super) fn instruction<L: Lang>(
        &mut self, b: &mut FunctionBuilder<'_>, p: &Proto<L>, regs: &mut Regs, pc: usize,
    ) -> Result<bool, String> {
        use ManagedOp::*;
        let Some(op) = self.ops.get(&pc).cloned() else { return Ok(false) };
        let get = |r| register(regs, r);
        let reference = |r, tag| get(r).and_then(|arg| {
            if arg.tag == tag { Ok(arg.v) }
            else { Err(format!("unproven managed reference in register {r}")) }
        });
        let number = kernel::number::<L>;
        let double = |v| Ok::<_, String>(Arg { v, tag: kernel::repr::<L>(Type::F64)?.0 });
        let key = |r| reference(r, KEY);
        match op {
            #[cfg(feature = "aot-control")]
            Control(_) => return Err("unlowered control transfer".into()),
            #[cfg(feature = "aot-map-lowering")]
            NumberMap(op) => self.number_map::<L>(b, p, regs, pc, op)?,
            #[cfg(feature = "aot-list-lowering")]
            List(op) => self.list::<L>(b, regs, op)?,
            New { dst, length } => {
                let length = number(b, regs, length, Type::I32)?;
                regs[dst] = Some(self.acquire(b, pc, Helper::ArrayNew, &[length], ARRAY)?);
            }
            Dense { dst, first, count, policy, integer_only } => {
                let tag = DENSE + self.dense.len() as u8;
                self.dense.push((count, policy, integer_only));
                let length = b.iconst(Type::I32, count as i64);
                let a = self.acquire(b, pc, Helper::ArrayNew, &[length], tag)?;
                if let Some(first) = first { self.fill::<L>(b, regs, a, first, count, 0)?; }
                regs[dst] = Some(a);
            }
            Fill { array, first, count, offset } => self.fill::<L>(b, regs, get(array)?, first, count, offset)?,
            IndexKey { array, index } => {
                let base = get(array)?;
                self.layout(base)?;
                self.pos::<L>(b, base, get(index)?)?;
            }
            Read { dst, array, index } => {
                let a = get(array)?;
                let v = if a.tag == MAP {
                    self.lookup(b, a.v, key(index)?)?
                } else {
                    let pos = self.pos::<L>(b, a, get(index)?)?;
                    self.read(b, a.v, pos)?
                };
                regs[dst] = Some(double(v)?);
            }
            Write { array, index, src } => {
                let a = get(array)?;
                let v = number(b, regs, src, Type::F64)?;
                if a.tag == MAP {
                    self.insert(b, a.v, key(index)?, v)?;
                } else {
                    let pos = self.pos::<L>(b, a, get(index)?)?;
                    self.write(b, a.v, pos, v)?;
                }
            }
            Element { dst, array, index } => {
                let v = number(b, regs, index, Type::I32)?;
                self.read(b, reference(array, ARRAY)?, v)?;
                regs[dst] = Some(Arg { v, tag: ELEMENT });
            }
            Load { dst, byref } => {
                let owner = self.single_array(b)?;
                regs[dst] = Some(double(self.read(b, owner, reference(byref, ELEMENT)?)?)?);
            }
            Store { byref, src } => {
                let owner = self.single_array(b)?;
                let v = number(b, regs, src, Type::F64)?;
                self.write(b, owner, reference(byref, ELEMENT)?, v)?;
            }
            Dictionary { dst, capacity, first } => {
                let len = b.iconst(Type::I32, capacity as i64);
                let map = self.acquire(b, pc, Helper::MapNew, &[len], MAP)?;
                if let Some(first) = first {
                    for i in 0..capacity {
                        let value = number(b, regs, first + i*2 + 1, Type::F64)?;
                        self.insert(b, map.v, key(first + i*2)?, value)?;
                    }
                }
                regs[dst] = Some(map);
            }
            Key { dst, bytes } => {
                regs[dst] = Some(Arg { v: self.key(b, bytes), tag: KEY });
            }
            Lookup { dst, map, key } => {
                let id = self.key(b, key);
                regs[dst] = Some(double(self.lookup(b, reference(map, MAP)?, id)?)?);
            }
            Insert { map, key, src } => {
                let id = self.key(b, key);
                let v = number(b, regs, src, Type::F64)?;
                self.insert(b, reference(map, MAP)?, id, v)?;
            }
            Class { dst } => {
                regs[dst] = Some(Arg { tag: CLASS, v: b.iconst(Type::I32, 0) });
            }
            Record { dst, class, shape } => {
                if let Some(r) = class { reference(r, CLASS)?; }
                let desc = b.iconst(Type::I32, shape.word() as i64);
                regs[dst] = Some(self.acquire(b, pc, Helper::RecordNew, &[desc], OBJECT)?);
            }
            GetField { dst, base, shape, field } => {
                let desc = b.iconst(Type::I32, shape.word() as i64);
                let index = b.iconst(Type::I32, field as i64);
                let obj = reference(base, OBJECT)?;
                self.checked(b, Helper::RecordGet, &[self.ctx, obj, desc, index, self.scratch])?;
                regs[dst] = Some(double(b.load(MemKind::F64, self.scratch, 0))?);
            }
            SetField { base, shape, field, src } => {
                let desc = b.iconst(Type::I32, shape.word() as i64);
                let index = b.iconst(Type::I32, field as i64);
                let obj = reference(base, OBJECT)?;
                let v = number(b, regs, src, Type::F64)?;
                self.checked(b, Helper::RecordSet, &[self.ctx, obj, desc, index, v])?;
                self.observe_write(b, obj)?;
            }
            Text { dst, mode, bytes } => {
                let id = (1 << 24) + self.services.next_literal;
                self.services.next_literal += 1;
                let len = self.module.byte_literal(id, &bytes)?;
                let mode = b.iconst(Type::I32, mode as i64);
                let ptr = b.symbol_addr(id);
                let n = b.iconst(Type::I32, len as i64);
                regs[dst] = Some(self.acquire(b, pc, Helper::StringNew, &[mode, ptr, n], TEXT)?);
            }
            LengthFunction { dst } => {
                regs[dst] = Some(Arg { tag: TEXT_LENGTH, v: b.iconst(Type::I32, 0) });
            }
            NonNullText { base } => { reference(base, TEXT)?; }
            Length { dst, .. } | CallLength { dst, .. } => {
                let (base, integer) = match op {
                    Length { base, .. } => (base, false),
                    CallLength { integer, .. } => {
                        reference(dst, TEXT_LENGTH)?;
                        (dst + 1, integer)
                    }
                    _ => unreachable!(),
                };
                let h = reference(base, TEXT)?;
                self.checked(b, Helper::StringLen, &[self.ctx, h, self.scratch])?;
                let n = b.load(MemKind::I32, self.scratch, 0);
                regs[dst] = Some(if integer {
                    Arg { tag: kernel::repr::<L>(Type::I32)?.0, v: n }
                } else {
                    double(b.convert(ConvOp::FromUint, Type::F64, n))?
                });
            }
            Alias { dst, src } => regs[dst] = Some(get(src)?),
            Initialized { base } => { reference(base, OBJECT)?; }
            Arithmetic { dst, left, right, op } => {
                if op != Op::Add { return Err("unresolved numeric assignment".into()); }
                number(b, regs, left, Type::F64)?;
                number(b, regs, right, Type::F64)?;
                let word = crate::bytecode::insn::abc(op as u8, dst as u8, left as u8, right as u8);
                super::step::<L>(b, p, regs, &Insn { word, aux: 0, aux2: 0, len: 1 })?;
            }
        }
        Ok(true)
    }

    pub(super) fn ret<L: Lang>(
        &mut self, b: &mut FunctionBuilder<'_>, regs: &Regs, i: &Insn,
    ) -> Result<(), String> {
        if i.b() != 2 { return Err("expected one managed scalar result".into()); }
        #[cfg(feature = "aot-control")]
        if self.plan.as_ref().is_some_and(|p| p.owned_result) {
            return self.return_closure(b, regs, i.a());
        }
        let v = kernel::number::<L>(b, regs, i.a(), Type::F64)?;
        self.complete(b, v)
    }

    fn complete(&mut self, b: &mut FunctionBuilder<'_>, v: Value) -> Result<(), String> {
        self.release(b)?;
        self.checked(b, Helper::Poll, &[self.ctx])?;
        b.store(MemKind::F64, self.output, v, 0);
        let ok = b.iconst(Type::I32, 0);
        b.ret(&[ok]);
        Ok(())
    }
}

impl Compiler {
    pub fn select_managed(&mut self, observe: bool) -> Result<(), String> {
        if !self.standalone() || self.closed || self.record_parameter() {
            return Err("managed exports require their own C ABI".into());
        }
        self.managed = Some(observe);
        Ok(())
    }

    pub fn managed(&self) -> bool { self.managed.is_some() }

    /// Resolve storage effects before graph analysis. Each forward path
    /// executes an allocation site at most once, so a fixed slot per site
    /// covers all cleanup edges without a dynamic shadow stack.
    pub fn add_managed<L: Lang>(
        &mut self, lang: &L, p: &Proto<L>, user: Range<usize>,
        declared: Option<&[Type]>,
        resolve: impl FnMut(usize, &Insn) -> Result<Option<ManagedOp>, String>,
    ) -> Result<(), String> {
        if !self.wants_function(&p.name) { return Ok(()); }
        self.emit_managed(lang, p, user, declared, resolve, &mut Services::default(),
            #[cfg(feature = "aot-control")] None)
    }

    fn emit_managed<L: Lang>(
        &mut self, lang: &L, p: &Proto<L>, user: Range<usize>, declared: Option<&[Type]>,
        mut resolve: impl FnMut(usize, &Insn) -> Result<Option<ManagedOp>, String>,
        services: &mut Services,
        #[cfg(feature = "aot-control")] plan: Option<control::Plan>,
    ) -> Result<(), String> {
        let observe = self.managed.ok_or("managed export not selected")?;
        #[cfg(feature = "aot-suspension")]
        if self.suspension.is_some() { return Err("expected a resumable body".into()); }
        #[cfg(feature = "aot-control")]
        let (local, control, returns_owner) = (plan.as_ref().and_then(|r| r.local), plan.is_some(),
            plan.as_ref().is_some_and(|p| p.owned_result));
        #[cfg(not(feature = "aot-control"))]
        let (local, control, returns_owner) = (None::<u32>, false, false);
        let requested = if local.is_none() { self.params.as_deref() } else { None };
        if let (Some(declared), Some(requested)) = (declared, requested) {
            if declared != requested { return Err("managed parameter mismatch".into()); }
        }
        if std::env::var_os("LUMEN_VM_JIT_LOG").is_some() {
            eprintln!("[llvm] {} managed bytecode\n{}", p.name, p.disassemble());
        }
        let hidden = user.start;
        // A private callback receives only the checked double lanes of
        // this graph. Its public entry still obeys the frontend policy,
        // and a declared non-double guard is never overridden.
        let accepts_double = local.is_some() || L::DYNAMIC_NUMBER_PARAMS;
        let params = super::parameters(p, user, declared.or(requested), None, accepts_double)?;
        if control && params.iter().any(|(t, _)| *t != Type::F64) {
            return Err("managed call graph requires double parameters".into());
        }
        let mut ops = BTreeMap::new();
        let mut sites = vec![];
        #[cfg(feature = "aot-control")]
        if plan.as_ref().is_some_and(|r| !r.cells.is_empty()) { sites.push(usize::MAX); }
        for (pc, i) in p.insns() {
            if observe && i.target(pc).is_some() {
                return Err("single-write observation requires straight-line code".into());
            }
            if i.target(pc).is_some_and(|target| target <= pc) {
                return Err("managed backedge needs a repeating cleanup region".into());
            }
            let op = resolve(pc, &i)?.or_else(|| match i.op()? {
                Op::GetIndex => Some(ManagedOp::Read { dst: i.a(), array: i.b(), index: i.c() }),
                Op::SetIndex => Some(ManagedOp::Write { src: i.a(), array: i.b(), index: i.c() }),
                _ => None,
            });
            if let Some(op) = op {
                match &op {
                    #[cfg(feature = "aot-map-lowering")]
                    ManagedOp::NumberMap(op) => op.validate()?,
                    ManagedOp::Dense { count, first, policy, .. } if *count > 64 || *policy > aot_abi::ONE_BASED
                        || first.is_some_and(|r| r > 256 - count) => return Err("unsupported dense list layout".into()),
                    ManagedOp::Fill { first, count, .. } if *count > 64 || *first > 256 - count =>
                        return Err("invalid dense list initializer".into()),
                    ManagedOp::Dictionary { first, capacity, .. } if *capacity > crate::table::ordered_map::LINEAR_MAX
                        || first.is_some_and(|r| r > 256 - 2*capacity) => return Err("unsupported dictionary layout".into()),
                    _ => {}
                }
                if op.allocates() { sites.push(pc); }
                ops.insert(pc, op);
            }
        }
        #[cfg(feature = "aot-list-lowering")]
        if ops.values().any(|op| matches!(op, ManagedOp::List(_)))
            && p.insns().any(|(pc, i)| i.target(pc).is_some())
        {
            return Err("list growth requires straight-line code".into());
        }
        if (!control && sites.is_empty()) || sites.len() > MAX_OWNERS {
            return Err(format!("expected 1..={MAX_OWNERS} managed allocations"));
        }
        let symbol = if local.is_some() { "managed_body" } else { self.export_symbol(&p.name)? };
        let mut sig = Signature::new(vec![Type::I64], vec![Type::I32]);
        if local.is_some() {
            sig.params.extend([Type::I64, Type::F64, Type::F64]);
        } else {
            sig.params.extend(params.iter().map(|(ty, _)| ty));
        }
        let output = sig.params.len();
        sig.params.push(Type::I64);
        let mut private = sig.clone();
        private.params.push(Type::I64);
        let mut f = Function::new(symbol, private);
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let args = b.block_params(entry).to_vec();
        let frame = args[output + 1];
        let bytes = 8 * (sites.len() as u32 + 1);
        let mut owners = BTreeMap::new();
        let empty = b.iconst(Type::I64, 0);
        for (i, pc) in sites.into_iter().enumerate() {
            let slot = kernel::add(&mut b, frame, 8 * i as u32);
            b.store(MemKind::I64, slot, empty, 0);
            owners.insert(pc, slot);
        }
        let mut region = Region::new(&mut self.module, services, args[0], args[output],
            kernel::add(&mut b, frame, bytes - 8));
        region.owners = owners;
        region.ops = ops;
        region.observe = observe;
        #[cfg(feature = "aot-control")]
        { region.plan = plan; }
        let mut regs = [None; 256];
        for (r, (_, tag)) in params.into_iter().enumerate() {
            regs[hidden + r] = Some(Arg { v: args[r + 1 + usize::from(local.is_some())], tag });
        }
        #[cfg(feature = "aot-control")]
        if control {
            region.open_activation::<L>(&mut b, &regs, local.map(|_| args[1]))?;
        }
        super::body(lang, p, b, regs, None, super::Strategy::Managed(&mut region))
            .map_err(|why| format!("cannot export {}: {why}", p.name))?;
        if region.observe { return Err("requested observer has no managed write".into()); }
        #[cfg(feature = "aot-control")]
        if let Some(id) = local {
            return self.module.define_local(id, &f, control::POINTERS, &[], bytes, true);
        }
        self.module.define_aligned(symbol, &f, &[(0, 1), (output, 1)], bytes)?;
        self.pointer_params.insert(0, "LumenContext*".into());
        self.pointer_params.insert(output, if returns_owner { "LumenHandle**" } else { "F64*" }.into());
        self.exported = Some((symbol.to_owned(), sig));
        self.max_frames = Some(1);
        self.compiled += 1;
        Ok(())
    }
}
