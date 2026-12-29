//! One function: its registers, variables and scopes, and the walk over its body.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::rc::Rc;

use lumen_common::fasthash::FastMap;
use lumen_vm::aot_abi::dynamic as abi;
use lumen_vm::ir::{Args, Builder, Captured, Const, FuncId, Function, Label, Local, Op, Reg};

use super::Unit;
use crate::ast::{FuncBody, LocalId, LocalInfo, UpvalSource};
use crate::compile::Sharing;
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
    /// The values of locals that are constants, in a function with more than [`SHOWN`] locals. Each use loads the
    /// value, as registers for thousands of them would take long to find.
    pub(crate) constant: Vec<Option<Const>>,
    /// Locals that do not keep the functions that capture them from being shared ([`Func::sharing`]).
    pub(crate) steady: Vec<bool>,
    pub(crate) up: Upvalues,
    /// The `(break, continue)` labels of the enclosing loops.
    pub(crate) loops: Vec<(Label, Label)>,
    /// The labels of the enclosing blocks by name, innermost last.
    pub(crate) labels: FastMap<Rc<str>, Vec<Label>>,
    /// Debug entries (in `Function::locals`) of the locals in scope, innermost last.
    pub(crate) scope: Vec<usize>,
    pub(crate) main: bool,
}

/// What a function knows of its upvalues, by index.
#[derive(Default)]
pub(crate) struct Upvalues {
    /// They hold a cell.
    pub(crate) cell: Vec<bool>,
    /// As [`Func::steady`].
    pub(crate) steady: Vec<bool>,
    /// The one that is the function itself. It is not captured.
    pub(crate) itself: Option<usize>,
}

impl Upvalues {
    /// Which of the captured values upvalue `i` is.
    pub(crate) fn place(&self, i: u32) -> usize {
        i as usize - usize::from(self.itself.is_some_and(|own| own < i as usize))
    }

    /// Those of a chunk: `_ENV`, if it has any.
    pub(crate) fn of_chunk(root: &FuncBody) -> Upvalues {
        let all = vec![true; root.upvals.len()];
        Upvalues { cell: all.clone(), steady: all, itself: None }
    }
}

/// The most variables that debuggers see at once.
pub(crate) const SHOWN: usize = 200;

/// Where more than [`SHOWN`] variables would be visible at once, each is only until its last use. A variable has a
/// register for as long as it is visible.
fn show_fewer(f: &mut Function) {
    if f.locals.len() <= SHOWN {
        return;
    }
    let mut ends = BinaryHeap::with_capacity(SHOWN);
    // They are in the order in which they begin.
    let fits = f.locals.iter().all(|l| {
        while ends.peek().is_some_and(|&Reverse(to)| to <= l.from) {
            ends.pop();
        }
        ends.push(Reverse(l.to));
        ends.len() <= SHOWN
    });
    if fits {
        return;
    }
    let mut read = vec![0; f.regs];
    for (at, i) in f.code.iter().enumerate() {
        i.op.visit(&mut |r, written| if !written { read[r] = at + 1; });
    }
    for l in &mut f.locals {
        l.to = l.to.min(read[l.reg]).max(l.from);
    }
}

/// Compile the function `body` into `unit` and return its number.
pub(crate) fn compile(unit: &mut Unit, body: &FuncBody, name: &str, up: Upvalues, main: bool, sharing: Sharing) -> R<FuncId> {
    let cell: Vec<bool> = body.locals.iter().map(|l| l.captured && l.assigned).collect();
    let info = crate::compile::proto_info::<Runtime>(body, name, &unit.source, &unit.options, main, sharing);
    let lua = unit.options.lua_syntax;
    let steady = |(l, &cell): (&LocalInfo, &bool)| if lua { l.single || cell } else { !l.written && (l.single || l.fixed) };
    let steady = body.locals.iter().zip(&cell).map(steady).collect();
    let f = Func {
        b: Builder::new(name, body.params.len()),
        body,
        unit,
        reg: vec![None; body.locals.len()],
        cell,
        constant: vec![None; body.locals.len()],
        steady,
        up,
        loops: Vec::new(),
        labels: FastMap::default(),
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
        let captured = body.upvals.iter().zip(&self.up.cell).enumerate().filter(|&(i, _)| self.up.itself != Some(i));
        f.captured = captured.map(|(_, ((name, _), &cell))| Captured { name: (&**name).into(), cell }).collect();
        f.captures = f.captured.len();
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
        let mut f = b.finish()?;
        show_fewer(&mut f);
        Ok(unit.add(f))
    }

    pub(crate) fn fail<T>(&self, line: u32, msg: impl AsRef<str>) -> R<T> {
        Err(format!("{}:{line}: {}", self.unit.chunk, msg.as_ref()))
    }

    /// Fails when the stack of the thread has no room for what is inside a tree at `line`.
    pub(crate) fn check_stack(&self, line: u32) -> R<()> {
        match lumen_common::stack::exhausted() {
            true => self.fail(line, crate::parser::too_deep("expression")),
            false => Ok(()),
        }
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

    /// A register with what local `id` holds: its value, or its cell when it has one.
    pub(crate) fn variable(&mut self, id: LocalId, line: u32) -> R<Reg> {
        match self.constant[id as usize].clone() {
            Some(value) => Ok(self.literal(value)),
            None => self.local(id, line),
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
        let r = self.variable(id, line)?;
        if !self.cell[id as usize] {
            return Ok(r);
        }
        let t = self.b.reg();
        self.b.emit(Op::GetCell { dst: t, cell: r, unset: false });
        Ok(t)
    }

    /// Whether, and when, making the function `f` again may give the one that is there. `own`: the local that
    /// it is the value of. Luau looks at which variables it captures: those that are never assigned, and
    /// of which there is one only or whose value is a function that can be shared itself. So a function
    /// that others are made for is not kept for nothing.
    pub(crate) fn sharing(&self, f: &FuncBody, own: Option<LocalId>) -> Sharing {
        let steady = |(_, src): &(Rc<str>, UpvalSource)| match *src {
            UpvalSource::Local(id) => self.steady[id as usize] || own == Some(id) && !self.body.locals[id as usize].written,
            UpvalSource::Upval(j) => self.up.steady[j as usize],
        };
        let options = &self.unit.options;
        match !options.always_new && f.upvals.iter().all(steady) {
            false => Sharing::Never,
            true if options.lua_syntax => Sharing::Variables,
            true => Sharing::Values,
        }
    }

    /// The first value of local `id` is the function `f`.
    pub(crate) fn begins_as(&mut self, id: LocalId, f: &FuncBody) {
        if !self.unit.options.lua_syntax && !self.body.locals[id as usize].written {
            self.steady[id as usize] |= self.sharing(f, Some(id)) != Sharing::Never;
        }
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

