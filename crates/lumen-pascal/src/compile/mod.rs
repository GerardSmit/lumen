//! What the front end shares between loading a program and the IR: reading the source and the
//! units it uses, the types of an event heading and the starting value of a variable.

use std::collections::HashSet;
use std::rc::Rc;

use crate::ast::{self, Ident, Pos, TypeExpr, TypeKind, Unit};
use crate::env::Env;
use crate::error::CompileError;
use crate::obj::SetBits;
use crate::ops;
use crate::runtime::Runtime;
use crate::source::{Files, Preprocessor};
use crate::types::{Sig, SigParam, Type};
use crate::value::Value;

type C<T> = Result<T, CompileError>;

fn fail<T>(pos: Pos, msg: impl Into<String>) -> C<T> {
    Err(CompileError::new(pos, msg))
}

pub(crate) fn parse_source(rt: &mut Runtime, src: &str, file: u16, files: &mut Files) -> C<Unit> {
    let defines = rt.defines.iter().map(|d| d.to_ascii_uppercase()).collect();
    crate::parser::parse_file(src, file, &mut Preprocessor { files, include: rt.include_loader.as_mut(), defines })
}

pub(crate) fn load_units(rt: &mut Runtime, uses: &[Ident], files: &mut Files, seen: &mut HashSet<String>, out: &mut Vec<Unit>) -> C<()> {
    for u in uses {
        let key = u.key();
        if rt.env.units.contains(&key) || !seen.insert(key) {
            continue;
        }
        let src = rt.unit_loader.as_mut().and_then(|f| f(&u.name));
        let Some(src) = src else { return fail(u.pos, format!("unit '{}' not found", u.name)) };
        let file = files.add(format!("unit '{}'", u.name), u.pos)?;
        let unit = parse_source(rt, &src, file, files)?;
        load_units(rt, &unit.uses, files, seen, out)?;
        out.push(unit);
    }
    Ok(())
}

/// The types of a heading written by the embedder (an event).
pub fn resolve_sig(env: &mut Env, s: &ast::Signature) -> Result<Sig, CompileError> {
    let named = |t: &TypeExpr| match &t.kind {
        TypeKind::Name(n) => match env.type_named(n) {
            Some(t) => Ok(t),
            None => fail(t.pos, format!("Unknown type '{n}'")),
        },
        TypeKind::DynArray(e) => match &e.kind {
            TypeKind::Name(n) if env.type_named(n).is_some() => Ok(Rc::new(Type::Array(env.type_named(n).unwrap()))),
            _ => fail(e.pos, "expected a type name"),
        },
        _ => fail(t.pos, "expected a type name"),
    };
    let mut params = Vec::new();
    for p in &s.params {
        let ty = match &p.ty {
            Some(t) => Some(named(t)?),
            None => None,
        };
        params.push(SigParam { name: p.name.name.clone(), mode: p.mode, ty, optional: false });
    }
    let ret = match &s.ret {
        Some(t) => Some(named(t)?),
        None => None,
    };
    Ok(Sig { params, ret })
}

/// The value a variable starts with. A record or static array is a template to copy.
pub(crate) fn default_value(ty: &Type) -> Value {
    match ty {
        Type::Bool => Value::Bool(false),
        Type::Int(_) | Type::Enum(_) => Value::Int(0),
        Type::Real(_) => Value::Float(0.0),
        Type::Char => Value::Char(0),
        Type::Str => Value::str(""),
        Type::Set(_) => ops::new_set(SetBits::default()),
        Type::StaticArray { lo, hi, elem } => ops::new_array((*lo..=*hi).map(|_| default_value(elem)).collect()),
        Type::Record(r) => ops::new_record(r.fields.iter().map(|f| default_value(&f.1)).collect()),
        Type::Variant | Type::Array(_) | Type::ConstArray | Type::Class(_) | Type::Proc(_) | Type::Nil => Value::Nil,
    }
}
