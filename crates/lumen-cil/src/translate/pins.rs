//! Interior pointers keep their base object alive.
//!
//! A managed pointer is a raw address, so `ref arr[i]` or `ref obj.field` does not count the
//! object it points into. Wherever the translator forms such a pointer it copies the base object
//! into a *pin register* of the frame: the register holds a counted reference until the frame
//! ends. A method that can hand a pointer to its caller (a `ref` result, or a `ref struct` result
//! or `this`) copies its pin registers to the runtime's transfer list when it returns (`XFER`),
//! and every call of such a method adopts the list into a pin register of the caller (`ADOPT`),
//! so a `Span<T>` made from a temporary array keeps the array alive for as long as the frame
//! that holds the span.

use super::*;
use crate::metadata::MethodSignature;
use crate::types::TypeId;

/// The last register can hold a counted group when there are more sites.
pub(super) const MAX_PINS: usize = 16;

impl Runtime {
    fn byref_like_tok(&mut self, asm: AsmId, tok: cildec::Token) -> bool {
        match self.ts.type_of_token(asm, tok) {
            Ok(t) => self.ts.is_byref_like(t),
            Err(_) => false,
        }
    }

    /// Whether a value of type `t` (a result, or the type a `ref` parameter points at) can hold a
    /// managed pointer.
    fn holds_pointer(&mut self, asm: AsmId, t: &SigType) -> bool {
        match t {
            SigType::TypedRef => true,
            SigType::ValueType(tok) => self.byref_like_tok(asm, *tok),
            SigType::GenericInst { def, value_type: true, .. } => self.byref_like_tok(asm, *def),
            SigType::Type(t) => self.ts.is_byref_like(*t),
            _ => false,
        }
    }

    /// Whether a call of a method with this signature can return a pointer into its arguments'
    /// objects.
    pub(super) fn sig_carries(&mut self, asm: AsmId, sig: &MethodSignature, owner: Option<TypeId>) -> bool {
        if sig.has_this && owner.is_some_and(|o| self.ts.is_byref_like(o)) {
            return true;
        }
        let ret = matches!(sig.ret, SigType::ByRef(_)) || self.holds_pointer(asm, &sig.ret);
        ret || sig.params.iter().any(|p| match p {
            SigType::ByRef(inner) => self.holds_pointer(asm, inner),
            p => self.holds_pointer(asm, p),
        })
    }

    pub(crate) fn sig_transfers(&mut self, m: MethodId) -> bool {
        let md = self.ts.method(m);
        let (sig, asm, owner) = (md.sig().clone(), md.asm, md.owner);
        self.sig_carries(asm, &sig, Some(owner))
    }
}

impl Translator<'_> {
    /// Explicit initialization matters when only one arm of a branch pins
    /// an object but both paths transfer their roots to the caller.
    pub(super) fn init_pins(&mut self) {
        // A filter receives a copy of these registers and ENDFILTER copies
        // them back. Its grouped register must also exist in the parent.
        if self.eh.regions.iter().any(|r| r.clauses.iter().any(|c| c.f_start.is_some())) {
            self.pins_used = 1;
            self.pins_needed = 1;
        }
        if self.pin_hint != 0 {
            self.b.abc(Op::LoadNil, self.pin_base as u8, (self.pin_hint - 1) as u8, 0);
        }
    }

    fn revisited(&self) -> bool {
        // A handler (especially finally) can run multiple times even
        // without an explicit backward branch in its own IL.
        if !self.eh.regions.is_empty() {
            return true;
        }
        let at = self.body.insns[self.cur_insn].first_offset;
        self.body.insns[self.cur_insn..].iter().any(|f| match &f.instruction.operand {
            Operand::BranchTarget(t) => *t <= at,
            Operand::Switch(ts) => ts.iter().any(|t| *t <= at),
            _ => false,
        })
    }

    /// The first pass counts sites. Merge only for a site that can run
    /// repeatedly, or for the single register shared by overflow sites.
    fn pin_register(&mut self) -> Option<(u8, bool)> {
        if self.filter.is_some() {
            return Some((self.pin_base as u8, true));
        }
        let k = self.pins_used;
        self.pins_used += 1;
        self.pins_needed = self.pins_used;
        if k >= self.pin_total {
            return None;
        }
        let slot = k.min(MAX_PINS - 1);
        let grouped = (self.pin_total > MAX_PINS && slot == MAX_PINS - 1) || self.revisited();
        Some(((self.pin_base + slot) as u8, grouped))
    }

    /// Only a stable, register-resident argument is already a root for
    /// the entire frame. An address-taken or reassigned variable is not.
    fn stable_arg(&self, loc: Loc) -> bool {
        let Loc::Reg(r) = loc else { return false };
        let a = usize::from(r);
        a < self.nargs && self.homes[a] == Home::Reg && !self.body.insns.iter().any(|f| {
            f.instruction.opcode == OpCode::Jmp ||
                (matches!(f.instruction.opcode, OpCode::Starg | OpCode::StargS)
                 && matches!(f.instruction.operand, Operand::Var(v) if v as usize == a))
        })
    }

    pub(super) fn pin_owner(&mut self, kind: Kind, src: u8) {
        self.pin(Ent::new(kind, Loc::Slot), src);
    }

    /// Keep the object in `base` alive for the rest of the frame (and for the caller when this
    /// method can return the pointer). `ent` is the stack entry `base` was popped from.
    pub(super) fn pin(&mut self, ent: Ent, base: u8) {
        if ent.kind != Kind::Ref {
            return;
        }
        if self.filter.is_none() && !self.transfers && self.stable_arg(ent.loc) {
            return;
        }
        if let Some((p, grouped)) = self.pin_register() {
            if grouped {
                self.b.ext(extops::PIN, p, p, base);
            } else {
                self.b.abc(Op::Move, p, base, 0);
            }
            self.last_def = None;
        }
    }

    /// After a call of a method that can return a pointer: take over the objects it pinned.
    pub(super) fn adopt_pins(&mut self, asm: AsmId, sig: &MethodSignature, owner: Option<TypeId>) {
        if !self.rt.sig_carries(asm, sig, owner) {
            return;
        }
        if let Some((p, grouped)) = self.pin_register() {
            if grouped {
                // Only W (the result) is live in the outgoing call window.
                let tmp = (self.w + 1) as u8;
                self.b.ext(extops::ADOPT, tmp, 0, 0);
                self.b.ext(extops::PIN, p, p, tmp);
                self.b.abc(Op::LoadNil, tmp, 0, 0);
            } else {
                self.b.ext(extops::ADOPT, p, 0, 0);
            }
            self.last_def = None;
        }
    }

    /// Before a return of a method that can return a pointer: hand the pins to the caller.
    pub(super) fn pin_xfer(&mut self) {
        if self.transfers && self.pin_hint > 0 {
            self.b.ext(extops::XFER, self.pin_base as u8, self.pin_hint as u8, 0);
            self.last_def = None;
        }
    }
}
