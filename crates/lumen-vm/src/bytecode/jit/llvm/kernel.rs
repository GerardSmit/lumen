//! Closed, typed call graphs for freestanding targets. A language resolves its
//! types, extension opcodes and direct targets before entering this layer.
//! The C interface uses native pointers for aggregates; private functions
//! receive individual numeric values and can return several SSA values.
use super::{scalar, Compiler};
use crate::bytecode::{Lang, Proto};
use lumen_codegen::{Signature, Type};
use std::collections::BTreeMap;

/// All fields are densely packed in storage order, with target-native scalar
/// byte order. A value is copied on entry. A borrow aliases the caller's
/// storage, which must remain live throughout the call and cannot escape.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KernelType {
    Scalar(Type),
    Value(Vec<Type>),
    Borrow(Vec<Type>),
    /// A hidden entry argument (receiver or argument vector) proven dead.
    /// No register is defined for it, so any real use prevents compilation.
    #[cfg(feature = "aot-output")]
    Unused,
}

/// A frontend's interpretation of one particular instruction. The bytecode
/// still supplies register operands, control flow and all scalar operations.
/// Storage operations are checked against the remaining extent of the base.
#[derive(Clone, Copy, Debug)]
pub enum KernelOp {
    /// A = address of a zero-initialized local allocation.
    Frame(u32),
    /// A = B + byte offset.
    Address(u32),
    /// A = load from B.
    Load(Type, u32),
    /// Store B into A.
    Store(Type, u32),
    /// Copy bytes from B to A, permitting overlap.
    Copy(u32),
    /// Clear the specified bytes at A.
    Zero(u32),
    /// A = address of a value of this size at B for immediate return.
    ReturnValue(u32),
    /// End the lifetime of the language's frame. LLVM owns the allocation.
    EndFrame,
    /// The nonnull precondition is covered by the borrowed parameter ABI.
    NonNull,
    /// A = the indicated prior member of this closed graph.
    Target(usize),
    /// Load the identity of a checked signed-integer output import.
    #[cfg(feature = "aot-output")]
    Output { id: u32, ty: Type },
    /// Discard the implicit nil result of a procedure, after frontend proof.
    #[cfg(feature = "aot-output")]
    VoidReturn,
    /// An exact private method pointer is opaque until resolved at calli.
    #[cfg(feature = "aot-fnptr")]
    FunctionPointer(usize),
    #[cfg(feature = "aot-fnptr")]
    ResolveI32 { arity: usize },
}

/// A statically resolved method. `None` denotes a void return. Only
/// reference-free aggregates and numeric scalars can cross the boundary.
pub struct Kernel<L: Lang> {
    pub proto: std::rc::Rc<Proto<L>>,
    pub params: Vec<KernelType>,
    pub result: Option<KernelType>,
    pub ops: BTreeMap<usize, KernelOp>,
    pub no_inline: bool,
}

impl KernelType {
    fn check(&self) -> Result<(), String> {
        let lanes = match self {
            Self::Scalar(t) => std::slice::from_ref(t),
            #[cfg(feature = "aot-output")]
            Self::Unused => return Err("hidden arguments require a public entry".into()),
            Self::Value(fields) | Self::Borrow(fields) => fields.as_slice(),
        };
        if lanes.is_empty() || lanes.len() > 64 || lanes.contains(&Type::V128) {
            return Err("expected 1..64 scalar fields in a numeric value".into());
        }
        Ok(())
    }

    fn pointer_name(&self, out: bool) -> String {
        let fields = match self {
            Self::Value(fields) | Self::Borrow(fields) => fields,
            Self::Scalar(_) => unreachable!(),
            #[cfg(feature = "aot-output")]
            Self::Unused => unreachable!(),
        };
        let direction = if out {
            "out "
        } else if matches!(self, Self::Value(_)) {
            "const "
        } else {
            ""
        };
        let layout = fields.iter().map(|t| format!("{t:?}")).collect::<Vec<_>>().join(",");
        format!("{direction}{{{layout}}}*")
    }
}

pub(super) struct Abi {
    pub sig: Signature,
    pub pointers: BTreeMap<usize, String>,
    pub values: Vec<(usize, usize)>,
}

impl<L: Lang> Kernel<L> {
    pub(super) fn abi(&self, public: bool) -> Result<Abi, String> {
        let p = &self.proto;
        if p.vararg || p.max_stack > 256 || self.params.len() != usize::from(p.nparams) {
            return Err("expected a closed, fixed signature with at most 256 registers".into());
        }
        let mut params = Vec::new();
        let mut results = Vec::new();
        let mut pointers = BTreeMap::new();
        let mut values = Vec::new();
        for field in &self.params {
            #[cfg(feature = "aot-output")]
            if public && matches!(field, KernelType::Unused) {
                continue;
            }
            field.check()?;
            match field {
                KernelType::Scalar(t) => params.push(*t),
                KernelType::Value(lanes) if !public => {
                    values.push((params.len(), lanes.len()));
                    params.extend_from_slice(lanes);
                }
                _ => {
                    pointers.insert(params.len(), field.pointer_name(false));
                    params.push(Type::I64);
                }
            }
        }
        if let Some(ret) = &self.result {
            ret.check()?;
            match ret {
                KernelType::Scalar(t) => results.push(*t),
                KernelType::Value(lanes) if !public => results.extend_from_slice(lanes),
                KernelType::Value(_) => {
                    pointers.insert(params.len(), ret.pointer_name(true));
                    params.push(Type::I64);
                }
                KernelType::Borrow(_) => return Err("a borrowed address cannot escape".into()),
                #[cfg(feature = "aot-output")]
                KernelType::Unused => unreachable!(),
            }
        }
        Ok(Abi { sig: Signature::new(params, results), pointers, values })
    }
}

impl Compiler {
    /// Define one selected C entry point together with all direct callees in
    /// postorder. Recursive, dynamic and managed calls require hosted code.
    pub fn add_kernel<L: Lang>(&mut self, lang: &L, graph: &[Kernel<L>]) -> Result<(), String> {
        let root = graph.last().ok_or("no standalone kernel")?;
        if !self.wants_function(&root.proto.name) || self.record_parameter() {
            return Err("expected a selected standalone function without a record override".into());
        }
        let symbol = self.export_symbol(&root.proto.name)?;
        if let Some(requested) = &self.params {
            let declared = root.params.iter().filter_map(|t| match t {
                KernelType::Scalar(ty) => Some(ty),
                _ => None,
            });
            if !declared.eq(requested) {
                return Err("explicit parameter types must match the declared scalar parameters".into());
            }
        }

        for (index, item) in graph.iter().enumerate() {
            let public = index + 1 == graph.len();
            #[cfg(feature = "aot-output")]
            for op in item.ops.values() {
                if let KernelOp::Output { id, ty } = op {
                    if !self.native.values().any(|&(n, kind, safe)| safe && *id == n
                        && kind == scalar::numeric::ImportKind::Output(*ty)) {
                        return Err("unregistered output import".into());
                    }
                }
            }
            let abi = item.abi(public)?;
            let (f, frame) = scalar::kernel::lower(lang, item, &graph[..index], &abi.sig, public)
                .map_err(|why| {
                    super::super::log_with(|| item.proto.disassemble());
                    format!("cannot export {}: {why}", item.proto.name)
                })?;
            let indices = abi.pointers.keys().copied().collect::<Vec<_>>();
            if public {
                let pointers: Vec<_> = indices.iter().map(|&i| (i, self.pointer_alignment)).collect();
                self.module.define_aligned(symbol, &f, &pointers, frame)?;
                self.pointer_params = abi.pointers;
                self.exported = Some((symbol.to_owned(), abi.sig));
            } else {
                self.module.define_local(index as u32, &f, &indices, &abi.values, frame, item.no_inline)?;
            }
        }
        self.compiled += graph.len();
        Ok(())
    }
}
