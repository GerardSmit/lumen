//! Exception regions in the translator (`docs/languages/csharp.md`, "Exceptions").
//!
//! Every distinct protected range of the method is one *region*: a `PushHandler` at the first
//! instruction of its `try` block names the region's stub, a single `EH_ENTER` placed after the
//! body or beside a distant branch. The exception lands in the region's own register. The stub decides which
//! clause runs (see `exceptions.rs`) and continues at its handler. `leave` pops the handlers of
//! the regions it exits and runs their finally blocks in order: each finally has a continuation
//! register. A normal `leave` saves an I4 continuation index. The unwinder saves an I8
//! handler and clause instead, so even the first handler (0, 0) keeps unwinding.
//! Filters are translated into protos of their own that take the method's arguments, locals and pins
//! (copied from the frame when the filter runs) and the exception.

use cildec::HandlerKind;

use super::*;
use crate::exceptions::{EhClause, EhKind, EhRegion, EhTables};
use crate::types::TypeId;

pub(super) enum CKind {
    Catch(TypeId),
    Filter,
    Finally,
    Fault,
}

pub(super) struct ClauseInfo {
    pub kind: CKind,
    pub h_start: usize,
    pub h_end: usize,
    pub f_start: Option<usize>,
    pub cont_reg: u8,
    pub fin_id: usize,
}

pub(super) struct RegionInfo {
    pub try_start: usize,
    pub try_end: usize,
    pub exc_reg: u8,
    pub clauses: Vec<ClauseInfo>,
    pub stub_pc: usize,
    pub after_push: usize,
}

#[derive(Default)]
pub(super) struct Eh {
    pub regions: Vec<RegionInfo>,
    pub conts: Vec<Vec<usize>>,
    // The final step of a leave can share a target. Preserve whether it
    // resumes inside an already active try at that exact instruction.
    landings: HashMap<(usize, usize, Option<usize>), usize>,
    pub pushes: Vec<(Label, usize)>,
    pub cur: usize,
    nregs: usize,
}

impl Eh {
    pub(super) fn reg_count(&self) -> usize {
        self.nregs
    }

    pub(super) fn analyze(rt: &mut Runtime, asm: AsmId, body: &IlBody, args: &GenericArgs, first_reg: usize) -> Result<Eh> {
        let n = body.insns.len();
        let idx = |off: u32| -> Result<usize> {
            if off >= body.code_size {
                Ok(n)
            } else {
                body.index_of.get(&off).copied().ok_or_else(|| "exception clause offset is in the middle of an instruction".to_string())
            }
        };
        let mut regions: Vec<RegionInfo> = Vec::new();
        for h in &body.handlers {
            let (ts, te) = (idx(h.try_offset)?, idx(h.try_end())?);
            let (hs, he) = (idx(h.handler_offset)?, idx(h.handler_end())?);
            let pos = match regions.iter().position(|r| r.try_start == ts && r.try_end == te) {
                Some(p) => p,
                None => {
                    regions.push(RegionInfo { try_start: ts, try_end: te, exc_reg: 0, clauses: Vec::new(), stub_pc: 0, after_push: 0 });
                    regions.len() - 1
                }
            };
            let (kind, f_start) = match h.kind {
                HandlerKind::Catch(tok) => {
                    let ty = rt.ts.resolve_type_token(asm, tok, args)?;
                    // The exception table stores a concrete type and cannot
                    // perform dictionary lookups during unwinding.
                    if rt.ts.contains_canon(ty) {
                        return Err(NEEDS_EXACT.into());
                    }
                    (CKind::Catch(ty), None)
                }
                HandlerKind::Filter { filter_offset } => (CKind::Filter, Some(idx(filter_offset)?)),
                HandlerKind::Finally => (CKind::Finally, None),
                HandlerKind::Fault => (CKind::Fault, None),
            };
            regions[pos].clauses.push(ClauseInfo { kind, h_start: hs, h_end: he, f_start, cont_reg: 0, fin_id: 0 });
        }
        regions.sort_by_key(|r| (r.try_start, std::cmp::Reverse(r.try_end)));
        let mut reg = first_reg;
        for r in &mut regions {
            r.exc_reg = u8::try_from(reg).map_err(|_| "frame too large")?;
            reg += 1;
        }
        let mut nfin = 0;
        for r in &mut regions {
            for c in &mut r.clauses {
                if matches!(c.kind, CKind::Finally | CKind::Fault) {
                    c.cont_reg = u8::try_from(reg).map_err(|_| "frame too large")?;
                    c.fin_id = nfin;
                    nfin += 1;
                    reg += 1;
                }
            }
        }
        Ok(Eh { regions, conts: vec![Vec::new(); nfin], nregs: reg - first_reg, ..Eh::default() })
    }

    /// Instruction ranges `[start, end)` of filter code (between the end of the `try` block's
    /// handlers' predecessor and the handler of a filter clause).
    pub(super) fn filter_ranges(&self) -> Vec<(usize, usize)> {
        let mut v = Vec::new();
        for r in &self.regions {
            for c in &r.clauses {
                if let Some(f) = c.f_start {
                    v.push((f, c.h_start));
                }
            }
        }
        v
    }

    pub(super) fn in_filter(&self, i: usize) -> bool {
        self.regions.iter().flat_map(|r| &r.clauses).any(|c| c.f_start.is_some_and(|f| f <= i && i < c.h_start))
    }

    /// The clause start labels and the stack depth each starts with.
    pub(super) fn entry_states(&self) -> Vec<(usize, Vec<Kind>)> {
        let mut v = Vec::new();
        for r in &self.regions {
            for c in &r.clauses {
                match c.kind {
                    CKind::Catch(_) => v.push((c.h_start, vec![Kind::Ref])),
                    CKind::Filter => {
                        v.push((c.h_start, vec![Kind::Ref]));
                        if let Some(f) = c.f_start {
                            v.push((f, vec![Kind::Ref]));
                        }
                    }
                    CKind::Finally | CKind::Fault => v.push((c.h_start, Vec::new())),
                }
            }
        }
        v
    }
}

impl Translator<'_> {
    /// `PushHandler` of every region whose `try` block starts at instruction `i`, outermost first.
    pub(super) fn emit_pushes(&mut self, i: usize) -> Result<()> {
        let mut any = false;
        for ri in 0..self.eh.regions.len() {
            if self.eh.regions[ri].try_start == i {
                let reg = self.eh.regions[ri].exc_reg;
                let l = self.b.jump(Op::PushHandler, reg);
                if self.far_branches {
                    // The unwinder looks up the region by the actual catch
                    // PC. Keep the stub itself beside PushHandler and skip
                    // over it on normal entry, without a distant jump.
                    let skip = self.b.jump(Op::Jump, 0);
                    self.b.here(l).map_err(|e| e.to_string())?;
                    self.emit_stub(ri);
                    self.b.here(skip).map_err(|e| e.to_string())?;
                } else {
                    self.eh.pushes.push((l, ri));
                }
                self.eh.regions[ri].after_push = self.b.pc();
                any = true;
            }
        }
        if any {
            self.last_def = None;
        }
        Ok(())
    }

    /// Skip the handlers already active on a branch back to the start of
    /// a protected range. Return the innermost region shared by both PCs.
    pub(super) fn reentered_region(&self, from: usize, target: usize) -> Option<usize> {
        (0..self.eh.regions.len()).rev().find(|&ri| {
            let r = &self.eh.regions[ri];
            r.try_start == target && r.try_start <= from && from < r.try_end
        })
    }

    pub(super) fn leave(&mut self, i: usize, target: usize) -> Result<()> {
        self.stack.clear();
        let mut exits: Vec<usize> = (0..self.eh.regions.len())
            .filter(|&ri| {
                let r = &self.eh.regions[ri];
                r.try_start <= i && i < r.try_end && !(r.try_start <= target && target < r.try_end)
            })
            .collect();
        exits.sort_by_key(|&ri| {
            let r = &self.eh.regions[ri];
            r.try_end - r.try_start
        });
        let n = exits.len();
        for (index, ri) in exits.into_iter().enumerate() {
            self.b.abc(Op::PopHandler, 0, 0, 0);
            let fin = self.eh.regions[ri]
                .clauses
                .iter()
                .find(|c| matches!(c.kind, CKind::Finally))
                .map(|c| (c.cont_reg, c.fin_id, c.h_start));
            if let Some((cont_reg, fin_id, h_start)) = fin {
                let next = self.eh.conts[fin_id].len();
                // Several returns often lower to the same destination.
                // Only share the last jump, never the intervening pops
                // or finally calls. Since the destination lies outside
                // this try, all leaves agree on its backedge poll.
                let k = if index + 1 == n && !self.rt.debug.attached() {
                    let key = (fin_id, target, self.reentered_region(i, target));
                    *self.eh.landings.entry(key).or_insert(next)
                } else {
                    next
                };
                self.load_number(cont_reg, Value::i4(k as i32));
                self.branch_to(h_start, h_start <= i)?;
                self.last_def = None;
                if k != next {
                    self.reachable = false;
                    return Ok(());
                }
                self.eh.conts[fin_id].push(self.b.pc());
            }
        }
        self.jump(i, target)?;
        self.last_def = None;
        self.reachable = false;
        Ok(())
    }

    pub(super) fn endfinally(&mut self, i: usize) -> Result<()> {
        let (exc_reg, cont_reg, fin_id, try_end) = self
            .eh
            .regions
            .iter()
            .flat_map(|r| r.clauses.iter().map(move |c| (r, c)))
            .filter(|(_, c)| matches!(c.kind, CKind::Finally | CKind::Fault) && c.h_start <= i && i < c.h_end)
            .min_by_key(|(_, c)| c.h_end - c.h_start)
            .map(|(r, c)| (r.exc_reg, c.cont_reg, c.fin_id, r.try_end))
            .ok_or("endfinally outside a finally or fault block")?;
        // Only expose edges after translating every leave. Cap code
        // growth at two compares plus the zero/nonzero branch. Faults,
        // early handlers and larger switches retain the complete table.
        let count = self.eh.conts[fin_id].len();
        let split = try_end <= i && (1..=4).contains(&count) && !self.far_branches;
        self.b.ext(extops::ENDFINALLY, cont_reg, exc_reg, if split { count as u8 } else { 0 });
        self.b.aux(fin_id as u32);
        if split {
            // The tag guard above handles unwinding first. Normal leave
            // clears the evaluation stack, so slot zero is free scratch.
            for k in (2..count).rev() {
                let key = self.slot(0)?;
                self.load_number(key, Value::i4(k as i32));
                let branch = self.b.cmp_jump(Op::JumpIfEq, cont_reg, key, false);
                self.patch_branch(branch, self.eh.conts[fin_id][k])?;
            }
            let first = self.eh.conts[fin_id][0];
            if let Some(&second) = self.eh.conts[fin_id].get(1) {
                let nonzero = self.b.jump(Op::JumpIf, cont_reg);
                self.patch_branch(nonzero, second)?;
            }
            // This rejoins a leave immediately after its jump to the
            // handler. Any loop poll belongs to the leave's own branch.
            let resume = self.b.jump(Op::Jump, 0);
            self.patch_branch(resume, first)?;
        }
        self.last_def = None;
        self.stack.clear();
        self.reachable = false;
        Ok(())
    }

    pub(super) fn endfilter(&mut self) -> Result<()> {
        let (e, r) = self.pop()?;
        if e.kind != Kind::I4 {
            return Err(format!("endfilter of {:?}", e.kind));
        }
        self.b.ext(extops::ENDFILTER, 0, 0, 0);
        self.b.aux(self.s as u32);
        self.b.abc(Op::Return, r, 2, 0);
        self.last_def = None;
        self.stack.clear();
        self.reachable = false;
        Ok(())
    }

    pub(super) fn throw(&mut self) -> Result<()> {
        let (_e, r) = self.pop()?;
        self.b.ext(extops::THROW, r, 0, 0);
        self.b.abc(Op::Return, 0, 1, 0);
        self.last_def = None;
        self.stack.clear();
        self.reachable = false;
        Ok(())
    }

    pub(super) fn rethrow(&mut self, i: usize) -> Result<()> {
        let region = self
            .eh
            .regions
            .iter()
            .filter(|r| r.clauses.iter().any(|c| matches!(c.kind, CKind::Catch(_) | CKind::Filter) && c.h_start <= i && i < c.h_end))
            .min_by_key(|r| r.try_end - r.try_start)
            .ok_or("rethrow outside a catch block")?;
        let reg = region.exc_reg;
        self.b.ext(extops::RETHROW, reg, 0, 0);
        self.b.abc(Op::Return, 0, 1, 0);
        self.last_def = None;
        self.stack.clear();
        self.reachable = false;
        Ok(())
    }

    fn emit_stub(&mut self, ri: usize) {
        self.eh.regions[ri].stub_pc = self.b.pc();
        self.frame_trim();
        let reg = self.eh.regions[ri].exc_reg;
        self.b.ext(extops::EH_ENTER, reg, 0, 0);
        self.b.aux(ri as u32);
        self.b.abc(Op::Return, 0, 1, 0);
    }

    /// Finish the `PushHandler` targets that were not emitted at try entry.
    pub(super) fn emit_stubs(&mut self) -> Result<()> {
        for ri in 0..self.eh.regions.len() {
            if self.eh.regions[ri].stub_pc == 0 {
                self.emit_stub(ri);
            }
        }
        for (l, ri) in std::mem::take(&mut self.eh.pushes) {
            let pc = self.eh.regions[ri].stub_pc;
            self.patch_branch(l, pc)?;
        }
        Ok(())
    }

    pub(super) fn eh_tables(&mut self, filters: Vec<Value>) -> EhTables {
        let mut filters = filters.into_iter();
        let nregs = self.s;
        let stack_reg = self.s as u8;
        let mut regions = Vec::new();
        for r in &self.eh.regions {
            let mut clauses = Vec::new();
            for c in &r.clauses {
                let kind = match c.kind {
                    CKind::Catch(t) => EhKind::Catch(t),
                    CKind::Filter => EhKind::Filter { func: filters.next().unwrap_or_default(), nregs },
                    CKind::Finally => EhKind::Finally,
                    CKind::Fault => EhKind::Fault,
                };
                clauses.push(EhClause { kind, entry_pc: self.pc_of[c.h_start], finally: c.fin_id, cont_reg: c.cont_reg });
            }
            regions.push(EhRegion { stub_pc: r.stub_pc, exc_reg: r.exc_reg, stack_reg, clauses });
        }
        EhTables { regions, conts: std::mem::take(&mut self.eh.conts), ..EhTables::default() }
    }
}
