//! `match` statements. A pattern tests a subject register and jumps to `fail` when it does not
//! match; on success it binds the names it captures and falls through.

use lumen_vm::aot_abi::dynamic::{self as abi};
use lumen_vm::ir::{Args, Compare, Const, Label, Op, Reg};

use super::function::Fx;
use super::{fail, R};
use crate::ast::{Expr, MatchCase, Pattern};
use crate::compile::const_value;

impl<'c, 'a> Fx<'c, 'a> {
    pub fn match_stmt(&mut self, subject: &'a Expr, cases: &'a [MatchCase]) -> R<()> {
        let subj = self.expr(subject)?;
        let end = self.b.label();
        for case in cases {
            let next = self.b.label();
            self.pattern(&case.pattern, subj, next)?;
            if let Some(g) = &case.guard {
                let c = self.cond(g)?;
                self.b.branch(c, false, next);
            }
            self.stmts(&case.body)?;
            self.b.jump(end);
            self.b.bind(next);
        }
        self.b.bind(end);
        Ok(())
    }

    /// Jumps to `to` when the Python truth of `v` is `when`.
    fn truth_branch(&mut self, v: Reg, when: bool, to: Label) {
        let t = self.b.reg();
        self.b.emit(Op::Truth { dst: t, src: v, negate: false });
        self.b.branch(t, when, to);
    }

    /// Matches the value in `subj` against `p`.
    fn pattern(&mut self, p: &'a Pattern, subj: Reg, fail_to: Label) -> R<()> {
        match p {
            Pattern::MatchValue(e) => {
                let v = self.expr(e)?;
                let eq = self.b.reg();
                self.b.compare(eq, Compare::Eq, subj, v);
                self.truth_branch(eq, false, fail_to);
            }
            Pattern::MatchSingleton(c) => {
                let v = self.b.reg();
                self.value_to(&const_value(c), v, 0)?;
                let same = self.b.reg();
                self.b.compare(same, Compare::Same, subj, v);
                self.b.branch(same, false, fail_to);
            }
            Pattern::MatchAs { pattern: None, name } => {
                if let Some(n) = name {
                    self.name_store(n, subj)?;
                }
            }
            Pattern::MatchAs { pattern: Some(inner), name } => {
                self.pattern(inner, subj, fail_to)?;
                if let Some(n) = name {
                    self.name_store(n, subj)?;
                }
            }
            Pattern::MatchOr(alts) => {
                let ok = self.b.label();
                let last = alts.len().saturating_sub(1);
                for (i, alt) in alts.iter().enumerate() {
                    if i < last {
                        let next = self.b.label();
                        self.pattern(alt, subj, next)?;
                        self.b.jump(ok);
                        self.b.bind(next);
                    } else {
                        self.pattern(alt, subj, fail_to)?;
                    }
                }
                self.b.bind(ok);
            }
            Pattern::MatchSequence(pats) => self.sequence(pats, subj, fail_to)?,
            Pattern::MatchMapping { keys, patterns, rest } => {
                let is_map = self.helper("__match_map", vec![subj]);
                self.truth_branch(is_map, false, fail_to);
                let key_regs = keys.iter().map(|k| self.expr(k)).collect::<R<Vec<Reg>>>()?;
                let keys_tuple = self.b.reg();
                self.b.emit(Op::New { dst: keys_tuple, kind: abi::TUPLE, items: key_regs });
                let values = self.helper("__match_keys", vec![subj, keys_tuple]);
                let nil = self.b.reg();
                self.b.constant(nil, Const::Nil);
                let missing = self.b.reg();
                self.b.compare(missing, Compare::Same, values, nil);
                self.b.branch(missing, true, fail_to);
                for (i, sp) in patterns.iter().enumerate() {
                    let item = self.b.reg();
                    let idx = self.b.reg();
                    self.b.constant(idx, Const::Int(i as i64));
                    self.b.emit(Op::GetIndex { dst: item, on: values, key: idx });
                    self.pattern(sp, item, fail_to)?;
                }
                if let Some(r) = rest {
                    let rest_value = self.helper("__match_rest", vec![subj, keys_tuple]);
                    self.name_store(r, rest_value)?;
                }
            }
            Pattern::MatchClass { cls, patterns, kwd_attrs, kwd_patterns } => {
                let class = self.expr(cls)?;
                let name_regs = kwd_attrs
                    .iter()
                    .map(|k| {
                        let r = self.b.reg();
                        self.b.constant(r, Const::text(k));
                        r
                    })
                    .collect::<Vec<Reg>>();
                let names = self.b.reg();
                self.b.emit(Op::New { dst: names, kind: abi::TUPLE, items: name_regs });
                let npos = self.b.reg();
                self.b.constant(npos, Const::Int(patterns.len() as i64));
                let nkw = self.b.reg();
                self.b.constant(nkw, Const::Int(kwd_attrs.len() as i64));
                let attrs = self.helper("__match_class", vec![subj, class, names, npos, nkw]);
                let nil = self.b.reg();
                self.b.constant(nil, Const::Nil);
                let missing = self.b.reg();
                self.b.compare(missing, Compare::Same, attrs, nil);
                self.b.branch(missing, true, fail_to);
                for (i, sp) in patterns.iter().chain(kwd_patterns.iter()).enumerate() {
                    let item = self.b.reg();
                    let idx = self.b.reg();
                    self.b.constant(idx, Const::Int(i as i64));
                    self.b.emit(Op::GetIndex { dst: item, on: attrs, key: idx });
                    self.pattern(sp, item, fail_to)?;
                }
            }
            Pattern::MatchStar(_) => return fail(0, "a star pattern is only allowed in a sequence"),
        }
        Ok(())
    }

    fn sequence(&mut self, pats: &'a [Pattern], subj: Reg, fail_to: Label) -> R<()> {
        let is_seq = self.helper("__match_seq", vec![subj]);
        self.truth_branch(is_seq, false, fail_to);
        let star = pats.iter().position(|p| matches!(p, Pattern::MatchStar(_)));
        let fixed = pats.len() - usize::from(star.is_some());
        let len = self.b.reg();
        self.b.emit(Op::Length { dst: len, src: subj });
        let want = self.b.reg();
        self.b.constant(want, Const::Int(fixed as i64));
        let fits = self.b.reg();
        self.b.compare(fits, if star.is_some() { Compare::Ge } else { Compare::Eq }, len, want);
        self.b.branch(fits, false, fail_to);
        for (i, sp) in pats.iter().enumerate() {
            match star {
                Some(si) if i == si => {
                    if let Pattern::MatchStar(Some(name)) = sp {
                        let after = pats.len() - si - 1;
                        let before = self.b.reg();
                        self.b.constant(before, Const::Int(si as i64));
                        let after_reg = self.b.reg();
                        self.b.constant(after_reg, Const::Int(after as i64));
                        let stop = self.b.reg();
                        self.b.binary(stop, lumen_vm::ir::Arith::Sub, len, lumen_vm::ir::Operand::Reg(after_reg));
                        let nil = self.b.reg();
                        self.b.constant(nil, Const::Nil);
                        let slice = self.b.reg();
                        self.b.emit(Op::GetSlice { dst: slice, on: subj, range: [before, stop, nil] });
                        let list = self.b.reg();
                        self.b.library(list, lumen_vm::aot_abi::dynamic::Intrinsic::ListFrom, Args::one(slice));
                        self.name_store(name, list)?;
                    }
                }
                Some(si) if i > si => {
                    let item = self.b.reg();
                    let idx = self.b.reg();
                    self.b.constant(idx, Const::Int(i as i64 - pats.len() as i64));
                    self.b.emit(Op::GetIndex { dst: item, on: subj, key: idx });
                    self.pattern(sp, item, fail_to)?;
                }
                _ => {
                    let item = self.b.reg();
                    let idx = self.b.reg();
                    self.b.constant(idx, Const::Int(i as i64));
                    self.b.emit(Op::GetIndex { dst: item, on: subj, key: idx });
                    self.pattern(sp, item, fail_to)?;
                }
            }
        }
        Ok(())
    }
}
