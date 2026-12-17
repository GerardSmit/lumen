//! Eliminate small allocations whose identity cannot be observed.
//! A box is read with an exact unbox.any or an immediate read through
//! unbox. A record's aliases all point to the same frame storage. Only
//! direct fields and verified getters may access that storage.

use super::*;
use crate::generics::fold::Action;
use crate::types::{Store, TypeKind};
use cildec::Token;

#[derive(Clone, Copy)]
enum Source {
    Box(Token),
    Record(TypeId),
}

#[derive(Clone)]
pub(super) enum Replacement {
    Copy(TypeId),
    ReadAddress,
    Forward { ty: TypeId, target: usize, clear: Option<u8> },
    New(Rc<record::Constructor>),
    Field(FieldId),
}

#[derive(Default)]
struct Uses {
    locals: Vec<usize>,
    unboxes: Vec<(usize, OpCode)>,
    fields: Vec<(usize, FieldId)>,
    direct_access: bool,
}

impl Translator<'_> {
    pub(super) fn plan_private_values(&mut self, scan: &valuetypes::Scan) {
        if scan.allocations.is_empty() || self.async_body || self.filter.is_some()
            || !self.body.handlers.is_empty() || self.g.shared || self.rt.debug.attached()
            || self.rt.ts.method(self.mid).impl_flags & 0x40 != 0
        {
            return;
        }
        for &at in &scan.allocations {
            let f = &self.body.insns[at];
            if !f.prefixes.is_empty() || self.g.plan.dead[at]
                || !matches!(self.g.plan.actions[at], Action::Normal)
            {
                continue;
            }
            let (t, uses, replacement) = match f.instruction.operand {
                Operand::Type(token) if scan.has_unbox => {
                    let edge = self.private_edge(at, token, scan);
                    let uses = if edge.is_some() {
                        Uses::default()
                    } else {
                        let Some(uses) = self.private_uses(at, Source::Box(token), scan) else { continue };
                        uses
                    };
                    let Ok(t) = self.type_operand(token) else { continue };
                    // Nullable<T> uses null or the inner type's box. Keep that
                    // conversion and primitive narrowing on their normal path.
                    if generic::kind_of_type(self.rt, t).ok() != Some(Kind::Val)
                        || self.rt.ts.ensure_layout(t).is_err()
                        || self.rt.ts.is_nullable(t) || self.rt.ts.is_byref_like(t)
                        || !self.rt.ts.ty(t).mt.ref_offsets().is_empty()
                    {
                        continue;
                    }
                    let replacement = match edge {
                        Some((target, clear)) => Replacement::Forward { ty: t, target, clear },
                        None => Replacement::Copy(t),
                    };
                    (t, uses, replacement)
                }
                Operand::Method(token) => {
                    let Ok(CallTarget::Method(m)) = self.rt.ts.resolve_callee_in(self.asm, token, &self.g.args)
                        else { continue };
                    let md = self.rt.ts.method(m);
                    let t = md.owner;
                    if md.sig().params.is_empty() || self.rt.ts.ty(t).kind != TypeKind::Class {
                        continue;
                    }
                    let Some(class) = record::class(self.rt, t, false) else { continue };
                    let Some(uses) = self.private_uses(at, Source::Record(t), scan) else { continue };
                    let Some(ctor) = record::constructor(self.rt, class, m) else { continue };
                    (t, uses, Replacement::New(Rc::new(ctor)))
                }
                _ => continue,
            };
            if self.rt.ts.ty(t).obj.size.get() > 64 {
                continue;
            }
            for n in uses.locals {
                if matches!(&replacement, Replacement::New(_)) {
                    // Copying a record's payload into each local would
                    // snapshot fields, losing subsequent writes via dup or
                    // another local. Only the original frame slot owns it.
                    self.locals[n] = SigType::ByRef(Box::new(SigType::Type(t)));
                    self.local_kinds[n] = Kind::Ptr;
                } else {
                    self.locals[n] = SigType::Type(t);
                    self.local_kinds[n] = Kind::Val;
                }
            }
            if let Replacement::Forward { target, .. } = &replacement {
                self.leaders[*target] = true;
            }
            self.private_values.push((at, replacement));
            self.private_values.extend(uses.unboxes.into_iter().map(|(n, op)| {
                let read = if op == OpCode::Unbox { Replacement::ReadAddress } else { Replacement::Copy(t) };
                (n, read)
            }));
            self.private_values.extend(uses.fields.into_iter().map(|(n, id)| (n, Replacement::Field(id))));
        }
        self.private_values.sort_unstable_by_key(|&(at, _)| at);
    }

    /// Only discard the identity of an interior pointer when the very
    /// next instruction consumes it by reading a value. In particular,
    /// ldflda, dup, stores, indirect calls and byref returns are excluded.
    fn private_read(&self, at: usize, token: Token) -> bool {
        let code = &self.body.insns;
        let ins = &code[at].instruction;
        if !matches!(ins.operand, Operand::Type(t) if t == token) {
            return false;
        }
        match ins.opcode {
            OpCode::UnboxAny => true,
            OpCode::Unbox => {
                let Some(next) = code.get(at + 1) else { return false };
                !self.g.plan.dead[at + 1] && next.prefixes.is_empty()
                    && matches!(self.g.plan.actions[at + 1], Action::Normal)
                    && match next.instruction.opcode {
                        OpCode::Ldfld => true,
                        OpCode::Ldobj => matches!(next.instruction.operand, Operand::Type(t) if t == token),
                        _ => false,
                    }
            }
            _ => false,
        }
    }

    /// A newly boxed value can flow into a shared unbox, for example
    /// `(Vector3)(input ?? fallback)`. Redirect just this incoming edge
    /// after the unbox. Other predecessors still perform the checked read.
    ///
    /// Also allow a store and immediate reload when this is the slot's
    /// last use. Reject backward control flow, address-taken slots and
    /// argument transfers: a dead store must not become observable later.
    fn private_edge(&self, at: usize, token: Token, scan: &valuetypes::Scan) -> Option<(usize, Option<u8>)> {
        use OpCode::*;
        let insns = &self.body.insns;
        let next = &insns.get(at + 1)?.instruction;
        let (unbox, clear) = match next.opcode.canonical() {
            Unbox | UnboxAny if self.leaders[at + 1] => (at + 1, None),
            store @ (Stloc | Starg) if !self.leaders[at + 1] && insns.len() <= 256 => {
                let read = &insns.get(at + 2)?.instruction;
                let Operand::Var(n) = next.operand else { return None };
                let n = n as usize;
                if !self.leaders[at + 2] || !matches!(read.operand, Operand::Var(r) if r as usize == n) {
                    return None;
                }
                let (load, slot) = if store == Stloc {
                    if *scan.addr_locals.get(n)? || self.locals[n] != SigType::Object {
                        return None;
                    }
                    (Ldloc, self.nargs + n)
                } else {
                    if (n == 0 && self.rt.ts.method(self.mid).sig().has_this)
                        || *scan.addr_args.get(n)? || self.arg_sig(n)? != SigType::Object
                    {
                        return None;
                    }
                    (Ldarg, n)
                };
                if slot >= self.anchor as usize || read.opcode.canonical() != load {
                    return None;
                }
                for (i, f) in insns.iter().enumerate() {
                    let ins = &f.instruction;
                    match &ins.operand {
                        Operand::Switch(_) => return None,
                        Operand::BranchTarget(dest) if *dest <= f.first_offset => return None,
                        Operand::Var(r) if i > at + 2 && ins.opcode.canonical() == load && *r as usize == n => {
                            return None;
                        }
                        _ => {}
                    }
                    if matches!(ins.opcode, Jmp | Arglist) {
                        return None;
                    }
                }
                (at + 3, Some(slot as u8))
            }
            _ => return None,
        };
        if unbox + 1 >= insns.len() || self.g.plan.dead[unbox + 1] || !self.private_read(unbox, token)
            || (at + 1..=unbox).any(|i| self.g.plan.dead[i] || !insns[i].prefixes.is_empty()
                || !matches!(self.g.plan.actions[i], Action::Normal))
        {
            return None;
        }
        Some((unbox + 1, clear))
    }

    /// Permit only stores with a known producer and compatible field.
    /// In particular a raw word can never become a counted reference.
    fn private_store(&mut self, id: FieldId, value: &Instruction) -> Option<()> {
        use OpCode::*;
        let field = self.rt.ts.field(id);
        if field.is_init_only() || field.store == Store::Ptr {
            return None;
        }
        let store = field.store;
        let expected = record::field_type(self.rt, id)?;
        let actual = match (value.opcode.canonical(), &value.operand) {
            (Ldnull, _) => return (store == Store::Ref).then_some(()),
            (Ldstr, _) => self.rt.ts.known_type("System.String").ok()?,
            (LdcI4, _) => return matches!(store, Store::I1 | Store::U1 | Store::I2 | Store::U2 | Store::I4).then_some(()),
            (LdcI8, _) => return (store == Store::I8).then_some(()),
            (LdcR4, _) => return (store == Store::R4).then_some(()),
            (LdcR8, _) => return (store == Store::R8).then_some(()),
            (Ldarg, Operand::Var(n)) => {
                let sig = self.arg_sig(*n as usize)?;
                self.rt.ts.type_of_sig_in(self.asm, &sig, &self.g.args).ok()?
            }
            (Ldloc, Operand::Var(n)) => {
                let sig = self.locals.get(*n as usize)?;
                self.rt.ts.type_of_sig_in(self.asm, sig, &self.g.args).ok()?
            }
            (op @ (Ldsfld | Ldfld), Operand::Field(token)) => {
                let f = self.rt.ts.resolve_field_token(self.asm, *token, &self.g.args).ok()?;
                if self.rt.ts.field(f).is_static() != (op == Ldsfld) {
                    return None;
                }
                record::field_type(self.rt, f)?
            }
            _ => return None,
        };
        (actual == expected || (store == Store::Ref && self.rt.ts.is_ref_type(actual)
            && self.rt.ts.is_assignable(actual, expected))).then_some(())
    }

    /// An interior pointer can only project into inline structs and end
    /// in an exact read or write. Never walk through a reference as though
    /// it were embedded storage or pass the address to another method.
    fn private_address(&mut self, at: usize, mut field: FieldId) -> Option<()> {
        use OpCode::*;
        let body = self.body.clone();
        let code = &body.insns;
        let mut read_only = false;
        for (i, f) in code.iter().enumerate().skip(at + 1).take(16) {
            if self.leaders[i] || self.g.plan.dead[i] || !f.prefixes.is_empty()
                || !matches!(self.g.plan.actions[i], Action::Normal)
            {
                return None;
            }
            let ins = &f.instruction;
            read_only |= self.rt.ts.field(field).is_init_only();
            match ins.opcode {
                Ldfld | Ldflda => {
                    let owner = record::projected_type(self.rt, field)?;
                    field = record::field(self.rt, owner, self.asm, &self.g.args, ins)?;
                    if ins.opcode == Ldfld {
                        return Some(());
                    }
                }
                Ldobj => {
                    let Operand::Type(token) = ins.operand else { return None };
                    let t = self.rt.ts.resolve_type_token(self.asm, token, &self.g.args).ok()?;
                    return (t == record::field_type(self.rt, field)?).then_some(());
                }
                op => {
                    let store = self.rt.ts.field(field).store;
                    if valuetypes::indirect_access(op) == Some((store, false)) {
                        return Some(());
                    }
                    // A simple assignment pushes just the replacement
                    // value above the address. It must never consume the
                    // address itself, even as the receiver of an ldfld.
                    let next = code.get(i + 1)?;
                    if read_only || self.leaders[i + 1] || self.g.plan.dead[i + 1]
                        || !next.prefixes.is_empty() || !matches!(self.g.plan.actions[i + 1], Action::Normal)
                        || !matches!(Self::private_effect(self.rt, self.asm, &self.g.args, ins)?, (0, 1, _))
                    {
                        return None;
                    }
                    let write = &next.instruction;
                    let dest = match write.opcode {
                        Stfld => {
                            let owner = record::projected_type(self.rt, field)?;
                            record::field(self.rt, owner, self.asm, &self.g.args, write)?
                        }
                        op if valuetypes::indirect_access(op) == Some((store, true)) => field,
                        _ => return None,
                    };
                    return self.private_store(dest, ins);
                }
            }
        }
        None
    }

    /// Track just this allocation. Everything below its initial stack
    /// position is unrelated. A local must have a single definition and
    /// *all* its loads must be covered, including uses through aliases.
    fn private_uses(
        &mut self,
        at: usize,
        source: Source,
        scan: &valuetypes::Scan,
    ) -> Option<Uses> {
        let mut stack = vec![true];
        let mut reads_left = 0u32;
        let mut uses = Uses::default();
        let body = self.body.clone();
        // Keep the search linear in method size even in generated IL
        // containing many overlapping allocations.
        for (i, f) in body.insns.iter().enumerate().skip(at + 1).take(96) {
            if self.leaders[i] || self.g.plan.dead[i] || !f.prefixes.is_empty()
                || !matches!(self.g.plan.actions[i], Action::Normal)
            {
                return None;
            }
            let ins = &f.instruction;
            let op = ins.opcode.canonical();
            let (pops, pushes, method) = Self::private_effect(self.rt, self.asm, &self.g.args, ins)?;
            let split = stack.len().saturating_sub(pops);
            let mut carries_value = false;
            if stack[split..].contains(&true) {
                match (source, op, &ins.operand) {
                    (_, OpCode::Dup, _) => carries_value = true,
                    (Source::Box(token), OpCode::Unbox | OpCode::UnboxAny, _) if self.private_read(i, token) => {
                        uses.unboxes.push((i, op));
                    }
                    (Source::Record(owner), OpCode::Ldfld | OpCode::Ldflda, _) => {
                        let id = record::field(self.rt, owner, self.asm, &self.g.args, ins)?;
                        if op == OpCode::Ldflda {
                            self.private_address(i, id)?;
                        }
                        uses.direct_access = true;
                    }
                    // The record may be the receiver, never the stored
                    // value, including a self-reference via another alias.
                    (Source::Record(owner), OpCode::Stfld, _) if stack[split..] == [true, false] => {
                        let id = record::field(self.rt, owner, self.asm, &self.g.args, ins)?;
                        self.private_store(id, &body.insns[i - 1].instruction)?;
                        uses.direct_access = true;
                    }
                    (Source::Record(owner), OpCode::Call | OpCode::Callvirt, _) if pops == 1 => {
                        let id = record::getter(self.rt, owner, method?)?;
                        uses.fields.push((i, id));
                    }
                    (_, OpCode::Stloc, Operand::Var(n)) => {
                        let n = *n as usize;
                        if *scan.stores.get(n)? != 1 || scan.addr_locals[n] || self.local_kinds[n] != Kind::Ref {
                            return None;
                        }
                        if self.locals[n] != SigType::Object {
                            let Source::Record(owner) = source else { return None };
                            let local = self.rt.ts.type_of_sig_in(self.asm, &self.locals[n], &self.g.args).ok()?;
                            if self.rt.ts.ty(local).kind != TypeKind::Class || !self.rt.ts.is_assignable(owner, local) {
                                return None;
                            }
                        }
                        uses.locals.push(n);
                        reads_left = reads_left.checked_add(*scan.loads.get(n)?)?;
                    }
                    (_, OpCode::Pop, _) => {}
                    // Includes passing a reference to a call, comparing
                    // identity and publishing the record itself.
                    _ => return None,
                }
            } else if let (OpCode::Ldloc, Operand::Var(n)) = (op, &ins.operand) {
                if uses.locals.contains(&(*n as usize)) {
                    reads_left = reads_left.checked_sub(1)?;
                    carries_value = true;
                }
            }
            stack.truncate(split);
            stack.resize(split + pushes, carries_value);
            if reads_left == 0 && !stack.contains(&true) {
                return (uses.direct_access || !uses.unboxes.is_empty() || !uses.fields.is_empty()).then_some(uses);
            }
        }
        None
    }

    /// Capture the source as of the box and make each read independent.
    fn private_copy(&mut self, ty: TypeId) -> Result<()> {
        let (value, src) = self.pop()?;
        if value.kind != Kind::Val {
            return Err("expected a value type at a private box or unbox".into());
        }
        self.push_copy_of(src, ty)
    }

    fn read_address(&mut self) -> Result<()> {
        // A private struct is already represented by its frame address.
        // Match the stack kind supplied by a checked unbox on other paths.
        let top = self.stack.last_mut().ok_or("unbox on an empty stack")?;
        if top.kind != Kind::Val {
            return Err("expected a value type at a private unbox".into());
        }
        top.kind = Kind::Ptr;
        Ok(())
    }

    pub(super) fn emit_private_value(&mut self, at: usize) -> Result<bool> {
        let Ok(index) = self.private_values.binary_search_by_key(&at, |&(i, _)| i) else {
            return Ok(false);
        };
        match self.private_values[index].1.clone() {
            Replacement::Copy(t) => self.private_copy(t)?,
            Replacement::ReadAddress => self.read_address()?,
            Replacement::Forward { ty, target, clear } => {
                // A folded-away predecessor does not supply a stack at
                // the old join. In that case keep the original sequence.
                let join = at + if clear.is_some() { 2 } else { 1 };
                if !self.label_state.contains_key(&join) {
                    return Ok(false);
                }
                self.private_copy(ty)?;
                if self.body.insns[target - 1].instruction.opcode == OpCode::Unbox {
                    self.read_address()?;
                }
                self.flush()?;
                if let Some(slot) = clear {
                    // A real starg/stloc would drop the previous reference.
                    self.b.abc(Op::LoadNil, slot, 0, 0);
                }
                self.jump(at, target)?;
                self.reachable = false;
            }
            Replacement::New(ctor) => self.new_record(&ctor)?,
            Replacement::Field(id) => self.load_field(id)?,
        }
        Ok(true)
    }
}
