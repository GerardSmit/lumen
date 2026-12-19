//! Code objects and the constants their instructions name.

use crate::object::{Kind, Obj, Object, Value, WeakObj};
use std::cell::{OnceCell, RefCell};
use std::rc::Rc;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum UnOp {
    Neg,
    Pos,
    Invert,
    Not,
}

pub const CO_VARARGS: u32 = 1;
pub const CO_VARKEYWORDS: u32 = 2;
pub const CO_GENERATOR: u32 = 4;
pub const CO_COROUTINE: u32 = 8;
pub const CO_ASYNC_GENERATOR: u32 = 16;
pub const CO_CLASS_BODY: u32 = 32;

pub const INTRINSIC1_TYPEVAR: u32 = 0;
pub const INTRINSIC1_PARAMSPEC: u32 = 1;
pub const INTRINSIC1_TYPEVARTUPLE: u32 = 2;
pub const INTRINSIC1_SUBSCRIPT_GENERIC: u32 = 3;
pub const INTRINSIC1_TYPEALIAS: u32 = 4;
/// Passes an interactive expression statement's value to `sys.displayhook`.
pub const INTRINSIC1_PRINT: u32 = 5;
/// A t-string field from `(value, expression, conversion, format_spec)`.
pub const INTRINSIC1_INTERPOLATION: u32 = 6;

pub const INTRINSIC2_TYPEVAR_WITH_BOUND: u32 = 0;
pub const INTRINSIC2_TYPEVAR_WITH_CONSTRAINTS: u32 = 1;
pub const INTRINSIC2_SET_FUNCTION_TYPE_PARAMS: u32 = 2;
/// A t-string from its strings tuple and interpolations tuple.
pub const INTRINSIC2_TEMPLATE: u32 = 3;

pub const MF_DEFAULTS: u32 = 1;
pub const MF_KWDEFAULTS: u32 = 2;
pub const MF_ANNOTATIONS: u32 = 4;
pub const MF_CLOSURE: u32 = 8;

pub struct Code {
    pub name: Rc<str>,
    pub qualname: Rc<str>,
    pub filename: Rc<str>,
    pub first_line: u32,
    /// The line of each instruction; see [`Code::lines`].
    pub line_table: OnceCell<Vec<u32>>,
    pub consts: Vec<Value>,
    pub names: Vec<Obj>,
    pub varnames: Vec<Rc<str>>,
    pub cellvars: Vec<Rc<str>>,
    pub freevars: Vec<Rc<str>>,
    pub argcount: u32,
    pub posonly: u32,
    pub kwonly: u32,
    pub flags: u32,
    /// (cell index, local index) pairs for arguments captured by closures.
    pub cell_args: Vec<(u32, u32)>,
    pub doc: Option<Value>,
    /// The code object that wraps this code, while one is alive (`f.__code__` twice yields one
    /// object, so code objects compare and hash by identity like CPython's compare by value).
    pub pyobj: RefCell<WeakObj>,
    /// Facts about the instruction stream computed on first use (tracing).
    pub info: OnceCell<CodeInfo>,
    /// The prototype on the shared loop (made on first use).
    pub shared: crate::shared::CodeSlot,
}

/// Per-instruction facts the tracer needs.
#[derive(Clone)]
pub struct CodeInfo {
    /// Instructions a line event can fire on ([`lumen_common::lineno::line_starts`]).
    pub line_starts: Vec<bool>,
    /// Instructions some jump or handler entry lands on.
    pub targets: Vec<bool>,
    /// For code written from Lumen IR, what its blocks keep at the instructions lines start on.
    pub(crate) blocks: Option<crate::jump::IrBlocks>,
}

impl Drop for Code {
    fn drop(&mut self) {
        crate::watch::code_dropped(self as *const Code as usize);
    }
}

impl Code {
    pub fn info(&self) -> &CodeInfo {
        self.shared.write();
        self.info.get_or_init(|| {
            let targets = vec![false; self.lines().len() + 1];
            let line_starts = lumen_common::lineno::line_starts(self.lines(), &targets);
            CodeInfo { line_starts, targets, blocks: None }
        })
    }

    /// The code object of `code`, the same one for as long as it is alive.
    pub fn object(code: &Rc<Code>) -> Obj {
        if let Some(o) = code.pyobj.borrow().upgrade() {
            return o;
        }
        let o = Object::new(Kind::Code(code.clone()));
        *code.pyobj.borrow_mut() = Obj::downgrade(&o);
        o
    }

    pub fn has(&self, flag: u32) -> bool {
        self.flags & flag != 0
    }

    pub fn line_at(&self, pc: usize) -> u32 {
        self.lines().get(pc).copied().filter(|&l| l != 0).unwrap_or(self.first_line)
    }

    /// The line of each instruction. Code from Lumen IR has them once its bytecode is written,
    /// by IR instruction.
    pub fn lines(&self) -> &[u32] {
        self.shared.write();
        self.line_table.get().map_or(&[], Vec::as_slice)
    }
}
