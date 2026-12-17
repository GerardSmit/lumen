//! `System.Type` members over type names: a table of facts per type, emitted for programs that ask.
use super::calls::Fw;
use super::tx::Tx;
use super::Gen;
use crate::types::{TypeId, TypeKind};
use lumen_vm::aot_abi::dynamic as abi;
use lumen_vm::aot_abi::dynamic::Intrinsic as I;
use lumen_vm::ir::{run, Arith, Compare, Const, Narrow, Op};
use std::collections::BTreeSet;

pub(super) const TYPES_GLOBAL: &str = "$types";
pub(super) const ENUMS_GLOBAL: &str = "$enums";

const BASE: i32 = 0;
const VALUE: i32 = 1;
const ENUM: i32 = 2;
const INTERFACE: i32 = 3;
const ARRAY: i32 = 4;
const ELEMENT: i32 = 5;
const DEFINITION: i32 = 6;
const ARGUMENTS: i32 = 7;
const UNDERLYING: i32 = 8;
const SUPERS: i32 = 9;
const GENERIC: i32 = 10;
const OPEN: i32 = 11;
const FACTS: usize = 12;

enum Fact {
    Nil,
    Flag(bool),
    Text(String),
    Texts(Vec<String>),
}

impl<'r> Gen<'r> {
    fn type_row(&mut self, t: TypeId) -> Result<Vec<Fact>, String> {
        self.rt.ts.ensure_dispatch(t)?;
        let (raw, kind, element, args) = {
            let d = self.rt.ts.ty(t);
            (d.name.to_string(), d.kind, d.element, d.generic_args.clone())
        };
        let name = super::tx::display_type(&raw);
        let mut supers = vec![name.clone()];
        let mut cur = self.rt.ts.base_of(t);
        let base = cur.map(|b| super::tx::display_type(&self.rt.ts.ty(b).name)).filter(|_| kind != TypeKind::Interface);
        while let Some(b) = cur {
            supers.push(super::tx::display_type(&self.rt.ts.ty(b).name));
            cur = self.rt.ts.base_of(b);
        }
        for (i, _) in self.rt.ts.ty(t).interface_map.clone() {
            supers.push(super::tx::display_type(&self.rt.ts.ty(i).name));
        }
        let underlying = if kind == TypeKind::Enum {
            match self.rt.ts.prim_of_type(t) {
                Some(p) => Some(self.rt.ts.prim_type(p).map(|u| super::tx::display_type(&self.rt.ts.ty(u).name))?),
                None => None,
            }
        } else { None };
        let args: Vec<String> = args.iter().map(|a| super::tx::display_type(&self.rt.ts.ty(*a).name)).collect();
        let opt = |s: Option<String>| s.map_or(Fact::Nil, Fact::Text);
        let mut row = Vec::with_capacity(FACTS);
        row.push(opt(base));
        row.push(Fact::Flag(matches!(kind, TypeKind::Struct | TypeKind::Enum | TypeKind::Primitive(_))));
        row.push(Fact::Flag(kind == TypeKind::Enum));
        row.push(Fact::Flag(kind == TypeKind::Interface));
        row.push(Fact::Flag(matches!(kind, TypeKind::SzArray | TypeKind::Array { .. })));
        row.push(opt(element.map(|e| super::tx::display_type(&self.rt.ts.ty(e).name))));
        row.push(Fact::Flag(raw.contains('`') && !raw.contains('<')));
        row.push(Fact::Texts(args));
        row.push(opt(underlying));
        row.push(Fact::Texts(supers));
        row.push(Fact::Flag(raw.contains('<')));
        row.push(Fact::Text(super::tx::display_type(super::tx::open_name(&raw))));
        Ok(row)
    }
}

impl<'g, 'r> Tx<'g, 'r> {
    /// Builds the table of type facts the `Type` members read.
    pub(super) fn emit_type_table(&mut self, types: &BTreeSet<TypeId>) -> Result<(), String> {
        let map = self.tmp(1);
        self.emit(Op::New { dst: map, kind: abi::MAP, items: vec![] });
        for &t in types {
            let name = super::tx::display_type(&self.g.rt.ts.ty(t).name);
            let Ok(row) = self.g.type_row(t) else { continue };
            let regs = self.tmp(FACTS);
            for (i, fact) in row.into_iter().enumerate() {
                let r = regs + i;
                match fact {
                    Fact::Nil => self.constant(r, Const::Nil),
                    Fact::Flag(b) => self.int32(r, i32::from(b)),
                    Fact::Text(s) => self.constant(r, Const::text(&s)),
                    Fact::Texts(list) => {
                        let items = self.tmp(list.len().max(1));
                        for (k, s) in list.iter().enumerate() { self.constant(items + k, Const::text(s)); }
                        self.emit(Op::New { dst: r, kind: abi::LIST, items: run(items, list.len()) });
                    }
                }
            }
            let (row_list, p) = (self.tmp(1), self.tmp(3));
            self.emit(Op::New { dst: row_list, kind: abi::LIST, items: run(regs, FACTS) });
            self.copy(p, map);
            self.constant(p + 1, Const::text(&name));
            self.copy(p + 2, row_list);
            self.library(p, I::MapSet, [p, p + 1, p + 2]);
        }
        self.set_global(TYPES_GLOBAL, map);
        self.emit_enum_table(types)
    }

    /// The members of each enum a program names, by type name: `[names, values, class]`.
    fn emit_enum_table(&mut self, types: &BTreeSet<TypeId>) -> Result<(), String> {
        let table = self.tmp(1);
        self.emit(Op::New { dst: table, kind: abi::MAP, items: vec![] });
        for &t in types {
            if self.g.rt.ts.ty(t).kind != TypeKind::Enum || !self.g.boxes.contains(&t) { continue; }
            let name = self.g.rt.ts.ty(t).name.to_string();
            let members = self.g.enum_members(t);
            let (names, values, row, p) = (self.tmp(1), self.tmp(1), self.tmp(3), self.tmp(3));
            let items = self.tmp(members.len().max(1));
            for (i, (m, _)) in members.iter().enumerate() { self.constant(items + i, Const::text(m)); }
            self.emit(Op::New { dst: names, kind: abi::LIST, items: run(items, members.len()) });
            for (i, (_, x)) in members.iter().enumerate() { self.constant(items + i, Const::Int(*x)); }
            self.emit(Op::New { dst: values, kind: abi::LIST, items: run(items, members.len()) });
            self.copy(row, names);
            self.copy(row + 1, values);
            self.get_global(row + 2, &name);
            let (to_text, kind, entry) = (self.g.enum_to_string(t)?, self.tmp(1), self.tmp(1));
            let rows = self.tmp(5);
            self.copy(rows, row);
            self.copy(rows + 1, row + 1);
            self.copy(rows + 2, row + 2);
            self.closure(rows + 3, to_text);
            let number_kind = super::numbers::rep_kind(self.rep_of_type(t)?).unwrap_or(32) & !(1 << 9) | (1 << 12);
            self.constant(kind, Const::Int(number_kind));
            self.copy(rows + 4, kind);
            self.emit(Op::New { dst: entry, kind: abi::LIST, items: vec![rows, rows + 1, rows + 2, rows + 3, rows + 4] });
            self.copy(p, table);
            self.constant(p + 1, Const::text(&name));
            self.copy(p + 2, entry);
            self.library(p, I::MapSet, [p, p + 1, p + 2]);
        }
        self.set_global(ENUMS_GLOBAL, table);
        Ok(())
    }

    fn type_row_of(&mut self, dst: usize, name: usize) {
        self.g.type_facts = true;
        let (g, p) = (self.tmp(1), self.tmp(3));
        self.get_global(g, TYPES_GLOBAL);
        self.copy(p, g);
        self.copy(p + 1, name);
        self.constant(p + 2, Const::Nil);
        self.library(dst, I::MapGet, [p, p + 1, p + 2]);
    }

    fn type_fact(&mut self, dst: usize, name: usize, at: i32, flag: bool) {
        let (row, skip) = (self.tmp(1), self.label());
        self.type_row_of(row, name);
        if flag { self.int32(dst, 0); } else { self.constant(dst, Const::Nil); }
        self.branch_nil(row, true, skip);
        self.element(dst, row, at);
        self.bind(skip);
    }

    pub(super) fn type_members(&mut self, fw: &Fw, a0: usize) -> Result<bool, String> {
        if !matches!(fw.owner.as_str(), "System.Type" | "System.RuntimeType" | "System.Reflection.TypeInfo") { return Ok(false); }
        let (at, flag) = match fw.name.as_str() {
            "get_BaseType" => (BASE, false),
            "get_IsValueType" | "IsValueTypeImpl" => (VALUE, true),
            "get_IsEnum" => (ENUM, true),
            "get_IsInterface" => (INTERFACE, true),
            "get_IsArray" => (ARRAY, true),
            "GetElementType" => (ELEMENT, false),
            "get_IsGenericTypeDefinition" => (DEFINITION, true),
            "get_IsGenericType" => (GENERIC, true),
            "GetGenericArguments" => (ARGUMENTS, false),
            "GetEnumUnderlyingType" => (UNDERLYING, false),
            "GetGenericTypeDefinition" => (OPEN, false),
            "GetNullableUnderlyingType" => {
                let (row, open, want, same, args, done) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.label());
                self.type_row_of(row, a0);
                self.constant(a0, Const::Nil);
                self.branch_nil(row, true, done);
                self.element(open, row, OPEN);
                self.constant(want, Const::text("System.Nullable`1"));
                self.compare(same, Compare::Eq, open, want);
                self.branch(same, false, done);
                self.element(args, row, ARGUMENTS);
                self.element(a0, args, 0);
                self.bind(done);
                return Ok(true);
            }
            "get_IsClass" => {
                let (v, i) = (self.tmp(1), self.tmp(1));
                self.type_fact(v, a0, VALUE, true);
                self.type_fact(i, a0, INTERFACE, true);
                self.binary(v, Arith::Or, v, i);
                self.binary(a0, Arith::Xor, v, Const::Int32(1));
                return Ok(true);
            }
            "IsAssignableFrom" | "IsSubclassOf" | "IsAssignableTo" => {
                let (sub, sup) = if fw.name == "IsAssignableFrom" { (a0 + 1, a0) } else if fw.name == "IsAssignableTo" { (a0, a0 + 1) } else { (a0, a0 + 1) };
                let (row, supers, p, same, c, done) = (self.tmp(1), self.tmp(1), self.tmp(2), self.tmp(1), self.tmp(1), self.label());
                self.compare(same, Compare::Eq, sub, sup);
                self.convert(same, same, abi::INT32, Narrow::Wrap);
                self.int32(c, 0);
                self.type_row_of(row, sub);
                self.branch_nil(row, true, done);
                self.element(supers, row, SUPERS);
                self.copy(p, supers);
                self.copy(p + 1, sup);
                self.library(c, I::ListContains, [p, p + 1]);
                self.convert(c, c, abi::INT32, Narrow::Wrap);
                self.bind(done);
                if fw.name == "IsSubclassOf" {
                    self.binary(same, Arith::Xor, same, Const::Int32(1));
                    self.binary(a0, Arith::And, c, same);
                } else {
                    self.binary(a0, Arith::Or, c, same);
                }
                return Ok(true);
            }
            _ => return Ok(false),
        };
        let r = self.tmp(1);
        self.type_fact(r, a0, at, flag);
        self.copy(a0, r);
        Ok(true)
    }
}
