//! Strings that scripts ask for over and over, made once per runtime.

use crate::table::Table;
use crate::value::{Value, TYPE_NAMES};
use lumen_vm::string::ByteStr;
use lumen_vm::table::Names;
use std::cell::Cell;

pub(crate) struct Texts {
    types: [ByteStr; TYPE_NAMES.len()],
    /// The strings of one byte that were asked for.
    bytes: [Option<ByteStr>; 256],
    empty: ByteStr,
    index: ByteStr,
    /// Where [`index`](Texts::index_of) was in the last table.
    index_at: Cell<u32>,
}

impl Texts {
    pub(crate) fn new(names: &mut Names<ByteStr>) -> Texts {
        Texts {
            types: TYPE_NAMES.map(|name| names.get(name.as_bytes())),
            bytes: [const { None }; 256],
            empty: ByteStr::from(""),
            index: names.get(b"__index"),
            index_at: Cell::new(0),
        }
    }

    /// `type(v)`.
    #[inline]
    pub(crate) fn type_name(&self, v: &Value) -> ByteStr {
        self.types[v.tag() as usize].clone()
    }

    /// The string `bytes`, if it is shorter than two.
    #[inline]
    pub(crate) fn short(&mut self, bytes: &[u8]) -> Option<ByteStr> {
        match *bytes {
            [] => Some(self.empty.clone()),
            [b] => Some(self.bytes[b as usize].get_or_insert_with(|| ByteStr::from(&[b][..])).clone()),
            _ => None,
        }
    }

    /// `__index` of the metatable `meta`.
    #[inline]
    pub(crate) fn index_of<'a>(&self, meta: &'a Table) -> Option<&'a Value> {
        meta.named(&self.index, &self.index_at)
    }
}
