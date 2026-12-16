//! Prove the managed layout before handing a frame allocation to the VM.

use super::*;
use crate::types::Store;
use crate::value::{T_I4, T_I8, T_R4, T_R8};
use lumen_vm::bytecode::{op::RegType, FrameField, FrameLayout, FrameSlot, Insn};

impl FrameLayout for Runtime {
    fn scalar_tag(i: &Insn, constant: Option<&Value>, inputs: [Option<u8>; 2]) -> Option<u8> {
        use extops::{conv, AOp};
        if let Some(v) = constant {
            return Some(v.tag());
        }
        match i.opcode() {
            extops::ARITH => {
                return match AOp::from_u32(i.aux)? {
                    AOp::Neg | AOp::Not | AOp::Abs | AOp::Math | AOp::CkFinite => inputs[0],
                    _ => None,
                }
            }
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
    fn plain_slot(&self, offset: u32, ty: TypeId, pending: &mut Vec<Value>) -> Option<FrameSlot> {
        let td = self.rt.ts.ty(ty);
        if td.obj.layout.get() != 2 || !td.mt.ref_offsets().is_empty() || td.obj.size.get() > 32 {
            return None;
        }
        let mut layout = Vec::new();
        for &id in &td.fields {
            let f = self.rt.ts.field(id);
            if f.is_static() {
                continue;
            }
            let zero = match f.store {
                Store::I4 => Value::i4(0),
                Store::I8 => Value::I8(0),
                Store::R4 => Value::r4(0.0),
                Store::R8 => Value::R8(0.0),
                _ => return None,
            };
            layout.push((f.offset, f.store, zero));
        }
        // Do not lose padding or make overlapping fields independent.
        layout.sort_unstable_by_key(|f| f.0);
        let mut end = 0;
        for (off, st, _) in &layout {
            if *off != end {
                return None;
            }
            end += st.size() as u32;
        }
        if end == 0 || end != td.obj.size.get() {
            return None;
        }
        let mut fields = Vec::with_capacity(layout.len());
        for (_, st, zero) in layout {
            let (tag, width) = crate::jit::scalar_width(st)?;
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
                .any(|i| i.instruction.opcode == OpCode::Localloc)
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
            .filter_map(|(off, ty)| self.plain_slot(off, ty, &mut pending))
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
