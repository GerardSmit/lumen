//! The expressions that a program has as constants, with the machine code that its compiler made for them. Each is
//! compiled to a pattern once.
use super::{Pattern, Program};
use crate::managed::dynamic::{Body, Value};
use alloc::{rc::Rc, vec::Vec};
use core::cell::{Cell, OnceCell, RefCell};
use lumen_common::regex::native::{self, Call, Entry, Width};

const WIDTHS: [Width; 3] = [Width::One, Width::Two, Width::Four];

pub(super) struct Literal {
    /// The constants with the source and the flags.
    constants: [u32; 2],
    codes: [Cell<Option<Entry>>; WIDTHS.len()],
    pub made: OnceCell<Rc<Pattern>>,
    /// The expression that was made from it last.
    last: RefCell<Option<Value>>,
}

impl Literal {
    /// The expression that was made last, when nothing but this refers to it.
    pub fn unused(&self) -> Option<Value> {
        self.last.borrow().as_ref().filter(|last| last.payload().is_some_and(|p| p.strong() == 1)).cloned()
    }

    pub fn keep(&self, expression: &Value) {
        let before = self.last.borrow_mut().replace(expression.clone());
        drop(before);
    }

    /// `program`, which is the one of this expression, with the code there is.
    pub fn with_code(&self, program: Program) -> Program {
        self.codes.iter().zip(WIDTHS).fold(program, |program, (code, width)| match code.get() {
            // SAFETY: the compiler made it from the same text with the same flags, and it stays as long as the program.
            Some(code) => unsafe { program.with_code(width, code) },
            None => program,
        })
    }
}

/// In the order of their constants.
#[derive(Default)]
pub(in crate::managed::dynamic) struct Literals(Vec<Literal>);

impl Literals {
    /// Those with these constants, or none when there is no memory for them.
    pub fn of(all: &[[u32; 2]]) -> Option<Self> {
        let mut out = Vec::new();
        out.try_reserve_exact(all.len()).ok()?;
        out.extend(all.iter().map(|&constants| Literal { constants, codes: Default::default(), made: OnceCell::new(), last: RefCell::new(None) }));
        Some(Self(out))
    }

    pub(super) fn find(&self, constants: [u32; 2]) -> Option<&Literal> {
        self.0.binary_search_by_key(&constants, |l| l.constants).ok().map(|at| &self.0[at])
    }

    /// Take the code with the number `n`, see [`PATTERN_CODE`](crate::aot_abi::dynamic::PATTERN_CODE). Whether there
    /// is such an expression.
    ///
    /// # Safety
    /// It is the code of that expression, for the width that the number tells.
    pub unsafe fn give(&self, n: u32, code: Body) -> bool {
        let place = self.0.get(n as usize >> 2).and_then(|l| l.codes.get(n as usize & 3));
        // SAFETY: both are addresses of functions, and this one is what the caller says.
        place.map(|p| p.set(Some(unsafe { core::mem::transmute::<Body, Entry>(code) }))).is_some()
    }
}

/// # Safety
/// The code of a pattern asks, with what it was called with.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_pattern_grow(call: *mut Call) -> u32 { native::grow(call) }

/// # Safety
/// As for [`lumen_v1_pattern_grow`].
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_pattern_poll(call: *mut Call) -> u32 { native::poll(call) }
