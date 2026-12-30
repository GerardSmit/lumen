//! Functions in a saved state: their bytecode, what describes them, and the source text that both refer to.

use std::rc::Rc;

use lumen_vm::bytecode::image::{decode_proto, encode_proto, Decode, Encode};
use lumen_vm::bytecode::{Closure, Proto};

use super::{Loader, Reader, Saver, Writer};
use crate::ast::{FnSource, Function};
use crate::bytecode::shared::{Data, IrFunction, Literal, Mark, Pattern, Spelled, Template, FN_CLASS, FN_KNOWN};
use crate::bytecode::shared::JsLang;
use crate::bytecode::{Chunk, IrFrame, IrRef};
use crate::interpreter::stack_trace::SourceFacts;
use crate::srctext::Src;
use crate::value::Value;

/// How deep the constants of a literal can be in each other.
const DEEPEST: usize = 200;


const READ: u8 = 0;
const WRITE: u8 = 1;
const CALL: u8 = 2;
const CONSTRUCT: u8 = 3;

const VALUE: u8 = 0;
const LIST: u8 = 1;
const RECORD: u8 = 2;
const FIELDS: u8 = 3;
const SPELLED: u8 = 4;
const PATTERN: u8 = 5;

impl Saver<'_> {
    pub fn source(&mut self, w: &mut Writer, src: &Src) {
        let at = src.key();
        if self.sources.refer(w, at) {
            return;
        }
        w.str(&src.pieces(0, src.len()).map(|pieces| pieces.concat()).unwrap_or_default());
        let facts = self.i.source_facts(src);
        w.str(&facts.name);
        w.uv(facts.body_start.into());
        w.iv(facts.offsets.0.into());
        w.iv(facts.offsets.1.into());
        w.bool(facts.classic_script.is_some());
        if let Some(script) = &facts.classic_script {
            for part in [&script.base_url, &script.nonce, &script.credentials_mode, &script.referrer_policy] {
                w.str(part);
            }
        }
        w.bool(facts.table.is_some());
        facts.table.iter().for_each(|table| w.bytes(table));
        self.kept.push(src.clone());
        self.sources.add(at);
    }

    /// What tells of a function: its name, its parameters, and its body where no bytecode is made of it.
    pub fn function(&mut self, w: &mut Writer, f: &Rc<Function>) {
        let at = Rc::as_ptr(f) as usize;
        if self.functions.refer(w, at) {
            return;
        }
        let src = match &f.source {
            FnSource::Range { src, .. } => src.clone(),
            _ => self.no_source.clone(),
        };
        self.source(w, &src);
        w.bytes(&crate::snapshot::encode_function(f, &src));
        self.functions.add(at);
    }

    pub fn proto(&mut self, w: &mut Writer, p: &Rc<Proto<JsLang>>, depth: usize) -> Result<(), String> {
        let at = Rc::as_ptr(p) as usize;
        if !self.protos.refer(w, at) {
            crate::ir::write_code(self.i, p)?;
            encode_proto(w, p, self, depth)?;
            self.protos.add(at);
        }
        Ok(())
    }

    pub fn closure(&mut self, w: &mut Writer, closure: &Closure<JsLang>) -> Result<(), String> {
        self.proto(w, &closure.proto, 0)?;
        w.usize(closure.upvals.len());
        closure.upvals.iter().for_each(|v| self.value(w, v));
        Ok(())
    }

    fn template(&mut self, w: &mut Writer, template: &Template) {
        w.usize(template.keys.len());
        template.keys.iter().for_each(|key| self.key(w, key));
    }

    fn literal(&mut self, w: &mut Writer, literal: &Literal, depth: usize) -> Result<(), String> {
        if depth > DEEPEST {
            return Err("a literal nests too deeply".into());
        }
        match literal {
            Literal::Value(v) => {
                w.u8(VALUE);
                self.value(w, v);
            }
            Literal::List(items) => {
                w.u8(LIST);
                w.usize(items.len());
                items.iter().try_for_each(|item| self.literal(w, item, depth + 1))?;
            }
            Literal::Record(template, values) => {
                w.u8(RECORD);
                let at = Rc::as_ptr(template) as usize;
                if !self.templates.refer(w, at) {
                    self.template(w, template);
                    self.templates.add(at);
                }
                values.iter().try_for_each(|value| self.literal(w, value, depth + 1))?;
            }
            Literal::Fields(fields) => {
                w.u8(FIELDS);
                w.usize(fields.len());
                for (key, value) in fields {
                    self.value(w, key);
                    self.literal(w, value, depth + 1)?;
                }
            }
            Literal::Spelled(spelled) => {
                w.u8(SPELLED);
                w.str(&spelled.text);
                w.bool(spelled.again.get());
            }
            Literal::Pattern(pattern) => {
                w.u8(PATTERN);
                w.str(&pattern.source);
                w.str(&pattern.flags);
            }
        }
        Ok(())
    }

    fn chunk(&mut self, w: &mut Writer, chunk: &Chunk) {
        let frame = chunk.ir_frame();
        w.usize(frame.names.len());
        frame.names.iter().for_each(|name| self.key(w, name));
        w.usize(frame.refs.len());
        for r in &frame.refs {
            let (kind, n) = match *r {
                IrRef::Read(n) => (READ, n),
                IrRef::Write(n) => (WRITE, n),
                IrRef::Site { construct, pos } => (if construct { CONSTRUCT } else { CALL }, pos),
            };
            w.u8(kind);
            w.uv(n.into());
        }
        w.usize(frame.params);
        w.usize(frame.slots);
        for slot in [frame.arguments, frame.rest] {
            w.uv(slot.map_or(0, |slot| u64::from(slot) + 1));
        }
        w.bool(frame.this);
        w.bool(frame.derived);
    }
}

impl Encode<JsLang> for Saver<'_> {
    fn encode_value(&mut self, w: &mut Writer, v: &Value) -> Result<(), String> {
        self.value(w, v);
        Ok(())
    }

    fn encode_data(&mut self, w: &mut Writer, data: &Data) -> Result<(), String> {
        let ir = data.ir.as_ref().ok_or("a function without its description")?;
        self.function(w, &ir.func);
        self.chunk(w, &ir.chunk);
        w.usize(ir.cleanup.len());
        ir.cleanup.iter().for_each(|pc| w.uv((*pc).into()));
        w.usize(ir.templates.len());
        ir.templates.iter().for_each(|template| self.template(w, template));
        w.usize(ir.own_keys.len());
        w.usize(ir.literals.len());
        ir.literals.iter().try_for_each(|literal| self.literal(w, literal, 0))?;
        w.usize(ir.lives.len());
        ir.lives.iter().flatten().for_each(|registers| w.uv(*registers));
        w.u8(data.fn_flags.get() & !FN_KNOWN);
        let (calls, marks) = data.sites();
        w.usize(calls.iter().filter(|site| **site != u32::MAX).count());
        for (pc, site) in calls.iter().enumerate().filter(|(_, site)| **site != u32::MAX) {
            w.usize(pc);
            w.uv((*site).into());
        }
        w.usize(marks.len());
        for (pc, mark) in marks {
            w.uv((*pc).into());
            w.u8(match mark {
                Mark::Inc => 0,
                Mark::Dec => 1,
                Mark::Same => 2,
            });
        }
        Ok(())
    }

    fn encode_child(&mut self, w: &mut Writer, p: &Rc<Proto<JsLang>>, depth: usize) -> Result<(), String> {
        self.proto(w, p, depth)
    }
}

impl Loader<'_> {
    pub fn source(&mut self, r: &mut Reader<'_>) -> Result<Src, String> {
        if let Some(src) = self.sources.refer(r)? {
            return Ok(src);
        }
        let src = Src::from(Rc::<str>::from(r.str()?));
        let name = r.str()?.to_owned();
        let body_start = r.u32()?;
        let mut offset = || i32::try_from(r.iv()?).map_err(|_| "a number out of range".to_owned());
        let offsets = (offset()?, offset()?);
        let classic_script = if r.bool()? {
            let mut part = || r.str().map(str::to_owned);
            let (base_url, nonce, credentials_mode, referrer_policy) = (part()?, part()?, part()?, part()?);
            Some(Rc::new(crate::ClassicScriptContext { base_url, nonce, credentials_mode, referrer_policy }))
        } else {
            None
        };
        let table = if r.bool()? { Some(r.bytes()?.to_vec()) } else { None };
        self.i.set_source_facts(&src, SourceFacts { name, body_start, offsets, classic_script, table });
        Ok(self.sources.add(src))
    }

    pub fn function(&mut self, r: &mut Reader<'_>) -> Result<Rc<Function>, String> {
        if let Some(f) = self.functions.refer(r)? {
            return Ok(f);
        }
        let src = self.source(r)?;
        let f = crate::snapshot::decode_function(r.bytes()?, src)?;
        Ok(self.functions.add(f))
    }

    pub fn proto(&mut self, r: &mut Reader<'_>, depth: usize) -> Result<Rc<Proto<JsLang>>, String> {
        if let Some(p) = self.protos.refer(r)? {
            return Ok(p);
        }
        let p = decode_proto(r, self, depth)?;
        Ok(self.protos.add(p))
    }

    pub fn closure(&mut self, r: &mut Reader<'_>) -> Result<Closure<JsLang>, String> {
        let proto = self.proto(r, 0)?;
        let upvals = (0..r.count()?).map(|_| self.value(r)).collect::<Result<Box<[Value]>, _>>()?;
        if upvals.len() != usize::from(proto.nupvals) {
            return Err("a function with other captured variables".into());
        }
        Ok(Closure::new(proto, upvals))
    }

    fn template(&mut self, r: &mut Reader<'_>) -> Result<Template, String> {
        let keys = (0..r.count()?).map(|_| self.key(r)).collect::<Result<_, _>>()?;
        Ok(Template { keys, props: Default::default() })
    }

    fn literal(&mut self, r: &mut Reader<'_>, depth: usize) -> Result<Literal, String> {
        if depth > DEEPEST {
            return Err("a literal nests too deeply".into());
        }
        Ok(match r.u8()? {
            VALUE => Literal::Value(self.value(r)?),
            LIST => Literal::List((0..r.count()?).map(|_| self.literal(r, depth + 1)).collect::<Result<_, _>>()?),
            RECORD => {
                let template = match self.templates.refer(r)? {
                    Some(template) => template,
                    None => {
                        let template = Rc::new(self.template(r)?);
                        self.templates.add(template)
                    }
                };
                let values = (0..template.keys.len()).map(|_| self.literal(r, depth + 1)).collect::<Result<_, _>>()?;
                Literal::Record(template, values)
            }
            FIELDS => {
                let count = r.count()?;
                let field = |_| Ok::<_, String>((self.value(r)?, self.literal(r, depth + 1)?));
                Literal::Fields((0..count).map(field).collect::<Result<_, _>>()?)
            }
            SPELLED => {
                let text = std::sync::Arc::new(r.str()?.to_owned());
                Literal::Spelled(Box::new(Spelled { text, again: r.bool()?.into(), made: Default::default() }))
            }
            PATTERN => Literal::Pattern(Box::new(Pattern::new(r.str()?.to_owned(), r.str()?.to_owned()))),
            _ => return Err("an unknown kind of literal".into()),
        })
    }

    fn chunk(&mut self, r: &mut Reader<'_>) -> Result<Rc<Chunk>, String> {
        let names = (0..r.count()?).map(|_| self.key(r)).collect::<Result<Vec<_>, _>>()?;
        let mut refs = Vec::new();
        for _ in 0..r.count()? {
            let (kind, n) = (r.u8()?, r.u32()?);
            refs.push(match kind {
                READ | WRITE if n as usize >= names.len() => return Err("a name that is not there".into()),
                READ => IrRef::Read(n),
                WRITE => IrRef::Write(n),
                CALL | CONSTRUCT => IrRef::Site { construct: kind == CONSTRUCT, pos: n },
                _ => return Err("an unknown kind of reference".into()),
            });
        }
        let mut small = || u16::try_from(r.uv()?).map_err(|_| "a frame too large".to_owned());
        let (params, slots) = (small()?.into(), small()?.into());
        let [arguments, rest] = [small()?.checked_sub(1), small()?.checked_sub(1)];
        Ok(Chunk::for_ir(&IrFrame { names, refs, params, slots, arguments, rest, this: r.bool()?, derived: r.bool()? }))
    }
}

impl Decode<JsLang> for Loader<'_> {
    fn decode_value(&mut self, r: &mut Reader<'_>) -> Result<Value, String> {
        self.value(r)
    }

    fn decode_data(&mut self, r: &mut Reader<'_>, words: usize) -> Result<Data, String> {
        let func = self.function(r)?;
        let chunk = self.chunk(r)?;
        let cleanup = (0..r.count()?).map(|_| r.u32()).collect::<Result<_, _>>()?;
        let templates = (0..r.count()?).map(|_| self.template(r)).collect::<Result<_, _>>()?;
        let own_keys = u16::try_from(r.usize()?).map_err(|_| "too many keys")?;
        let own_keys = std::iter::repeat_with(Default::default).take(own_keys.into()).collect();
        let literals = (0..r.count()?).map(|_| self.literal(r, 0)).collect::<Result<_, _>>()?;
        let lives = (0..r.count()?).map(|_| Ok([r.uv()?, r.uv()?, r.uv()?, r.uv()?])).collect::<Result<_, String>>()?;
        let flags = r.u8()?;
        let mut calls = vec![u32::MAX; words + 1];
        for _ in 0..r.count()? {
            let (pc, site) = (r.usize()?, r.u32()?);
            *calls.get_mut(pc).ok_or("a call that is not there")? = site;
        }
        let mut marks = Vec::new();
        for _ in 0..r.count()? {
            let pc = r.u32()?;
            marks.push((pc, *[Mark::Inc, Mark::Dec, Mark::Same].get(usize::from(r.u8()?)).ok_or("an unknown kind of operation")?));
        }
        let _ = func.code.set(Some(chunk.clone()));
        let ir = IrFunction { func, chunk, cleanup, templates, own_keys, literals, lives, later: None, mould: Default::default() };
        let data = Data::ir(ir, flags & !FN_CLASS, calls, marks);
        if flags & FN_CLASS != 0 {
            data.set_class();
        }
        Ok(data)
    }

    fn decode_child(&mut self, r: &mut Reader<'_>, depth: usize) -> Result<Rc<Proto<JsLang>>, String> {
        self.proto(r, depth)
    }
}
