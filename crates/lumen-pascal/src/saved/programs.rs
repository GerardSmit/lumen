//! The loaded programs with the types of their procedures, and the format settings.

use std::collections::HashMap;
use std::rc::Rc;

use lumen_common::image::wire::{Reader, Writer};

use super::{Reading, Saver, T_FUNC};
use crate::ast::ParamMode;
use crate::runtime::{ProcInfo, Program};
use crate::system::Formats;
use crate::types::{self, EnumType, IntTy, RealTy, RecordType, Sig, SigParam, Type, TypeRef};

/// Types deeper in others than this are refused, before they can exhaust the stack.
const MOST_NESTED: usize = 200;

const TY_BOOL: u8 = 0;
const TY_INT: u8 = 1;
const TY_REAL: u8 = 2;
const TY_CHAR: u8 = 3;
const TY_STR: u8 = 4;
const TY_VARIANT: u8 = 5;
const TY_ENUM: u8 = 6;
const TY_SET: u8 = 7;
const TY_ARRAY: u8 = 8;
const TY_CONST_ARRAY: u8 = 9;
const TY_STATIC_ARRAY: u8 = 10;
const TY_RECORD: u8 = 11;
const TY_CLASS: u8 = 12;
const TY_PROC: u8 = 13;
const TY_NIL: u8 = 14;

const INTS: [IntTy; 8] = [IntTy::U8, IntTy::I8, IntTy::U16, IntTy::I16, IntTy::U32, IntTy::I32, IntTy::I64, IntTy::U64];
const REALS: [RealTy; 3] = [RealTy::Single, RealTy::Double, RealTy::Currency];
const MODES: [ParamMode; 4] = [ParamMode::Value, ParamMode::Const, ParamMode::Var, ParamMode::Out];

fn pick<T: Copy>(all: &[T], r: &mut Reader<'_>) -> Result<T, String> {
    all.get(usize::from(r.u8()?)).copied().ok_or_else(|| "an unknown kind of type".to_owned())
}

fn place<T: PartialEq>(all: &[T], one: T) -> u8 {
    all.iter().position(|x| *x == one).expect("all of them are listed") as u8
}

impl Saver<'_> {
    pub(super) fn program(&mut self, w: &mut Writer, p: &Program) -> Result<(), String> {
        w.str(&p.name);
        self.root(w, &p.main, || format!("the program {}", p.name));
        w.uv(p.first_global.into());
        w.uv(p.globals.into());
        w.bool(p.pairs);
        let mut procs: Vec<_> = p.procs.iter().collect();
        procs.sort_by_key(|(key, _)| *key);
        w.usize(procs.len());
        for (key, info) in procs {
            w.str(key);
            w.str(&info.name);
            w.uv(info.slot.into());
            self.sig(w, &info.sig, 0)?;
        }
        Ok(())
    }

    fn sig(&mut self, w: &mut Writer, sig: &Sig, depth: usize) -> Result<(), String> {
        w.usize(sig.params.len());
        for p in &sig.params {
            w.str(&p.name);
            w.u8(place(&MODES, p.mode));
            w.bool(p.optional);
            w.bool(p.ty.is_some());
            if let Some(ty) = &p.ty {
                self.ty(w, ty, depth)?;
            }
        }
        w.bool(sig.ret.is_some());
        if let Some(ty) = &sig.ret {
            self.ty(w, ty, depth)?;
        }
        Ok(())
    }

    fn ty(&mut self, w: &mut Writer, ty: &TypeRef, depth: usize) -> Result<(), String> {
        if depth > MOST_NESTED {
            return Err("cannot save a program: its types nest too deeply".into());
        }
        let at = Rc::as_ptr(ty) as usize;
        if self.types.refer(w, at) {
            return Ok(());
        }
        let depth = depth + 1;
        match &**ty {
            Type::Bool => w.u8(TY_BOOL),
            Type::Int(t) => {
                w.u8(TY_INT);
                w.u8(place(&INTS, *t));
            }
            Type::Real(t) => {
                w.u8(TY_REAL);
                w.u8(place(&REALS, *t));
            }
            Type::Char => w.u8(TY_CHAR),
            Type::Str => w.u8(TY_STR),
            Type::Variant => w.u8(TY_VARIANT),
            Type::Enum(e) => {
                w.u8(TY_ENUM);
                w.str(&e.name);
                w.usize(e.values.len());
                for (name, ordinal) in &e.values {
                    w.str(name);
                    w.iv(*ordinal);
                }
            }
            Type::Set(element) => {
                w.u8(TY_SET);
                self.ty(w, element, depth)?;
            }
            Type::Array(element) => {
                w.u8(TY_ARRAY);
                self.ty(w, element, depth)?;
            }
            Type::ConstArray => w.u8(TY_CONST_ARRAY),
            Type::StaticArray { lo, hi, elem } => {
                w.u8(TY_STATIC_ARRAY);
                w.iv(*lo);
                w.iv(*hi);
                self.ty(w, elem, depth)?;
            }
            Type::Record(record) => {
                w.u8(TY_RECORD);
                w.str(&record.name);
                w.usize(record.fields.len());
                for (name, field) in &record.fields {
                    w.str(name);
                    self.ty(w, field, depth)?;
                }
            }
            Type::Class(id) => {
                w.u8(TY_CLASS);
                w.str(&self.rt.env.classes[*id as usize].name);
            }
            Type::Proc(sig) => {
                w.u8(TY_PROC);
                self.sig(w, sig, depth)?;
            }
            Type::Nil => w.u8(TY_NIL),
        }
        self.types.add(at);
        Ok(())
    }
}

impl Reading<'_> {
    pub(super) fn program(&mut self, r: &mut Reader<'_>) -> Result<Program, String> {
        let name = r.str()?.into();
        let main = self.value(r)?;
        if main.tag() != T_FUNC {
            return Err("a program without its main block".into());
        }
        let (first_global, globals, pairs) = (r.u32()?, r.u32()?, r.bool()?);
        let mut procs = HashMap::new();
        for _ in 0..r.count()? {
            let key = r.str()?.to_owned();
            let name = r.str()?.into();
            let slot = r.u32()?;
            let sig = Rc::new(self.sig(r, 0)?);
            procs.insert(key, ProcInfo { name, sig, slot });
        }
        Ok(Program { name, procs, main, first_global, globals, pairs })
    }

    fn sig(&mut self, r: &mut Reader<'_>, depth: usize) -> Result<Sig, String> {
        let mut params = Vec::new();
        for _ in 0..r.count()? {
            let name = r.str()?.into();
            let mode = pick(&MODES, r)?;
            let optional = r.bool()?;
            let ty = r.bool()?.then(|| self.ty(r, depth)).transpose()?;
            params.push(SigParam { name, mode, ty, optional });
        }
        let ret = r.bool()?.then(|| self.ty(r, depth)).transpose()?;
        Ok(Sig { params, ret })
    }

    fn ty(&mut self, r: &mut Reader<'_>, depth: usize) -> Result<TypeRef, String> {
        if depth > MOST_NESTED {
            return Err("types nest too deeply".into());
        }
        if let Some(ty) = self.types.refer(r)? {
            return Ok(ty);
        }
        let depth = depth + 1;
        let ty = match r.u8()? {
            TY_BOOL => Type::Bool,
            TY_INT => Type::Int(pick(&INTS, r)?),
            TY_REAL => Type::Real(pick(&REALS, r)?),
            TY_CHAR => Type::Char,
            TY_STR => Type::Str,
            TY_VARIANT => Type::Variant,
            TY_ENUM => {
                let name: Rc<str> = r.str()?.into();
                let mut values = Vec::new();
                for _ in 0..r.count()? {
                    values.push((Rc::from(r.str()?), r.iv()?));
                }
                // The host's own types stay the ones they are.
                if let Some(known) = self.rt.env.type_named(&name) {
                    if matches!(&*known, Type::Enum(e) if e.values == values) {
                        return Ok(self.types.add(known));
                    }
                }
                Type::Enum(Rc::new(EnumType { name, values }))
            }
            TY_SET => Type::Set(self.ty(r, depth)?),
            TY_ARRAY => Type::Array(self.ty(r, depth)?),
            TY_CONST_ARRAY => Type::ConstArray,
            TY_STATIC_ARRAY => {
                let (lo, hi) = (r.iv()?, r.iv()?);
                Type::StaticArray { lo, hi, elem: self.ty(r, depth)? }
            }
            TY_RECORD => {
                let name: Rc<str> = r.str()?.into();
                let mut fields: Vec<(Rc<str>, TypeRef)> = Vec::new();
                for _ in 0..r.count()? {
                    let field = r.str()?.into();
                    fields.push((field, self.ty(r, depth)?));
                }
                if let Some(known) = self.rt.env.type_named(&name) {
                    let same = |a: &(Rc<str>, TypeRef), b: &(Rc<str>, TypeRef)| a.0 == b.0 && types::same(&a.1, &b.1);
                    let equal = |k: &RecordType| k.fields.len() == fields.len() && k.fields.iter().zip(&fields).all(|(a, b)| same(a, b));
                    if matches!(&*known, Type::Record(k) if equal(k)) {
                        return Ok(self.types.add(known));
                    }
                }
                Type::Record(Rc::new(RecordType { name, fields }))
            }
            TY_CLASS => {
                let name = r.str()?;
                match self.rt.env.type_named(name).as_deref() {
                    Some(Type::Class(id)) => Type::Class(*id),
                    _ => return Err(format!("the state needs the class '{name}', which this runtime does not have")),
                }
            }
            TY_PROC => Type::Proc(Rc::new(self.sig(r, depth)?)),
            TY_NIL => Type::Nil,
            _ => return Err("an unknown kind of type".into()),
        };
        Ok(self.types.add(Rc::new(ty)))
    }
}

pub(super) fn write_formats(w: &mut Writer, f: &Formats) {
    for c in [f.decimal, f.thousand, f.date_sep, f.time_sep] {
        w.uv(u32::from(c).into());
    }
    for text in [&f.short_date, &f.long_date, &f.short_time, &f.long_time, &f.am, &f.pm, &f.currency, &f.pending] {
        w.str(text);
    }
    for names in [&f.month_names, &f.short_month_names, &f.day_names, &f.short_day_names] {
        w.usize(names.len());
        names.iter().for_each(|name| w.str(name));
    }
}

fn read_char(r: &mut Reader<'_>) -> Result<char, String> {
    char::from_u32(r.u32()?).ok_or_else(|| "a character out of range".to_owned())
}

fn read_names(r: &mut Reader<'_>, count: usize) -> Result<Vec<String>, String> {
    if r.count()? != count {
        return Err("a list of names of another length".into());
    }
    (0..count).map(|_| Ok(r.str()?.to_owned())).collect()
}

pub(super) fn read_formats(r: &mut Reader<'_>) -> Result<Formats, String> {
    let [decimal, thousand, date_sep, time_sep] = [read_char(r)?, read_char(r)?, read_char(r)?, read_char(r)?];
    let mut text = || Ok::<_, String>(r.str()?.to_owned());
    let (short_date, long_date, short_time, long_time) = (text()?, text()?, text()?, text()?);
    let (am, pm, currency, pending) = (text()?, text()?, text()?, text()?);
    let (month_names, short_month_names) = (read_names(r, 12)?, read_names(r, 12)?);
    let (day_names, short_day_names) = (read_names(r, 7)?, read_names(r, 7)?);
    Ok(Formats {
        decimal,
        thousand,
        date_sep,
        time_sep,
        short_date,
        long_date,
        short_time,
        long_time,
        am,
        pm,
        currency,
        month_names,
        short_month_names,
        day_names,
        short_day_names,
        pending,
    })
}
