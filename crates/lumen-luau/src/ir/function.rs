//! One function: its registers, variables and scopes, and the walk over its body.

use std::rc::Rc;

use lumen_vm::aot_abi::dynamic as abi;
use lumen_vm::ir::{Args, Builder, Captured, Const, FuncId, Label, Local, Op, Reg};

use super::Unit;
use crate::ast::{FuncBody, LocalId};
use crate::runtime::Runtime;

pub(crate) type R<T> = Result<T, String>;

pub(crate) struct Func<'a> {
    pub(crate) b: Builder,
    pub(crate) body: &'a FuncBody,
    pub(crate) unit: &'a mut Unit,
    /// The register of each local, once it is declared.
    pub(crate) reg: Vec<Option<Reg>>,
    /// Locals that closures share and that are assigned: they live in a cell.
    pub(crate) cell: Vec<bool>,
    /// Upvalues that hold a cell, by index.
    pub(crate) up_cell: Vec<bool>,
    /// The `(break, continue)` labels of the enclosing loops.
    pub(crate) loops: Vec<(Label, Label)>,
    /// The labels of the enclosing blocks, innermost last.
    pub(crate) labels: Vec<(Rc<str>, Label)>,
    /// Debug entries (in `Function::locals`) of the locals in scope, innermost last.
    pub(crate) scope: Vec<usize>,
    pub(crate) main: bool,
}

/// Compile the function `body` into `unit` and return its number.
pub(crate) fn compile(unit: &mut Unit, body: &FuncBody, name: &str, up_cell: Vec<bool>, main: bool) -> R<FuncId> {
    let cell = body.locals.iter().map(|l| l.captured && l.assigned).collect();
    let info = crate::compile::proto_info::<Runtime>(body, name, &unit.source, &unit.options, main);
    let f = Func {
        b: Builder::new(name, body.params.len()),
        body,
        unit,
        reg: vec![None; body.locals.len()],
        cell,
        up_cell,
        loops: Vec::new(),
        labels: Vec::new(),
        scope: Vec::new(),
        main,
    };
    let id = f.run()?;
    unit.infos.insert(id, info);
    Ok(id)
}

impl<'a> Func<'a> {
    fn run(mut self) -> R<FuncId> {
        let body = self.body;
        let f = self.b.function();
        f.traits.variadic = body.vararg;
        f.required = 0;
        f.captures = body.upvals.len();
        f.captured = body.upvals.iter().zip(&self.up_cell).map(|((name, _), &cell)| Captured { name: (&**name).into(), cell }).collect();
        for (i, &p) in body.params.iter().enumerate() {
            let r = i as Reg;
            if self.cell[p as usize] {
                self.b.emit(Op::NewCell { dst: r, src: r });
            }
            self.activate(p, r);
        }
        self.stats(&body.body.stats)?;
        if self.main && !body.exports.is_empty() {
            self.exports()?;
        }
        self.end_scope(0);
        let Func { b, unit, .. } = self;
        let f = b.finish()?;
        Ok(unit.add(f))
    }

    pub(crate) fn fail<T>(&self, line: u32, msg: impl AsRef<str>) -> R<T> {
        Err(format!("{}:{line}: {}", self.unit.chunk, msg.as_ref()))
    }

    /// Positions the operations that follow, and records the line for errors raised by them.
    pub(crate) fn line(&mut self, line: u32) {
        if line == 0 {
            return;
        }
        self.b.at(line, 0);
        self.b.emit(Op::Line { line, chunk: Const::Text(self.unit.chunk.clone().into_bytes()) });
    }

    pub(crate) fn local(&self, id: LocalId, line: u32) -> R<Reg> {
        match self.reg[id as usize] {
            Some(r) => Ok(r),
            None => self.fail(line, format!("internal compiler error: local '{}' used before its declaration", self.body.locals[id as usize].name)),
        }
    }

    /// Local `id` lives in `r` from here on, until the scope that declares it ends.
    pub(crate) fn activate(&mut self, id: LocalId, r: Reg) {
        self.reg[id as usize] = Some(r);
        let from = self.b.here();
        let name = self.body.locals[id as usize].name.clone();
        let locals = &mut self.b.function().locals;
        locals.push(Local { name: (&*name).into(), reg: r, from, to: from });
        let index = locals.len() - 1;
        self.scope.push(index);
    }

    /// Declare local `id` in `r` with the value in `value`: a new cell when closures share it.
    pub(crate) fn init(&mut self, id: LocalId, r: Reg, value: Reg) {
        if self.cell[id as usize] {
            self.b.emit(Op::NewCell { dst: r, src: value });
        } else {
            self.b.copy(r, value);
        }
        self.activate(id, r);
    }

    /// Close the scopes opened after the first `mark` entries of [`Self::scope`].
    pub(crate) fn end_scope(&mut self, mark: usize) {
        if self.scope.len() <= mark {
            return;
        }
        let to = self.b.here();
        let ended: Vec<usize> = self.scope.drain(mark..).collect();
        let locals = &mut self.b.function().locals;
        for i in ended {
            locals[i].to = to;
        }
    }

    /// The value of local `id`, read from its cell when it has one.
    pub(crate) fn read_local(&mut self, id: LocalId, line: u32) -> R<Reg> {
        let r = self.local(id, line)?;
        if !self.cell[id as usize] {
            return Ok(r);
        }
        let t = self.b.reg();
        self.b.emit(Op::GetCell { dst: t, cell: r, unset: false });
        Ok(t)
    }

    pub(crate) fn literal(&mut self, value: Const) -> Reg {
        let r = self.b.reg();
        self.b.constant(r, value);
        r
    }

    /// Store `v` into a new register holding the value of the chunk's exports.
    fn exports(&mut self) -> R<()> {
        let body = self.body;
        let t = self.b.reg();
        self.b.emit(Op::NewSized { dst: t, kind: abi::MAP, items: 0, keys: self.body.exports.len() as u32 });
        for &id in &body.exports {
            let v = self.read_local(id, 0)?;
            let name = body.locals[id as usize].name.as_bytes().to_vec();
            self.b.emit(Op::SetField { on: t, name: Const::Text(name), src: v });
        }
        let f = self.b.reg();
        self.b.get_global(f, "table");
        self.b.get_field(f, f, "freeze");
        self.b.call(f, f, [t]);
        self.b.exit_return(Args::one(f));
        Ok(())
    }
}

