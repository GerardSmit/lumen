//! Python bytecode images (AOT-BC): a module's code object tree and the shared-VM prototype of
//! every code object, in the shared-VM image container. The code objects keep what Python asks
//! of them (names, line tables, tracing facts); the prototypes go through the shared codec
//! (`lumen_vm::bytecode::image`), so a loaded image runs without the compiler. Code objects are
//! numbered in the order the tree meets them, and prototypes name the code object they belong to
//! by that number. Constants other than code objects and natives use the `marshal` encoding.

use std::collections::HashMap;
use std::rc::Rc;

use lumen_common::aot::vm_image::{self, Image};
use lumen_common::aot::wire::{Reader, Writer};
use lumen_common::aot::{version_bytes, Language};
use lumen_vm::bytecode::image::{self, Decode, Encode};

use crate::bytecode::{Code, CodeInfo};
use crate::ir::natives;
use crate::jump::IrBlocks;
use crate::object::{is_name, Kind, Obj, Value};
use crate::shared::{CodeSlot, PyProto};
use crate::vm::Interp;

/// Bumped when the encoding below changes.
pub(crate) const VERSION: u64 = 0x5059_0003;

const K_NONE: u8 = 0;
const K_FALSE: u8 = 1;
const K_TRUE: u8 = 2;
const K_INT: u8 = 3;
const K_FLOAT: u8 = 4;
const K_ELLIPSIS: u8 = 5;
const K_CODE: u8 = 6;
const K_MARSHAL: u8 = 7;
const K_NOT_IMPLEMENTED: u8 = 8;
const K_CODE_REF: u8 = 9;
const K_NATIVE: u8 = 10;
const K_UNBOUND: u8 = 11;

/// Code objects nest deeper than any compiler emits: rejected before the stack runs out.
const MAX_DEPTH: usize = 200;

fn strs(w: &mut Writer, v: &[Rc<str>]) {
    w.usize(v.len());
    v.iter().for_each(|s| w.str(s));
}

fn read_strs(r: &mut Reader<'_>) -> Result<Vec<Rc<str>>, String> {
    Ok((0..r.count()?).map(|_| r.str().map(Rc::from)).collect::<Result<_, _>>()?)
}

fn flags(w: &mut Writer, v: &[bool]) {
    w.usize(v.len());
    v.iter().for_each(|&b| w.bool(b));
}

fn read_flags(r: &mut Reader<'_>) -> Result<Vec<bool>, String> {
    Ok((0..r.count()?).map(|_| r.bool()).collect::<Result<_, _>>()?)
}

fn ints(w: &mut Writer, v: &[u32]) {
    w.usize(v.len());
    v.iter().for_each(|&i| w.uv(u64::from(i)));
}

fn read_ints(r: &mut Reader<'_>) -> Result<Vec<u32>, String> {
    Ok((0..r.count()?).map(|_| r.u32()).collect::<Result<_, _>>()?)
}

/// Both halves of the image encoding of Python: the code objects, and the constants and data of
/// the prototypes.
struct Codec<'a> {
    it: &'a mut Interp,
    /// The code objects by number; while decoding, a slot is empty until its object is built.
    codes: Vec<Option<Rc<Code>>>,
    numbers: HashMap<*const Code, u32>,
    depth: usize,
}

impl<'a> Codec<'a> {
    fn new(it: &'a mut Interp) -> Self {
        Codec { it, codes: Vec::new(), numbers: HashMap::new(), depth: 0 }
    }

    fn msg(&mut self, e: Obj) -> String {
        self.it.exc_message(&e)
    }

    fn name(&mut self, s: &str) -> Obj {
        self.it.names.borrow_mut().get(s.as_bytes())
    }

    fn encode_code(&mut self, w: &mut Writer, c: &Rc<Code>) -> Result<(), String> {
        CodeSlot::proto(c).ok_or_else(|| CodeSlot::why(c))?;
        w.str(&c.name);
        w.str(&c.qualname);
        w.str(&c.filename);
        w.uv(u64::from(c.first_line));
        ints(w, c.lines());
        w.usize(c.consts.len());
        for k in &c.consts {
            self.write_value(w, k, true)?;
        }
        w.usize(c.names.len());
        for n in &c.names {
            let v = Value::Obj(n.clone());
            w.str(v.as_str().ok_or("a name that is not a str")?);
        }
        strs(w, &c.varnames);
        strs(w, &c.cellvars);
        strs(w, &c.freevars);
        w.uv(u64::from(c.argcount));
        w.uv(u64::from(c.posonly));
        w.uv(u64::from(c.kwonly));
        w.uv(u64::from(c.flags));
        w.usize(c.cell_args.len());
        for &(a, b) in &c.cell_args {
            w.uv(u64::from(a));
            w.uv(u64::from(b));
        }
        match &c.doc {
            Some(d) => {
                w.bool(true);
                self.write_value(w, d, true)?;
            }
            None => w.bool(false),
        }
        let info = c.info();
        flags(w, &info.line_starts);
        flags(w, &info.targets);
        match &info.blocks {
            Some(b) => {
                w.bool(true);
                b.encode(w);
            }
            None => w.bool(false),
        }
        Ok(())
    }

    /// A constant. With `define`, code objects the image has not met are written in full;
    /// otherwise they must have been.
    fn write_value(&mut self, w: &mut Writer, v: &Value, define: bool) -> Result<(), String> {
        match v {
            Value::None => w.u8(K_NONE),
            Value::Bool(false) => w.u8(K_FALSE),
            Value::Bool(true) => w.u8(K_TRUE),
            Value::Int(i) => {
                w.u8(K_INT);
                w.iv(*i);
            }
            Value::Float(f) => {
                w.u8(K_FLOAT);
                w.f64(*f);
            }
            Value::Ellipsis => w.u8(K_ELLIPSIS),
            Value::NotImplemented => w.u8(K_NOT_IMPLEMENTED),
            Value::Unbound => w.u8(K_UNBOUND),
            Value::Obj(o) => match &o.kind {
                Kind::Code(c) => {
                    if let Some(&n) = self.numbers.get(&Rc::as_ptr(c)) {
                        w.u8(K_CODE_REF);
                        w.uv(u64::from(n));
                    } else if define {
                        let c = c.clone();
                        self.numbers.insert(Rc::as_ptr(&c), self.codes.len() as u32);
                        self.codes.push(Some(c.clone()));
                        w.u8(K_CODE);
                        return self.encode_code(w, &c);
                    } else {
                        return Err(format!("{}: a code object outside the image", c.qualname));
                    }
                }
                Kind::Native(n) => {
                    if natives::lookup(n.name).is_none() {
                        return Err(format!("the native function {} has no image encoding", n.name));
                    }
                    w.u8(K_NATIVE);
                    w.str(n.name);
                }
                _ => {
                    let bytes = crate::builtins::marshalm::marshal::dump_bytes(self.it, v, 5).map_err(|e| self.msg(e))?;
                    w.u8(K_MARSHAL);
                    w.bytes(&bytes);
                }
            },
        }
        Ok(())
    }

    fn decode_code(&mut self, r: &mut Reader<'_>) -> Result<Rc<Code>, String> {
        let tag = r.u8()?;
        self.decode_code_after(r, tag)
    }

    fn decode_code_after(&mut self, r: &mut Reader<'_>, tag: u8) -> Result<Rc<Code>, String> {
        match tag {
            K_CODE => self.decode_new_code(r),
            K_CODE_REF => {
                let n = r.u32()? as usize;
                self.codes.get(n).and_then(Option::clone).ok_or_else(|| "a code object that is not built yet".into())
            }
            _ => Err("expected a code object".into()),
        }
    }

    fn decode_new_code(&mut self, r: &mut Reader<'_>) -> Result<Rc<Code>, String> {
        if self.depth > MAX_DEPTH {
            return Err("code objects nest too deeply".into());
        }
        self.depth += 1;
        let number = self.codes.len();
        self.codes.push(None);
        let name = r.str()?.into();
        let qualname = r.str()?.into();
        let filename = r.str()?.into();
        let first_line = r.u32()?;
        let lines = read_ints(r)?;
        let consts = (0..r.count()?).map(|_| self.read_value(r)).collect::<Result<Vec<_>, _>>()?;
        let names = (0..r.count()?)
            .map(|_| {
                let s = r.str()?;
                Ok(self.name(s))
            })
            .collect::<Result<Vec<_>, String>>()?;
        let varnames = read_strs(r)?;
        let cellvars = read_strs(r)?;
        let freevars = read_strs(r)?;
        let argcount = r.u32()?;
        let posonly = r.u32()?;
        let kwonly = r.u32()?;
        let flags = r.u32()?;
        let cell_args = (0..r.count()?).map(|_| Ok((r.u32()?, r.u32()?))).collect::<Result<Vec<_>, String>>()?;
        let doc = if r.bool()? { Some(self.read_value(r)?) } else { None };
        let line_starts = read_flags(r)?;
        let targets = read_flags(r)?;
        let blocks = if r.bool()? { Some(IrBlocks::decode(r)?) } else { None };
        let code = Rc::new(Code {
            name,
            qualname,
            filename,
            first_line,
            line_table: std::cell::OnceCell::from(lines),
            consts,
            names,
            varnames,
            cellvars,
            freevars,
            argcount,
            posonly,
            kwonly,
            flags,
            cell_args,
            doc,
            pyobj: Default::default(),
            info: std::cell::OnceCell::from(CodeInfo { line_starts, targets, blocks }),
            shared: Default::default(),
        });
        self.codes[number] = Some(code.clone());
        self.depth -= 1;
        Ok(code)
    }

    fn read_value(&mut self, r: &mut Reader<'_>) -> Result<Value, String> {
        Ok(match r.u8()? {
            K_NONE => Value::None,
            K_FALSE => Value::Bool(false),
            K_TRUE => Value::Bool(true),
            K_INT => Value::Int(r.iv()?),
            K_FLOAT => Value::Float(r.f64()?),
            K_ELLIPSIS => Value::Ellipsis,
            K_NOT_IMPLEMENTED => Value::NotImplemented,
            K_UNBOUND => Value::Unbound,
            tag @ (K_CODE | K_CODE_REF) => Value::Obj(Code::object(&self.decode_code_after(r, tag)?)),
            K_NATIVE => {
                let name = r.str()?;
                natives::lookup(name).ok_or_else(|| format!("the interpreter has no native function {name}"))?
            }
            K_MARSHAL => {
                let bytes = r.bytes()?;
                let (v, n) = crate::builtins::marshalm::marshal::load_bytes(self.it, bytes, false, false).map_err(|e| self.msg(e))?;
                if n != bytes.len() {
                    return Err("trailing bytes after a marshalled constant".into());
                }
                match v.as_str().filter(|s| is_name(s.as_bytes())) {
                    Some(s) => Value::Obj(self.name(s)),
                    None => v,
                }
            }
            _ => return Err("unknown constant kind".into()),
        })
    }

    fn number(&self, code: &std::rc::Weak<Code>) -> Result<u32, String> {
        self.numbers.get(&code.as_ptr()).copied().ok_or_else(|| "a prototype of a code object outside the image".into())
    }
}

impl Encode<Interp> for Codec<'_> {
    fn encode_value(&mut self, w: &mut Writer, v: &Value) -> Result<(), String> {
        self.write_value(w, v, false)
    }

    fn encode_data(&mut self, w: &mut Writer, d: &PyProto) -> Result<(), String> {
        w.uv(u64::from(self.number(&d.code)?));
        ints(w, &d.pcmap);
        ints(w, &d.inplace);
        w.uv(u64::from(d.nlocals));
        w.uv(u64::from(d.low));
        w.uv(u64::from(d.hi_base));
        w.u8(d.cell_base);
        w.u8(d.ncells);
        w.uv(u64::from(d.nconsts));
        w.usize(d.dead.len());
        for &(pc, regs) in d.dead.iter() {
            w.uv(u64::from(pc));
            regs.iter().for_each(|&r| w.u8(r));
        }
        w.bool(d.gen);
        w.usize(d.ns_at);
        w.bool(d.twin);
        w.bool(d.ir);
        Ok(())
    }
}

impl Decode<Interp> for Codec<'_> {
    fn decode_value(&mut self, r: &mut Reader<'_>) -> Result<Value, String> {
        self.read_value(r)
    }

    fn decode_data(&mut self, r: &mut Reader<'_>, _: usize) -> Result<PyProto, String> {
        let n = r.u32()? as usize;
        let code = self.codes.get(n).and_then(Option::as_ref).map(Rc::downgrade).ok_or("a prototype of a code object outside the image")?;
        let pcmap = read_ints(r)?.into();
        let inplace = read_ints(r)?.into();
        let nlocals = u16::try_from(r.uv()?).map_err(|_| "too many locals")?;
        let low = u16::try_from(r.uv()?).map_err(|_| "too many locals")?;
        let hi_base = u16::try_from(r.uv()?).map_err(|_| "too many locals")?;
        let cell_base = r.u8()?;
        let ncells = r.u8()?;
        let nconsts = r.u32()?;
        let dead = (0..r.count()?).map(|_| Ok((r.u32()?, [r.u8()?, r.u8()?, r.u8()?]))).collect::<Result<Vec<_>, String>>()?.into();
        let gen = r.bool()?;
        let ns_at = r.usize()?;
        let twin = r.bool()?;
        let ir = r.bool()?;
        Ok(PyProto { code, pcmap, inplace, nlocals, low, hi_base, cell_base, ncells, nconsts, dead, gen, ns_at, twin, ir })
    }
}

/// The code objects of a saved state: each is written where it is met first, with the prototypes of what is in it.
#[derive(Default)]
pub(crate) struct Codes {
    codes: Vec<Option<Rc<Code>>>,
    numbers: HashMap<*const Code, u32>,
}

impl Codes {
    pub(crate) fn write(&mut self, it: &mut Interp, w: &mut Writer, code: &Rc<Code>) -> Result<(), String> {
        let first = self.codes.len();
        let mut codec = Codec::new(it);
        std::mem::swap(&mut codec.codes, &mut self.codes);
        std::mem::swap(&mut codec.numbers, &mut self.numbers);
        let done = codec.write_tree(w, code, first);
        std::mem::swap(&mut codec.codes, &mut self.codes);
        std::mem::swap(&mut codec.numbers, &mut self.numbers);
        done
    }

    pub(crate) fn read(&mut self, it: &mut Interp, r: &mut Reader<'_>) -> Result<Rc<Code>, String> {
        let first = self.codes.len();
        let mut codec = Codec::new(it);
        std::mem::swap(&mut codec.codes, &mut self.codes);
        let done = codec.read_tree(r, first);
        std::mem::swap(&mut codec.codes, &mut self.codes);
        done
    }
}

impl Codec<'_> {
    fn write_tree(&mut self, w: &mut Writer, code: &Rc<Code>, first: usize) -> Result<(), String> {
        self.write_value(w, &Value::Obj(Code::object(code)), true)?;
        for n in first..self.codes.len() {
            let code = self.codes[n].clone().ok_or("a code object that was not written")?;
            let proto = CodeSlot::proto(&code).ok_or_else(|| CodeSlot::why(&code))?;
            let bytes = image::encode::<Interp>(proto, self)?;
            w.bytes(&bytes);
        }
        Ok(())
    }

    fn read_tree(&mut self, r: &mut Reader<'_>, first: usize) -> Result<Rc<Code>, String> {
        let root = self.decode_code(r)?;
        for n in first..self.codes.len() {
            let code = self.codes[n].clone().ok_or("a code object that is not built yet")?;
            let proto = image::decode::<Interp>(r.bytes()?, self)?;
            crate::shared::keep_interpreted(&proto);
            code.shared.preset(proto);
        }
        Ok(root)
    }
}

pub fn lumen_version() -> [u8; 16] {
    version_bytes(env!("CARGO_PKG_VERSION"))
}

/// The image of module code `code`, run as `filename`.
pub fn encode(it: &mut Interp, code: &Rc<Code>, filename: &str) -> Result<Vec<u8>, String> {
    let mut codec = Codec::new(it);
    let mut w = Writer::new();
    codec.write_value(&mut w, &Value::Obj(Code::object(code)), true)?;
    let count = codec.codes.len();
    w.usize(count);
    for n in 0..count {
        let code = codec.codes[n].clone().ok_or("a code object that was not written")?;
        let proto = CodeSlot::proto(&code).ok_or_else(|| CodeSlot::why(&code))?;
        let bytes = image::encode::<Interp>(proto, &mut codec)?;
        w.bytes(&bytes);
    }
    let body = w.finish();
    vm_image::encode(&Image {
        language: Language::Python,
        fingerprint: image::fingerprint(VERSION),
        lumen_version: lumen_version(),
        entry: filename,
        protos: &body,
        lang: &[],
    })
    .map_err(str::to_owned)
}

/// The module code and filename of an image.
pub fn decode(it: &mut Interp, bytes: &[u8]) -> Result<(Rc<Code>, String), String> {
    let img = vm_image::parse(bytes)?;
    if img.language != Language::Python {
        return Err("not a Python bytecode image".into());
    }
    let mut codec = Codec::new(it);
    if img.fingerprint != image::fingerprint(VERSION) || img.lumen_version != lumen_version() {
        return Err("bytecode image from another Lumen build (recompile it)".into());
    }
    let mut r = Reader::new(img.protos);
    let root = codec.decode_code(&mut r)?;
    if r.count()? != codec.codes.len() || codec.codes.iter().any(Option::is_none) {
        return Err("the prototypes of the image do not match its code objects".into());
    }
    let codes: Vec<Rc<Code>> = codec.codes.iter().flatten().cloned().collect();
    for code in &codes {
        let proto = image::decode::<Interp>(r.bytes()?, &mut codec)?;
        crate::shared::keep_interpreted(&proto);
        code.shared.preset(proto);
    }
    if !r.is_empty() {
        return Err("trailing bytes after the prototypes".into());
    }
    Ok((root, img.entry.to_owned()))
}
