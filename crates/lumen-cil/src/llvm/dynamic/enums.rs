//! `System.Enum` statics over a known enum type argument.
use super::calls::Fw;
use super::tx::Tx;
use lumen_vm::aot_abi::dynamic as abi;
use lumen_vm::aot_abi::dynamic::Intrinsic as I;
use lumen_vm::ir::{run, Arith, Compare, Const, Narrow, Op};


impl<'g, 'r> Tx<'g, 'r> {
    pub fn enum_framework(&mut self, fw: &Fw, a0: usize, n: usize) -> Result<bool, String> {
        if fw.owner != "System.Enum" { return Ok(false); }
        let Some(&t) = fw.targs.first() else { return Ok(false) };
        let members = self.g.enum_members(t);
        match (fw.name.as_str(), n) {
            ("GetNames", 0) => {
                let p = self.tmp(members.len().max(1));
                for (i, (m, _)) in members.iter().enumerate() { self.constant(p + i, Const::text(m)); }
                self.emit(Op::New { dst: a0, kind: abi::LIST, items: run(p, members.len()) });
            }
            ("GetValues", 0) => {
                let (p, v) = (self.tmp(members.len().max(1)), self.tmp(1));
                let wide = matches!(self.rep_of_type(t)?, super::tx::Rep::I8 | super::tx::Rep::U8);
                for (i, (_, x)) in members.iter().enumerate() {
                    self.constant(v, if wide { Const::Int(*x) } else { Const::Int32(*x as i32) });
                    self.copy(p + i, v);
                }
                self.emit(Op::New { dst: a0, kind: abi::LIST, items: run(p, members.len()) });
            }
            ("GetName" | "IsDefined", 1) => {
                let (v, k, c, r, hit, end) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.label(), self.label());
                self.convert(v, a0, abi::INT, Narrow::Wrap);
                self.constant(r, Const::Nil);
                for (m, x) in &members {
                    let next = self.label();
                    self.constant(k, Const::Int(*x));
                    self.compare(c, Compare::Eq, v, k);
                    self.branch(c, false, next);
                    self.constant(r, Const::text(m));
                    self.jump(hit);
                    self.bind(next);
                }
                self.bind(hit);
                if fw.name == "IsDefined" {
                    self.branch_nil(r, true, end);
                    self.int32(a0, 1);
                    let done = self.label();
                    self.jump(done);
                    self.bind(end);
                    self.int32(a0, 0);
                    self.bind(done);
                } else {
                    self.copy(a0, r);
                    self.bind(end);
                }
            }
            ("Parse" | "TryParse", _) => {
                let try_ = fw.name == "TryParse";
                let ignore = (if try_ { n == 3 } else { n == 2 }).then_some(a0 + 1);
                let (s, low, k, c, r, hit, miss, end) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.label(), self.label(), self.label());
                self.copy(s, a0);
                self.copy(low, a0);
                self.library(low, I::TextLower, [low]);
                for (m, x) in &members {
                    let (next, fold) = (self.label(), self.label());
                    self.constant(k, Const::text(m));
                    self.compare(c, Compare::Eq, s, k);
                    self.branch(c, true, fold);
                    if let Some(flag) = ignore {
                        self.branch(flag, false, next);
                        self.constant(k, Const::text(&m.to_lowercase()));
                        self.compare(c, Compare::Eq, low, k);
                        self.branch(c, false, next);
                    } else {
                        self.jump(next);
                    }
                    self.bind(fold);
                    self.constant(r, Const::Int(*x));
                    self.jump(hit);
                    self.bind(next);
                }
                self.jump(miss);
                self.bind(hit);
                if try_ {
                    self.store_through(a0 + n - 1, r);
                    self.int32(a0, 1);
                    self.jump(end);
                    self.bind(miss);
                    self.int32(r, 0);
                    self.store_through(a0 + n - 1, r);
                    self.int32(a0, 0);
                } else {
                    self.copy(a0, r);
                    self.jump(end);
                    self.bind(miss);
                    self.throw_new("System.ArgumentException", "Requested value was not found.");
                }
                self.bind(end);
            }
            _ => return Ok(false),
        }
        Ok(true)
    }
}

impl<'g, 'r> Tx<'g, 'r> {
    /// `Enum` statics that take the enum as a `Type` value: its members are looked up in the table of enums.
    pub fn enum_by_type(&mut self, fw: &Fw, a0: usize, n: usize) -> Result<bool, String> {
        if fw.owner != "System.Enum" || !fw.targs.is_empty() || fw.params.first().map(String::as_str) != Some("System.Type") { return Ok(false); }
        if !matches!(fw.name.as_str(), "GetName" | "GetNames" | "IsDefined" | "Parse") { return Ok(false); }
        self.g.type_facts = true;
        let (table, row, p) = (self.tmp(1), self.tmp(1), self.tmp(3));
        self.get_global(table, super::typeinfo::ENUMS_GLOBAL);
        self.copy(p, table);
        self.copy(p + 1, a0);
        self.constant(p + 2, Const::Nil);
        self.library(row, I::MapGet, [p, p + 1, p + 2]);
        let (names, values, class) = (self.tmp(1), self.tmp(1), self.tmp(1));
        let found = self.label();
        self.branch_nil(row, false, found);
        self.throw_new("System.ArgumentException", "Type provided must be an Enum.");
        self.bind(found);
        self.element(names, row, 0);
        self.element(values, row, 1);
        self.element(class, row, 2);
        match fw.name.as_str() {
            "GetNames" => self.copy(a0, names),
            "GetName" | "IsDefined" => {
                let (v, tag, k, c, plain, at, miss, end) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.label(), self.tmp(2), self.label(), self.label());
                self.copy(v, a0 + 1);
                self.library(tag, I::TagOf, [v]);
                self.int32(k, 16);
                self.compare(c, Compare::Lt, tag, k);
                self.branch(c, true, plain);
                self.get_field(v, v, "v");
                self.bind(plain);
                self.convert(v, v, abi::INT, Narrow::Wrap);
                self.copy(at, values);
                self.copy(at + 1, v);
                self.library(k, I::ListIndexOf, [at, at + 1]);
                self.int32(c, 0);
                self.compare(c, Compare::Lt, k, c);
                self.branch(c, true, miss);
                if fw.name == "IsDefined" {
                    self.int32(a0, 1);
                } else {
                    self.emit(Op::GetIndex { dst: a0, on: names, key: k });
                }
                self.jump(end);
                self.bind(miss);
                if fw.name == "IsDefined" { self.int32(a0, 0); } else { self.constant(a0, Const::Nil); }
                self.bind(end);
            }
            _ => {
                let ignore = (n == 3).then_some(a0 + 2);
                let (s, low, i, len, c, nm, cand, top, hit, miss, end) = (self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.tmp(1), self.label(), self.label(), self.label(), self.label());
                self.copy(s, a0 + 1);
                self.copy(low, a0 + 1);
                self.library(low, I::TextLower, [low]);
                self.emit(Op::Length { dst: len, src: names });
                self.int32(i, 0);
                self.bind(top);
                self.compare(c, Compare::Lt, i, len);
                self.branch(c, false, miss);
                self.emit(Op::GetIndex { dst: nm, on: names, key: i });
                self.compare(c, Compare::Eq, s, nm);
                self.branch(c, true, hit);
                if let Some(flag) = ignore {
                    let next = self.label();
                    self.branch(flag, false, next);
                    self.copy(cand, nm);
                    self.library(cand, I::TextLower, [cand]);
                    self.compare(c, Compare::Eq, low, cand);
                    self.branch(c, true, hit);
                    self.bind(next);
                }
                self.binary(i, Arith::Add, i, Const::Int32(1));
                self.jump(top);
                self.bind(miss);
                self.throw_new("System.ArgumentException", "Requested value was not found.");
                self.bind(hit);
                self.emit(Op::GetIndex { dst: cand, on: values, key: i });
                self.emit(Op::NewObject { dst: a0, kind: abi::OBJECT, proto: class });
                self.set_field(a0, "v", cand);
                self.bind(end);
            }
        }
        Ok(true)
    }
}

impl<'g, 'r> Tx<'g, 'r> {
    /// `Activator.CreateInstance<T>()` and the `new T()` the compiler lowers to it: the parameterless constructor of `T`.
    pub fn activator_framework(&mut self, fw: &Fw, a0: usize, n: usize) -> Result<bool, String> {
        if fw.owner != "System.Activator" || fw.name != "CreateInstance" || n != 0 { return Ok(false); }
        let Some(&t) = fw.targs.first() else { return Ok(false) };
        let rep = self.rep_of_type(t)?;
        let ctor = self.g.rt.ts.ty(t).methods.clone().into_iter().find(|&m| {
            let md = self.g.rt.ts.method(m);
            md.is_ctor() && !md.is_static() && md.sig().params.is_empty()
        });
        match ctor {
            Some(m) => {
                let cfw = self.fw_of(m)?;
                self.new_object(Some(m), &cfw, a0, 0, 0)?;
            }
            None if rep.is_struct() => self.default(a0, rep)?,
            None => self.throw_new("System.MissingMethodException", "No parameterless constructor defined for this object."),
        }
        Ok(true)
    }
}
