//! Saving all that the scripts of an interpreter have, to go on with it in another process
//! ([`Interp::save_state`], [`Interp::restore_state`]): modules, classes, objects, functions and generators that are
//! suspended.
//!
//! A state holds everything that can be reached from `sys.modules` and what the host names. Functions and types in
//! Rust are in it by name only: the new interpreter has them, as its host prepares it like the one before. The same
//! goes for what the host has registered with [`Interp::set_permanent`].

pub use lumen_common::image::saved::StateError;

use lumen_common::image::saved::Saved;

use crate::object::{Obj, Value};
use crate::vm::Interp;

pub(crate) mod anchors;
pub(crate) mod opaque;
mod read;
mod write;

pub(crate) use read::{Loader, Want};
pub(crate) use write::Saver;

const LANGUAGE: &str = "python";

/// Bumped when what is written here changes.
const FORMAT: u64 = 1;

const V_UNBOUND: u8 = 0;
const V_NONE: u8 = 1;
const V_NOT_IMPLEMENTED: u8 = 2;
const V_ELLIPSIS: u8 = 3;
const V_FALSE: u8 = 4;
const V_TRUE: u8 = 5;
const V_INT: u8 = 6;
const V_FLOAT: u8 = 7;
/// An object of the state, by number.
const V_OBJECT: u8 = 8;
/// An object that the new interpreter has, by its place in the list of names.
const V_ANCHOR: u8 = 9;
/// The `str` object of a name.
const V_NAME: u8 = 10;

const F_CLASS: u8 = 1;
const F_DICT: u8 = 2;
const F_FINALIZED: u8 = 4;

const K_INSTANCE: u8 = 0;
const K_STR: u8 = 1;
const K_INT: u8 = 2;
const K_FLOAT: u8 = 3;
const K_COMPLEX: u8 = 4;
const K_TUPLE: u8 = 5;
const K_LIST: u8 = 6;
const K_DICT: u8 = 7;
const K_SET: u8 = 8;
const K_FROZENSET: u8 = 9;
const K_BYTES: u8 = 10;
const K_BYTEARRAY: u8 = 11;
const K_TYPE: u8 = 12;
const K_FUNCTION: u8 = 13;
const K_METHOD: u8 = 14;
const K_MODULE: u8 = 15;
const K_CELL: u8 = 16;
const K_CODE: u8 = 17;
const K_GENERATOR: u8 = 18;
const K_EXCEPTION: u8 = 19;
const K_SLICE: u8 = 20;
const K_RANGE: u8 = 21;
const K_BIG_RANGE: u8 = 22;
const K_ITER: u8 = 23;
const K_PROPERTY: u8 = 24;
const K_STATIC_METHOD: u8 = 25;
const K_CLASS_METHOD: u8 = 26;
const K_SUPER: u8 = 27;
const K_DICT_VIEW: u8 = 28;
const K_ASYNC_GEN_VALUE: u8 = 29;
const K_OPAQUE: u8 = 30;
const K_HOST: u8 = 31;

const I_LIST: u8 = 0;
const I_TUPLE: u8 = 1;
const I_STR: u8 = 2;
const I_BYTES: u8 = 3;
const I_RANGE: u8 = 4;
const I_DICT: u8 = 5;
const I_SET: u8 = 6;
const I_SEQ: u8 = 7;
const I_CALL: u8 = 8;
const I_REVERSED: u8 = 9;
const I_ENUMERATE: u8 = 10;
const I_ZIP: u8 = 11;
const I_MAP: u8 = 12;
const I_FILTER: u8 = 13;
const I_EMPTY: u8 = 14;

const G_CREATED: u8 = 0;
const G_SUSPENDED: u8 = 1;
const G_DONE: u8 = 2;

/// How deep tuples and frozensets in keys may be nested.
const MOST_NESTED: usize = 1000;
const NESTED: &str = "a key that is nested too deeply";

/// What a state needs to be read by: the encoding of functions, and this one.
fn fingerprint() -> u64 {
    lumen_vm::bytecode::image::fingerprint(crate::image::VERSION | FORMAT << 48)
}

impl Interp {
    /// Have states refer to `value`, an object of the host, by `name` instead of holding what it is. The interpreter
    /// that loads a state has to be given an object with the same name.
    pub fn set_permanent(&mut self, name: &str, value: &Value) {
        self.native_state::<anchors::Permanent>().0.set(name, value.clone());
    }

    /// Everything that the scripts have, for [`Interp::restore_state`] in this or another process. With it go the
    /// values `held`, which the host keeps to go on with: the modules of `sys.modules` are there anyway. The scripts
    /// can go on afterwards as if nothing had happened.
    ///
    /// This fails while code runs. What the host itself keeps is not in it: limits, permissions, the platform and
    /// where output goes are those of the interpreter that loads it.
    pub fn save_state(&mut self, held: &[Value]) -> Result<Vec<u8>, StateError> {
        self.check_idle("save")?;
        self.flush_out();
        let body = Saver::new(self).all(held)?;
        let saved = Saved { language: LANGUAGE, fingerprint: fingerprint(), lumen_version: crate::image::lumen_version(), body: &body };
        Ok(saved.encode()?)
    }

    /// Go on with a `state` that [`Interp::save_state`] made: the values that were held. This interpreter has to be
    /// made like the one that was saved, with the same host modules and permanent objects. Its `sys.modules` become
    /// those of the state.
    ///
    /// If this fails, nothing has changed. Only load what this host has saved itself: a state is code that runs.
    pub fn restore_state(&mut self, state: &[u8]) -> Result<Vec<Value>, StateError> {
        self.check_idle("load a state")?;
        let body = Saved::read(state, LANGUAGE, fingerprint(), crate::image::lumen_version())?;
        self.flush_out();
        let modules: Vec<(Value, Value, u64)> = entries(&self.modules);
        let born = self.native_state::<anchors::Born>().0.len();
        match Loader::load(self, body) {
            Ok(held) => Ok(held),
            Err(why) => {
                self.native_state::<anchors::Born>().0.truncate(born);
                self.bump_type_epoch();
                refill(&self.modules, modules);
                Err(why.into())
            }
        }
    }
}

impl Interp {
    fn check_idle(&self, to: &str) -> Result<(), StateError> {
        let why = if self.py_depth() > 0 || !self.sh.segs.is_empty() {
            "code runs"
        } else if self.other_threads() {
            "other threads run"
        } else if self.mon.active {
            "tracing or monitoring is on"
        } else {
            return Ok(());
        };
        Err(format!("cannot {to} while {why}").into())
    }
}

/// The entries of a dict or set with their hashes, in order.
fn entries(dict: &Obj) -> Vec<(Value, Value, u64)> {
    match &dict.kind {
        crate::object::Kind::Dict(d) => d.borrow().iter().map(|e| (e.key.clone(), e.val.clone(), e.hash)).collect(),
        _ => Vec::new(),
    }
}

fn refill(dict: &Obj, entries: Vec<(Value, Value, u64)>) {
    if let crate::object::Kind::Dict(d) = &dict.kind {
        let mut d = d.borrow_mut();
        d.clear();
        for (key, val, hash) in entries {
            d.insert_new(hash as i64, key, val);
        }
    }
}
