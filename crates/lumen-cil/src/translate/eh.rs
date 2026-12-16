//! Exception regions in the translator (`docs/languages/csharp.md`, "Exceptions").
//!
//! Every distinct protected range of the method is one *region*: a `PushHandler` at the first
//! instruction of its `try` block names the region's stub, a single `EH_ENTER` placed after the
//! method body, and the exception lands in the region's own register. The stub decides which
//! clause runs (see `exceptions.rs`) and continues at its handler. `leave` pops the handlers of
//! the regions it exits and runs their finally blocks in order: each finally has a continuation
//! register, `leave` stores the index of the code to resume at, and `endfinally` jumps through the
//! finally's continuation table (index -1: the finally ran for an exception, unwinding goes on).
//! Filters are translated into protos of their own that take the method's arguments and locals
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
        Ok(Eh { regions, conts: vec![Vec::new(); nfin], pushes: Vec::new(), cur: 0, nregs: reg - first_reg })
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
                self.eh.pushes.push((l, ri));
                self.eh.regions[ri].after_push = self.b.pc();
                any = true;
            }
        }
        if any {
            self.last_def = None;
        }
        Ok(())
    }

    /// The last region whose PushHandler a branch from rom to 	arget must skip: the ones
    /// whose 	ry block starts at 	arget and holds rom are already pushed.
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
        for ri in exits {
            self.b.abc(Op::PopHandler, 0, 0, 0);
            let fin = self.eh.regions[ri]
                .clauses
                .iter()
                .find(|c| matches!(c.kind, CKind::Finally))
                .map(|c| (c.cont_reg, c.fin_id, c.h_start));
            if let Some((cont_reg, fin_id, h_start)) = fin {
                let k = self.eh.conts[fin_id].len() as i32;
                self.load_number(cont_reg, Value::i4(k));
                let l = self.b.jump(if h_start <= i { Op::JumpBack } else { Op::Jump }, 0);
                self.jump_to_index(l, h_start)?;
                self.last_def = None;
                let at = self.b.pc();
                self.eh.conts[fin_id].push(at);
            }
        }
        self.jump(i, target)?;
        self.last_def = None;
        self.reachable = false;
        Ok(())
    }

    pub(super) fn endfinally(&mut self, i: usize) -> Result<()> {
        let (exc_reg, cont_reg, fin_id) = self
            .eh
            .regions
            .iter()
            .flat_map(|r| r.clauses.iter().map(move |c| (r, c)))
            .filter(|(_, c)| matches!(c.kind, CKind::Finally | CKind::Fault) && c.h_start <= i && i < c.h_end)
            .min_by_key(|(_, c)| c.h_end - c.h_start)
            .map(|(r, c)| (r.exc_reg, c.cont_reg, c.fin_id))
            .ok_or("endfinally outside a finally or fault block")?;
        self.b.ext(extops::ENDFINALLY, cont_reg, exc_reg, 0);
        self.b.aux(fin_id as u32);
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

    /// The stubs after the body, the `PushHandler` targets, and the tables the runtime reads.
    pub(super) fn emit_stubs(&mut self) -> Result<()> {
        for ri in 0..self.eh.regions.len() {
            let pc = self.b.pc();
            self.eh.regions[ri].stub_pc = pc;
            self.frame_trim();
            let reg = self.eh.regions[ri].exc_reg;
            self.b.ext(extops::EH_ENTER, reg, 0, 0);
            self.b.aux(ri as u32);
            self.b.abc(Op::Return, 0, 1, 0);
        }
        for (l, ri) in std::mem::take(&mut self.eh.pushes) {
            let pc = self.eh.regions[ri].stub_pc;
            self.b.patch(l, pc).map_err(|e| e.to_string())?;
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
        EhTables { regions, conts: std::mem::take(&mut self.eh.conts) }
    }
}
