//! Closed, numeric calls. Frontends identify bindings using their own lexical
//! scopes and constants. A string at a call site is never a binding proof.
//! A symbolic target can be moved, but cannot escape through a numeric return,
//! memory, an arithmetic operation or a join with a different target.
use super::{scalar, step, Arg, Bin, Function, FunctionBuilder, Insn, Lang, Op, Proto,
            RegSet, Regs, Signature, Type, UnaryOp, Value};
use super::super::Compiler;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

/// Ordered, non-suspending module initialization. The language frontend
/// validates each read against declaration order. An early read that must
/// throw is an explicit status, never a speculative load from zeroed data.
#[derive(Clone)]
pub enum NumericInit {
    Copy { slot: u32, from: u32 },
    Native { slot: u32, name: String, args: Vec<f64>, line: u32 },
    Bytes { slot: u32, name: String, data: Vec<u8>, line: u32 },
    Fail(u32),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::bytecode::jit::llvm) enum ImportKind {
    Doubles(usize),
    Bytes(usize),
    #[cfg(any(feature = "aot-output", feature = "aot-stream"))]
    Output(Type),
    #[cfg(feature = "aot-stream")]
    Write,
}

impl ImportKind {
    pub(super) fn signature(self) -> Signature {
        match self {
            Self::Doubles(n) => Signature::new(vec![Type::F64; n], vec![Type::F64]),
            Self::Bytes(prefix) => {
                let mut params = vec![Type::F64; prefix];
                params.extend([Type::I64, Type::I32]);
                Signature::new(params, vec![Type::I32])
            }
            #[cfg(any(feature = "aot-output", feature = "aot-stream"))]
            Self::Output(t) => Signature::new(vec![t], vec![]),
            #[cfg(feature = "aot-stream")]
            Self::Write => Signature::new(vec![Type::I64, Type::I32], vec![]),
        }
    }
}

/// The language adapter must prove each binding in the selected closed world.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NumericTarget {
    Function(String),
    Native { id: u32, arity: usize },
    NativeBytes,
    #[cfg(feature = "aot-literal-calls")]
    NativeLiteral { id: u32, arity: usize, key: u32, length: u32 },
    Absolute,
    #[cfg(feature = "aot-builtins")]
    Builtin(Builtin),
    Namespace(String),
}

/// Intrinsics with exact binary64 call semantics. Library functions
/// instead resolve to typed imports from the freestanding math catalogue.
#[cfg(feature = "aot-builtins")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Builtin {
    Sqrt, Ceil, Floor, Trunc, Fround,
    Reduction { id: u32, op: crate::numeric::Extremum },
}

#[cfg(feature = "aot-builtins")]
impl Builtin {
    fn emit(self, b: &mut FunctionBuilder<'_>, args: &[Value]) -> Result<Value, String> {
        use lumen_codegen::ConvOp;
        if let Self::Reduction { id, op } = self {
            // LLVM 22 cannot legalize minimum/maximum.f64 on PPC32 and
            // several ARM32 targets. Use the VM's IEEE primitive on all CPUs.
            let Some((&first, rest)) = args.split_first() else {
                return Ok(b.f64const(op.identity_f64()));
            };
            if rest.is_empty() {
                return Ok(first);
            }
            let f = b.func.import_function(ImportKind::Doubles(2).signature(), id);
            return Ok(rest.iter().fold(first, |a, &y| b.call_fn(f, &[a, y])[0]));
        }
        let &[x] = args else { return Err("unary builtin requires one binary64 argument".into()); };
        let unary = match self {
            Self::Sqrt => UnaryOp::Sqrt,
            Self::Ceil => UnaryOp::Ceil,
            Self::Floor => UnaryOp::Floor,
            Self::Trunc => UnaryOp::Trunc,
            Self::Fround => {
                let single = b.convert(ConvOp::Demote, Type::F32, x);
                return Ok(b.convert(ConvOp::Promote, Type::F64, single));
            }
            Self::Reduction { .. } => unreachable!(),
        };
        Ok(b.unary(unary, x))
    }
}

#[derive(Clone, Debug)]
pub enum NumericOp {
    Bind { dst: usize, target: NumericTarget },
    Read { slot: u32 },
    Write { slot: u32 },
    /// A conversion that is the identity only for an already proven F64.
    RequireNumber,
    /// A known member lookup still has to see the right receiver at this PC.
    Member { base: usize, namespace: String, target: NumericTarget, method: bool },
    /// A language-specific call with an explicit argument window.
    Call { callee: usize, first: usize, count: usize },
}

pub struct NumericBody<'a, L: Lang> {
    pub proto: &'a Proto<L>,
    pub params: Range<usize>,
    /// Stable binding within this compilation, separate from a source
    /// name that can be shadowed in another module.
    pub binding: Option<String>,
    pub private: bool,
    pub source: Option<String>,
    pub ops: BTreeMap<usize, NumericOp>,
}

impl<'a, L: Lang> NumericBody<'a, L> {
    pub fn new(proto: &'a Proto<L>, params: Range<usize>) -> Self {
        Self { proto, params, ops: BTreeMap::new(), binding: None, private: false, source: None }
    }

    fn key(&self) -> &str {
        self.binding.as_deref().unwrap_or(&self.proto.name)
    }

    pub fn bind(&mut self, pc: usize, dst: usize, target: NumericTarget) {
        self.ops.insert(pc, NumericOp::Bind { dst, target });
    }

    fn dependencies(&self) -> impl Iterator<Item = &str> {
        self.ops.values().filter_map(|op| match op {
            NumericOp::Bind { target: NumericTarget::Function(name), .. }
            | NumericOp::Member { target: NumericTarget::Function(name), .. } => Some(name.as_str()),
            _ => None,
        })
    }
}

struct Entry {
    id: u32,
    arity: usize,
    recursive: bool,
}

pub(in crate::bytecode::jit::llvm) struct Lower<'a> {
    ops: &'a BTreeMap<usize, NumericOp>,
    table: &'a BTreeMap<String, Entry>,
    targets: Vec<(NumericTarget, bool)>,
    pub recursive: bool,
    pub depth: Option<Value>,
    limit: Option<u32>,
    open: BTreeSet<(usize, usize)>,
}

impl Lower<'_> {
    pub fn effects(&self, pc: usize, i: &Insn) -> Option<(RegSet, RegSet)> {
        let mut reads = RegSet::default();
        let mut defs = RegSet::default();
        match self.ops.get(&pc)? {
            NumericOp::Bind { dst, .. } => defs.insert(*dst),
            NumericOp::Read { .. } => defs.insert(i.a()),
            NumericOp::Write { .. } | NumericOp::RequireNumber => reads.insert(i.a()),
            NumericOp::Member { base, method, .. } => {
                reads.insert(*base);
                defs.insert(i.a());
                if *method {
                    defs.insert(i.a() + 1);
                }
            }
            NumericOp::Call { callee, first, count } => {
                reads.insert(*callee);
                for r in *first..*first + count {
                    reads.insert(r);
                }
                defs.insert(i.a());
            }
        }
        Some((reads, defs))
    }

    pub fn open_return(&self, pc: usize, reg: usize) -> bool {
        self.open.contains(&(pc, reg))
    }

    fn bind(&mut self, b: &mut FunctionBuilder<'_>, target: &NumericTarget, method: bool) -> Result<Arg, String> {
        let item = (target.clone(), method);
        let id = self.targets.iter().position(|t| *t == item).unwrap_or_else(|| {
            self.targets.push(item);
            self.targets.len() - 1
        });
        if id >= 190 {
            return Err("too many distinct call targets in one numeric function".into());
        }
        Ok(Arg { v: b.iconst(Type::I32, id as i64), tag: 64 + id as u8 })
    }

    fn get(&self, regs: &Regs, reg: usize) -> Result<&(NumericTarget, bool), String> {
        let id = regs.get(reg).copied().flatten().and_then(|a| a.tag.checked_sub(64));
        id.and_then(|id| self.targets.get(id as usize))
            .ok_or_else(|| format!("unresolved call target in register {reg}"))
    }

    pub(super) fn instruction<L: Lang>(
        &mut self, b: &mut FunctionBuilder<'_>, p: &Proto<L>, regs: &mut Regs, pc: usize, i: &Insn,
    ) -> Result<bool, String> {
        let dst = i.a();
        let mut tail = false;
        let (callee, first, count) = match self.ops.get(&pc) {
            Some(NumericOp::Read { slot }) => {
                let ptr = b.symbol_addr(*slot);
                let v = b.load(lumen_codegen::MemKind::F64, ptr, 0);
                regs[dst] = Some(Arg { v, tag: L::JIT.unwrap().num_tag });
                return Ok(false);
            }
            Some(NumericOp::RequireNumber) => {
                super::kernel::number::<L>(b, regs, dst, Type::F64)?;
                return Ok(false);
            }
            Some(NumericOp::Write { slot }) => {
                let arg = scalar(regs, dst)?;
                if arg.tag != L::JIT.unwrap().num_tag || b.func.value_type(arg.v) != Type::F64 {
                    return Err("only numeric values may be stored in a numeric binding".into());
                }
                let ptr = b.symbol_addr(*slot);
                b.store(lumen_codegen::MemKind::F64, ptr, arg.v, 0);
                return Ok(false);
            }
            Some(NumericOp::Bind { dst, target }) => {
                regs[*dst] = Some(self.bind(b, target, false)?);
                return Ok(false);
            }
            Some(NumericOp::Member { base, namespace, target, method }) => {
                if !matches!(&self.get(regs, *base)?.0, NumericTarget::Namespace(n) if n == namespace) {
                    return Err(format!("receiver is not the proven {namespace} binding"));
                }
                if *method {
                    regs[dst + 1] = regs[*base];
                }
                regs[dst] = Some(self.bind(b, target, *method)?);
                return Ok(false);
            }
            Some(NumericOp::Call { callee, first, count }) => (*callee, *first, *count),
            None if matches!(i.op(), Some(Op::Call | Op::TailCall)) => {
                tail = i.op() == Some(Op::TailCall);
                if !tail && i.c() != 2 && !(i.c() == 0 && self.open_return(pc + i.len as usize, dst)) {
                    return Err("numeric calls require a single result".into());
                }
                let hidden = usize::from(self.get(regs, dst)?.1);
                let count = i.b().checked_sub(1 + hidden).ok_or("variadic arguments require the runtime")?;
                (dst, dst + 1 + hidden, count)
            }
            None => {
                step::<L>(b, p, regs, i)?;
                return Ok(false);
            }
        };
        let tag = L::JIT.unwrap().num_tag;
        if first + count > regs.len() {
            return Err("invalid argument window".into());
        }
        let mut args = Vec::with_capacity(count);
        for r in first..first + count {
            let arg = scalar(regs, r)?;
            if arg.tag != tag || b.func.value_type(arg.v) != Type::F64 {
                return Err("direct call requires exact F64 arguments".into());
            }
            args.push(arg.v);
        }
        let v = match &self.get(regs, callee)?.0 {
            NumericTarget::Absolute if args.len() == 1 => b.unary(UnaryOp::Fabs, args[0]),
            #[cfg(feature = "aot-builtins")]
            NumericTarget::Builtin(op) => op.emit(b, &args)?,
            NumericTarget::Native { id, arity } => {
                if count != *arity {
                    return Err("wrong arity for typed native import".into());
                }
                let sig = ImportKind::Doubles(count).signature();
                let f = b.func.import_function(sig, *id);
                b.call_fn(f, &args)[0]
            }
            #[cfg(feature = "aot-literal-calls")]
            NumericTarget::NativeLiteral { id, arity, key, length } => {
                if count != *arity {
                    return Err("wrong arity for typed literal import".into());
                }
                call_bytes(b, *id, args, (*key, *length))
            }
            NumericTarget::NativeBytes => return Err("a byte import requires a literal".into()),
            NumericTarget::Function(name) => {
                let entry = self.table.get(name).ok_or_else(|| format!("unknown numeric callee {name}"))?;
                if count != entry.arity {
                    return Err(format!("wrong arity for numeric callee {name}"));
                }
                let mut sig = Signature::new(vec![Type::F64; count], vec![Type::F64]);
                if entry.recursive {
                    // One depth slot is consumed per frame, independently of
                    // the number of sibling calls made by the parent.
                    let remaining = if let Some(depth) = self.depth {
                        let one = b.iconst(Type::I32, 1);
                        let exhausted = b.icmp(lumen_codegen::IntCC::Ule, depth, one);
                        b.trap_if(exhausted, STACK_LIMIT);
                        b.binary(Bin::Isub, depth, one)
                    } else {
                        b.iconst(Type::I32, self.limit.ok_or("missing recursion limit")?.into())
                    };
                    args.push(remaining);
                    sig.params.push(Type::I32);
                }
                let f = b.func.import_function(sig, entry.id);
                b.call_fn(f, &args)[0]
            }
            _ => return Err("invalid numeric callee or arity".into()),
        };
        if tail {
            b.func.sig.results = vec![Type::F64];
            b.ret(&[v]);
        } else {
            regs[dst] = Some(Arg { v, tag });
        }
        Ok(tail)
    }
}

// Borrow exactly the byte span of a verified immutable literal. The byte
// count excludes the dummy address used when the span is empty.
pub(super) fn span_arguments(b: &mut FunctionBuilder<'_>, (key, length): (u32, u32)) -> [Value; 2] {
    [b.symbol_addr(key), b.iconst(Type::I32, i64::from(length))]
}

fn call_bytes(b: &mut FunctionBuilder<'_>, id: u32, mut args: Vec<Value>, span: (u32, u32)) -> Value {
    let kind = ImportKind::Bytes(args.len());
    args.extend(span_arguments(b, span));
    let target = b.func.import_function(kind.signature(), id);
    let result = b.call_fn(target, &args)[0];
    // Every uint32 is exactly representable in binary64.
    b.convert(lumen_codegen::ConvOp::FromUint, Type::F64, result)
}

/// Standalone recursion has no language stack object. A caller explicitly
/// opts into an aborting depth limit, including the first invocation.
const STACK_LIMIT: u32 = 0x4c000201;

fn wrapper(entry: &Entry, limit: u32) -> Function {
    let mut sig = Signature::new(vec![Type::F64; entry.arity], vec![Type::F64]);
    let mut f = Function::new("entry", sig.clone());
    sig.params.push(Type::I32);
    let target = f.import_function(sig, entry.id);
    let mut b = FunctionBuilder::new(&mut f);
    let start = b.create_entry_block();
    let mut args = b.block_params(start).to_vec();
    args.push(b.iconst(Type::I32, limit.into()));
    let result = b.call_fn(target, &args);
    b.ret(&result);
    b.finish();
    f
}

fn visit<L: Lang>(
    bodies: &[NumericBody<'_, L>], table: &BTreeMap<String, Entry>,
    index: usize, active: &mut BTreeSet<usize>, order: &mut Vec<usize>,
) -> Result<(), String> {
    if order.contains(&index) {
        return Ok(());
    }
    if !active.insert(index) || active.len() > 128 {
        return Err("mutual recursion or an excessively deep call graph requires the runtime".into());
    }
    for name in bodies[index].dependencies() {
        let target = table.get(name).ok_or_else(|| format!("unresolved closed binding {name}"))?;
        if target.id as usize != index {
            visit(bodies, table, target.id as usize, active, order)?;
        }
    }
    active.remove(&index);
    order.push(index);
    Ok(())
}

impl Compiler {
    /// Assign a stable ordinal to one source file across its export units.
    /// This is private to the current program, never a cross-object ABI.
    pub fn select_module(&mut self, ordinal: u32, emit_initializer: bool) -> Result<(), String> {
        if !self.standalone() || self.compiled != 0 || self.module_id.replace(ordinal).is_some() {
            return Err("select a single module before exporting".into());
        }
        self.emit_initializer = emit_initializer;
        Ok(())
    }

    pub fn selected_module(&self) -> (u32, bool) {
        (self.module_id.unwrap_or(0), self.emit_initializer)
    }

    pub fn initialize_numeric(&mut self, plan: &[NumericInit]) -> Result<(), String> {
        if plan.is_empty() || !self.emit_initializer {
            return Ok(());
        }
        let module = self.module_id.ok_or("initialization requires --llvm-exports")?;
        self.initialize_module(module, plan, None)
    }

    pub fn initialize_module(&mut self, module: u32, plan: &[NumericInit], file: Option<&str>) -> Result<(), String> {
        if plan.is_empty() { return Ok(()); }
        if let Some(file) = file { self.module.select_source(file)?; }
        let name = format!("lumen_init_{module}");
        let mut f = Function::new(&name, Signature::new(vec![Type::I64], vec![Type::I32]));
        let mut b = FunctionBuilder::new(&mut f);
        b.create_entry_block();
        let mut status = 0;
        for init in plan {
            let (slot, value) = match init {
                NumericInit::Copy { slot, from } => {
                    let ptr = b.symbol_addr(*from);
                    (*slot, b.load(lumen_codegen::MemKind::F64, ptr, 0))
                }
                NumericInit::Native { slot, name, args, line } => {
                    b.set_source(*line, 0);
                    let &(id, kind, nounwind) = self.native.get(name).ok_or_else(|| format!("unknown initializer {name}"))?;
                    if !nounwind {
                        return Err(format!("line {line}: initializer {name} requires a nonunwinding host"));
                    }
                    if kind != ImportKind::Doubles(args.len()) {
                        return Err(format!("line {line}: wrong arity for initializer {name}"));
                    }
                    let signature = kind.signature();
                    let target = b.func.import_function(signature, id);
                    let values = args.iter().map(|&x| b.f64const(x)).collect::<Vec<_>>();
                    (*slot, b.call_fn(target, &values)[0])
                }
                NumericInit::Bytes { slot, name, data, line } => {
                    b.set_source(*line, 0);
                    let &(id, kind, nounwind) = self.native.get(name).ok_or_else(|| format!("unknown initializer {name}"))?;
                    if !nounwind || kind != ImportKind::Bytes(0) {
                        return Err(format!("line {line}: {name} requires a nonunwinding bytes -> u32 binding"));
                    }
                    let literal = self.byte_span(data)?;
                    (*slot, call_bytes(&mut b, id, vec![], literal))
                }
                NumericInit::Fail(error) => {
                    status = *error;
                    break;
                }
            };
            let ptr = b.symbol_addr(slot);
            b.store(lumen_codegen::MemKind::F64, ptr, value, 0);
        }
        let result = b.iconst(Type::I32, i64::from(status));
        b.ret(&[result]);
        b.finish();
        self.module.define_aligned(&name, &f, &[(0, 1)], 0)?;
        self.initializers.push(name);
        Ok(())
    }

    pub fn numeric_binding(&mut self, module: u32, slot: u32, id: u32, initial: f64) -> Result<(), String> {
        if self.module_id.is_none() {
            return Err("module variables require --llvm-exports".into());
        }
        self.module.numeric_binding(module, slot, id, initial)
    }

    pub fn numeric_slot(&mut self, id: u32, initial: f64) -> Result<(), String> {
        let module = self.module_id.ok_or("module variables require --llvm-exports")?;
        self.module.numeric_slot(module, id, initial)
    }

    /// The scalar adapter handles only an exact double signature, with no
    /// ownership transfer or VM callback. No numeric conversion is implicit.
    pub fn import_numeric(&mut self, name: &str, symbol: &str, arity: usize, nounwind: bool) -> Result<(), String> {
        if arity > 255 { return Err("too many native parameters".into()); }
        self.register_import(name, symbol, ImportKind::Doubles(arity), nounwind)
    }

    /// Select a pure numeric operation after the frontend has established
    /// the binding and the language-specific argument and exception rules.
    #[cfg(feature = "aot-builtins")]
    pub fn math_target(&mut self, name: &str) -> Result<NumericTarget, String> {
        let builtin = match name {
            "abs" => return Ok(NumericTarget::Absolute),
            "sqrt" => Builtin::Sqrt,
            "ceil" => Builtin::Ceil,
            "floor" => Builtin::Floor,
            "trunc" => Builtin::Trunc,
            "fround" => Builtin::Fround,
            _ => {
                let (symbol, arity) = crate::math::double(name).or_else(|| crate::math::ecmascript(name))
                    .ok_or_else(|| format!("unknown freestanding math function {name}"))?;
                // This internal key cannot be a source-language identifier.
                let key = format!("\0{symbol}");
                if !self.native.contains_key(&key) {
                    self.import_numeric(&key, symbol, arity, true)?;
                }
                let binding = self.native_binding(&key).ok_or("missing math binding")?;
                let op = match name {
                    "minimum" => crate::numeric::Extremum::Min,
                    "maximum" => crate::numeric::Extremum::Max,
                    _ => return Ok(binding),
                };
                let NumericTarget::Native { id, arity: 2 } = binding else {
                    return Err("invalid binary reduction ABI".into());
                };
                Builtin::Reduction { id, op }
            }
        };
        Ok(NumericTarget::Builtin(builtin))
    }

    /// A synchronous borrow has no escape, VM callbacks, GC or unwind.
    pub fn import_bytes(&mut self, name: &str, symbol: &str) -> Result<(), String> {
        self.register_import(name, symbol, ImportKind::Bytes(0), true)
    }

    pub(super) fn byte_span(&mut self, data: &[u8]) -> Result<(u32, u32), String> {
        if let Some(&span) = self.literals.get(data) {
            return Ok(span);
        }
        let key = (1 << 28) + self.literals.len() as u32;
        let span = (key, self.module.byte_literal(key, data)?);
        self.literals.insert(data.to_vec(), span);
        Ok(span)
    }

    /// The script ABI supplies exact doubles followed by a borrowed literal.
    /// Omission is explicit in the binding and passes a zero-length range.
    #[cfg(feature = "aot-literal-calls")]
    pub fn import_literal(&mut self, name: &str, symbol: &str, prefix: usize) -> Result<(), String> {
        if !(1..=253).contains(&prefix) { return Err("invalid literal import arity".into()); }
        self.register_import(name, symbol, ImportKind::Bytes(prefix), true)
    }

    #[cfg(feature = "aot-literal-calls")]
    pub fn literal_target(&mut self, name: &str, data: &[u8]) -> Result<NumericTarget, String> {
        let Some(&(id, ImportKind::Bytes(arity), true)) = self.native.get(name) else {
            return Err(format!("invalid literal binding {name}"));
        };
        if arity == 0 { return Err("this binding requires a literal initializer".into()); }
        let (key, length) = self.byte_span(data)?;
        Ok(NumericTarget::NativeLiteral { id, arity, key, length })
    }

    /// A signed integer delivered by value, synchronously. The host may not
    /// reenter or unwind. Only a typed kernel can call this binding.
    #[cfg(feature = "aot-output")]
    pub fn import_output(&mut self, name: &str, symbol: &str, ty: Type) -> Result<(), String> {
        if !matches!(ty, Type::I32 | Type::I64) {
            return Err("output requires one signed integer".into());
        }
        if self.output_binding().is_some() {
            return Err("select one output binding per entry".into());
        }
        self.register_import(name, symbol, ImportKind::Output(ty), true)
    }

    /// The operand's exact scalar width is checked at the call instruction.
    #[cfg(feature = "aot-output")]
    pub fn output_binding(&self) -> Option<super::super::KernelOp> {
        self.native.values().find_map(|&(id, kind, safe)| match kind {
            ImportKind::Output(ty) if safe => Some(super::super::KernelOp::Output { id, ty }),
            _ => None,
        })
    }

    pub(super) fn register_import(&mut self, name: &str, symbol: &str, kind: ImportKind, nounwind: bool) -> Result<(), String> {
        use lumen_codegen::llvm::{Import, Unwind};
        if !self.closed || self.native.contains_key(name)
            || symbol.starts_with("lumen_state_")
        {
            return Err(format!("invalid or duplicate native import {name:?}"));
        }
        let id = (1 << 24) + self.native.len() as u32;
        let borrow;
        let pointers: &[(usize, u32)] = match kind {
            ImportKind::Bytes(index) => {
                borrow = [(index, 1)];
                &borrow
            }
            #[cfg(feature = "aot-stream")]
            ImportKind::Write => &[(0, 1)],
            _ => &[],
        };
        self.module.import(id, symbol, kind.signature(), Import {
            pointers,
            unwind: if nounwind { Unwind::Never } else { Unwind::May },
            ..Import::default()
        })?;
        self.native.insert(name.into(), (id, kind, nounwind));
        Ok(())
    }

    pub fn native_binding(&self, name: &str) -> Option<NumericTarget> {
        let &(id, kind, _) = self.native.get(name)?;
        Some(match kind {
            ImportKind::Doubles(arity) => NumericTarget::Native { id, arity },
            ImportKind::Bytes(_) => NumericTarget::NativeBytes,
            #[cfg(any(feature = "aot-output", feature = "aot-stream"))]
            ImportKind::Output(_) => return None,
            #[cfg(feature = "aot-stream")]
            ImportKind::Write => return None,
        })
    }

    /// The caller opts into a fixed set of bindings, scalar parameters
    /// and a fixed builtin environment. The frontend still has to verify
    /// that the program cannot replace or mutate a selected binding.
    pub fn close_numeric(&mut self, max_depth: Option<u32>) -> Result<(), String> {
        if !self.standalone() || self.compiled != 0 || self.record_parameter() {
            return Err("a closed numeric graph requires a pending scalar export".into());
        }
        if max_depth.is_some_and(|n| !(1..=1024).contains(&n)) {
            return Err("numeric recursion depth must be between 1 and 1024".into());
        }
        self.closed = true;
        self.max_depth = max_depth;
        Ok(())
    }

    pub fn closed_numeric(&self) -> bool {
        self.closed
    }

    /// Take only the subgraph reachable from the selected entry point.
    /// Missing functions are left for the next compilation unit. Reject
    /// ambiguous names even if a different definition would have compiled.
    pub fn add_numeric<L: Lang>(
        &mut self, lang: &L, bodies: &[NumericBody<'_, L>],
    ) -> Result<bool, String> {
        if !self.closed {
            return Err("closed numeric calls are disabled".into());
        }
        let Some(root) = bodies.iter().position(|f| !f.private && self.wants_function(&f.proto.name)) else {
            return Ok(false);
        };
        let symbol = self.export_symbol(&bodies[root].proto.name)?;
        let mut table = BTreeMap::new();
        for (index, body) in bodies.iter().enumerate() {
            let name = body.key().to_owned();
            let recursive = body.dependencies().any(|callee| callee == name);
            let entry = Entry { id: index as u32, arity: body.params.len(), recursive };
            if name.is_empty() || table.insert(name.clone(), entry).is_some() {
                return Err(format!("ambiguous numeric binding {name:?}"));
            }
            for (&pc, op) in &body.ops {
                let i = body.proto.insn(pc).ok_or("invalid binding PC")?;
                let valid = match op {
                    NumericOp::Bind { dst, .. } => *dst < 256,
                    NumericOp::Read { .. } | NumericOp::Write { .. } | NumericOp::RequireNumber => i.a() < 256,
                    NumericOp::Member { base, method, .. } => *base < 256 && (!method || i.a() < 255),
                    NumericOp::Call { callee, first, count } =>
                        *callee < 256 && *first <= 256 && *count <= 256 - first,
                };
                if !valid {
                    return Err(format!("invalid numeric registers in {name} at pc {pc}"));
                }
            }
        }
        let mut order = Vec::new();
        visit(bodies, &table, root, &mut BTreeSet::new(), &mut order)?;
        let mut frames = vec![0_u32; bodies.len()];
        for index in order {
            let item = &bodies[index];
            let p = item.proto;
            let info = &table[item.key()];
            if let Some(file) = &item.source { self.module.select_source(file)?; }
            if info.recursive && self.max_depth.is_none() {
                return Err(format!("recursive call in {} requires a declared --llvm-depth", p.name));
            }
            let nested = item.dependencies().map(|name| table[name].id as usize)
                .filter(|&n| n != index).map(|n| frames[n]).max().unwrap_or(0);
            let current = if info.recursive { self.max_depth.unwrap() } else { 1 };
            frames[index] = current.checked_add(nested).ok_or("stack bound overflow")?;
            if index == root {
                self.max_frames = Some(frames[index] + u32::from(info.recursive));
            }
            let mut plan = Lower {
                ops: &item.ops, table: &table, targets: vec![],
                recursive: info.recursive, depth: None, limit: self.max_depth, open: BTreeSet::new(),
            };
            for (pc, i) in p.insns() {
                if i.op() == Some(Op::Call) && i.c() == 0 {
                    let next = pc + i.len as usize;
                    if p.insn(next).is_some_and(|r| r.op() == Some(Op::Return) && r.b() == 0 && r.a() == i.a())
                        && !p.insns().any(|(start, op)| op.target(start) == Some(next))
                    {
                        plan.open.insert((next, i.a()));
                    }
                }
            }
            let params = vec![Type::F64; info.arity];
            let requested = if index == root { self.params.as_deref() } else { Some(params.as_slice()) };
            let mut f = super::lower(lang, p, item.params.clone(), requested, None, Some(&mut plan))
                .map_err(|why| format!("cannot export {}: {why}", p.name))?;
            if !f.sig.params.starts_with(&params) || f.sig.results != [Type::F64] {
                return Err(format!("{} is not an F64 numeric function", p.name));
            }
            if index != root || info.recursive {
                self.module.define_local(info.id, &f, &[], &[], 0, info.recursive)?;
                self.compiled += 1;
                if index != root {
                    continue;
                }
                f = wrapper(info, self.max_depth.unwrap());
            }
            self.module.define(symbol, &f)?;
            self.exported = Some((symbol.to_owned(), f.sig));
            self.compiled += 1;
        }
        Ok(true)
    }
}

#[cfg(feature = "aot-lowering")]
impl Compiler {
    pub fn select_guarded(&mut self) -> Result<(), String> {
        if !self.closed || self.module_id.is_none() || self.managed.is_some() {
            return Err("guarded functions require a closed numeric program".into());
        }
        self.guarded = true;
        Ok(())
    }

    pub fn guarded(&self) -> bool { self.guarded }

    /// Compile the language's parameterless initializer using the same
    /// resolved scalar operations and module slots as the exported body.
    /// The optional failure is an explicit terminal language exception.
    pub fn guard_numeric<L: Lang>(
        &mut self, init: &NumericBody<'_, L>, identity: u32,
        failure: Option<(usize, u32)>, retry: bool,
    ) -> Result<(), String> {
        if !self.guarded || !init.params.is_empty() || init.proto.nparams != 0 {
            return Err("expected a parameterless initializer for the guarded entry".into());
        }
        let module = self.module_id.ok_or("missing guarded source module")?;
        let key = format!("{module}_{identity}");
        let name = format!("lumen_init_{key}");
        let table = BTreeMap::new();
        let mut lower = Lower {
            ops: &init.ops, table: &table, targets: vec![], recursive: false, depth: None,
            limit: None, open: BTreeSet::new(),
        };
        let mut regs = [None; 256];
        let mut f = Function::new(&name, Signature::new(vec![Type::I64], vec![Type::I32]));
        let mut b = FunctionBuilder::new(&mut f);
        b.create_entry_block();
        let mut exit = None;
        for (pc, i) in init.proto.insns() {
            b.set_source(init.proto.line_at(pc), 0);
            if let Some((at, code)) = failure {
                if at == pc {
                    exit = Some(code);
                    break;
                }
            }
            if i.op() == Some(Op::Return) && i.b() == 1 {
                exit = Some(0);
                break;
            }
            if i.target(pc).is_some() || matches!(i.op(), Some(Op::Call | Op::TailCall)) {
                return Err(format!("initializer control flow at pc {pc} requires managed execution"));
            }
            lower.instruction::<L>(&mut b, init.proto, &mut regs, pc, &i)
                .map_err(|why| format!("cannot export {} at pc {pc}: {why}", init.proto.name))?;
        }
        let result = b.iconst(Type::I32, i64::from(exit.ok_or("missing initializer return")?));
        b.ret(&[result]);
        b.finish();
        self.module.define_aligned(&name, &f, &[(0, 1)], 0)?;
        self.wrap_guard(&name, &key, retry)
    }

    fn wrap_guard(&mut self, init: &str, key: &str, retry: bool) -> Result<(), String> {
        let (symbol, signature) = self.exported.as_mut().ok_or("missing guarded numeric body")?;
        let arity = signature.params.len();
        self.module.guard_numeric(symbol, arity, init, key, retry)?;
        signature.params.push(Type::I64);
        signature.results = vec![Type::I32];
        self.pointer_params.insert(arity, "F64*".into());
        self.max_frames = self.max_frames.and_then(|n| n.checked_add(1));
        Ok(())
    }
}
