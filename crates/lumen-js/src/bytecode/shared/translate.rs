//! The JS side of a shared prototype that Lumen IR wrote: its extension opcodes, and the tables
//! of what its instructions refer to ([`Data`]).

use lumen_vm::bytecode::{Moved, EXT_BASE};

use crate::bytecode::{ArithKind, Chunk};

/// The extension opcodes. Every one is two words: the instruction, then the JS pc it came from.
pub(crate) mod ext {
    use super::EXT_BASE;
    /// `R(A) = R(B) == R(C)` / `!=` (loose).
    pub(crate) const LOOSE_EQ: u8 = EXT_BASE + 6;
    pub(crate) const LOOSE_NE: u8 = EXT_BASE + 7;
    /// `R(A) = R(B) op R(C)` for the bitwise and shift operators, in [`super::BIT_KINDS`] order.
    pub(crate) const BIT: u8 = EXT_BASE + 8;
    pub(crate) const BIT_END: u8 = BIT + 6;
    /// `new R(A)(R(A+1..A+1+B))`, three words (the JS pc, then the pc after the call that
    /// follows): a direct construct moves the window up one register and puts the new
    /// instance in `R(A)` for that call; any other construct runs here, its result in `R(A)`,
    /// and continues after the call.
    pub(crate) const NEW_PREP: u8 = BIT_END + 3;
    /// The operations of code that Lumen IR wrote, from [`IR`] up (see `crate::ir::runtime`).
    pub(crate) const IR: u8 = BIT_END + 9;
    pub(crate) const IR_END: u8 = IR + 48;
}

/// The bitwise operators of [`ext::BIT`]`..`, in opcode order.
pub(crate) const BIT_KINDS: [ArithKind; 6] = [
    ArithKind::BitAnd,
    ArithKind::BitOr,
    ArithKind::BitXor,
    ArithKind::Shl,
    ArithKind::Shr,
    ArithKind::UShr,
];

/// What an arithmetic op at a marked site means when its operand is not a number (see
/// [`Data::mark`]): `x++` / `x--` are `ToNumeric(x) ± 1` (BigInt included), and their old value is
/// `ToNumeric(x)` alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mark {
    Inc,
    Dec,
    Same,
}

/// The JS side of a prototype that Lumen IR wrote.
pub struct Data {
    /// The chunk this describes; it owns the prototype, so it outlives it.
    pub(crate) chunk: *const Chunk,
    /// Arithmetic ops with JS update semantics, by the pc after them.
    marks: Box<[(u32, Mark)]>,
    /// The JS pc of the `Call` at each pc (`u32::MAX`: not a call).
    calls: Box<[u32]>,
    /// The function's strictness and arrow-ness, learned at its first direct entry ([`FN_KNOWN`] |
    /// [`FN_STRICT`] | [`FN_ARROW`] | [`FN_PLAIN`]; 0: not yet).
    pub(crate) fn_flags: std::cell::Cell<u8>,
    /// What the prototype belongs to. No chunk owns it.
    pub(crate) ir: Option<IrFunction>,
}

/// The function of a prototype that Lumen IR wrote: its description, and the chunk that
/// [`Data::chunk`] refers to.
pub(crate) struct IrFunction {
    pub(crate) func: std::rc::Rc<crate::ast::Function>,
    pub(crate) chunk: std::rc::Rc<Chunk>,
    /// Where the handlers continue that also run when a suspended call is closed.
    pub(crate) cleanup: Box<[u32]>,
    /// The object literals with fixed keys, by the aux word of their instruction.
    pub(crate) templates: Box<[Template]>,
    /// The containers of constants, by the aux word of their instruction.
    pub(crate) literals: Box<[Literal]>,
    /// The registers that are read after an instruction that asks for them.
    pub(crate) lives: Box<[[u64; 4]]>,
}

/// What a container literal that holds only constants makes.
pub(crate) enum Literal {
    Value(crate::value::Value),
    List(Box<[Literal]>),
    /// An object of the template with this number: the values of its keys, in order.
    Record(u32, Box<[Literal]>),
    /// An object with keys that no template can have.
    Fields(Box<[(crate::value::Value, Literal)]>),
}

/// The keys of an object literal, and the shape its objects share once the first is made.
pub(crate) struct Template {
    pub(crate) keys: Box<[std::rc::Rc<str>]>,
    pub(crate) props: std::cell::OnceCell<crate::value::Props>,
    /// What adding the keys to an object did.
    pub(crate) added: crate::value::Added,
}

impl Data {
    /// The data of a prototype that Lumen IR wrote. It has no JS ops. `calls` gives the site of the
    /// call at each pc, `marks` the arithmetic with update semantics by the pc after it, in order.
    pub(crate) fn ir(ir: IrFunction, flags: u8, calls: Vec<u32>, marks: Vec<(u32, Mark)>) -> Data {
        Data {
            chunk: std::rc::Rc::as_ptr(&ir.chunk),
            marks: marks.into_boxed_slice(),
            calls: calls.into_boxed_slice(),
            fn_flags: std::cell::Cell::new(FN_KNOWN | flags),
            ir: Some(ir),
        }
    }

    /// The function is the constructor of a class.
    pub(crate) fn set_class(&self) {
        self.fn_flags.set(self.fn_flags.get() | FN_CLASS);
    }

    /// The update semantics of the arithmetic op ending at `pc_after`, if any.
    pub(crate) fn mark(&self, pc_after: usize) -> Option<Mark> {
        let i = self.marks.binary_search_by_key(&(pc_after as u32), |&(p, _)| p).ok()?;
        Some(self.marks[i].1)
    }

    /// The site of the call whose `Call` is at `pc`.
    pub(crate) fn call_site(&self, pc: usize) -> Option<usize> {
        match self.calls.get(pc) {
            Some(&j) if j != u32::MAX => Some(j as usize),
            _ => None,
        }
    }

    pub(crate) fn chunk(&self) -> &Chunk {
        // SAFETY: the chunk owns this prototype (see `chunk`).
        unsafe { &*self.chunk }
    }

    /// Follow the code to where constant folding put it.
    pub(super) fn moved(&mut self, m: &Moved) {
        // The table is by the pc after the (one-word) op.
        self.marks =
            self.marks.iter().filter(|p| m.kept(p.0 as usize - 1)).map(|&(p, k)| (m.to(p as usize - 1) as u32 + 1, k)).collect();
        let mut calls = vec![u32::MAX; m.new_len()];
        for (pc, &j) in self.calls.iter().enumerate() {
            if j != u32::MAX && m.kept(pc) {
                calls[m.to(pc)] = j;
            }
        }
        self.calls = calls.into_boxed_slice();
        if let Some(ir) = &mut self.ir {
            ir.cleanup = ir.cleanup.iter().map(|&p| m.to(p as usize) as u32).collect();
        }
    }
}

pub(crate) const FN_KNOWN: u8 = 1;
pub(crate) const FN_STRICT: u8 = 2;
pub(crate) const FN_ARROW: u8 = 4;
/// No environment, `arguments`, rest parameter or slot resets to set up (see
/// `shared::native_call::enter_quick`).
pub(crate) const FN_PLAIN: u8 = 8;
/// A derived class constructor, which Lumen IR wrote: it returns the object that it made.
pub(crate) const FN_DERIVED: u8 = 16;
/// A generator or asynchronous function that Lumen IR wrote: calls start a coroutine.
pub(crate) const FN_SUSPENDS: u8 = 32;
/// A generator that runs at its call up to its first yield (`ir::Traits::primed`).
pub(crate) const FN_PRIMED: u8 = 64;
/// A class constructor, which cannot be called without `new`: set where the class is made.
pub(crate) const FN_CLASS: u8 = 128;
