//! Lowering of the IL of one method.
use super::tx::{Rep, Tx, INVALID_CAST, K};
use super::Gen;
use crate::generics::GenericArgs;
use crate::metadata::{IlBody};
use crate::types::{MethodId, MethodImpl, TypeKind};
use cildec::{HandlerKind, OpCode, Operand};
use lumen_vm::aot_abi::dynamic as abi;
use lumen_vm::aot_abi::dynamic::Intrinsic;
use lumen_vm::ir::{Args, Arith, Builder, Compare, Const, Function, Label, Narrow, Op};
use std::collections::{HashMap};
use std::rc::Rc;


struct Clause {
    kind: HandlerKind,
    h_off: u32,
    h_end: u32,
}

struct Region {
    start: u32,
    end: u32,
    clauses: Vec<Clause>,
    pad: Label,
    tests: Vec<Label>,
    exc: usize,
    sel: usize,
    disp: Label,
    conts: Vec<(i32, Label)>,
    caches: Vec<usize>,
}

impl Region {
    fn finally(&self) -> bool {
        matches!(self.clauses[0].kind, HandlerKind::Finally | HandlerKind::Fault)
    }
    fn first_offset(&self) -> u32 {
        match self.clauses[0].kind {
            HandlerKind::Filter { filter_offset } => filter_offset,
            _ => self.clauses[0].h_off,
        }
    }
    fn contains(&self, off: u32) -> bool { self.start <= off && off < self.end }
}

/// A private copy of a filter's code that runs in the first pass from one finally block.
struct FilterCopy {
    variant: u32,
    start: u32,
    end: u32,
    back: Label,
}

struct Flow {
    regions: Vec<Region>,
    labels: HashMap<(u32, usize), Label>,
    depth: HashMap<u32, Vec<K>>,
    tails: Vec<(Label, usize, Vec<Op>)>,
    next_cont: i32,
    variant: u32,
    copies: Vec<FilterCopy>,
}

impl<'g, 'r> Tx<'g, 'r> {
    pub fn for_method(g: &'g mut Gen<'r>, m: MethodId) -> Result<(Self, Rc<IlBody>, Vec<crate::metadata::SigType>), String> {
        let (src, gargs) = match g.rt.ts.method_inst(m).cloned() {
            Some(mi) => (mi.def, (*mi.args).clone()),
            None => (m, GenericArgs::default()),
        };
        let name = g.rt.ts.method_name(m);
        let md = g.rt.ts.method(m);
        if md.imp != MethodImpl::Il {
            return Err(format!("{name} has no IL body"));
        }
        md.check_sig()?;
        let sig = md.sig().clone();
        let (owner, masm) = (md.owner, md.asm);
        let sd = g.rt.ts.method(src);
        let (asm, rid) = (sd.asm, sd.rid);
        let assembly = g.rt.ts.universe.get(asm).clone();
        let body = Rc::new(IlBody::decode(&assembly, rid)?.ok_or_else(|| format!("{name} has no IL body"))?);
        let mut t = Tx::synthetic(g, &name, 0);
        t.mid = Some(m);
        t.asm = asm;
        t.gargs = gargs;
        t.sig = sig.clone();
        t.body = Some(body.clone());
        if sig.has_this {
            let st = t.g.rt.ts.ty(owner).kind == TypeKind::Struct;
            t.arg_rep.push(if st { Rep::Addr } else { Rep::Ref });
        }
        for p in &sig.params {
            let r = t.rep_of(p, masm)?;
            t.arg_rep.push(r);
        }
        let locals = body.locals.clone();
        for l in &locals {
            let r = t.rep_of(l, asm)?;
            t.loc_rep.push(r);
        }
        t.nargs = t.arg_rep.len();
        t.code = Builder::new(name, t.nargs);
        Ok((t, body, locals))
    }

    fn reg_of_var(&self, local: bool, i: usize) -> usize { if local { self.nargs + i } else { i } }

    fn rep_of_var(&self, local: bool, i: usize) -> Result<Rep, String> {
        let v = if local { &self.loc_rep } else { &self.arg_rep };
        v.get(i).copied().ok_or_else(|| "variable out of range".to_string())
    }

    pub fn lower_method(mut self, body: Rc<IlBody>) -> Result<Function, String> {
        let nloc = self.loc_rep.len();
        self.s0 = self.nargs + nloc;
        let mut regions: Vec<Region> = Vec::new();
        for h in &body.handlers {
            let (start, end) = (h.try_offset, h.try_end());
            let clause = Clause { kind: h.kind, h_off: h.handler_offset, h_end: h.handler_end() };
            match regions.iter_mut().find(|r| r.start == start && r.end == end) {
                Some(r) => {
                    if r.finally() || matches!(clause.kind, HandlerKind::Finally | HandlerKind::Fault) {
                        return Err(format!("{}: a finally or fault clause shares its protected block", self.name));
                    }
                    r.clauses.push(clause);
                }
                None => regions.push(Region {
                    start, end, clauses: vec![clause], pad: 0, tests: vec![], exc: 0, sel: 0, disp: 0, conts: vec![], caches: vec![],
                }),
            }
        }
        let base = self.s0 + body.max_stack as usize + 2;
        for (i, r) in regions.iter_mut().enumerate() {
            r.exc = base + 2 * i;
            r.sel = base + 2 * i + 1;
        }
        let pre = base + 2 * regions.len();
        let mut next_reg = pre + 1;
        for r in regions.iter_mut() {
            r.caches = r.clauses.iter().map(|_| { next_reg += 1; next_reg - 1 }).collect();
        }
        self.t0 = next_reg;
        self.tp = self.t0;
        if !regions.is_empty() && self.s0 > 250 {
            return Err(format!("{}: frame too large for handlers", self.name));
        }
        for r in &mut regions {
            r.pad = self.label();
            r.disp = self.label();
            r.tests = (0..=r.clauses.len()).map(|_| self.label()).collect();
        }
        // Outermost region first at a shared start offset.
        regions.sort_by_key(|r| (r.start, std::cmp::Reverse(r.end)));

        for i in 0..self.nargs {
            if self.cells_needed(&body, i, false) {
                self.cells.insert(i);
                if self.memory_needed(&body, i, false) { self.memory_vars.insert(i); }
            }
        }
        for i in 0..nloc {
            if self.cells_needed(&body, i, true) {
                self.cells.insert(self.nargs + i);
                if self.memory_needed(&body, i, true) { self.memory_vars.insert(self.nargs + i); }
            }
        }
        for i in 0..self.nargs {
            if self.memory_vars.contains(&i) {
                let rep = self.arg_rep[i];
                self.memory_cell(i, rep);
            } else if self.cells.contains(&i) {
                self.emit(Op::NewCell { dst: i, src: i });
            }
        }
        for i in 0..nloc {
            let r = self.nargs + i;
            let rep = self.loc_rep[i];
            self.default(r, rep)?;
            if self.memory_vars.contains(&r) {
                self.memory_cell(r, rep);
            } else if self.cells.contains(&r) {
                self.emit(Op::NewCell { dst: r, src: r });
            }
        }

        let mut flow = Flow { regions, labels: HashMap::new(), depth: HashMap::new(), tails: vec![], next_cont: 0, variant: 0, copies: vec![] };
        for r in &flow.regions {
            for c in &r.clauses {
                match c.kind {
                    HandlerKind::Catch(_) => { flow.depth.insert(c.h_off, vec![K::O]); }
                    HandlerKind::Filter { filter_offset } => {
                        flow.depth.insert(filter_offset, vec![K::O]);
                        flow.depth.insert(c.h_off, vec![K::O]);
                    }
                    _ => { flow.depth.insert(c.h_off, vec![]); }
                }
            }
        }
        let mut dead = false;
        for (idx, ins) in body.insns.iter().enumerate() {
            let off = ins.first_offset;
            self.reset_tmp();
            let pad_here = flow.regions.iter().position(|r| r.first_offset() == off);
            if let Some(ri) = pad_here { self.dispatch_stub(&mut flow, ri, off)?; self.reset_tmp(); }
            if let Some(s) = flow.depth.get(&off) { self.stack = s.clone(); } else if dead { self.stack.clear(); }
            let l0 = self.il_label(&mut flow, off, 0);
            self.bind(l0);
            let starts: Vec<usize> = (0..flow.regions.len()).filter(|&i| flow.regions[i].start == off).collect();
            for (k, &ri) in starts.iter().enumerate() {
                let (reg, pad) = (self.s0, flow.regions[ri].pad);
                self.enter(pad, reg);
                for c in flow.regions[ri].caches.clone() { self.constant(c, Const::Nil); }
                let l = self.il_label(&mut flow, off, k + 1);
                self.bind(l);
            }
            dead = self.insn(&mut flow, &body, idx)?;
        }
        self.filter_copies(&mut flow, &body)?;
        let tails = std::mem::take(&mut flow.tails);
        for (l, pops, ops) in tails {
            self.bind(l);
            for _ in 0..pops { self.leave(); }
            self.extend(ops);
        }
        for ri in 0..flow.regions.len() {
            let (disp, exc, sel) = (flow.regions[ri].disp, flow.regions[ri].exc, flow.regions[ri].sel);
            let conts = flow.regions[ri].conts.clone();
            self.bind(disp);
            self.reset_tmp();
            for (id, l) in conts {
                let (k, c) = (self.tmp(1), self.tmp(1));
                self.int32(k, id);
                self.compare(c, Compare::Eq, sel, k);
                self.branch(c, true, l);
            }
            self.emit(Op::Throw { value: exc, keeps_frames: true });
        }
        self.code.finish()
    }

    /// Whether a pointer is made of the address of the variable, which then holds its value in memory.
    fn memory_needed(&self, body: &IlBody, i: usize, local: bool) -> bool {
        let rep = if local { self.loc_rep[i] } else { self.arg_rep[i] };
        if super::pointers::elem_code(rep).is_none() { return false; }
        body.insns.windows(2).any(|w| {
            let at = match w[0].instruction.opcode {
                OpCode::LdlocaS | OpCode::Ldloca => local,
                OpCode::LdargaS | OpCode::Ldarga => !local,
                _ => return false,
            };
            matches!(w[0].instruction.operand, Operand::Var(n) if at && n as usize == i)
                && matches!(w[1].instruction.opcode, OpCode::ConvU | OpCode::ConvI)
        })
    }

    /// Moves the value of the variable in `R(r)` into memory, which the register then holds.
    fn memory_cell(&mut self, r: usize, rep: Rep) {
        let code = super::pointers::elem_code(rep).unwrap_or(0);
        let (value, bytes, memory) = (self.tmp(1), self.tmp(1), self.tmp(1));
        self.copy(value, r);
        self.int32(bytes, super::pointers::code_size(code));
        self.mem_new(memory, bytes, Some(code));
        self.emit(Op::SetCell { cell: memory, src: value });
        self.copy(r, memory);
    }

    fn cells_needed(&self, body: &IlBody, i: usize, local: bool) -> bool {
        let rep = if local { self.loc_rep[i] } else { self.arg_rep[i] };
        if rep.is_struct() || rep == Rep::Lib { return false; }
        body.insns.iter().any(|x| {
            let at = match x.instruction.opcode {
                OpCode::LdlocaS | OpCode::Ldloca => local,
                OpCode::LdargaS | OpCode::Ldarga => !local,
                _ => return false,
            };
            matches!(x.instruction.operand, Operand::Var(n) if at && n as usize == i)
        })
    }

    fn il_label(&mut self, flow: &mut Flow, off: u32, k: usize) -> Label {
        let key = (off, k + flow.variant as usize * 4096);
        if let Some(&l) = flow.labels.get(&key) { return l; }
        let l = self.label();
        flow.labels.insert(key, l);
        l
    }

    fn target_label(&mut self, flow: &mut Flow, off: u32, from: u32) -> Label {
        let k = flow.regions.iter().filter(|r| r.start == off && r.contains(from)).count();
        let stack = self.stack.clone();
        flow.depth.entry(off).or_insert(stack);
        self.il_label(flow, off, k)
    }

    /// Before a finally or fault block runs, the enclosing handlers of this method are searched
    /// outwards for the one that takes the exception, running filters once and caching their
    /// answer for the dispatch of their own region.
    fn first_pass(&mut self, flow: &mut Flow, ri: usize) -> Result<(), String> {
        let (start, end, exc) = (flow.regions[ri].start, flow.regions[ri].end, flow.regions[ri].exc);
        let mut chain: Vec<usize> = (0..flow.regions.len())
            .filter(|&i| i != ri && flow.regions[i].start <= start && end <= flow.regions[i].end)
            .collect();
        chain.sort_by_key(|&i| flow.regions[i].end - flow.regions[i].start);
        let s0 = self.s0;
        let done = self.label();
        for (k, &oi) in chain.iter().enumerate() {
            if flow.regions[oi].finally() { continue; }
            for ci in 0..flow.regions[oi].clauses.len() {
                match flow.regions[oi].clauses[ci].kind {
                    HandlerKind::Catch(tok) => {
                        let (asm, args) = (self.asm, self.gargs.clone());
                        let t = self.g.rt.ts.resolve_type_token(asm, tok, &args)?;
                        if &*self.g.rt.ts.ty(t).name == "System.Object" {
                            self.jump(done);
                        } else {
                            let (c, r) = (self.tmp(1), self.tmp(1));
                            self.class_of(c, t);
                            self.emit(Op::InstanceOf { dst: r, src: exc, class: c });
                            self.branch(r, true, done);
                        }
                    }
                    HandlerKind::Filter { filter_offset } => {
                        let cache = flow.regions[oi].caches[ci];
                        let (ready, back) = (self.label(), self.label());
                        let variant = flow.copies.len() as u32 + 1;
                        flow.copies.push(FilterCopy { variant, start: filter_offset, end: flow.regions[oi].clauses[ci].h_off, back });
                        self.branch_nil(cache, false, ready);
                        self.copy(flow.regions[oi].exc, exc);
                        self.copy(s0, exc);
                        for _ in 0..=k { self.leave(); }
                        flow.variant = variant;
                        let f = self.il_label(flow, filter_offset, 0);
                        flow.variant = 0;
                        self.jump(f);
                        self.bind(back);
                        for &j in chain[..=k].iter().rev() {
                            let pad = flow.regions[j].pad;
                            self.enter(pad, s0);
                        }
                        self.bind(ready);
                        self.branch(cache, true, done);
                    }
                    _ => {}
                }
            }
        }
        self.bind(done);
        Ok(())
    }

    /// The private copies of filters for the first pass, placed after the method body.
    fn filter_copies(&mut self, flow: &mut Flow, body: &Rc<IlBody>) -> Result<(), String> {
        let mut dead = true;
        for i in 0..flow.copies.len() {
            let (variant, start, end) = (flow.copies[i].variant, flow.copies[i].start, flow.copies[i].end);
            flow.variant = variant;
            for (idx, ins) in body.insns.iter().enumerate() {
                let off = ins.first_offset;
                if off < start || off >= end { continue; }
                self.reset_tmp();
                if let Some(s) = flow.depth.get(&off) { self.stack = s.clone(); } else if dead { self.stack.clear(); }
                let l0 = self.il_label(flow, off, 0);
                self.bind(l0);
                dead = self.insn(flow, body, idx)?;
            }
        }
        flow.variant = 0;
        Ok(())
    }

    fn dispatch_stub(&mut self, flow: &mut Flow, ri: usize, off: u32) -> Result<(), String> {
        let (pad, exc, sel, finally) = {
            let r = &flow.regions[ri];
            (r.pad, r.exc, r.sel, r.finally())
        };
        let s0 = self.s0;
        self.stack.clear();
        self.bind(pad);
        self.copy(exc, s0);
        if finally {
            self.int32(sel, -1);
            let h_off = flow.regions[ri].clauses[0].h_off;
            let body = self.il_label(flow, h_off, 0);
            self.first_pass(flow, ri)?;
            self.jump(body);
            return Ok(());
        }
        let n = flow.regions[ri].clauses.len();
        for j in 0..n {
            let (test, next, h_off, kind) = {
                let r = &flow.regions[ri];
                (r.tests[j], r.tests[j + 1], r.clauses[j].h_off, r.clauses[j].kind)
            };
            self.bind(test);
            let body = self.il_label(flow, h_off, 0);
            match kind {
                HandlerKind::Catch(tok) => {
                    let (asm, args) = (self.asm, self.gargs.clone());
                    let t = self.g.rt.ts.resolve_type_token(asm, tok, &args)?;
                    if &*self.g.rt.ts.ty(t).name != "System.Object" {
                        let (c, r) = (self.tmp(1), self.tmp(1));
                        self.class_of(c, t);
                        self.emit(Op::InstanceOf { dst: r, src: exc, class: c });
                        self.branch(r, false, next);
                    }
                    self.copy(s0, exc);
                    self.jump(body);
                }
                HandlerKind::Filter { filter_offset } => {
                    let (cache, run, flag) = (flow.regions[ri].caches[j], self.label(), self.tmp(1));
                    self.copy(s0, exc);
                    self.branch_nil(cache, true, run);
                    self.copy(flag, cache);
                    self.constant(cache, Const::Nil);
                    self.branch(flag, true, body);
                    self.jump(next);
                    self.bind(run);
                    let f = self.il_label(flow, filter_offset, 0);
                    self.jump(f);
                }
                _ => return self.err(off, "unexpected handler kind"),
            }
        }
        let last = flow.regions[ri].tests[n];
        self.bind(last);
        self.emit(Op::Throw { value: exc, keeps_frames: true });
        Ok(())
    }

    fn var_load(&mut self, local: bool, i: usize) -> Result<(), String> {
        let rep = self.rep_of_var(local, i)?;
        let r = self.reg_of_var(local, i);
        let d = self.push(rep.kind());
        if self.cells.contains(&r) {
            self.emit(Op::GetCell { dst: d, cell: r, unset: false });
        } else if rep.is_struct() {
            self.emit(Op::CopyValue { dst: d, src: r });
        } else {
            self.copy(d, r);
        }
        if let Some(&e) = self.var_elems.get(&r) { self.elems.insert(d, e); }
        Ok(())
    }

    fn var_store(&mut self, local: bool, i: usize) -> Result<(), String> {
        let rep = self.rep_of_var(local, i)?;
        let r = self.reg_of_var(local, i);
        let (s, _) = self.pop()?;
        match self.elems.get(&s).copied() {
            Some(e) => { self.var_elems.insert(r, e); }
            None => { self.var_elems.remove(&r); }
        }
        self.narrow(s, rep);
        if self.cells.contains(&r) {
            self.emit(Op::SetCell { cell: r, src: s });
        } else {
            self.copy(r, s);
        }
        Ok(())
    }

    fn var_addr(&mut self, local: bool, i: usize) -> Result<(), String> {
        let rep = self.rep_of_var(local, i)?;
        let r = self.reg_of_var(local, i);
        let d = self.push(K::O);
        self.copy(d, r);
        if rep == Rep::Lib && !self.cells.contains(&r) { self.variables.insert(d, r); }
        Ok(())
    }

    /// `div` and `rem`: the one signed overflow, the minimum value over -1, throws.
    fn signed_division(&mut self, op: Arith, off: u32) -> Result<(), String> {
        let depth = self.stack.len();
        if depth < 2 { return self.err(off, "evaluation stack underflow"); }
        let (ka, kb) = (self.stack[depth - 2], self.stack[depth - 1]);
        let (a, b) = (self.slot(depth - 2), self.slot(depth - 1));
        if matches!(join(ka, kb), K::I4 | K::I8) {
            let wide = join(ka, kb) == K::I8;
            let (m, c, k, ok) = (self.tmp(1), self.tmp(1), self.tmp(1), self.label());
            if wide { self.constant(k, Const::Int(-1)); } else { self.int32(k, -1); }
            self.compare(c, Compare::Eq, b, k);
            self.branch(c, false, ok);
            if wide { self.constant(m, Const::Int(i64::MIN)); } else { self.int32(m, i32::MIN); }
            self.compare(c, Compare::Eq, a, m);
            self.branch(c, false, ok);
            self.fail(abi::OVERFLOW);
            self.bind(ok);
        }
        self.bin(op, off)
    }

    fn bin(&mut self, op: Arith, off: u32) -> Result<(), String> {
        let (b, kb) = self.pop()?;
        let (a, ka) = self.pop()?;
        let d = self.push(join(ka, kb));
        let _ = off;
        self.binary(d, op, a, b);
        Ok(())
    }

    fn shift(&mut self, op: Arith) -> Result<(), String> {
        let (b, _) = self.pop()?;
        let (a, ka) = self.pop()?;
        let d = self.push(ka);
        self.binary(d, op, a, b);
        Ok(())
    }

    fn zext(&mut self, dst: usize, src: usize) {
        self.convert(dst, src, abi::INT, Narrow::Wrap);
        self.binary(dst, Arith::And, dst, Const::Int(0xffff_ffff));
    }

    fn unsigned_div(&mut self, op: Arith, intr: Intrinsic) -> Result<(), String> {
        let (b, kb) = self.pop()?;
        let (a, ka) = self.pop()?;
        let d = self.push(join(ka, kb));
        if join(ka, kb) == K::I4 {
            let (x, y) = (self.tmp(1), self.tmp(1));
            self.zext(x, a);
            self.zext(y, b);
            self.binary(x, op, x, y);
            self.convert(d, x, abi::INT32, Narrow::Wrap);
        } else {
            let (p, zero, c, ok) = (self.tmp(2), self.tmp(1), self.tmp(1), self.label());
            self.constant(zero, Const::Int(0));
            self.compare(c, Compare::Eq, b, zero);
            self.branch(c, false, ok);
            self.fail(abi::ZERO_DIVISION);
            self.bind(ok);
            self.copy(p, a);
            self.copy(p + 1, b);
            self.library(d, intr, [p, p + 1]);
        }
        Ok(())
    }

    /// A register whose truth is the comparison, and the truth that means it held.
    fn cond(&mut self, op: Compare, unsigned: bool) -> Result<(usize, bool), String> {
        let (b, kb) = self.pop()?;
        let (a, ka) = self.pop()?;
        let r = self.tmp(1);
        let float = matches!(ka, K::R4 | K::R8) || matches!(kb, K::R4 | K::R8);
        if !unsigned {
            self.compare(r, op, a, b);
            return Ok((r, true));
        }
        if float {
            let inv = match op { Compare::Lt => Compare::Ge, Compare::Le => Compare::Gt, Compare::Gt => Compare::Le, Compare::Ge => Compare::Lt, Compare::Eq => Compare::Ne, _ => Compare::Eq };
            self.compare(r, inv, a, b);
            return Ok((r, false));
        }
        if join(ka, kb) == K::I4 {
            let (x, y) = (self.tmp(1), self.tmp(1));
            self.zext(x, a);
            self.zext(y, b);
            self.compare(r, op, x, y);
        } else if ka == K::O || kb == K::O {
            self.compare(r, if op == Compare::Gt { Compare::Ne } else { op }, a, b);
        } else {
            let p = self.tmp(2);
            self.copy(p, a);
            self.copy(p + 1, b);
            let c = self.tmp(2);
            self.library(c, Intrinsic::UnsignedCompare, [p, p + 1]);
            self.int32(c + 1, 0);
            self.compare(r, op, c, c + 1);
        }
        Ok((r, true))
    }

    fn convert_op(&mut self, op: OpCode) -> Result<(), String> {
        let (s, k) = self.pop()?;
        if matches!(op, OpCode::ConvI | OpCode::ConvU) && matches!(k, K::O | K::N) {
            let elem = self.elems.get(&s).copied().and_then(super::pointers::elem_code);
            let d = self.push(K::N);
            match (k, elem) {
                (K::O, Some(code)) => self.mem_from_address(d, s, None, Some(code)),
                _ => self.copy(d, s),
            }
            return Ok(());
        }
        let (rep, kind) = match op {
            OpCode::ConvI1 => (Rep::I1, K::I4),
            OpCode::ConvI2 => (Rep::I2, K::I4),
            OpCode::ConvU1 => (Rep::U1, K::I4),
            OpCode::ConvU2 => (Rep::U2, K::I4),
            OpCode::ConvI4 | OpCode::ConvU4 => (Rep::I4, K::I4),
            OpCode::ConvI8 | OpCode::ConvI => (Rep::I8, if op == OpCode::ConvI { K::N } else { K::I8 }),
            OpCode::ConvU8 | OpCode::ConvU => (Rep::U8, if op == OpCode::ConvU { K::N } else { K::I8 }),
            OpCode::ConvR4 => (Rep::R4, K::R4),
            OpCode::ConvR8 => (Rep::R8, K::R8),
            _ => (Rep::R8, K::R8),
        };
        let d = self.push(kind);
        match op {
            OpCode::ConvI1 | OpCode::ConvI2 | OpCode::ConvU1 | OpCode::ConvU2 | OpCode::ConvI4 | OpCode::ConvU4 => {
                self.copy(d, s);
                let saturate = op == OpCode::ConvI4 && matches!(k, K::R4 | K::R8);
                self.convert(d, d, abi::INT32, if saturate { Narrow::Saturate } else { Narrow::Wrap });
                self.narrow(d, rep);
            }
            OpCode::ConvU8 | OpCode::ConvU if k == K::I4 => self.zext(d, s),
            OpCode::ConvU8 | OpCode::ConvU if matches!(k, K::R4 | K::R8) => self.convert(d, s, abi::INT, Narrow::Unsigned),
            OpCode::ConvI8 | OpCode::ConvI | OpCode::ConvU8 | OpCode::ConvU => self.convert(d, s, abi::INT, Narrow::Wrap),
            OpCode::ConvR4 => self.convert(d, s, abi::FLOAT32, Narrow::Wrap),
            OpCode::ConvR8 => self.convert(d, s, abi::NUM, Narrow::Wrap),
            _ => {
                if k == K::I4 {
                    self.zext(d, s);
                    self.convert(d, d, abi::NUM, Narrow::Wrap);
                } else if matches!(k, K::R4 | K::R8) {
                    self.convert(d, s, abi::NUM, Narrow::Wrap);
                } else {
                    let p = self.tmp(1);
                    self.copy(p, s);
                    self.library(d, Intrinsic::UnsignedToFloat, [p]);
                }
            }
        }
        Ok(())
    }

    /// `R(dst)` = the scalar of the given tag boxed in `R(src)`: the bare value, or the one a wrapper holds
    /// (a boxed enum). Any other box is an invalid cast.
    fn unbox_primitive(&mut self, dst: usize, src: usize, tag: u32) {
        let (t, k, c, ok, wrapped, end) = (self.tmp(1), self.tmp(1), self.tmp(1), self.label(), self.label(), self.label());
        self.library(t, Intrinsic::TagOf, [src]);
        self.int32(k, tag as i32);
        self.compare(c, Compare::Eq, t, k);
        self.branch(c, true, ok);
        self.int32(k, abi::REF as i32);
        self.compare(c, Compare::Gt, t, k);
        self.branch(c, true, wrapped);
        self.fail(INVALID_CAST);
        self.bind(wrapped);
        let p = self.tmp(2);
        self.copy(p, src);
        self.constant(p + 1, Const::text("v"));
        self.library(dst, Intrinsic::RawGet, [p, p + 1]);
        self.branch_nil(dst, false, end);
        self.fail(INVALID_CAST);
        self.bind(ok);
        self.copy(dst, src);
        self.bind(end);
    }


    fn overflow_unless(&mut self, ok_when: usize) {
        let ok = self.label();
        self.branch(ok_when, true, ok);
        self.fail(abi::OVERFLOW);
        self.bind(ok);
    }

    /// Overflows unless `lo <= R(v) <= hi`.
    fn range_check(&mut self, v: usize, lo: i64, hi: Option<i64>) {
        let (k, c) = (self.tmp(1), self.tmp(1));
        self.constant(k, Const::Int(lo));
        self.compare(c, Compare::Ge, v, k);
        self.overflow_unless(c);
        if let Some(hi) = hi {
            self.constant(k, Const::Int(hi));
            self.compare(c, Compare::Le, v, k);
            self.overflow_unless(c);
        }
    }

    fn checked(&mut self, op: Arith, unsigned: bool, off: u32) -> Result<(), String> {
        let (b, kb) = self.pop()?;
        let (a, ka) = self.pop()?;
        let k = join(ka, kb);
        if matches!(k, K::R4 | K::R8) { return self.err(off, "overflow-checked floating point arithmetic"); }
        let d = self.push(k);
        if k == K::I4 {
            let (x, y) = (self.tmp(1), self.tmp(1));
            if unsigned { self.zext(x, a); self.zext(y, b); } else { self.convert(x, a, abi::INT, Narrow::Wrap); self.convert(y, b, abi::INT, Narrow::Wrap); }
            self.binary(x, op, x, y);
            if unsigned {
                self.range_check(x, 0, Some(0xffff_ffff));
                self.convert(d, x, abi::INT32, Narrow::Wrap);
            } else {
                self.convert(d, x, abi::INT32, Narrow::Check);
            }
            return Ok(());
        }
        let (x, y, r, z, t, c) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1));
        self.convert(x, a, abi::INT, Narrow::Wrap);
        self.convert(y, b, abi::INT, Narrow::Wrap);
        self.binary(r, op, x, y);
        self.constant(z, Const::Int(0));
        match (op, unsigned) {
            (Arith::Add | Arith::Sub, false) => {
                let (u, v) = (self.tmp(1), self.tmp(1));
                if op == Arith::Add {
                    self.binary(u, Arith::Xor, x, r);
                    self.binary(v, Arith::Xor, y, r);
                } else {
                    self.binary(u, Arith::Xor, x, y);
                    self.binary(v, Arith::Xor, x, r);
                }
                self.binary(t, Arith::And, u, v);
                self.compare(c, Compare::Ge, t, z);
                self.overflow_unless(c);
            }
            (_, false) => {
                let (skip, other) = (self.label(), self.label());
                self.compare(c, Compare::Eq, x, z);
                self.branch(c, true, skip);
                self.binary(t, Arith::Div, r, x);
                self.compare(c, Compare::Eq, t, y);
                self.overflow_unless(c);
                self.constant(t, Const::Int(-1));
                self.compare(c, Compare::Eq, x, t);
                self.branch(c, false, other);
                self.constant(t, Const::Int(i64::MIN));
                self.compare(c, Compare::Ne, y, t);
                self.overflow_unless(c);
                self.bind(other);
                self.bind(skip);
            }
            (Arith::Add | Arith::Sub, true) => {
                let p = self.tmp(2);
                if op == Arith::Add { self.copy(p, r); self.copy(p + 1, x); } else { self.copy(p, x); self.copy(p + 1, y); }
                self.library(t, Intrinsic::UnsignedCompare, [p, p + 1]);
                self.compare(c, Compare::Ge, t, z);
                self.overflow_unless(c);
            }
            _ => {
                let (skip, p) = (self.label(), self.tmp(2));
                self.compare(c, Compare::Eq, x, z);
                self.branch(c, true, skip);
                self.copy(p, r);
                self.copy(p + 1, x);
                self.library(t, Intrinsic::UnsignedDivide, [p, p + 1]);
                self.compare(c, Compare::Eq, t, y);
                self.overflow_unless(c);
                self.bind(skip);
            }
        }
        self.copy(d, r);
        Ok(())
    }

    fn convert_overflow(&mut self, op: OpCode, off: u32) -> Result<(), String> {
        use OpCode::*;
        let (s, k) = self.pop()?;
        let (lo, hi, narrow, un): (i64, Option<i64>, bool, bool) = match op {
            ConvOvfI1 | ConvOvfI1Un => (-128, Some(127), true, op == ConvOvfI1Un),
            ConvOvfI2 | ConvOvfI2Un => (-32768, Some(32767), true, op == ConvOvfI2Un),
            ConvOvfU1 | ConvOvfU1Un => (0, Some(255), true, op == ConvOvfU1Un),
            ConvOvfU2 | ConvOvfU2Un => (0, Some(65535), true, op == ConvOvfU2Un),
            ConvOvfI4 | ConvOvfI4Un => (i64::from(i32::MIN), Some(i64::from(i32::MAX)), true, op == ConvOvfI4Un),
            ConvOvfU4 | ConvOvfU4Un => (0, Some(0xffff_ffff), true, op == ConvOvfU4Un),
            ConvOvfI8 | ConvOvfI | ConvOvfI8Un | ConvOvfIUn => (if matches!(op, ConvOvfI8Un | ConvOvfIUn) { 0 } else { i64::MIN }, None, false, matches!(op, ConvOvfI8Un | ConvOvfIUn)),
            ConvOvfU8 | ConvOvfU => (0, None, false, false),
            ConvOvfU8Un | ConvOvfUUn => (0, None, false, true),
            _ => return self.err(off, format!("{op:?}")),
        };
        let kind = match op {
            ConvOvfI8 | ConvOvfI8Un | ConvOvfU8 | ConvOvfU8Un => K::I8,
            ConvOvfI | ConvOvfIUn | ConvOvfU | ConvOvfUUn => K::N,
            _ => K::I4,
        };
        let d = self.push(kind);
        let v = self.tmp(1);
        if matches!(k, K::R4 | K::R8) {
            self.convert(v, s, abi::INT, Narrow::Check);
        } else if un && k == K::I4 {
            self.zext(v, s);
        } else {
            self.convert(v, s, abi::INT, Narrow::Wrap);
        }
        if !matches!(op, ConvOvfU8Un | ConvOvfUUn) && !(lo == i64::MIN && hi.is_none()) { self.range_check(v, lo, hi); }
        if narrow { self.convert(d, v, abi::INT32, Narrow::Wrap); } else { self.copy(d, v); }
        Ok(())
    }

    fn size_of(&mut self, t: crate::types::TypeId, off: u32) -> Result<i32, String> {
        use crate::types::Prim::*;
        match self.g.rt.ts.prim_of_type(t) {
            Some(Bool | I1 | U1) => Ok(1),
            Some(Char | I2 | U2) => Ok(2),
            Some(I4 | U4 | R4) => Ok(4),
            Some(I8 | U8 | R8 | IntPtr | UIntPtr) => Ok(8),
            None => {
                if self.g.rt.ts.ty(t).kind != TypeKind::Struct { return Ok(8); }
                self.g.rt.ts.ensure_layout(t).map_err(|e| format!("{} at IL offset {off:#x}: sizeof ({e})", self.name))?;
                Ok(self.g.rt.ts.ty(t).obj.size.get() as i32)
            }
        }
    }

    fn elem_rep(&mut self, op: OpCode, tok: Option<cildec::Token>) -> Result<Rep, String> {
        Ok(match op {
            OpCode::LdelemI1 | OpCode::StelemI1 => Rep::I1,
            OpCode::LdelemU1 => Rep::U1,
            OpCode::LdelemI2 | OpCode::StelemI2 => Rep::I2,
            OpCode::LdelemU2 => Rep::U2,
            OpCode::LdelemI4 | OpCode::LdelemU4 | OpCode::StelemI4 => Rep::I4,
            OpCode::LdelemI8 | OpCode::StelemI8 => Rep::I8,
            OpCode::LdelemI | OpCode::StelemI => Rep::N,
            OpCode::LdelemR4 | OpCode::StelemR4 => Rep::R4,
            OpCode::LdelemR8 | OpCode::StelemR8 => Rep::R8,
            OpCode::LdelemRef | OpCode::StelemRef => Rep::Ref,
            _ => {
                let (asm, args) = (self.asm, self.gargs.clone());
                let t = self.g.rt.ts.resolve_type_token(asm, tok.ok_or("missing element type")?, &args)?;
                self.rep_of_type(t)?
            }
        })
    }

    pub(super) fn fill_array_structs(&mut self, arr: usize, len: usize, t: crate::types::TypeId) -> Result<(), String> {
        let (i, e, c) = (self.tmp(1), self.tmp(1), self.tmp(1));
        self.int32(i, 0);
        let (top, end) = (self.label(), self.label());
        self.bind(top);
        self.compare(c, Compare::Lt, i, len);
        self.branch(c, false, end);
        self.new_struct(e, t)?;
        self.emit(Op::SetIndex { on: arr, key: i, src: e });
        self.binary(i, Arith::Add, i, Const::Int32(1));
        self.jump(top);
        self.bind(end);
        Ok(())
    }

    /// Returns whether control cannot continue to the next instruction.
    fn insn(&mut self, flow: &mut Flow, body: &IlBody, idx: usize) -> Result<bool, String> {
        let ins = &body.insns[idx];
        let off = ins.first_offset;
        let op = ins.instruction.opcode;
        let operand = ins.instruction.operand.clone();
        let (asm, args) = (self.asm, self.gargs.clone());
        let var = |o: &Operand| match o { Operand::Var(n) => *n as usize, _ => 0 };
        let token_type = |t: &mut Self, o: &Operand| -> Result<crate::types::TypeId, String> {
            match o {
                Operand::Type(tok) | Operand::Tok(tok) => t.g.rt.ts.resolve_type_token(asm, *tok, &args),
                _ => Err("missing type operand".into()),
            }
        };
        use OpCode::*;
        match op {
            Nop | Break | Volatile | Unaligned | Tail | Readonly | No | Constrained => {}
            Ldarg0 => self.var_load(false, 0)?,
            Ldarg1 => self.var_load(false, 1)?,
            Ldarg2 => self.var_load(false, 2)?,
            Ldarg3 => self.var_load(false, 3)?,
            LdargS | Ldarg => self.var_load(false, var(&operand))?,
            Ldloc0 => self.var_load(true, 0)?,
            Ldloc1 => self.var_load(true, 1)?,
            Ldloc2 => self.var_load(true, 2)?,
            Ldloc3 => self.var_load(true, 3)?,
            LdlocS | Ldloc => self.var_load(true, var(&operand))?,
            Stloc0 => self.var_store(true, 0)?,
            Stloc1 => self.var_store(true, 1)?,
            Stloc2 => self.var_store(true, 2)?,
            Stloc3 => self.var_store(true, 3)?,
            StlocS | Stloc => self.var_store(true, var(&operand))?,
            StargS | Starg => self.var_store(false, var(&operand))?,
            LdargaS | Ldarga => self.var_addr(false, var(&operand))?,
            LdlocaS | Ldloca => self.var_addr(true, var(&operand))?,
            Ldnull => { let d = self.push(K::O); self.constant(d, Const::Nil); }
            LdcI4M1 | LdcI40 | LdcI41 | LdcI42 | LdcI43 | LdcI44 | LdcI45 | LdcI46 | LdcI47 | LdcI48 | LdcI4S | LdcI4 => {
                let n = match (&operand, op) {
                    (Operand::I32(n), _) => *n,
                    (Operand::I8(n), _) => i32::from(*n),
                    (_, LdcI4M1) => -1,
                    (_, LdcI40) => 0,
                    (_, LdcI41) => 1,
                    (_, LdcI42) => 2,
                    (_, LdcI43) => 3,
                    (_, LdcI44) => 4,
                    (_, LdcI45) => 5,
                    (_, LdcI46) => 6,
                    (_, LdcI47) => 7,
                    _ => 8,
                };
                let d = self.push(K::I4);
                self.int32(d, n);
            }
            LdcI8 => {
                let Operand::I64(n) = operand else { return self.err(off, "bad ldc.i8") };
                let d = self.push(K::I8);
                self.constant(d, Const::Int(n));
            }
            LdcR4 => {
                let Operand::R32(n) = operand else { return self.err(off, "bad ldc.r4") };
                let d = self.push(K::R4);
                self.constant(d, Const::Float32(n));
            }
            LdcR8 => {
                let Operand::R64(n) = operand else { return self.err(off, "bad ldc.r8") };
                let d = self.push(K::R8);
                self.constant(d, Const::Num(n));
            }
            Ldstr => {
                let Operand::String(tok) = operand else { return self.err(off, "bad ldstr") };
                let s = self.g.rt.ts.universe.get(asm).user_string(tok);
                let d = self.push(K::O);
                self.constant(d, Const::text(&s));
                self.lits.insert(d, Rc::from(s.as_str()));
            }
            Dup => {
                let (s, k) = self.pop()?;
                let a = self.push(k);
                let _ = self.push(k);
                let stored = match body.insns.get(idx + 1).map(|i| (i.instruction.opcode, i.instruction.operand.clone())) {
                    Some((Stloc0, _)) => Some(0),
                    Some((Stloc1, _)) => Some(1),
                    Some((Stloc2, _)) => Some(2),
                    Some((Stloc3, _)) => Some(3),
                    Some((StlocS | Stloc, o)) => Some(var(&o)),
                    _ => None,
                };
                // The variable takes a struct of its own.
                let value = match stored { Some(i) => self.rep_of_var(true, i)?.is_struct(), None => false };
                if value { self.emit(Op::CopyValue { dst: a + 1, src: s }); } else { self.copy(a + 1, s); }
            }
            Pop => { self.pop()?; }
            Add => self.bin(Arith::Add, off)?,
            Sub => self.bin(Arith::Sub, off)?,
            Mul => self.bin(Arith::Mul, off)?,
            Div => self.signed_division(Arith::Div, off)?,
            Rem => self.signed_division(Arith::Mod, off)?,
            And => self.bin(Arith::And, off)?,
            Or => self.bin(Arith::Or, off)?,
            Xor => self.bin(Arith::Xor, off)?,
            Shl => self.shift(Arith::Shl)?,
            Shr => self.shift(Arith::Shr)?,
            ShrUn => self.shift(Arith::UShr)?,
            DivUn => self.unsigned_div(Arith::Div, Intrinsic::UnsignedDivide)?,
            RemUn => self.unsigned_div(Arith::Mod, Intrinsic::UnsignedRemainder)?,
            AddOvf => self.checked(Arith::Add, false, off)?,
            SubOvf => self.checked(Arith::Sub, false, off)?,
            MulOvf => self.checked(Arith::Mul, false, off)?,
            AddOvfUn => self.checked(Arith::Add, true, off)?,
            SubOvfUn => self.checked(Arith::Sub, true, off)?,
            MulOvfUn => self.checked(Arith::Mul, true, off)?,
            Neg => { let (s, k) = self.pop()?; let d = self.push(k); self.emit(Op::Negate { dst: d, src: s }); }
            Not => { let (s, k) = self.pop()?; let d = self.push(k); self.emit(Op::Invert { dst: d, src: s }); }
            ConvI1 | ConvI2 | ConvI4 | ConvI8 | ConvR4 | ConvR8 | ConvU4 | ConvU8 | ConvU2 | ConvU1 | ConvI | ConvU | ConvRUn => {
                self.convert_op(op)?;
            }
            ConvOvfI4 | ConvOvfI8 | ConvOvfI => {
                let (s, _) = self.pop()?;
                let (k, tag) = if op == ConvOvfI4 { (K::I4, abi::INT32) } else { (K::I8, abi::INT) };
                let d = self.push(k);
                self.convert(d, s, tag, Narrow::Check);
            }
            ConvOvfI1 | ConvOvfI2 | ConvOvfU1 | ConvOvfU2 | ConvOvfU4 | ConvOvfU8 | ConvOvfU | ConvOvfI1Un | ConvOvfI2Un
            | ConvOvfI4Un | ConvOvfI8Un | ConvOvfU1Un | ConvOvfU2Un | ConvOvfU4Un | ConvOvfU8Un | ConvOvfIUn | ConvOvfUUn => {
                self.convert_overflow(op, off)?;
            }
            Sizeof => {
                let t = token_type(self, &operand)?;
                let n = self.size_of(t, off)?;
                let d = self.push(K::I4);
                self.int32(d, n);
            }
            Ldtoken => {
                let Operand::Tok(tok) = operand else { return self.err(off, "bad ldtoken operand") };
                let h = self.g.rt.ts.resolve_handle(asm, tok, &args).map_err(|e| format!("{} at IL offset {off:#x}: ldtoken ({e})", self.name))?;
                let d = self.push(K::O);
                match h {
                    crate::types::TokenHandle::Type(t) => {
                        self.g.typeofs.insert(t);
                        if self.g.rt.ts.ty(t).kind == crate::types::TypeKind::Enum { self.g.boxes.insert(t); }
                        let name = super::tx::display_type(&self.g.rt.ts.ty(t).name);
                        self.constant(d, Const::text(&name));
                    }
                    crate::types::TokenHandle::Field(f) => {
                        self.constant(d, Const::Nil);
                        self.field_handles.insert(d, f);
                    }
                    crate::types::TokenHandle::Method(m) => {
                        let md = self.g.rt.ts.method(m);
                        let name = format!("{}::{}", self.g.rt.ts.ty(md.owner).name, md.name);
                        self.constant(d, Const::text(&name));
                    }
                }
            }
            Ceq | Clt | Cgt | CltUn | CgtUn => {
                let (cmp, un) = match op { Ceq => (Compare::Eq, false), Clt => (Compare::Lt, false), Cgt => (Compare::Gt, false), CltUn => (Compare::Lt, true), _ => (Compare::Gt, true) };
                let (r, when) = self.cond(cmp, un)?;
                let d = self.push(K::I4);
                self.bool_to_int(d, r);
                if !when { self.binary(d, Arith::Xor, d, Const::Int32(1)); }
            }
            Br | BrS => {
                let Operand::BranchTarget(t) = operand else { return self.err(off, "bad branch") };
                let l = self.target_label(flow, t, off);
                self.jump(l);
                return Ok(true);
            }
            Brtrue | BrtrueS | Brfalse | BrfalseS => {
                let Operand::BranchTarget(t) = operand else { return self.err(off, "bad branch") };
                let (s, kind) = self.pop()?;
                let l = self.target_label(flow, t, off);
                if kind == K::O {
                    self.branch_nil(s, !matches!(op, Brtrue | BrtrueS), l);
                } else {
                    self.branch(s, matches!(op, Brtrue | BrtrueS), l);
                }
            }
            Beq | BeqS | Bge | BgeS | Bgt | BgtS | Ble | BleS | Blt | BltS | BneUn | BneUnS | BgeUn | BgeUnS | BgtUn | BgtUnS
            | BleUn | BleUnS | BltUn | BltUnS => {
                let Operand::BranchTarget(t) = operand else { return self.err(off, "bad branch") };
                let (cmp, un) = match op {
                    Beq | BeqS => (Compare::Eq, false),
                    Bge | BgeS => (Compare::Ge, false),
                    Bgt | BgtS => (Compare::Gt, false),
                    Ble | BleS => (Compare::Le, false),
                    Blt | BltS => (Compare::Lt, false),
                    BneUn | BneUnS => (Compare::Ne, true),
                    BgeUn | BgeUnS => (Compare::Ge, true),
                    BgtUn | BgtUnS => (Compare::Gt, true),
                    BleUn | BleUnS => (Compare::Le, true),
                    _ => (Compare::Lt, true),
                };
                let (r, when) = self.cond(cmp, un)?;
                let l = self.target_label(flow, t, off);
                self.branch(r, when, l);
            }
            Switch => {
                let Operand::Switch(targets) = operand else { return self.err(off, "bad switch") };
                let (s, _) = self.pop()?;
                for (i, t) in targets.iter().enumerate() {
                    let (k, c) = (self.tmp(1), self.tmp(1));
                    self.int32(k, i as i32);
                    self.compare(c, Compare::Eq, s, k);
                    let l = self.target_label(flow, *t, off);
                    self.branch(c, true, l);
                }
            }
            Ret => {
                let async_body = self.in_async_body();
                if async_body && crate::async_rt::body_result(&self.sig.ret).is_some() {
                    let (s, _) = self.pop()?;
                    self.emit(Op::Return { values: Args::one(s) });
                } else if async_body {
                    self.emit(Op::Return { values: Args::none() });
                } else if self.sig.returns_value() {
                    let (s, _) = self.pop()?;
                    self.emit(Op::Return { values: Args::one(s) });
                } else {
                    self.emit(Op::Return { values: Args::none() });
                }
                return Ok(true);
            }
            Throw => {
                let (s, _) = self.pop()?;
                self.null_check(s);
                self.emit(Op::Throw { value: s, keeps_frames: false });
                return Ok(true);
            }
            Rethrow => {
                let r = flow.regions.iter().filter(|r| {
                    !r.finally() && r.clauses.iter().any(|c| c.h_off <= off && off < c.h_end)
                }).min_by_key(|r| r.end - r.start);
                let Some(r) = r else { return self.err(off, "rethrow outside a handler") };
                let exc = r.exc;
                self.emit(Op::Throw { value: exc, keeps_frames: true });
                return Ok(true);
            }
            Leave | LeaveS => {
                let Operand::BranchTarget(t) = operand else { return self.err(off, "bad leave") };
                self.stack.clear();
                let mut exited: Vec<usize> = (0..flow.regions.len())
                    .filter(|&i| flow.regions[i].contains(off) && !flow.regions[i].contains(t))
                    .collect();
                exited.sort_by_key(|&i| flow.regions[i].end - flow.regions[i].start);
                let dest = self.target_label(flow, t, u32::MAX);
                let fin_at: Vec<usize> = (0..exited.len()).filter(|&k| flow.regions[exited[k]].clauses[0].kind == HandlerKind::Finally).collect();
                let first_pops = fin_at.first().map_or(exited.len(), |&k| k + 1);
                for _ in 0..first_pops {
                    self.leave();
                }
                if fin_at.is_empty() {
                    self.jump(dest);
                } else {
                    let ids: Vec<i32> = fin_at.iter().map(|_| { let id = flow.next_cont; flow.next_cont += 1; id }).collect();
                    let stubs: Vec<Label> = fin_at.iter().map(|_| self.label()).collect();
                    for (j, &k) in fin_at.iter().enumerate() {
                        flow.regions[exited[k]].conts.push((ids[j], stubs[j]));
                    }
                    let enter = |tx: &mut Self, flow: &mut Flow, j: usize, ops: &mut Vec<Op>| {
                        let ri = exited[fin_at[j]];
                        let h = flow.regions[ri].clauses[0].h_off;
                        let body = tx.il_label(flow, h, 0);
                        ops.push(Op::Const { dst: flow.regions[ri].sel, value: Const::Int32(ids[j]) });
                        ops.push(Op::Jump { to: body });
                    };
                    let mut first = Vec::new();
                    enter(self, flow, 0, &mut first);
                    self.extend(first);
                    for j in 0..fin_at.len() {
                        let mut ops = Vec::new();
                        let pops = if j + 1 < fin_at.len() { fin_at[j + 1] - fin_at[j] } else { exited.len() - fin_at[j] - 1 };
                        if j + 1 < fin_at.len() { enter(self, flow, j + 1, &mut ops); } else { ops.push(Op::Jump { to: dest }); }
                        flow.tails.push((stubs[j], pops, ops));
                    }
                }
                return Ok(true);
            }
            Endfinally => {
                let r = flow.regions.iter().filter(|r| r.finally() && r.clauses[0].h_off <= off && off < r.clauses[0].h_end)
                    .min_by_key(|r| r.end - r.start);
                let Some(r) = r else { return self.err(off, "endfinally outside a finally") };
                let d = r.disp;
                self.jump(d);
                return Ok(true);
            }
            Endfilter => {
                let (s, _) = self.pop()?;
                let (ri, ci) = {
                    let mut found = None;
                    for (ri, r) in flow.regions.iter().enumerate() {
                        for (ci, c) in r.clauses.iter().enumerate() {
                            if let HandlerKind::Filter { filter_offset } = c.kind {
                                if filter_offset <= off && off < c.h_off { found = Some((ri, ci)); }
                            }
                        }
                    }
                    found.ok_or("endfilter outside a filter")?
                };
                let (next, h, exc) = (flow.regions[ri].tests[ci + 1], flow.regions[ri].clauses[ci].h_off, flow.regions[ri].exc);
                if flow.variant != 0 {
                    let back = flow.copies[flow.variant as usize - 1].back;
                    self.copy(flow.regions[ri].caches[ci], s);
                    self.jump(back);
                    return Ok(true);
                }
                self.branch(s, false, next);
                let s0 = self.s0;
                self.copy(s0, exc);
                let body = self.il_label(flow, h, 0);
                self.jump(body);
                return Ok(true);
            }
            Ldfld | Stfld | Ldflda | Ldsfld | Stsfld | Ldsflda => self.field_op(op, &operand, off)?,
            Newarr => {
                let t = token_type(self, &operand)?;
                let rep = self.rep_of_type(t)?;
                let (n, _) = self.pop()?;
                let (zero, neg, okn) = (self.tmp(1), self.tmp(1), self.label());
                self.int32(zero, 0);
                self.compare(neg, Compare::Lt, n, zero);
                self.branch(neg, false, okn);
                self.fail(abi::OVERFLOW);
                self.bind(okn);
                let d = self.push(K::O);
                self.last_elem = Some(t);
                if rep.is_struct() {
                    let len = self.tmp(1);
                    self.copy(len, n);
                    self.emit(Op::NewFilled { dst: d, count: len, fill: Const::Nil });
                    if let Rep::Struct(st) = rep { self.fill_array_structs(d, len, st)?; }
                } else {
                    self.emit(Op::NewFilled { dst: d, count: n, fill: Self::default_const(rep) });
                }
                self.name_array(d, t);
            }
            Ldlen => {
                let (s, _) = self.pop()?;
                self.null_check(s);
                let d = self.push(K::N);
                self.emit(Op::Length { dst: d, src: s });
                self.convert(d, d, abi::INT, Narrow::Wrap);
            }
            LdelemI1 | LdelemU1 | LdelemI2 | LdelemU2 | LdelemI4 | LdelemU4 | LdelemI8 | LdelemI | LdelemR4 | LdelemR8
            | LdelemRef | Ldelem => {
                let tok = if let Operand::Type(t) = operand { Some(t) } else { None };
                let rep = self.elem_rep(op, tok)?;
                let (i, _) = self.pop()?;
                let (a, _) = self.pop()?;
                self.null_check(a);
                let d = self.push(rep.kind());
                self.emit(Op::GetIndex { dst: d, on: a, key: i });
                if rep.is_struct() { self.emit(Op::CopyValue { dst: d, src: d }); }
            }
            StelemI | StelemI1 | StelemI2 | StelemI4 | StelemI8 | StelemR4 | StelemR8 | StelemRef | Stelem => {
                let tok = if let Operand::Type(t) = operand { Some(t) } else { None };
                let rep = self.elem_rep(op, tok)?;
                let (v, _) = self.pop()?;
                let (i, _) = self.pop()?;
                let (a, _) = self.pop()?;
                self.null_check(a);
                self.narrow(v, rep);
                if op == StelemRef { self.string_array_store_check(a, v); }
                self.emit(Op::SetIndex { on: a, key: i, src: v });
            }
            Ldelema => {
                let t = token_type(self, &operand)?;
                let rep = self.rep_of_type(t)?;
                let (i, _) = self.pop()?;
                let (a, _) = self.pop()?;
                self.null_check(a);
                let d = self.push(K::O);
                if rep.is_struct() || rep == Rep::Lib {
                    self.emit(Op::GetIndex { dst: d, on: a, key: i });
                } else {
                    self.pair(d, a, i);
                    self.elems.insert(d, rep);
                }
            }
            Box => {
                let t = token_type(self, &operand)?;
                let rep = self.rep_of_type(t)?;
                let (s, _) = self.pop()?;
                let d = self.push(K::O);
                if self.boxes_wrapped(t) {
                    self.box_wrapped(d, s, t);
                } else {
                    match rep {
                        Rep::I4 | Rep::I8 | Rep::R4 | Rep::R8 | Rep::Ref | Rep::Lib => self.copy(d, s),
                        Rep::Struct(_) => self.emit(Op::CopyValue { dst: d, src: s }),
                        Rep::Bool => self.convert(d, s, abi::BOOL, Narrow::Wrap),
                        _ => return self.err(off, format!("boxing of {:?}", rep)),
                    }
                }
            }
            UnboxAny | Unbox => {
                let t = token_type(self, &operand)?;
                let rep = self.rep_of_type(t)?;
                let (s, _) = self.pop()?;
                let d = self.push(rep.kind());
                if self.boxes_wrapped(t) && op == UnboxAny {
                    self.unbox_wrapped(d, s);
                    return Ok(false);
                }
                match rep {
                    Rep::Struct(_) => {
                        self.null_check(s);
                        if op == UnboxAny { self.emit(Op::CopyValue { dst: d, src: s }); } else { self.copy(d, s); }
                    }
                    Rep::Ref | Rep::Lib => self.copy(d, s),
                    _ if op == Unbox => return self.err(off, "unbox of a primitive"),
                    Rep::Bool => { self.null_check(s); self.unbox_primitive(d, s, abi::BOOL); self.convert(d, d, abi::INT32, Narrow::Wrap); }
                    Rep::I4 | Rep::I8 | Rep::R4 | Rep::R8 => {
                        let tag = match rep { Rep::I4 => abi::INT32, Rep::I8 => abi::INT, Rep::R4 => abi::FLOAT32, _ => abi::NUM };
                        self.null_check(s);
                        self.unbox_primitive(d, s, tag);
                        self.normalize(d, rep);
                    }
                    _ => return self.err(off, "unboxing of a small integer, native integer or enum"),
                }
            }
            Castclass | Isinst => {
                let t = token_type(self, &operand)?;
                let (s, k) = self.pop()?;
                let d = self.push(k);
                self.type_test(d, s, t, op == Castclass, off)?;
            }
            Ldftn => {
                let Operand::Method(tok) = operand else { return self.err(off, "bad ldftn") };
                let key = self.method_key(tok, off)?;
                let d = self.push(K::O);
                self.emit(Op::Closure { dst: d, function: key, captures: vec![] });
            }
            Initobj => {
                let t = token_type(self, &operand)?;
                let rep = self.rep_of_type(t)?;
                let (a, _) = self.pop()?;
                match rep {
                    Rep::Struct(st) => self.zero_struct(a, st)?,
                    Rep::Lib if super::span::is_span(super::tx::open_name(&self.g.rt.ts.ty(t).name)) => {
                        // The address of a span variable is the span itself, so it is reset in its register.
                        if let Some(&r) = self.variables.get(&a) { self.empty_span(r); }
                    }
                    Rep::Lib => {}
                    _ => {
                        let v = self.tmp(1);
                        self.default(v, rep)?;
                        self.store_through(a, v);
                    }
                }
            }
            LdindI1 | LdindU1 | LdindI2 | LdindU2 | LdindI4 | LdindU4 | LdindI8 | LdindI | LdindR4 | LdindR8 | LdindRef | Ldobj => {
                let rep = match op {
                    LdindI1 => Rep::I1, LdindU1 => Rep::U1, LdindI2 => Rep::I2, LdindU2 => Rep::U2, LdindI4 => Rep::I4,
                    LdindU4 => Rep::U4, LdindI8 => Rep::I8, LdindI => Rep::N, LdindR4 => Rep::R4, LdindR8 => Rep::R8,
                    LdindRef => Rep::Ref,
                    _ => { let t = token_type(self, &operand)?; self.rep_of_type(t)? }
                };
                let (a, ak) = self.pop()?;
                self.null_check(a);
                if ak == K::N && !rep.is_struct() && !matches!(rep, Rep::Ref | Rep::Lib) {
                    if let Some(code) = super::pointers::elem_code(rep) {
                        let p = self.tmp(3);
                        self.copy(p, a);
                        self.int32(p + 1, code);
                        self.constant(p + 2, Const::Nil);
                        let d = self.push(rep.kind());
                        self.library(d, Intrinsic::MemLoad, [p, p + 1, p + 2]);
                        return Ok(false);
                    }
                }
                let d = self.push(rep.kind());
                if rep.is_struct() { self.emit(Op::CopyValue { dst: d, src: a }); } else if rep == Rep::Lib { self.copy(d, a); } else { self.deref(d, a); }
            }
            StindRef | StindI1 | StindI2 | StindI4 | StindI8 | StindR4 | StindR8 | StindI | Stobj => {
                let rep = match op {
                    StindI1 => Rep::I1, StindI2 => Rep::I2, StindI4 => Rep::I4, StindI8 => Rep::I8, StindR4 => Rep::R4,
                    StindR8 => Rep::R8, StindI => Rep::N, StindRef => Rep::Ref,
                    _ => { let t = token_type(self, &operand)?; self.rep_of_type(t)? }
                };
                let (v, _) = self.pop()?;
                let (a, ak) = self.pop()?;
                self.null_check(a);
                if ak == K::N && !rep.is_struct() && !matches!(rep, Rep::Ref | Rep::Lib) {
                    if let Some(code) = super::pointers::elem_code(rep) {
                        let p = self.tmp(4);
                        self.copy(p, a);
                        self.int32(p + 1, code);
                        self.copy(p + 2, v);
                        self.constant(p + 3, Const::Nil);
                        let sink = self.tmp(1);
                        self.library(sink, Intrinsic::MemStore, [p, p + 1, p + 2, p + 3]);
                        return Ok(false);
                    }
                }
                match rep {
                    Rep::Struct(st) => {
                        for f in self.instance_fields(st) {
                            let (n, t) = (self.field_name(f), self.tmp(1));
                            self.get_field(t, v, &n);
                            self.set_field(a, &n, t);
                        }
                    }
                    _ => { self.narrow(v, rep); self.store_through(a, v); }
                }
            }
            Call | Callvirt | Newobj => {
                let Operand::Method(tok) = operand else { return self.err(off, "bad call") };
                let constrained = if ins.prefixes.constrained.is_some() { ins.prefixes.constrained } else { None };
                self.call_op(op, tok, constrained, off)?;
            }
            Localloc => {
                let (n, _) = self.pop()?;
                let d = self.push(K::N);
                self.mem_new(d, n, None);
            }
            Ldvirtftn => {
                let Operand::Method(tok) = operand else { return self.err(off, "bad ldvirtftn") };
                self.ldvirtftn(tok, off)?;
            }
            Calli => {
                let Operand::Sig(t) = operand else { return self.err(off, "bad calli") };
                self.calli(t, off)?;
            }
            Cpblk => {
                let (size, _) = self.pop()?;
                let (src, _) = self.pop()?;
                let (dst, _) = self.pop()?;
                let source = idx.checked_sub(2).map(|i| &body.insns[i].instruction);
                let Some(Operand::Field(tok)) = source.filter(|i| i.opcode == Ldsflda).map(|i| i.operand.clone()) else {
                    let p = self.tmp(3);
                    self.copy(p, dst);
                    self.copy(p + 1, src);
                    self.copy(p + 2, size);
                    let sink = self.tmp(1);
                    self.library(sink, Intrinsic::MemCopy, [p, p + 1, p + 2]);
                    return Ok(false);
                };
                let field = self.g.rt.ts.resolve_field_token(asm, tok, &args)?;
                let elem = self.pointer_element(body, idx, off)?;
                let rep = self.rep_of_type(elem)?;
                match super::pointers::elem_code(rep) {
                    Some(code) => {
                        let view = self.tmp(1);
                        self.mem_cast(view, dst, code);
                        self.fill_from_data(view, field, elem)?;
                    }
                    None => self.fill_from_data(dst, field, elem)?,
                }
            }
            Initblk => {
                let (size, _) = self.pop()?;
                let (value, _) = self.pop()?;
                let (dst, _) = self.pop()?;
                let p = self.tmp(3);
                self.copy(p, dst);
                self.copy(p + 1, value);
                self.copy(p + 2, size);
                let sink = self.tmp(1);
                self.library(sink, Intrinsic::MemFill, [p, p + 1, p + 2]);
            }
            Jmp | Cpobj | Mkrefany | Refanyval | Refanytype
            | Arglist | Ckfinite => return self.err(off, format!("{op:?}")),
            _ => return self.err(off, format!("{op:?}")),
        }
        Ok(false)
    }

    /// The element type of the span a block of stack memory is wrapped in further down the method.
    fn pointer_element(&mut self, body: &IlBody, idx: usize, off: u32) -> Result<crate::types::TypeId, String> {
        let (asm, args) = (self.asm, self.gargs.clone());
        for ins in body.insns.iter().skip(idx + 1).take(24) {
            let Operand::Method(tok) = ins.instruction.operand.clone() else { continue };
            let Ok(crate::types::CallTarget::Method(m)) = self.g.rt.ts.resolve_callee_in(asm, tok, &args) else { continue };
            let fw = self.fw_of(m)?;
            if super::span::is_span(&fw.owner) && fw.name == ".ctor" {
                if let Some(&t) = fw.targs.first() { return Ok(t); }
            }
        }
        self.err(off, "Cpblk into memory whose element type is not known")
    }

    fn field_op(&mut self, op: OpCode, operand: &Operand, off: u32) -> Result<(), String> {
        let Operand::Field(tok) = *operand else { return self.err(off, "bad field operand") };
        let (asm, args) = (self.asm, self.gargs.clone());
        let f = self.g.rt.ts.resolve_field_token(asm, tok, &args)?;
        let rep = self.field_rep(f)?;
        let name = self.field_name(f);
        let owner = self.g.rt.ts.field(f).owner;
        use OpCode::*;
        match op {
            Ldfld => {
                let (o, _) = self.pop()?;
                self.null_check(o);
                let d = self.push(rep.kind());
                self.get_field(d, o, &name);
                if rep.is_struct() { self.emit(Op::CopyValue { dst: d, src: d }); }
            }
            Stfld => {
                let (v, _) = self.pop()?;
                let (o, _) = self.pop()?;
                self.null_check(o);
                self.narrow(v, rep);
                self.set_field(o, &name, v);
            }
            Ldflda => {
                let (o, _) = self.pop()?;
                self.null_check(o);
                let d = self.push(K::O);
                if rep.is_struct() || rep == Rep::Lib {
                    self.get_field(d, o, &name);
                } else {
                    let k = self.tmp(1);
                    self.constant(k, Const::text(&name));
                    self.pair(d, o, k);
                }
            }
            Ldsfld | Ldsflda => {
                if self.g.rt.ts.is_framework(self.g.rt.ts.field(f).asm) && name == "System.String::Empty" {
                    let d = self.push(K::O);
                    self.constant(d, Const::text(""));
                    if op == Ldsflda { self.emit(Op::NewCell { dst: d, src: d }); }
                    return Ok(());
                }
                if self.g.rt.ts.is_framework(self.g.rt.ts.field(f).asm) && name == "System.BitConverter::IsLittleEndian" {
                    let d = self.push(if op == Ldsflda { K::O } else { K::I4 });
                    self.int32(d, 1);
                    if op == Ldsflda { self.emit(Op::NewCell { dst: d, src: d }); }
                    return Ok(());
                }
                self.ensure_cctor(owner, true)?;
                self.g.statics.insert(f);
                if self.g.rt.ts.field_has_attribute(f, "System.ThreadStaticAttribute") {
                    return self.thread_static(op, &name, rep);
                }
                if rep.is_struct() {
                    let d = self.push(rep.kind());
                    self.get_global(d, &name);
                    if op == Ldsfld { self.emit(Op::CopyValue { dst: d, src: d }); }
                } else if op == Ldsflda {
                    let d = self.push(K::O);
                    self.get_global(d, &name);
                } else {
                    let c = self.tmp(1);
                    let d = self.push(rep.kind());
                    self.get_global(c, &name);
                    self.emit(Op::GetCell { dst: d, cell: c, unset: false });
                }
            }
            _ => {
                self.ensure_cctor(owner, true)?;
                self.g.statics.insert(f);
                if self.g.rt.ts.field_has_attribute(f, "System.ThreadStaticAttribute") {
                    return self.thread_static(op, &name, rep);
                }
                let (v, _) = self.pop()?;
                self.narrow(v, rep);
                if rep.is_struct() {
                    self.set_global(&name, v);
                } else {
                    let c = self.tmp(1);
                    self.get_global(c, &name);
                    self.emit(Op::SetCell { cell: c, src: v });
                }
            }
        }
        Ok(())
    }

    pub(super) fn type_test(&mut self, dst: usize, src: usize, t: crate::types::TypeId, cast: bool, off: u32) -> Result<(), String> {
        let name = self.g.rt.ts.ty(t).name.to_string();
        if name.starts_with("System.Nullable`1<") {
            if let Some(&inner) = self.g.rt.ts.ty(t).generic_args.first() { return self.type_test(dst, src, inner, cast, off); }
        }
        let (done, no, yes) = (self.label(), self.label(), self.label());
        if name == "System.Object" {
            self.copy(dst, src);
            return Ok(());
        }
        self.copy(dst, src);
        self.branch_nil(src, true, done);
        let rep = self.rep_of_type(t)?;
        let kind = self.g.rt.ts.ty(t).kind;
        let on = |k: u8| abi::REF + 1 + u32::from(k);
        let rep_is_table = tags_need_table(&name, kind);
        let tags: Option<Vec<u32>> = if name == "System.String" {
            Some(vec![on(abi::ON_TEXT)])
        } else if matches!(super::tx::open_name(&name), "System.IComparable" | "System.IComparable`1" | "System.IEquatable`1" | "System.IConvertible" | "System.IFormattable") {
            Some(vec![on(abi::ON_TEXT), abi::INT32, abi::INT, abi::NUM, abi::FLOAT32, abi::BOOL])
        } else if matches!(rep, Rep::I4 | Rep::I8 | Rep::R4 | Rep::R8 | Rep::Bool) && !self.boxes_wrapped(t) {
            Some(vec![match rep { Rep::I4 => abi::INT32, Rep::I8 => abi::INT, Rep::R4 => abi::FLOAT32, Rep::R8 => abi::NUM, _ => abi::BOOL }])
        } else if matches!(kind, TypeKind::SzArray | TypeKind::Array { .. }) {
            Some(vec![on(abi::ON_LIST)])
        } else if kind == TypeKind::Delegate {
            Some(vec![on(abi::ON_FUNCTION), on(abi::ON_LIST)])
        } else if self.g.rt.ts.ty(t).def.is_some_and(|d| self.g.rt.ts.is_framework(d.asm)) {
            match name.as_str() {
                "System.Collections.Generic.List`1" | "System.Collections.Generic.IList`1" | "System.Collections.Generic.Stack`1" | "System.Collections.Generic.Queue`1"
                | "System.Collections.Generic.IReadOnlyList`1" | "System.Collections.IList" => Some(vec![on(abi::ON_LIST)]),
                "System.Collections.Generic.Dictionary`2" | "System.Collections.Generic.IDictionary`2" | "System.Collections.Generic.IReadOnlyDictionary`2" => Some(vec![on(abi::ON_MAP)]),
                "System.Collections.Generic.HashSet`1" | "System.Collections.Generic.ISet`1" => Some(vec![on(abi::ON_SET)]),
                "System.Collections.Generic.IEnumerable`1" | "System.Collections.IEnumerable" | "System.Collections.Generic.ICollection`1"
                | "System.Collections.Generic.IReadOnlyCollection`1" | "System.Collections.ICollection" => Some(vec![on(abi::ON_LIST), on(abi::ON_MAP), on(abi::ON_SET), on(abi::ON_ITERATOR)]),
                _ => None,
            }
        } else {
            None
        };
        if let Some(tags) = tags {
            let (tag, k, f) = (self.tmp(1), self.tmp(1), self.tmp(1));
            self.library(tag, Intrinsic::TagOf, [src]);
            for want in tags {
                self.int32(k, want as i32);
                self.compare(f, Compare::Eq, tag, k);
                self.branch(f, true, yes);
            }
            if kind == TypeKind::Interface && matches!(super::tx::open_name(&name), "System.Collections.Generic.IList`1" | "System.Collections.Generic.ICollection`1" | "System.Collections.Generic.IReadOnlyList`1" | "System.Collections.Generic.IReadOnlyCollection`1" | "System.Collections.IList" | "System.Collections.ICollection" | "System.Collections.Generic.IEnumerable`1" | "System.Collections.IEnumerable")
                || kind == TypeKind::Interface && matches!(super::tx::open_name(&name), "System.IComparable" | "System.IComparable`1" | "System.IEquatable`1" | "System.IConvertible" | "System.IFormattable") {
                let (c, flag) = (self.tmp(1), self.tmp(1));
                self.class_of(c, t);
                self.emit(Op::InstanceOf { dst: flag, src, class: c });
                self.branch(flag, true, yes);
            }
            self.jump(no);
        } else if name == "System.Enum" {
            let (tag, k, f, p, v) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(2), self.tmp(1));
            self.library(tag, Intrinsic::TagOf, [src]);
            self.int32(k, 16);
            self.compare(f, Compare::Lt, tag, k);
            self.branch(f, true, no);
            self.copy(p, src);
            self.constant(p + 1, Const::text("v"));
            self.library(v, Intrinsic::RawGet, [p, p + 1]);
            self.branch_nil(v, true, no);
            self.jump(yes);
        } else if matches!(kind, TypeKind::Class | TypeKind::Interface | TypeKind::Struct | TypeKind::Enum)
            && !matches!(rep, Rep::Char | Rep::U1 | Rep::I1 | Rep::I2 | Rep::U2 | Rep::U4 | Rep::U8 | Rep::N)
            || self.boxes_wrapped(t)
        {
            let (c, flag) = (self.tmp(1), self.tmp(1));
            self.class_of(c, t);
            self.emit(Op::InstanceOf { dst: flag, src, class: c });
            self.branch(flag, true, yes);
            self.jump(no);
        } else {
            return self.err(off, format!("type test against {name}"));
        }
        self.bind(yes);
        let elem_name = self.g.rt.ts.ty(t).element.map(|e| self.g.rt.ts.ty(e).name.to_string());
        let label = match (kind, elem_name) {
            (TypeKind::SzArray, Some(e)) => Some(Self::array_name(&e)),
            _ if matches!(super::tx::open_name(&name), "System.Collections.Generic.List`1" | "System.Collections.Generic.Stack`1" | "System.Collections.Generic.Queue`1") => Some(super::tx::open_name(&name).to_string()),
            _ => None,
        };
        if let Some(want) = label.filter(|_| rep_is_table) {
            let (n, w, c) = (self.tmp(1), self.tmp(1), self.tmp(1));
            self.library(n, Intrinsic::ClassName, [src]);
            self.branch_nil(n, true, done);
            self.constant(w, Const::text(&want));
            self.compare(c, Compare::Eq, n, w);
            self.branch(c, true, done);
            self.jump(no);
        }
        self.jump(done);
        self.bind(no);
        if cast { self.fail(INVALID_CAST); } else { self.constant(dst, Const::Nil); }
        self.bind(done);
        Ok(())
    }
}

pub(super) fn join(a: K, b: K) -> K {
    use K::*;
    match (a, b) {
        (R8, _) | (_, R8) => R8,
        (R4, _) | (_, R4) => R4,
        (I8, _) | (_, I8) => I8,
        (N, _) | (_, N) => N,
        (O, _) | (_, O) => O,
        _ => I4,
    }
}

fn tags_need_table(name: &str, kind: TypeKind) -> bool {
    kind == TypeKind::SzArray || matches!(super::tx::open_name(name), "System.Collections.Generic.List`1" | "System.Collections.Generic.Stack`1" | "System.Collections.Generic.Queue`1")
}
