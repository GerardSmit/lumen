//! Prove the managed layout before handing a frame allocation to the VM.

use super::*;
use crate::types::Store;
use crate::value::{T_I4, T_I8, T_R4, T_R8};
use lumen_vm::bytecode::{op::RegType, FrameField, FrameLayout, FrameSlot, Insn};

/// Register representation shared by scalar and aggregate bitcasts.
pub(super) fn bitcast_op(from: u8, to: u8) -> Option<extops::AOp> {
    match (from, to) {
        (T_I4, T_R4) | (T_I8, T_R8) => Some(extops::AOp::FromBits),
        (T_R4, T_I4) | (T_R8, T_I8) => Some(extops::AOp::ToBits),
        _ => None,
    }
}

impl FrameLayout for Runtime {
    fn frame_bitcast(from: u8, to: u8, dst: u8, src: u8) -> Option<Insn> {
        let op = bitcast_op(from, to)?;
        Some(Insn {
            word: u32::from_le_bytes([extops::ARITH, dst, src, 0]),
            aux: extops::with_kinds(op as u32, Some(from), None),
            aux2: 0,
            len: 2,
        })
    }

    fn scalar_tag(i: &Insn, constant: Option<&Value>, inputs: [Option<u8>; 2]) -> Option<u8> {
        use extops::{conv, AOp};
        if let Some(v) = constant {
            return Some(v.tag());
        }
        match i.opcode() {
            extops::ARITH => {
                return match AOp::from_u32(i.aux)? {
                    AOp::ToBits => match inputs[0]? {
                        T_R4 => Some(T_I4),
                        T_R8 => Some(T_I8),
                        _ => None,
                    },
                    AOp::FromBits => match inputs[0]? {
                        T_I4 => Some(T_R4),
                        T_I8 => Some(T_R8),
                        _ => None,
                    },
                    AOp::IsNaN => Some(T_I4),
                    AOp::Min | AOp::Max if inputs[0] == inputs[1] => inputs[0],
                    // Integer binary operations preserve their common
                    // width. A 64-bit shift also accepts a 32-bit count.
                    AOp::Shl | AOp::Shr | AOp::ShrUn if inputs == [Some(T_I8), Some(T_I4)] => Some(T_I8),
                    op if !op.is_unary() && matches!(inputs[0], Some(T_I4 | T_I8))
                        && inputs[0] == inputs[1] => inputs[0],
                    AOp::Neg | AOp::Not | AOp::Abs | AOp::Math | AOp::CkFinite => inputs[0],
                    _ => None,
                }
            }
            extops::CMP => return Some(T_I4),
            extops::CONV => {
                return Some(match i.aux & 0xff {
                    conv::I1 | conv::I2 | conv::I4 | conv::U1 | conv::U2 | conv::U4 => T_I4,
                    conv::I8 | conv::U8 => T_I8,
                    conv::R4 => T_R4,
                    conv::R8 => T_R8,
                    _ => return None,
                })
            }
            _ => {}
        }
        let tag = match i.op()?.reg_type()? {
            RegType::I32 => T_I4,
            RegType::I64 => T_I8,
            RegType::F32 => T_R4,
            RegType::F64 => T_R8,
        };
        (inputs == [Some(tag); 2]).then_some(tag)
    }

    fn frame_field(field: FrameField, offset: u32, a: u8, b: u8, store: bool) -> Option<Insn> {
        let st = match field.tag {
            T_I4 => Store::I4,
            T_I8 => Store::I8,
            T_R4 => Store::R4,
            T_R8 => Store::R8,
            _ => return None,
        };
        let op = if store { extops::STFLD } else { extops::LDFLD };
        let aux = crate::objects::field_aux(offset, st, true)?;
        Some(Insn {
            word: u32::from_le_bytes([op, a, b, 0]),
            aux,
            aux2: 0,
            len: 2,
        })
    }
}

impl Translator<'_> {
    fn plain_slot(&mut self, offset: u32, ty: TypeId, count: usize, pending: &mut Vec<Value>) -> Option<FrameSlot> {
        let td = self.rt.ts.ty(ty);
        if td.obj.layout.get() != 2 || !td.mt.ref_offsets().is_empty() || td.obj.size.get() > 64 {
            return None;
        }
        let mut layout = self.rt.ts.numeric_frame_fields(ty).ok()?;
        if count > 1 {
            // A compact array has one base LEA for all of its fields.
            // Validate them as one unit so a single escape keeps them all.
            let &[element] = layout.as_slice() else { return None };
            layout.resize(count, element);
        }
        let mut fields = Vec::with_capacity(layout.len());
        for st in layout {
            let zero = match st {
                Store::I4 => Value::i4(0),
                Store::I8 => Value::I8(0),
                Store::R4 => Value::r4(0.0),
                Store::R8 => Value::R8(0.0),
                _ => return None,
            };
            let (tag, width) = super::facts::scalar_width(st)?;
            // Reserve pool indices without changing a method that declines
            // promotion. At most four distinct zeros can be requested.
            let zero = self
                .consts
                .get(&Const::number(&zero))
                .copied()
                .unwrap_or_else(|| {
                    let n = pending
                        .iter()
                        .position(|v| v.tag() == tag)
                        .unwrap_or_else(|| {
                            pending.push(zero);
                            pending.len() - 1
                        });
                    (self.b.const_count() + n) as u32
                });
            fields.push(FrameField { tag, width, zero });
        }
        Some(FrameSlot { offset, fields })
    }

    pub(super) fn promote_structs(&mut self) {
        if !self.has_frame
            || self.async_body
            || self.filter.is_some()
            || !self.eh.regions.is_empty()
            || self.g.uses_ctx
            || self.rt.debug.attached()
            || self.rt.ts.method(self.mid).impl_flags & 0x40 != 0
            || self
                .body
                .insns
                .iter()
                // A jmp transfers the frame owner and any byrefs to the callee.
                .any(|i| i.prefixes.tail || matches!(i.instruction.opcode, OpCode::Localloc | OpCode::Jmp))
        {
            return;
        }
        let mut allocated = std::mem::take(&mut self.struct_temps);
        for home in &self.homes[self.nargs..] {
            if let Home::Mem {
                off, ty: Some(ty), ..
            } = *home
            {
                allocated.push((off, ty));
            }
        }
        let mut pending = Vec::new();
        let slots: Vec<_> = allocated
            .into_iter()
            .map(|(off, ty)| (off, ty, 1))
            .chain(std::mem::take(&mut self.numeric_arrays))
            .filter_map(|(off, ty, count)| self.plain_slot(off, ty, count, &mut pending))
            .collect();
        if slots.is_empty() {
            return;
        }
        let args: Vec<_> = self.arg_kinds.iter().map(|k| k.tag()).collect();
        if let Some(added) =
            self.b
                .promote_frame(self.rt, self.anchor, self.s, self.w, &slots, &args)
        {
            for zero in pending {
                self.konst(Const::number(&zero), zero);
            }
            self.s += added;
            self.w += added;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metadata::Universe;
    use lumen_vm::bytecode::{Builder, MemWidth, Op};

    #[test]
    fn word_store_requires_agreement_on_every_edge() {
        let mut rt = Runtime::new(Universe::new());
        let id = rt.ts.frame_type(8, &[]).0;
        // The layout is constant. The incoming value in R0 may have been
        // assigned a different representation on just one edge.
        let promote = |backedge: bool, tag| {
            let mut b = Builder::<Runtime>::new("join", 2, false);
            let zero = b.konst(Value::i4(0));
            let slot = FrameSlot { offset: 0, fields: vec![FrameField { tag: T_I4, width: MemWidth::Word, zero }] };
            b.ext(extops::FRAME, 3, 0, 0);
            b.aux(id);
            if !backedge {
                let skip = b.jump(Op::JumpIf, 0);
                b.abc(Op::Move, 0, 1, 0);
                b.patch(skip, b.pc()).unwrap();
            }
            let head = b.pc();
            b.ext(extops::LEA, 4, 3, 0);
            b.aux(0);
            b.ext(extops::STIND, 4, 0, 0);
            b.aux(Store::I4 as u32);
            b.ext(extops::LDIND, 2, 4, 0);
            b.aux(Store::I4 as u32);
            if backedge {
                b.abc(Op::Move, 0, 1, 0);
                let again = b.jump(Op::JumpIf, 2);
                b.patch(again, head).unwrap();
            }
            b.ext(extops::FRAME_END, 3, 0, 0);
            b.aux(id);
            b.abc(Op::Return, 2, 2, 0);
            b.promote_frame(&rt, 3, 4, 5, &[slot], &[Some(T_I4), tag]).is_some()
        };
        for backedge in [false, true] {
            assert!(promote(backedge, Some(T_I4)));
            assert!(!promote(backedge, Some(T_R4)));
            assert!(!promote(backedge, None));
        }
    }
}
