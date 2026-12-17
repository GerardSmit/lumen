//! Small, private SZ arrays can use the current value-type frame. Direct
//! accesses need only the distinct elements they observe. A real Span<T>
//! needs a contiguous buffer and keeps its ordinary managed bounds checks.
//! Neither representation is ever passed to an operation expecting an array.

use super::*;
use crate::generics::fold::Action;
use crate::objects::field_aux;
use crate::types::{method_table::flags, Store, TypeKind};

const MAX_BYTES: u32 = 512;
const FRAME_BUDGET: u32 = 2048;

#[derive(Clone, Copy)]
pub(super) enum Replacement {
    New { bytes: u32, st: Store, elem: TypeId },
    Span { ty: TypeId, fields: (u32, u32), len: u32, st: Store, join: bool },
    Length(u32),
    Access { offset: u32, st: Store, write: bool },
    Address(u32),
    SkipFieldStore,
    ReadLocal(usize),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    Array,
    Span(TypeId),
    SpanRef(TypeId),
    ElementRef,
    /// Originating instruction of a value unrelated to this allocation.
    Other(usize),
}

impl Source {
    fn private(&self) -> bool {
        !matches!(self, Self::Other(_))
    }
}

struct Plan {
    bytes: u32,
    replacements: Vec<(usize, Replacement)>,
    locals: Vec<(usize, Source)>,
}

impl Translator<'_> {
    pub(super) fn plan_local_arrays(&mut self, scan: &valuetypes::Scan) {
        if scan.arrays.is_empty() || self.async_body || self.filter.is_some()
            || !self.body.handlers.is_empty() || self.g.shared || self.rt.debug.attached()
            || self.rt.ts.method(self.mid).impl_flags & 0x40 != 0
        {
            return;
        }
        // FRAME zeroes each slot once. A site reached again would need a
        // fresh allocation, including disposal of its previous references.
        let last_backedge = self.body.insns.iter().rposition(|f| match &f.instruction.operand {
            Operand::BranchTarget(t) => *t <= f.first_offset,
            Operand::Switch(ts) => ts.iter().any(|t| *t <= f.first_offset),
            _ => false,
        });
        let mut budget = FRAME_BUDGET;
        for &at in &scan.arrays {
            if budget == 0 || last_backedge.is_some_and(|i| at <= i) {
                continue;
            }
            let Some(plan) = self.local_array_plan(at, scan) else { continue };
            if plan.bytes > budget {
                continue;
            }
            budget -= plan.bytes;
            for (n, source) in plan.locals {
                if source == Source::Array {
                    self.local_kinds[n] = Kind::Ptr;
                }
            }
            for (i, op) in plan.replacements {
                if matches!(op, Replacement::Span { join: true, .. }) {
                    self.leaders[i + 2] = true;
                }
                self.local_arrays.push((i, op));
            }
        }
        self.local_arrays.sort_unstable_by_key(|&(i, _)| i);
    }

    fn local_array_plan(&mut self, at: usize, scan: &valuetypes::Scan) -> Option<Plan> {
        use OpCode::*;
        let body = self.body.clone();
        let code = &body.insns;
        let before = at.checked_sub(1)?;
        if self.leaders[at] || (before..=at).any(|i| self.g.plan.dead[i]
            || !code[i].prefixes.is_empty() || !matches!(self.g.plan.actions[i], Action::Normal))
        {
            return None;
        }
        let len = u32::try_from(ops::i4_literal(&code[before].instruction)?).ok()?;
        if len == 0 || len > MAX_BYTES {
            return None;
        }
        let Operand::Type(token) = code[at].instruction.operand else { return None };
        let elem = self.type_operand(token).ok()?;
        let array = self.rt.ts.array_type(elem, 0).ok()?;
        if self.rt.ts.ty(array).mt.flags & flags::CONTAINS_GENERIC_VARIABLES != 0 {
            return None;
        }
        let st = self.rt.ts.store_of_type(elem).ok()?;
        let width = st.size() as u32;
        if matches!(st, Store::Struct | Store::Ptr) || len * width > MAX_BYTES {
            return None;
        }

        let mut stack = vec![Source::Array];
        let mut locals = Vec::<(usize, Source)>::new();
        let mut reads_left = 0u32;
        let mut replacements = Vec::new();
        let mut elements = Vec::new();
        let mut span = None;
        let mut projections = Vec::new();
        // Each candidate gets a bounded straight-line search, including
        // every alias. Stack entries below the initial array are unrelated.
        for (i, f) in code.iter().enumerate().skip(at + 1).take(96) {
            let ins = &f.instruction;
            let op = ins.opcode.canonical();
            let conversion = i == at + 1 && matches!(op, Call | Newobj);
            if (self.leaders[i] && !conversion) || self.g.plan.dead[i] || !f.prefixes.is_empty()
                || !matches!(self.g.plan.actions[i], Action::Normal)
            {
                return None;
            }
            let (pops, pushes, method) = Self::private_effect(self.rt, self.asm, &self.g.args, ins)?;
            if self.leaders[i] && (pops != 1 || pushes != 1) {
                return None;
            }
            let split = stack.len().saturating_sub(pops);
            let args = &stack[split..];
            let mut result = Source::Other(i);
            if op == Stfld && matches!(args, [Source::Other(_), Source::Array]) {
                if !projections.is_empty() {
                    return None;
                }
                let (local, reads) = self.private_array_field(i, array, scan, &locals)?;
                reads_left = reads_left.checked_add(reads.len() as u32)?;
                replacements.push((i, Replacement::SkipFieldStore));
                replacements.extend(reads.iter().map(|&n| (n, Replacement::ReadLocal(local))));
                projections = reads;
            } else if args.iter().any(Source::private) {
                // The only allowed positions are the receiver, a copied
                // value, or the destination of a store. Publishing one as
                // a value, index, or a call argument is always an escape.
                if args.len() != pops || !args[0].private() || args[1..].iter().any(Source::private) {
                    return None;
                }
                match (args[0], op) {
                    (src, Dup) => result = src,
                    (src @ (Source::Array | Source::Span(_)), Stloc) => {
                        let Operand::Var(n) = ins.operand else { return None };
                        let n = n as usize;
                        if *scan.stores.get(n)? != 1 {
                            return None;
                        }
                        let expected = match src {
                            Source::Array if !scan.addr_locals[n] && self.local_kinds[n] == Kind::Ref
                                && n + self.nargs < self.anchor as usize => array,
                            Source::Span(ty) if self.local_kinds[n] == Kind::Val => ty,
                            _ => return None,
                        };
                        let local = self.rt.ts.type_of_sig_in(self.asm, &self.locals[n], &self.g.args).ok()?;
                        if local != expected {
                            return None;
                        }
                        reads_left = reads_left.checked_add(scan.loads[n])?.checked_add(scan.local_addresses[n])?;
                        locals.push((n, src));
                    }
                    (Source::Array, Ldlen) => replacements.push((i, Replacement::Length(len))),
                    (Source::Array, _) if conversion && pops == 1 && pushes == 1 => {
                        let ty = self.array_span(method?, op, array, elem)?;
                        let fields = self.span_fields(ty).ok()?;
                        span = Some(Replacement::Span { ty, fields, len, st, join: self.leaders[i] });
                        result = Source::Span(ty);
                    }
                    (Source::SpanRef(ty), Call) => {
                        let md = self.rt.ts.method(method?);
                        let sig = md.sig().clone();
                        if md.owner != ty || !sig.has_this || md.is_static() || pushes != 1 {
                            return None;
                        }
                        match (md.name, sig.params.as_slice(), &sig.ret) {
                            ("get_Item", [SigType::I4], SigType::ByRef(inner)) => {
                                let asm = md.asm;
                                if self.sig_type(asm, inner).ok()? != elem {
                                    return None;
                                }
                                result = Source::ElementRef;
                            }
                            ("get_Length", [], SigType::I4) => {}
                            _ => return None,
                        }
                    }
                    (Source::Array, _) => {
                        let Source::Other(origin) = *args.get(1)? else { return None };
                        let index = u32::try_from(ops::i4_literal(&code[origin].instruction)?).ok()?;
                        if index >= len {
                            return None;
                        }
                        // Only the equality of proven indices is observable.
                        // Dense offsets bound the frame and GC descriptor even
                        // when a method touches only the last element.
                        let slot = elements.iter().position(|&x| x == index).unwrap_or_else(|| {
                            elements.push(index);
                            elements.len() - 1
                        });
                        let offset = slot as u32 * width;
                        let access = if op == Ldelema {
                            let Operand::Type(tok) = ins.operand else { return None };
                            if self.type_operand(tok).ok()? != elem {
                                return None;
                            }
                            result = Source::ElementRef;
                            Replacement::Address(offset)
                        } else {
                            let write = self.private_access(ins, st, elem, false)?;
                            if write && st == Store::Ref {
                                self.private_ref_store(*args.get(2)?, elem)?;
                            }
                            Replacement::Access { offset, st, write }
                        };
                        replacements.push((i, access));
                    }
                    (Source::ElementRef, _) => {
                        self.private_access(ins, st, elem, true)?;
                    }
                    _ => return None,
                }
            } else if op == Ldfld && projections.contains(&i) {
                reads_left = reads_left.checked_sub(1)?;
                result = Source::Array;
            } else if let (Ldloc | Ldloca, Operand::Var(n)) = (op, &ins.operand) {
                if let Some(&(_, src)) = locals.iter().find(|&&(local, _)| local == *n as usize) {
                    reads_left = reads_left.checked_sub(1)?;
                    result = match (op, src) {
                        (Ldloc, _) => src,
                        (Ldloca, Source::Span(ty)) => Source::SpanRef(ty),
                        _ => return None,
                    };
                }
            }
            stack.truncate(split);
            stack.resize(split + pushes, result);
            if reads_left == 0 && !stack.iter().any(Source::private) {
                let bytes = if let Some(span) = span {
                    replacements.push((at, span));
                    len * width
                } else {
                    if replacements.is_empty() {
                        return None;
                    }
                    let bytes = elements.len() as u32 * width;
                    replacements.push((at, Replacement::New { bytes, st, elem }));
                    bytes
                };
                return Some(Plan { bytes: bytes.max(1).next_multiple_of(8), replacements, locals });
            }
        }
        None
    }

    /// Forward an array through a local struct initializer and its
    /// single-assignment copies. Prove every read and address use of the
    /// containing values independently of the array's own alias proof.
    /// The caller still has to verify every subsequent use of the field.
    fn private_array_field(
        &mut self,
        store: usize,
        array: TypeId,
        scan: &valuetypes::Scan,
        arrays: &[(usize, Source)],
    ) -> Option<(usize, Vec<usize>)> {
        use OpCode::*;
        let body = self.body.clone();
        let code = &body.insns;
        if code.len() > 128 || code.iter().enumerate().any(|(i, f)| self.leaders[i]
            || self.g.plan.dead[i] || !f.prefixes.is_empty() || !matches!(self.g.plan.actions[i], Action::Normal))
        {
            return None;
        }
        let local = |i: usize, op: OpCode| {
            let ins = &code.get(i)?.instruction;
            let Operand::Var(n) = ins.operand else { return None };
            (ins.opcode.canonical() == op).then_some(n as usize)
        };
        let home = local(store.checked_sub(2)?, Ldloca)?;
        let src = local(store - 1, Ldloc)?;
        if !arrays.contains(&(src, Source::Array)) || *scan.stores.get(home)? != 0 {
            return None;
        }
        let owner = self.rt.ts.type_of_sig_in(self.asm, &self.locals[home], &self.g.args).ok()?;
        if self.rt.ts.ty(owner).kind != TypeKind::Struct || self.rt.ts.is_byref_like(owner) {
            return None;
        }
        self.rt.ts.ensure_layout(owner).ok()?;
        let field = record::field(self.rt, owner, self.asm, &self.g.args, &code[store].instruction)?;
        if self.rt.ts.field(field).store != Store::Ref || record::field_type(self.rt, field)? != array {
            return None;
        }
        let start = self.rt.ts.field(field).offset;
        let end = start.checked_add(Store::Ref.size() as u32)?;
        for &id in &self.rt.ts.ty(owner).fields {
            let f = self.rt.ts.field(id);
            if id == field || f.is_static() {
                continue;
            }
            if f.store == Store::Struct || (f.offset < end && f.offset.checked_add(f.store.size() as u32)? > start) {
                return None;
            }
        }
        let mut copies = vec![home];
        let mut left = scan.loads[home].checked_add(scan.local_addresses[home])?;
        let mut initialized = false;
        let mut reads = Vec::new();
        for (i, f) in code.iter().enumerate() {
            let ins = &f.instruction;
            let op = ins.opcode.canonical();
            let (Ldloc | Ldloca, Operand::Var(n)) = (op, &ins.operand) else { continue };
            let n = *n as usize;
            if !copies.contains(&n) {
                continue;
            }
            left = left.checked_sub(1)?;
            let next = &code.get(i + 1)?.instruction;
            match (op, next.opcode.canonical()) {
                (Ldloca, Initobj) if !initialized && i < store => {
                    let Operand::Type(token) = next.operand else { return None };
                    if self.type_operand(token).ok()? != owner {
                        return None;
                    }
                    initialized = true;
                }
                _ if !initialized => return None,
                (Ldloc, Stloc) if i > store => {
                    let dest = local(i + 1, Stloc)?;
                    if *scan.stores.get(dest)? != 1 || copies.contains(&dest)
                        || self.rt.ts.type_of_sig_in(self.asm, &self.locals[dest], &self.g.args).ok()? != owner
                    {
                        return None;
                    }
                    copies.push(dest);
                    left = left.checked_add(scan.loads[dest])?.checked_add(scan.local_addresses[dest])?;
                }
                (_, Ldfld) => {
                    if record::field(self.rt, owner, self.asm, &self.g.args, next)? == field {
                        if i <= store {
                            return None;
                        }
                        reads.push(i + 1);
                    }
                }
                (Ldloca, Ldloc | Ldarg | Ldnull | Ldstr | LdcI4 | LdcI8 | LdcR4 | LdcR8) if n == home => {
                    let write = &code.get(i + 2)?.instruction;
                    if write.opcode != Stfld {
                        return None;
                    }
                    let id = record::field(self.rt, owner, self.asm, &self.g.args, write)?;
                    if id == field && i + 2 != store {
                        return None;
                    }
                }
                // Includes returning the struct, handing it to a callee,
                // or exposing a mutable reference to any of its fields.
                _ => return None,
            }
        }
        (left == 0 && !reads.is_empty()).then_some((src, reads))
    }

    /// Only CoreLib's conversion or constructor taking the exact T[].
    /// In particular a covariant array could fail the Span<T> type check.
    fn array_span(&mut self, method: MethodId, op: OpCode, array: TypeId, elem: TypeId) -> Option<TypeId> {
        let core = self.rt.ts.corelib_asm().ok()?;
        let md = self.rt.ts.method(method);
        let ty = md.owner;
        let sig = md.sig().clone();
        if md.asm != core || sig.params.len() != 1 || self.rt.ts.ty(ty).generic_args != [elem]
            || self.rt.ts.ty(ty).cctor.is_some()
        {
            return None;
        }
        let def = self.rt.ts.ty(ty).generic_def?;
        let name = &*self.rt.ts.ty(def).name;
        if !matches!(name, "System.Span`1" | "System.ReadOnlySpan`1") {
            return None;
        }
        match (op, md.name, md.is_static()) {
            (OpCode::Call, "op_Implicit", true) if !sig.has_this && self.sig_type(core, &sig.ret).ok()? == ty => {}
            (OpCode::Newobj, ".ctor", false) if sig.has_this && sig.ret == SigType::Void => {}
            _ => return None,
        }
        (self.sig_type(core, &sig.params[0]).ok()? == array).then_some(ty)
    }

    /// A valid proof uses the actual element width and load signedness.
    /// IL has just one store opcode for each signed/unsigned byte pair.
    fn private_access(&mut self, ins: &Instruction, st: Store, elem: TypeId, indirect: bool) -> Option<bool> {
        use OpCode::*;
        let op = ins.opcode;
        if matches!((op, indirect), (Ldobj | Stobj, true) | (Ldelem | Stelem, false)) {
            let Operand::Type(token) = ins.operand else { return None };
            return (self.type_operand(token).ok()? == elem).then_some(matches!(op, Stobj | Stelem));
        }
        let (access, write) = if indirect {
            valuetypes::indirect_access(op)?
        } else {
            objects::array_access(op)?
        };
        let unsigned = matches!((st, access), (Store::U1, Store::I1) | (Store::U2, Store::I2));
        (access == st || (write && unsigned)).then_some(write)
    }

    /// Without an array header we cannot perform a dynamic covariance
    /// check. A declared local or argument type alone is insufficient in
    /// unsafe IL. Restrict narrow arrays to proven object producers.
    fn private_ref_store(&mut self, source: Source, elem: TypeId) -> Option<()> {
        let Source::Other(i) = source else { return None };
        let ins = &self.body.insns[i].instruction;
        if ins.opcode == OpCode::Ldnull || elem == self.rt.ts.known_type("System.Object").ok()? {
            return Some(());
        }
        let value = match ins.opcode {
            OpCode::Ldstr => self.rt.ts.known_type("System.String").ok()?,
            OpCode::Newobj => {
                let Operand::Method(token) = ins.operand else { return None };
                let target = self.rt.ts.resolve_callee_in(self.asm, token, &self.g.args).ok()?;
                let CallTarget::Method(m) = target else { return None };
                let owner = self.rt.ts.method(m).owner;
                if !self.rt.ts.is_ref_type(owner) {
                    return None;
                }
                owner
            }
            _ => return None,
        };
        (value == elem || self.rt.ts.is_assignable(value, elem)).then_some(())
    }

    fn array_storage(&mut self, bytes: u32, st: Store) -> Result<u32> {
        let refs = if st == Store::Ref {
            (0..bytes).step_by(st.size()).collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        self.alloc_mem(bytes, &refs)
    }

    pub(super) fn emit_local_array(&mut self, at: usize) -> Result<bool> {
        let Ok(index) = self.local_arrays.binary_search_by_key(&at, |&(i, _)| i) else {
            return Ok(false);
        };
        match self.local_arrays[index].1 {
            Replacement::New { bytes, st, elem } => {
                self.pop()?; // proven length
                let off = self.array_storage(bytes, st)?;
                if (1..=64).contains(&bytes) && matches!(st, Store::I4 | Store::I8 | Store::R4 | Store::R8) {
                    // The existing frame promoter decides whether every
                    // access can become a register operation.
                    self.numeric_arrays.push((off, elem, bytes as usize / st.size()));
                }
                let dst = self.push_slot(Kind::Ptr)?;
                self.ext2(extops::LEA, dst, self.anchor, 0, off);
            }
            Replacement::Span { ty, fields, len, st, join } => {
                // In `existing ?? new T[n]` other predecessors still need
                // the ordinary array conversion and its ownership checks.
                if join && !self.label_state.contains_key(&(at + 1)) {
                    return Ok(false);
                }
                self.pop()?;
                let off = self.array_storage(len * st.size() as u32, st)?;
                let w = self.reg(self.w)?;
                self.ext2(extops::LEA, w, self.anchor, 0, off);
                self.push_span(ty, fields, len as i32)?;
                if join {
                    self.flush()?;
                    self.jump(at, at + 2)?;
                    self.reachable = false;
                } else {
                    self.skip = 1;
                }
            }
            Replacement::Length(len) => {
                self.pop()?;
                let dst = self.push_slot(Kind::NI)?;
                self.load_number(dst, Value::NInt(i64::from(len)));
            }
            Replacement::Access { offset, st, write } => {
                let aux = field_aux(offset, st, true).ok_or("private array offset")?;
                let value = if write { Some(self.pop()?) } else { None };
                self.pop()?; // proven in-bounds index
                let (_, ptr) = self.pop()?;
                if let Some(value) = value {
                    self.ext2(extops::STFLD, ptr, value.1, 0, aux);
                    self.last_def = None;
                    self.release_popped(value);
                } else {
                    let dst = self.push_slot(objects::kind_of_store(st).ok_or("private array element")?)?;
                    self.ext2(extops::LDFLD, dst, ptr, 0, aux);
                }
            }
            Replacement::Address(offset) => {
                self.pop()?;
                let (_, ptr) = self.pop()?;
                let dst = self.push_slot(Kind::Ptr)?;
                self.ext2(extops::LEA, dst, ptr, 0, offset);
            }
            Replacement::SkipFieldStore => {
                // The GC slot stays null even while the enclosing struct
                // is copied. It never contains an unmanaged frame address.
                self.pop()?;
                self.pop()?;
                self.last_def = None;
            }
            Replacement::ReadLocal(n) => {
                self.pop()?;
                self.ldloc(n)?;
                self.last_def = None;
            }
        }
        Ok(true)
    }
}
