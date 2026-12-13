//! Bytecode: the instruction set and code objects.

use crate::ast::{BinOp, CmpOp};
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

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Op {
    Nop,
    Pop,
    Dup,
    DupTwo,
    /// Swap TOS with the n-th item from the top (`Swap(2)` swaps the top two).
    Swap(u32),
    /// `a b c -> c a b`
    Rot3,
    /// `a b c d -> d a b c`
    Rot4,

    LoadConst(u32),
    LoadFast(u32),
    StoreFast(u32),
    DelFast(u32),
    LoadName(u32),
    StoreName(u32),
    DelName(u32),
    LoadGlobal(u32),
    StoreGlobal(u32),
    DelGlobal(u32),
    LoadDeref(u32),
    StoreDeref(u32),
    DelDeref(u32),
    LoadClosure(u32),
    LoadClassDeref(u32),
    LoadAttr(u32),
    StoreAttr(u32),
    DelAttr(u32),
    LoadMethod(u32),
    Subscr,
    StoreSubscr,
    DelSubscr,

    Binary(BinOp),
    Inplace(BinOp),
    Unary(UnOp),
    Compare(CmpOp),

    Jump(u32),
    JumpIfFalse(u32),
    JumpIfTrue(u32),
    JumpIfFalseKeep(u32),
    JumpIfTrueKeep(u32),
    ForIter(u32),
    GetIter,

    BuildTuple(u32),
    BuildList(u32),
    BuildSet(u32),
    BuildSetConst(u32),
    BuildMap(u32),
    BuildSlice(u32),
    BuildString(u32),
    ListAppend(u32),
    SetAdd(u32),
    MapAdd(u32),
    ListExtend(u32),
    SetUpdate(u32),
    DictUpdate(u32),
    KwMerge,
    ListToTuple,
    UnpackSequence(u32),
    UnpackEx(u32, u32),
    FormatValue(u8, bool),

    MakeFunction(u32),
    Call(u32),
    CallKw(u32),
    CallEx(u32),
    /// Pops `(self, args...)` style method call prepared by `LoadMethod`: `CallMethod(argc)`.
    CallMethod(u32),
    ReturnValue,

    Raise(u32),
    SetupBlock(u32),
    PopBlock,
    PushExcInfo,
    PopExcInfo(u32),
    UnwindExc(u32),
    CheckExcMatch,
    ExcStarWrap,
    ExcStarSplit,
    ExcStarEnd,
    Reraise,
    CleanupReraise,
    EndFinally,

    SetupWith(u32),
    BeforeAsyncWith,
    WithCallExit,
    WithExceptStart,
    WithExceptEnd(u32),

    ImportName(u32),
    ImportFrom(u32),
    ImportStar,
    LoadBuildClass,

    YieldValue,
    YieldFrom,
    GetAwaitable,
    GetYieldFromIter,
    GetAIter,
    GetANext,
    EndAsyncFor(u32),
    AsyncGenWrap,

    LoadAssertionError,
    SetupAnnotations,

    /// Pushes the frame's local namespace (a class body's namespace).
    LoadLocals,
    /// Pops a mapping and pushes the value of cell `i`'s name in it, else the cell's value.
    LoadFromDictOrDeref(u32),
    /// Pops a mapping and pushes the value of `names[i]` in it, else the global or builtin.
    LoadFromDictOrGlobals(u32),
    /// `TOS = intrinsic(TOS)`, one of the `INTRINSIC1_*` functions.
    CallIntrinsic1(u32),
    /// `TOS = intrinsic(TOS1, TOS)`, one of the `INTRINSIC2_*` functions.
    CallIntrinsic2(u32),

    /// Pattern matching helpers.
    MatchClass(u32, u32),
    MatchMapping,
    MatchSequence,
    MatchKeys(u32),
    MatchLen(u32, bool),
    MatchStarSlice(u32, u32),
    MatchSeqItem(i32),
    MatchRest(u32),
}

impl Op {
    /// The instruction index this op can transfer control to besides falling through (jumps,
    /// loop exits, exception-handler entries).
    pub fn jump_target(&self) -> Option<u32> {
        match self {
            Op::Jump(t)
            | Op::JumpIfFalse(t)
            | Op::JumpIfTrue(t)
            | Op::JumpIfFalseKeep(t)
            | Op::JumpIfTrueKeep(t)
            | Op::ForIter(t)
            | Op::SetupBlock(t)
            | Op::SetupWith(t)
            | Op::WithExceptEnd(t)
            | Op::EndAsyncFor(t) => Some(*t),
            _ => None,
        }
    }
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
    pub ops: Vec<Op>,
    pub lines: Vec<u32>,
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
    #[cfg(feature = "shared-loop")]
    pub shared: crate::shared::CodeSlot,
}

/// Per-instruction facts the tracer needs, derived once from `ops` and `lines`.
pub struct CodeInfo {
    /// Instructions a line event can fire on ([`lumen_common::lineno::line_starts`]).
    pub line_starts: Vec<bool>,
    /// Instructions some jump or handler entry lands on.
    pub targets: Vec<bool>,
}

impl Drop for Code {
    fn drop(&mut self) {
        crate::watch::code_dropped(self as *const Code as usize);
    }
}

impl Code {
    pub fn info(&self) -> &CodeInfo {
        self.info.get_or_init(|| {
            let mut targets = vec![false; self.ops.len() + 1];
            for op in &self.ops {
                if let Some(t) = op.jump_target() {
                    if let Some(slot) = targets.get_mut(t as usize) {
                        *slot = true;
                    }
                }
            }
            let line_starts = lumen_common::lineno::line_starts(&self.lines, &targets);
            CodeInfo { line_starts, targets }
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
        self.lines.get(pc).copied().unwrap_or(self.first_line)
    }
}
