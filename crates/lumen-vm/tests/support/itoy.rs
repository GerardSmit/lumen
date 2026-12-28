//! The toy language with integers of its own (`Lang::HAS_INT`): `LoadInt` makes integers,
//! integer `+ - *` overflowing to floats, zero integers false.

#![allow(dead_code)]

const TOY_INT: bool = true;
const TOY_SAFEPOINTS: bool = false;

#[cfg(feature = "jit")]
const TOY_FACTS: bool = false;

include!("toy_lang.rs");
