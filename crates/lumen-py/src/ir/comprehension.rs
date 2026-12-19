//! Comprehensions and generator expressions: a unit of their own that takes the iterator of the
//! first generator as its one parameter.

use lumen_vm::aot_abi::dynamic::{self as abi};
use lumen_vm::ir::{Args, Op, Over, Reg, Results};

use super::function::{free_names, Fx};
use super::R;
use crate::ast::{Comprehension, Expr};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    List,
    Set,
    Dict,
    Gen,
}

impl<'c, 'a> Fx<'c, 'a> {
    /// Writes the comprehension `e` into `dst`: its first iterator is made here, the loops run in
    /// the comprehension's own unit.
    pub fn comprehension(&mut self, e: &'a Expr, gens: &'a [Comprehension], elts: &[&'a Expr], kind: Kind, dst: Reg) -> R<()> {
        let key = e as *const Expr as usize;
        let sid = self.scope_of(key)?;
        let (is_async, is_genexp) = {
            let sc = &self.src.scopes.scopes[sid];
            (sc.is_async, sc.is_genexp)
        };
        let first = self.expr(&gens[0].iter)?;
        let it = self.b.reg();
        if gens[0].is_async {
            self.b.emit(Op::IterateAsync { dst: it, src: first });
        } else {
            self.b.emit(Op::Iterate { dst: it, src: first, over: Over::Default });
        }
        let id = {
            let src = self.src;
            let module = self.module.clone();
            let library = self.library;
            let name = match kind {
                Kind::List => "<listcomp>",
                Kind::Set => "<setcomp>",
                Kind::Dict => "<dictcomp>",
                Kind::Gen => "<genexpr>",
            };
            let params = src.scopes.scopes[sid].params.clone();
            let function = {
                let mut unit = Fx::new(&mut *self.cx, src, sid, name, params.len(), module, library);
                unit.at(e.pos);
                unit.shape[0] = params.len() as u32;
                unit.prologue(&params, None, false, false)?;
                let container = match kind {
                    Kind::List => {
                        let c = unit.b.reg();
                        unit.b.emit(Op::New { dst: c, kind: abi::LIST, items: vec![] });
                        Some(c)
                    }
                    Kind::Set => {
                        let c = unit.b.reg();
                        unit.b.emit(Op::New { dst: c, kind: abi::SET, items: vec![] });
                        Some(c)
                    }
                    Kind::Dict => {
                        let c = unit.b.reg();
                        unit.b.emit(Op::New { dst: c, kind: abi::MAP, items: vec![] });
                        Some(c)
                    }
                    Kind::Gen => None,
                };
                unit.generators(gens, 0, Some(0), elts, kind, container)?;
                if let Some(c) = container {
                    unit.b.ret(Args::one(c));
                }
                unit.finish()?
            };
            self.cx.add(function)
        };
        let free = free_names(&self.src.scopes.scopes[sid]);
        let f = self.b.reg();
        self.closure(f, id, &free, Vec::new())?;
        self.b.call(dst, f, [it]);
        if is_async && !is_genexp {
            self.b.emit(Op::Await { dst, src: dst });
        }
        Ok(())
    }

    /// The loops of the generators from `index` on; `it` is the iterator of this generator when it
    /// is already made.
    fn generators(
        &mut self,
        gens: &'a [Comprehension],
        index: usize,
        it: Option<Reg>,
        elts: &[&'a Expr],
        kind: Kind,
        container: Option<Reg>,
    ) -> R<()> {
        let g = &gens[index];
        self.at(g.iter.pos);
        let it = match it {
            Some(r) => r,
            None => {
                let v = self.expr(&g.iter)?;
                let it = self.b.reg();
                if g.is_async {
                    self.b.emit(Op::IterateAsync { dst: it, src: v });
                } else {
                    self.b.emit(Op::Iterate { dst: it, src: v, over: Over::Default });
                }
                it
            }
        };
        let top = self.b.here();
        let item = self.b.reg();
        let has = self.b.reg();
        if g.is_async {
            self.b.emit(Op::NextAsync { dst: item, iterator: it, has });
        } else {
            self.b.emit(Op::Next { dst: item, iterator: it, has });
        }
        let end = self.b.label();
        self.b.branch(has, false, end);
        self.store_target(&g.target, item)?;
        for cond in &g.ifs {
            let c = self.cond(cond)?;
            self.b.branch(c, false, top);
        }
        if index + 1 < gens.len() {
            self.generators(gens, index + 1, None, elts, kind, container)?;
        } else {
            self.element(elts, kind, container)?;
        }
        self.b.jump(top);
        self.b.bind(end);
        Ok(())
    }

    fn element(&mut self, elts: &[&'a Expr], kind: Kind, container: Option<Reg>) -> R<()> {
        match kind {
            Kind::List | Kind::Set => {
                let v = self.expr(elts[0])?;
                let c = container.unwrap_or(0);
                self.b.emit(Op::Append { to: c, items: Args::one(v) });
            }
            Kind::Dict => {
                let k = self.expr(elts[0])?;
                let v = self.expr(elts[1])?;
                let c = container.unwrap_or(0);
                self.b.emit(Op::SetIndex { on: c, key: k, src: v });
            }
            Kind::Gen => {
                let v = self.expr(elts[0])?;
                self.b.emit(Op::Yield { values: Args::one(v), results: Results::NONE });
            }
        }
        Ok(())
    }
}
