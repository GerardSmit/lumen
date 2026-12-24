//! The JS emitters the shared JIT calls through `Lang`'s hooks (see `super::lang`): inline
//! object-layout fast paths ([`layout`]).

pub(crate) mod layout;
mod mem;
pub(crate) mod records;

use crate::value::Value;

/// The target's pointer type and a pointer's memory access.
pub(crate) use lumen_vm::exec::native::{PTR, PTR_MEM};

/// Offset of the f64 / pointer payload in a `Value`.
pub(crate) const VALUE_PAYLOAD: i32 = lumen_vm::value::VALUE_LAYOUT.payload_offset as i32;
const _: () = assert!(
    std::mem::size_of::<Value>() == lumen_vm::value::VALUE_LAYOUT.size
        && VALUE_PAYLOAD == 8
        && lumen_vm::value::VALUE_LAYOUT.tag_offset == 0
);

/// `Value` tags (see `Value`'s layout note).
pub(crate) const TAG_UNDEFINED: u8 = 0;
pub(crate) const TAG_NUM: u8 = 4;
pub(crate) const TAG_STR: u8 = 10;
pub(crate) const TAG_OBJ: u8 = 11;
