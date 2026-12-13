//! Luau bytecode images (AOT-BC): a chunk's prototype tree through the shared image codec
//! (`lumen_vm::bytecode::image`), with Luau's constants (nil, booleans, numbers, strings, class
//! shapes) and prototype data.

use std::rc::Rc;

use lumen_common::aot::vm_image::{self, Image};
use lumen_common::aot::wire::{Reader, Writer};
use lumen_common::aot::{version_bytes, Language};
use lumen_vm::bytecode::image::{self, ImageCodec};
use lumen_vm::bytecode::Proto;

use crate::compile::{ClassShape, CompileTarget};
use crate::lang::ProtoInfo;
use crate::runtime::Runtime;
use crate::value::Value;

const K_NIL: u8 = 0;
const K_FALSE: u8 = 1;
const K_TRUE: u8 = 2;
const K_NUM: u8 = 3;
const K_STR: u8 = 4;
const K_CLASS: u8 = 5;

pub struct Codec;

impl ImageCodec<Runtime> for Codec {
    fn version(&self) -> u64 {
        0x4C55_4155_0001
    }

    fn encode_const(&mut self, w: &mut Writer, v: &Value) -> Result<(), String> {
        match v {
            Value::Nil => w.u8(K_NIL),
            Value::Bool(false) => w.u8(K_FALSE),
            Value::Bool(true) => w.u8(K_TRUE),
            Value::Num(n) => {
                w.u8(K_NUM);
                w.f64(*n);
            }
            Value::Str(s) => {
                w.u8(K_STR);
                w.bytes(s.as_bytes());
            }
            Value::Class(_) => {
                let (name, props, private_props, methods, private_methods) =
                    crate::class::shape_of(v).ok_or("a class constant that is not a declaration's shape")?;
                w.u8(K_CLASS);
                w.bytes(&name);
                w.usize(props.len());
                for p in &props {
                    w.bytes(p);
                }
                w.usize(private_props);
                w.usize(methods.len());
                for m in &methods {
                    w.bytes(m);
                }
                w.usize(private_methods);
            }
            other => return Err(format!("a {} constant has no image encoding", other.type_name())),
        }
        Ok(())
    }

    fn decode_const(&mut self, r: &mut Reader<'_>) -> Result<Value, String> {
        Ok(match r.u8()? {
            K_NIL => Value::Nil,
            K_FALSE => Value::Bool(false),
            K_TRUE => Value::Bool(true),
            K_NUM => Value::Num(r.f64()?),
            K_STR => <Runtime as CompileTarget>::str_const(r.bytes()?),
            K_CLASS => {
                let name = r.bytes()?;
                let props = (0..r.count()?).map(|_| r.bytes()).collect::<Result<Vec<_>, _>>()?;
                let private_props = r.usize()?;
                let methods = (0..r.count()?).map(|_| r.bytes()).collect::<Result<Vec<_>, _>>()?;
                let private_methods = r.usize()?;
                if !methods.iter().any(|m| *m == b"__init") || private_props > u16::MAX as usize || private_methods > u16::MAX as usize {
                    return Err("malformed class shape".into());
                }
                crate::class::from_shape(&ClassShape { name, props, private_props, methods, private_methods })
            }
            _ => return Err("unknown constant kind".into()),
        })
    }

    fn encode_data(&mut self, w: &mut Writer, d: &ProtoInfo) -> Result<(), String> {
        w.str(&d.src);
        w.uv(d.line as u64);
        w.bool(d.builtin);
        w.bool(d.main);
        w.bool(d.hinted);
        w.bool(d.native);
        w.usize(d.param_masks.len());
        for &m in d.param_masks.iter() {
            w.uv(m);
        }
        Ok(())
    }

    fn decode_data(&mut self, r: &mut Reader<'_>) -> Result<ProtoInfo, String> {
        Ok(ProtoInfo {
            src: Rc::from(r.str()?),
            line: r.u32()?,
            builtin: r.bool()?,
            main: r.bool()?,
            hinted: r.bool()?,
            native: r.bool()?,
            param_masks: (0..r.count()?).map(|_| r.uv()).collect::<Result<Vec<_>, _>>()?.into(),
        })
    }
}

pub fn fingerprint() -> u64 {
    image::fingerprint::<Runtime>(&Codec)
}

pub fn lumen_version() -> [u8; 16] {
    version_bytes(env!("CARGO_PKG_VERSION"))
}

/// The image of main prototype `p` of chunk `chunk`.
pub fn encode(p: &Proto<Runtime>, chunk: &str) -> Result<Vec<u8>, String> {
    let protos = image::encode(p, &mut Codec)?;
    vm_image::encode(&Image {
        language: Language::Luau,
        fingerprint: fingerprint(),
        lumen_version: lumen_version(),
        entry: chunk,
        protos: &protos,
        lang: &[],
    })
    .map_err(str::to_owned)
}

/// The main prototype and chunk name of an image (string constants intern through the
/// caller's scope).
pub fn decode(bytes: &[u8]) -> Result<(Rc<Proto<Runtime>>, String), String> {
    let img = vm_image::parse(bytes)?;
    if img.language != Language::Luau {
        return Err("not a Luau bytecode image".into());
    }
    if img.fingerprint != fingerprint() || img.lumen_version != lumen_version() {
        return Err("bytecode image from another Lumen build (recompile it)".into());
    }
    Ok((image::decode(img.protos, &mut Codec)?, img.entry.to_owned()))
}
