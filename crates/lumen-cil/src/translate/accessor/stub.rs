//! The generated instructions use the normal translator for argument homes,
//! pins, struct temporaries, delegate construction, dispatch and returns.
//! Bindings replace metadata operands only. No synthetic tokens enter the loader.

use super::{Declaration, Generated, GenericArgs, Kind, Result, TypeId, TypeSystem, BAD};
use crate::metadata::{IlBody, SigType};
use crate::translate::{objects::CallMode, Const, Kind as StackKind, Translator};
use crate::types::{CallTarget, FieldId, MethodId};
use crate::value::Value;
use cildec::{FoldedInstruction, Instruction, OpCode, Operand};

#[derive(Clone, Copy)]
pub(in crate::translate) enum Binding {
    Cast(TypeId),
    Address(FieldId),
    Method(MethodId, CallMode),
}

impl Translator<'_> {
    pub(in crate::translate) fn emit_bound(&mut self, bound: Binding) -> Result<()> {
        match bound {
            Binding::Cast(ty) => self.cast_object(ty, true),
            Binding::Address(field) => self.field_address(field),
            Binding::Method(m, mode) => {
                if mode == CallMode::Call && self.rt.image_wanted() && self.rt.ts.method(m).asm != self.asm {
                    // A static marker is never cast. If the callee inlines,
                    // its assembly may otherwise disappear from the image's
                    // dependency hashes, particularly for a type known only
                    // by a string in an attribute.
                    let owner = self.rt.ts.method(m).owner;
                    self.konst(Const::TypeId(owner), Value::i4(owner.0 as i32));
                }
                if mode == CallMode::Newobj && self.construct_struct(m, None)? {
                    return Ok(());
                }
                if mode != CallMode::Call && self.delegate_call(m, mode == CallMode::Newobj)? {
                    return Ok(());
                }
                if mode == CallMode::Callvirt && self.rt.ts.is_value_type(self.rt.ts.method(m).owner) {
                    // A value receiver is already an unboxed &T. The virtual
                    // slot on this exact T is its implementation, even for
                    // overrides of Object methods.
                    let argc = self.rt.ts.method(m).sig().arg_count();
                    let depth = self.stack.len().checked_sub(argc).ok_or(BAD)?;
                    if self.stack[depth].kind != StackKind::Ptr {
                        return Err(BAD.into());
                    }
                    self.flush()?;
                    let this = self.slot(depth)?;
                    self.b.ext(crate::extops::NULLCHK, this, 0, 0);
                    self.last_def = None;
                    return self.call_target(CallTarget::Method(m), None, CallMode::Call);
                }
                self.call_target(CallTarget::Method(m), None, mode)
            }
        }
    }
}

struct Builder {
    body: IlBody,
    bindings: Vec<Option<Binding>>,
}

impl Builder {
    fn emit(&mut self, opcode: OpCode, operand: Operand, binding: Option<Binding>) {
        let offset = self.body.code_size;
        let size = if binding.is_some() { 5 } else if matches!(operand, Operand::Var(_)) { 4 } else { 1 };
        self.body.index_of.insert(offset, self.body.insns.len());
        self.body.insns.push(FoldedInstruction {
            instruction: Instruction { offset, size, opcode, operand },
            first_offset: offset,
            prefixes: Default::default(),
        });
        self.body.code_size += size;
        self.bindings.push(binding);
    }

    fn var(&mut self, opcode: OpCode, index: u16) {
        self.emit(opcode, Operand::Var(index), None);
    }
}

pub(super) fn build(ts: &mut TypeSystem, d: &Declaration<'_>, args: &GenericArgs) -> Result<Generated> {
    use OpCode::*;
    let (opcode, binding) = if d.kind.is_field() {
        let f = d.field(ts, args)?;
        (if d.kind.is_static() { Ldsflda } else { Ldflda }, Binding::Address(f))
    } else {
        let m = d.method(ts, args)?;
        let (op, mode) = match d.kind {
            Kind::Constructor => (Newobj, CallMode::Newobj),
            Kind::Method => (Callvirt, CallMode::Callvirt),
            Kind::StaticMethod => (Call, CallMode::Call),
            _ => unreachable!(),
        };
        (op, Binding::Method(m, mode))
    };
    let argc = u16::try_from(d.sig.params.len()).map_err(|_| BAD)?;
    let mut stub = Builder {
        body: IlBody {
            max_stack: argc.max(3), init_locals: true, locals: Vec::new(), insns: Vec::new(),
            index_of: Default::default(), handlers: Vec::new(), code_size: 0,
        },
        bindings: Vec::new(),
    };
    let mut write_back = Vec::new();
    // For static members the target's first parameter is a type marker:
    // neither the null check nor a translated cast applies to it.
    for i in u16::from(d.kind.is_static())..argc {
        stub.var(Ldarg, i);
        let receiver = i == 0 && matches!(d.kind, Kind::Method | Kind::Field);
        let indirect = receiver && ts.is_ref_type(d.owner) &&
            matches!(d.sig.params[0], super::Pattern::ByRef(_));
        if let Some(check) = d.checks[usize::from(i)] {
            if check.byref {
                stub.emit(LdindRef, Operand::None, None);
            }
            stub.emit(Castclass, Operand::None, Some(Binding::Cast(check.ty)));
            if check.byref && !indirect {
                // Ref parameters are invariant. Do not give the typed callee
                // an alias of a slot that another argument can fill with
                // an arbitrary object. Use a typed, GC-traced local instead.
                let local = u16::try_from(stub.body.locals.len()).map_err(|_| BAD)?;
                stub.body.locals.push(SigType::Type(check.ty));
                stub.var(Stloc, local);
                stub.var(Ldloca, local);
                if !check.input_only {
                    write_back.push((i, local));
                }
            }
        } else if indirect {
            stub.emit(LdindRef, Operand::None, None);
        }
    }
    stub.emit(opcode, Operand::None, Some(binding));
    // The target's return value, if any, stays below these stack operations.
    // Exceptions bypass copy-back. In parameters are never written back.
    for (arg, local) in write_back {
        stub.var(Ldarg, arg);
        stub.var(Ldloc, local);
        stub.emit(StindRef, Operand::None, None);
    }
    stub.emit(Ret, Operand::None, None);
    Ok((stub.body, stub.bindings))
}
