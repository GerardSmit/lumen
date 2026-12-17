//! Optional native image appended to a portable JavaScript bytecode section.

use std::borrow::Cow;
use std::rc::Rc;
use std::sync::Arc;

use lumen_common::aot::wire::{Reader, Writer};
use lumen_common::aot::{version_bytes, Language};
use lumen_common::bytes::Bytes;
use lumen_vm::bytecode::jit::aot;
use lumen_vm::bytecode::Proto;

use super::fingerprint;
use crate::bytecode::shared::{closure, JsLang};
use crate::bytecode::{serialize, Chunk};
use crate::interpreter::Interp;
use crate::snapshot::SplitUnit;

fn lumen_version() -> [u8; 16] {
    version_bytes(crate::precompiled::LUMEN_VERSION)
}

fn decode_chunks(ast: &Arc<[u8]>, bodies: &Arc<[u8]>, section: &Arc<[u8]>) -> Result<Vec<(usize, Rc<Chunk>)>, String> {
    let bodies = bodies.clone();
    let split = SplitUnit::new(
        Bytes::owned(ast.clone()),
        Rc::from(""),
        None,
        Box::new(move |start: usize, len: usize| {
            start
                .checked_add(len)
                .and_then(|end| bodies.get(start..end))
                .map(|b| Cow::Owned(b.to_vec()))
                .ok_or_else(|| "body out of range".to_string())
        }),
    )?;
    serialize::attach_unit(Bytes::owned(section.clone()), &split)?;
    serialize::unit_chunks(&split)
}

/// The shared-loop prototypes of the chunks that have one, by function index.
fn protos_of(chunks: &[(usize, Rc<Chunk>)]) -> Vec<(usize, Rc<Proto<JsLang>>)> {
    chunks
        .iter()
        .filter_map(|(idx, chunk)| closure(chunk).map(|c| (*idx, c.proto.clone())))
        .collect()
}

/// The native image of a unit (its AST and function bodies as the bundle encodes them, and its
/// bytecode `section`), to be stored after the section: the function indices it covers and the
/// shared JIT's AOT container (`lumen_vm::bytecode::jit::aot`). `None` when no prototype compiled.
pub(crate) fn native_tail(lang: &JsLang, ast: &Arc<[u8]>, bodies: &Arc<[u8]>, section: &Arc<[u8]>) -> Result<Option<Vec<u8>>, String> {
    let a = decode_chunks(ast, bodies, section)?;
    let b = decode_chunks(ast, bodies, section)?;
    let (pa, pb) = (protos_of(&a), protos_of(&b));
    if pa.iter().map(|p| p.0).ne(pb.iter().map(|p| p.0)) {
        return Err("two decodes of a unit disagree".into());
    }
    let first: Vec<_> = pa.iter().map(|p| p.1.clone()).collect();
    let twin: Vec<_> = pb.iter().map(|p| p.1.clone()).collect();
    let (image, skipped) = aot::encode(lang, Language::JavaScript, lumen_version(), fingerprint(), &[], &first, &twin)?;
    if std::env::var_os("LUMEN_VM_JIT_LOG").is_some() {
        for (name, why) in &skipped {
            eprintln!("[aot] {name}: interpreted ({why})");
        }
    }
    let Some(image) = image else {
        return Ok(None);
    };
    let mut w = Writer::new();
    w.usize(pa.len());
    for (idx, _) in &pa {
        w.usize(*idx);
    }
    w.bytes(&image);
    Ok(Some(w.finish()))
}

/// Install the machine code of a unit's `tail` (see [`native_tail`]) on the prototypes of its
/// chunks, which are decoded now; the number of prototypes that got code. `ast` is the unit's
/// decoded AST with its bytecode section attached.
pub(crate) fn install_native(i: &mut Interp, ast: &Rc<SplitUnit>, tail: &[u8]) -> Result<usize, String> {
    let mut r = Reader::new(tail);
    let n = r.count()?;
    let mut indices = Vec::with_capacity(n);
    for _ in 0..n {
        indices.push(r.usize()?);
    }
    let container = r.bytes()?;
    if !r.is_empty() {
        return Err("trailing bytes after the native image".into());
    }
    let (language, _, meta) = aot::parts(container)?;
    if language != Language::JavaScript {
        return Err("not a JavaScript native image".into());
    }
    let mut protos = Vec::with_capacity(indices.len());
    for idx in indices {
        let f = ast.function(idx)?;
        serialize::attach_now(&f);
        let Some(Some(chunk)) = f.code.get() else {
            return Err("a function of the native image has no chunk".into());
        };
        let Some(closure) = closure(chunk) else {
            return Err("a function of the native image does not translate".into());
        };
        protos.push(closure.proto.clone());
    }
    Ok(aot::install(JsLang::of(i), &protos, container, meta, lumen_version(), fingerprint()))
}
