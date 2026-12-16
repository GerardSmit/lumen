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

/// Pin registers a frame has at most; more sites share them round-robin.
pub(super) const MAX_PINS: usize = 16;

impl Translator<'_> {
    fn byref_like_tok(&mut self, asm: AsmId, tok: cildec::Token) -> bool {
        match self.rt.ts.type_of_token(asm, tok) {
            Ok(t) => self.rt.ts.is_byref_like(t),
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
            SigType::Type(t) => self.rt.ts.is_byref_like(*t),
            _ => false,
        }
    }

    /// Whether a call of a method with this signature can return a pointer into its arguments'
    /// objects.
    pub(super) fn sig_carries(&mut self, asm: AsmId, sig: &MethodSignature, owner: Option<TypeId>) -> bool {
        if sig.has_this && owner.is_some_and(|o| self.rt.ts.is_byref_like(o)) {
            return true;
        }
        let ret = matches!(sig.ret, SigType::ByRef(_)) || self.holds_pointer(asm, &sig.ret);
        ret || sig.params.iter().any(|p| match p {
            SigType::ByRef(inner) => self.holds_pointer(asm, inner),
            p => self.holds_pointer(asm, p),
        })
    }

    pub(super) fn sig_transfers(&mut self, m: MethodId) -> bool {
        let md = self.rt.ts.method(m);
        let (sig, asm, owner) = (md.sig().clone(), md.asm, md.owner);
        self.sig_carries(asm, &sig, Some(owner))
    }

    fn pin_register(&mut self) -> Option<u8> {
        let k = self.pins_used % MAX_PINS;
        self.pins_used += 1;
        self.pins_needed = self.pins_needed.max(k + 1);
        (k < self.pin_hint).then(|| (self.pin_base + k) as u8)
    }

    /// Keep the object in `base` alive for the rest of the frame (and for the caller when this
    /// method can return the pointer). `ent` is the stack entry `base` was popped from.
    pub(super) fn pin(&mut self, ent: Ent, base: u8) {
        if self.filter.is_some() || ent.kind != Kind::Ref {
            return;
        }
        if !self.transfers && matches!(ent.loc, Loc::Reg(_)) {
            return;
        }
        if let Some(p) = self.pin_register() {
            self.b.abc(Op::Move, p, base, 0);
            self.last_def = None;
        }
    }

    /// After a call of a method that can return a pointer: take over the objects it pinned.
    pub(super) fn adopt_pins(&mut self, asm: AsmId, sig: &MethodSignature, owner: Option<TypeId>) {
        if self.filter.is_some() || !self.sig_carries(asm, sig, owner) {
            return;
        }
        if let Some(p) = self.pin_register() {
            self.b.ext(extops::ADOPT, p, 0, 0);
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
