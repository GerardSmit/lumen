//! The kinds by which languages sort and name values, the same for every runtime and compiler.

/// The numbers of the kinds, which are also those of receivers in the method table of a module image.
pub const ON_TEXT: u8 = 0;
pub const ON_LIST: u8 = 1;
pub const ON_MAP: u8 = 2;
pub const ON_SET: u8 = 3;
pub const ON_FUNCTION: u8 = 4;
pub const ON_NUMBER: u8 = 5;
pub const ON_ITERATOR: u8 = 6;
pub const ON_PROMISE: u8 = 7;
pub const ON_TUPLE: u8 = 8;
pub const ON_OBJECT: u8 = 9;
pub const ON_BOOL: u8 = 10;
pub const ON_FIBER: u8 = 11;
/// Only used to name kinds: absent values and integers.
pub const ON_NIL: u8 = 12;
pub const ON_INTEGER: u8 = 13;
/// Spellings of NIL, NULL and the booleans, as displayed.
pub const ON_NULL: u8 = 14;
pub const ON_TRUE: u8 = 15;
pub const ON_FALSE: u8 = 16;
/// A compiled regular expression. Unlike the kinds named only for display, it takes methods.
pub const ON_REGEX: u8 = 17;
/// A byte buffer. Needs `aot-buffer`.
pub const ON_BUFFER: u8 = 18;
/// A VALUE table, named apart from other objects only when the module names it.
pub const ON_VALUE: u8 = 19;
/// An object made only for its identity and prototype.
pub const ON_OPAQUE: u8 = 20;
/// A class object.
pub const ON_CLASS: u8 = 24;
/// A symbol, named apart from text only when the module names it.
pub const ON_SYMBOL: u8 = 21;
/// An integer beyond 64 bits, named apart from other numbers only when the module names it.
pub const ON_BIGINT: u8 = 22;
/// A typed view of a buffer. Needs `aot-buffer`.
pub const ON_TYPED: u8 = 23;
/// A set that rejects writes.
pub const ON_FROZEN_SET: u8 = 25;
/// The largest kind.
pub const ON_LAST: u8 = ON_FROZEN_SET;

/// A set of kinds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Kinds(pub u32);

impl Kinds {
    pub const fn of(kinds: &[u8]) -> Self {
        let (mut set, mut i) = (0, 0);
        while i < kinds.len() {
            set |= 1 << kinds[i];
            i += 1;
        }
        Self(set)
    }
    /// Every kind but those of `self`.
    pub const fn others(self) -> Self {
        Self(!self.0)
    }
    pub const fn has(self, kind: u8) -> bool {
        self.0 >> kind & 1 != 0
    }
}
