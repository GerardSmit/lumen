//! Classes and private members.

use lumen_vm::ir::{Const, Members, Op, Private};

use super::function::{Func, R};
use super::stmt::Lv;
use crate::ast::*;

impl<'a> Func<'a> {
    pub(crate) fn class(&mut self, c: &ClassDecl) -> R<()> {
        self.line(c.line);
        let hidden = self.b.reg();
        let (dst, store) = match &c.target {
            ClassTarget::Local(id) => {
                let r = self.b.reg();
                self.activate(*id, r);
                if self.cell[*id as usize] {
                    (self.b.reg(), Some(Lv::Cell(r)))
                } else {
                    (r, None)
                }
            }
            ClassTarget::Assign(e) => {
                let lv = self.lvalue(e, false)?;
                (self.b.reg(), Some(lv))
            }
        };
        let mark = self.b.mark();
        let sup = match &c.extends {
            Some(e) => Some(self.expr(e)?),
            None => None,
        };
        let text = |name: &str| Const::Text(name.as_bytes().to_vec());
        let members = Members {
            fields: c.fields.iter().filter(|f| f.public).map(|f| text(&f.name)).collect(),
            methods: c.methods.iter().filter(|m| m.public).map(|m| text(&m.name)).collect(),
            private_fields: c.fields.iter().filter(|f| !f.public).count(),
            private_methods: c.methods.iter().filter(|m| !m.public).count(),
            open: c.open,
        };
        self.b.emit(Op::NewClass { dst, name: text(&c.name), bases: sup.into_iter().collect(), members: Some(Box::new(members)) });
        let class = self.unit.classes;
        self.unit.classes += 1;
        self.unit.within.push(class);
        self.init(c.hidden, hidden, dst);
        if let (ClassTarget::Local(_), Some(Lv::Cell(r))) = (&c.target, &store) {
            self.b.emit(Op::NewCell { dst: *r, src: dst });
        }
        let mut private = 0u32;
        for m in &c.methods {
            let t = self.b.reg();
            self.closure(&m.func, &m.name, t, m.func.line, None)?;
            if m.public {
                let key = self.b.reg();
                self.b.constant(key, text(&m.name));
                self.b.emit(Op::Define { on: dst, key, src: t, enumerable: true });
            } else {
                let member = Private { class, index: private, shared: true };
                self.b.emit(Op::SetPrivate { on: dst, class: dst, member, src: t });
                private += 1;
            }
        }
        self.unit.within.pop();
        if let (ClassTarget::Assign(_), Some(lv)) = (&c.target, &store) {
            self.store(lv, dst);
        }
        self.b.release(mark);
        Ok(())
    }

    /// The class and the member of a resolved private access.
    pub(crate) fn private_target<'e>(&self, r: &'e PrivateRef, line: u32) -> R<(&'e Expr, Private)> {
        let level = r.res.get().and_then(|res| Some((res, *self.unit.within.get(res.level as usize)?)));
        let Some((res, class)) = level else {
            return self.fail(line, "Attempt to access undefined private field");
        };
        Ok((&r.classes[res.level as usize], Private { class, index: u32::from(res.index), shared: res.is_static }))
    }
}
