//! Shared-format images of JS prototypes: a chunk's translated prototype through the shared
//! image codec (`lumen_vm::bytecode::image`) with JS's constants and translation tables, and a
//! unit's machine code through the shared JIT's ahead-of-time path
//! (`lumen_vm::bytecode::jit::aot`).
//!
//! An image is read back against the chunk it was made from: the extension instructions name JS
//! ops by pc, and a chunk's function templates are the unit's AST nodes, so the chunk (the
//! bytecode section's entry) stays the source of everything the interpreter needs and the
//! prototype image is its translation, stored after it (see `bytecode::serialize`). The native
//! image of a unit is stored after the unit's bytecode section.

use std::rc::Rc;

use lumen_common::aot::wire::{Reader, Writer};
use lumen_vm::bytecode::image::{self, ImageCodec};
use lumen_vm::bytecode::{Closure, Proto};

use super::translate::{self, Data};
use super::JsLang;
use crate::bytecode::{prim_const, serialize, Chunk};
use crate::value::Value;

#[cfg(feature = "jit")]
mod native;
#[cfg(feature = "jit")]
pub(crate) use native::{install_native, native_tail};

/// Bumped when the translation (`translate`, the extension ops) changes in a way that makes
/// images made before it wrong.
// Derived constructors now return the raw result to their JS caller.
// Older images also predate the guarded iterator step and append fixes.
const TRANSLATION: u64 = 4;

const CONST_TAGS: prim_const::Tags = prim_const::Tags {
    undefined: 0,
    empty: Some(1),
    null: 2,
    false_: 3,
    true_: 4,
    num: 5,
    str: 6,
    bigint: 7,
};

/// Strings are length-prefixed UTF-8, numbers are the little-endian bits.
struct ConstSink<'a>(&'a mut Writer);

impl prim_const::Sink for ConstSink<'_> {
    fn tag(&mut self, tag: u8) {
        self.0.u8(tag);
    }
    fn num(&mut self, n: f64) {
        self.0.f64(n);
    }
    fn str(&mut self, s: &str) {
        self.0.str(s);
    }
    fn sign(&mut self, negative: bool) {
        self.0.bool(negative);
    }
}

struct ConstSource<'a, 'b>(&'a mut Reader<'b>);

impl prim_const::Source for ConstSource<'_, '_> {
    fn tag(&mut self) -> Result<u8, String> {
        Ok(self.0.u8()?)
    }
    fn num(&mut self) -> Result<f64, String> {
        Ok(self.0.f64()?)
    }
    fn str(&mut self) -> Result<&str, String> {
        Ok(self.0.str()?)
    }
    fn sign(&mut self) -> Result<bool, String> {
        Ok(self.0.bool()?)
    }
}

/// The JS half of the image encoding: constants (the primitive literals of a chunk and the
/// translator's own) and [`Data`]. `chunk` is the chunk a decoded prototype belongs to.
pub(crate) struct JsCodec {
    chunk: *const Chunk,
}

impl ImageCodec<JsLang> for JsCodec {
    fn version(&self) -> u64 {
        let mut h = lumen_common::fasthash::FNV1A64_OFFSET;
        for part in [TRANSLATION, serialize::FINGERPRINT, translate::ext::ITER_STEP as u64] {
            h = lumen_common::fasthash::fnv1a64(h, &part.to_le_bytes());
        }
        h
    }

    fn encode_const(&mut self, w: &mut Writer, v: &Value) -> Result<(), String> {
        prim_const::encode(&mut ConstSink(w), &CONST_TAGS, v)
    }

    fn decode_const(&mut self, r: &mut Reader<'_>) -> Result<Value, String> {
        prim_const::decode(&mut ConstSource(r), &CONST_TAGS)
    }

    fn encode_data(&mut self, w: &mut Writer, d: &Data) -> Result<(), String> {
        d.write(w);
        Ok(())
    }

    fn decode_data(&mut self, r: &mut Reader<'_>) -> Result<Data, String> {
        Data::read(r, self.chunk)
    }
}

/// The fingerprint images of this build carry.
pub(crate) fn fingerprint() -> u64 {
    image::fingerprint::<JsLang>(&JsCodec { chunk: std::ptr::null() })
}

/// What the bytecode section stores after `chunk`: the image fingerprint and the prototype
/// image, or nothing when the chunk does not translate.
pub(crate) fn trailer(chunk: &Chunk) -> Vec<u8> {
    let bytes = match translate::translate(chunk)
        .and_then(|proto| image::encode(&proto, &mut JsCodec { chunk }))
    {
        Ok(bytes) => bytes,
        Err(why) => {
            if std::env::var_os("LUMEN_VM_JIT_LOG").is_some() {
                eprintln!("[aot] {}: no shared prototype ({why})", chunk.debug_name);
            }
            return Vec::new();
        }
    };
    let mut out = fingerprint().to_le_bytes().to_vec();
    out.extend_from_slice(&bytes);
    out
}

/// The prototype a [`trailer`] holds, `None` when there is none or it is from another build.
fn decode(chunk: *const Chunk, trailer: &[u8]) -> Result<Option<Rc<Proto<JsLang>>>, String> {
    if trailer.len() < 8 {
        return Ok(None);
    }
    let (head, bytes) = trailer.split_at(8);
    if u64::from_le_bytes(head.try_into().unwrap()) != fingerprint() {
        return Ok(None);
    }
    image::decode::<JsLang>(bytes, &mut JsCodec { chunk }).map(Some)
}

/// Give `chunk` the prototype of its `trailer` as its shared-loop function. An absent or
/// foreign image leaves the chunk to translate on first use; a malformed one is an error.
pub(crate) fn attach(chunk: &Rc<Chunk>, trailer: &[u8]) -> Result<(), String> {
    let Some(proto) = decode(Rc::as_ptr(chunk), trailer)? else {
        return Ok(());
    };
    if proto.nparams as usize != chunk.n_slots + 1 {
        return Err("prototype image does not match its chunk".into());
    }
    let _ = chunk.shared.set(Some(Box::new(Closure {
        proto,
        upvals: Box::new([]),
    })));
    Ok(())
}

/// [`attach`]'s checks without attaching.
pub(crate) fn validate(chunk: &Rc<Chunk>, trailer: &[u8]) -> Result<(), String> {
    match decode(Rc::as_ptr(chunk), trailer)? {
        Some(proto) if proto.nparams as usize != chunk.n_slots + 1 => Err("prototype image does not match its chunk".into()),
        _ => Ok(()),
    }
}
