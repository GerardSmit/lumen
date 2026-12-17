//! Calls: user methods, virtual dispatch, constructors and framework members.
use super::linq::Order;
use super::tx::{Rep, Tx, K};
use crate::metadata::SigType;
use crate::types::{CallTarget, MethodId, MethodImpl, TypeId, TypeKind};
use cildec::{OpCode, Token};
use lumen_vm::aot_abi::dynamic as abi;
use lumen_vm::aot_abi::dynamic::{Intrinsic, Service};
use lumen_vm::bytecode::jit::llvm::dynamic::{Const, Imm, Step};

/// Identity of a framework member, independent of the instantiation.
#[derive(Clone)]
pub(super) struct Fw {
    pub owner: String,
    pub name: String,
    pub params: Vec<String>,
    pub has_this: bool,
    pub targs: Vec<TypeId>,
    pub ret: Option<Rep>,
    pub owner_type: Option<TypeId>,
}

impl<'g, 'r> Tx<'g, 'r> {
    pub fn fw_of(&mut self, m: MethodId) -> Result<Fw, String> {
        let (src, margs) = match self.g.rt.ts.method_inst(m) {
            Some(mi) => (mi.def, mi.args.method.clone()),
            None => (m, vec![]),
        };
        let ts = &self.g.rt.ts;
        let (md, sd) = (ts.method(m), ts.method(src));
        let owner = ts.ty(sd.owner).name.to_string();
        let params = sd.sig().params.iter().map(|p| ts.canon(sd.asm, p)).collect();
        let mut targs = ts.ty(md.owner).generic_args.clone();
        targs.extend(margs);
        let (ret, asm, owner_type, has_this) = (md.sig().ret.clone(), md.asm, md.owner, md.sig().has_this);
        let name = md.name.to_string();
        let ret = if ret == SigType::Void { None } else { Some(self.rep_of(&ret, asm)?) };
        Ok(Fw { owner, name, params, has_this, targs, ret, owner_type: Some(owner_type) })
    }

    pub fn fw_of_key(&mut self, key: &str, sig: &crate::metadata::MethodSignature) -> Result<Fw, String> {
        let (owner, rest) = key.split_once("::").ok_or("bad internal call key")?;
        let name = rest.split('(').next().unwrap_or(rest).to_string();
        let params = sig.params.iter().map(|p| p.short_name().to_string()).collect();
        let asm = self.asm;
        let ret = if sig.ret == SigType::Void { None } else { Some(self.rep_of(&sig.ret, asm)?) };
        Ok(Fw { owner: owner.into(), name, params, has_this: sig.has_this, targs: vec![], ret, owner_type: None })
    }

    pub fn method_key(&mut self, tok: Token, off: u32) -> Result<u64, String> {
        let (asm, args) = (self.asm, self.gargs.clone());
        match self.g.rt.ts.resolve_callee_in(asm, tok, &args)? {
            CallTarget::Method(m) => self.g.want(m).map_err(|e| format!("{} at IL offset {off:#x}: {e}", self.name)),
            _ => self.err(off, "function value of a runtime-implemented method"),
        }
    }

    pub fn ldvirtftn(&mut self, tok: Token, off: u32) -> Result<(), String> {
        let (asm, args) = (self.asm, self.gargs.clone());
        let CallTarget::Method(m) = self.g.rt.ts.resolve_callee_in(asm, tok, &args).map_err(|e| format!("{} at IL offset {off:#x}: {e}", self.name))? else {
            return self.err(off, "ldvirtftn of a runtime-implemented method");
        };
        let (o, _) = self.pop()?;
        let d = self.push(K::O);
        if !self.g.rt.ts.method(m).is_virtual() {
            let key = self.g.want(m).map_err(|e| format!("{} at IL offset {off:#x}: {e}", self.name))?;
            self.out.push(Step::Service { service: Service::Closure, a: d as u32, b: 0, c: 0, imm: Imm::Function(key) });
            return Ok(());
        }
        let fw = self.fw_of(m)?;
        self.null_check(o);
        self.g.slot_used(m, &fw);
        let slot = self.g.slot(m);
        let w = self.tmp(2);
        self.svck(Service::Method, w, o, 0, super::tx::text(&slot));
        self.copy(d, w);
        Ok(())
    }

    pub fn calli(&mut self, t: Token, off: u32) -> Result<(), String> {
        let (asm, args) = (self.asm, self.gargs.clone());
        let a = self.g.rt.ts.universe.get(asm).clone();
        let sig = crate::generics::subst_method_sig(&a.standalone_sig(t)?, &args);
        if sig.unmanaged || sig.vararg { return self.err(off, "calli of an unmanaged or vararg signature"); }
        let n = sig.arg_count();
        if self.depth() < n + 1 { return self.err(off, "evaluation stack underflow at calli"); }
        let (p, _) = self.pop()?;
        for _ in 0..n { self.pop()?; }
        let a0 = self.s0 + self.depth();
        self.max_reg = self.max_reg.max(a0 + n + 3);
        let w = self.tmp(n + 1);
        self.copy(w, p);
        for i in 0..n { self.copy(w + 1 + i, a0 + i); }
        let ret = sig.returns_value();
        self.svc(Service::Call, w, n + 1, if ret { 2 } else { 1 }, 0);
        if ret {
            let rep = self.rep_of(&sig.ret, asm)?;
            let d = self.push(rep.kind());
            self.copy(d, w);
        }
        Ok(())
    }

    fn comparer_call(&mut self, kind: Order, m: MethodId, fw: &Fw, a0: usize, n: usize, off: u32) -> Result<(), String> {
        let (default, end) = (self.label(), self.label());
        self.branch_nil(a0, true, default);
        self.virtual_call_user(m, fw, a0, n, off)?;
        self.jump(end);
        self.bind(default);
        self.default_comparer(kind, fw, a0)?;
        self.bind(end);
        Ok(())
    }

    pub(super) fn is_exception(&mut self, t: TypeId) -> bool {
        let mut cur = Some(t);
        while let Some(c) = cur {
            if &*self.g.rt.ts.ty(c).name == "System.Exception" { return true; }
            cur = self.g.rt.ts.base_of(c);
        }
        false
    }

    pub fn call_op(&mut self, op: OpCode, tok: Token, constrained: Option<Token>, off: u32) -> Result<(), String> {
        let (asm, args) = (self.asm, self.gargs.clone());
        let callee = self.g.rt.ts.resolve_callee_in(asm, tok, &args).map_err(|e| format!("{} at IL offset {off:#x}: {e}", self.name))?;
        let (m, fw, sig) = match callee {
            CallTarget::Method(m) => {
                let sig = self.g.rt.ts.method(m).sig().clone();
                (Some(m), self.fw_of(m)?, sig)
            }
            CallTarget::Icall { key, sig } => (None, self.fw_of_key(&key, &sig)?, sig),
            CallTarget::ArrayMethod { array, op: aop, sig } => return self.array_method(array, aop, &sig, off),
        };
        let newobj = op == OpCode::Newobj;
        let n = sig.params.len() + usize::from(sig.has_this && !newobj);
        if self.depth() < n { return self.err(off, "evaluation stack underflow at call"); }
        for _ in 0..n { self.pop()?; }
        let a0 = self.s0 + self.depth();
        let ret_value = sig.returns_value() || newobj;
        self.max_reg = self.max_reg.max(a0 + n + 2);
        let res = (|| -> Result<(), String> {
            if m.is_some() && self.inline_array_call(&fw, a0, n)? { return Ok(()); }
            if newobj { return self.new_object(m, &fw, a0, n, off); }
            let mut m = m;
            let mut virt = op == OpCode::Callvirt && m.is_some_and(|m| self.g.rt.ts.method(m).is_virtual());
            if let (Some(ctok), Some(dm)) = (constrained, m) {
                let t = self.g.rt.ts.resolve_type_token(self.asm, ctok, &self.gargs.clone())?;
                let rep = self.rep_of_type(t)?;
                if self.g.rt.ts.method(dm).is_static() {
                    let name = self.g.rt.ts.method_name(dm);
                    m = Some(self.g.rt.ts.resolve_implementation(t, dm).ok_or_else(|| format!("no static implementation of {name} on {}", self.g.rt.ts.ty(t).name))?);
                    virt = false;
                } else {
                match rep {
                    Rep::Struct(_) => {
                        let (target, _) = self.g.rt.ts.resolve_virtual(t, dm)?;
                        if self.g.rt.ts.method(target).owner == t { m = Some(target); virt = false; }
                    }
                    Rep::Ref if self.nullable_inner(t).is_some() => {
                        m = Some(self.g.rt.ts.resolve_virtual(t, dm)?.0);
                        virt = false;
                    }
                    Rep::Ref => { self.deref(a0, a0); }
                    Rep::Lib => {
                        m = Some(self.g.rt.ts.resolve_virtual(t, dm)?.0);
                        virt = false;
                    }
                    _ => {
                        // The type's own members take its address. Inherited ones take the box.
                        let (target, _) = self.g.rt.ts.resolve_virtual(t, dm)?;
                        if self.g.rt.ts.method(target).owner != t { self.deref(a0, a0); }
                        m = Some(target);
                        virt = false;
                    }
                }
                }
                if self.g.rt.ts.ty(t).kind == TypeKind::Enum { self.cur_enum = Some(t); }
            }
            let defaulted = match m { Some(m) => comparer_kind(&self.fw_of(m)?).is_some(), None => false };
            if sig.has_this && op == OpCode::Callvirt && !defaulted { self.null_check(a0); }
            let Some(m) = m else {
                return if self.framework(&fw, a0, n)? { Ok(()) } else { self.err(off, format!("internal call {}::{}", fw.owner, fw.name)) };
            };
            let fwm = self.fw_of(m)?;
            if fwm.name == "Invoke" && self.g.rt.ts.ty(self.g.rt.ts.method(m).owner).kind == TypeKind::Delegate {
                let ret = self.g.rt.ts.method(m).sig().returns_value();
                self.invoke_delegate(a0, n, ret);
                return Ok(());
            }
            if let Some(kind) = comparer_kind(&fwm) {
                return self.comparer_call(kind, m, &fwm, a0, n, off);
            }
            let md = self.g.rt.ts.method(m);
            let (framework, owner, is_iface) = (self.g.rt.ts.is_framework(md.asm), md.owner, self.g.rt.ts.ty(md.owner).kind == TypeKind::Interface);
            let base = matches!(&*fwm.owner, "System.Object" | "System.ValueType" | "System.Enum");
            if framework && (!virt || !(is_iface || base)) && self.framework(&fwm, a0, n)? { return Ok(()); }
            if virt { return self.virtual_call(m, &fwm, a0, n, off); }
            let md = self.g.rt.ts.method(m);
            if framework && md.imp != MethodImpl::Il {
                return self.err(off, format!("framework method {}::{} has no mapping", fwm.owner, fwm.name));
            }
            if md.is_static() || md.is_ctor() { self.ensure_cctor(owner, false)?; }
            self.direct_call(m, a0, n, off)
        })();
        self.cur_enum = None;
        res?;
        if ret_value {
            let k = if newobj { K::O } else { fw.ret.map_or(K::O, Rep::kind) };
            let d = self.push(k);
            if let Some(e) = self.pending_elem.take() { self.elems.insert(d, e); }
        }
        Ok(())
    }

    pub(super) fn direct_call(&mut self, m: MethodId, a0: usize, n: usize, off: u32) -> Result<(), String> {
        let key = self.g.want(m).map_err(|e| format!("{} at IL offset {off:#x}: {e}", self.name))?;
        let ret = self.g.rt.ts.method(m).sig().returns_value();
        let w = self.tmp(n + 1);
        self.out.push(Step::Service { service: Service::Closure, a: w as u32, b: 0, c: 0, imm: Imm::Function(key) });
        for i in 0..n { self.copy(w + 1 + i, a0 + i); }
        self.svc(Service::Call, w, n + 1, if ret { 2 } else { 1 }, 0);
        if ret { self.copy(a0, w); }
        Ok(())
    }

    fn virtual_call(&mut self, decl: MethodId, fw: &Fw, a0: usize, n: usize, off: u32) -> Result<(), String> {
        if matches!(fw.owner.as_str(), "System.Collections.Generic.IDictionary`2" | "System.Collections.Generic.IReadOnlyDictionary`2") && fw.name == "TryGetValue" {
            return self.dual_map_try_get(decl, fw, a0, n, off);
        }
        if matches!(fw.owner.as_str(), "System.IComparable" | "System.IComparable`1") && fw.name == "CompareTo" && n == 2 {
            let (tg, k, f, user, end) = (self.tmp(1), self.tmp(1), self.tmp(1), self.label(), self.label());
            self.intr(tg, Intrinsic::TagOf, a0, 1);
            self.int32(k, (abi::REF + 1 + u32::from(abi::ON_OBJECT)) as i32);
            self.compare(f, tg, k, 0);
            self.branch(f, true, user);
            let order = self.g.dynamic_order_function()?;
            self.call_key(order, &[a0, a0 + 1], Some(a0));
            self.jump(end);
            self.bind(user);
            self.virtual_call_user(decl, fw, a0, n, off)?;
            self.bind(end);
            return Ok(());
        }
        if fw.owner == "System.Linq.IGrouping`2" && fw.name == "get_Key" {
            self.group_key(a0);
            return Ok(());
        }
        if matches!(fw.owner.as_str(), "System.Collections.Generic.ICollection`1" | "System.Collections.Generic.IList`1" | "System.Collections.IList")
            && matches!(fw.name.as_str(), "Add" | "Clear" | "Insert" | "Remove" | "RemoveAt")
        {
            self.refuse_fixed_size(a0);
        }
        if let Some(what) = super::seq::seq_kind(fw) {
            return self.dual_enumeration(what, a0, |tx| tx.virtual_call_user(decl, fw, a0, n, off));
        }
        self.virtual_call_user(decl, fw, a0, n, off)
    }

    /// Throws when the list in `R(list)` is an array, whose size cannot change.
    fn refuse_fixed_size(&mut self, list: usize) {
        let (name, at, p, ok) = (self.tmp(1), self.tmp(1), self.tmp(2), self.label());
        self.intr(name, Intrinsic::ClassName, list, 1);
        self.branch_nil(name, true, ok);
        self.copy(p, name);
        self.load(p + 1, super::tx::text("[]"));
        self.intr(at, Intrinsic::TextFind, p, 2);
        self.int32(p, -1);
        self.compare(p + 1, at, p, 0);
        self.branch(p + 1, true, ok);
        self.throw_new("System.NotSupportedException", "Collection was of a fixed size.");
        self.bind(ok);
    }

    fn virtual_call_user(&mut self, decl: MethodId, fw: &Fw, a0: usize, n: usize, off: u32) -> Result<(), String> {
        if n == 0 { return self.err(off, "virtual call without a receiver"); }
        self.g.slot_used(decl, fw);
        let slot = self.g.slot(decl);
        let ret = self.g.rt.ts.method(decl).sig().returns_value();
        let w = self.tmp(n + 2);
        self.svck(Service::Method, w, a0, 0, super::tx::text(&slot));
        for i in 1..n { self.copy(w + 1 + i, a0 + i); }
        self.svc(Service::Call, w, n + 1, if ret { 2 } else { 1 }, 0);
        if ret { self.copy(a0, w); }
        Ok(())
    }

    /// Remembers the delegate type the function in `R(f)` was made as, for `GetType`.
    fn record_delegate_type(&mut self, f: usize, delegate: TypeId) {
        self.g.delegates = true;
        let name = super::tx::display_type(&self.g.rt.ts.ty(delegate).name);
        let (p, g) = (self.tmp(3), self.tmp(1));
        self.get_global(g, super::tx::DELEGATES_GLOBAL);
        self.copy(p, g);
        self.copy(p + 1, f);
        self.intr(p + 1, Intrinsic::FunctionName, p + 1, 1);
        self.load(p + 2, super::tx::text(&name));
        self.intr(p, Intrinsic::MapSet, p, 3);
    }

    pub(super) fn new_object(&mut self, m: Option<MethodId>, fw: &Fw, a0: usize, n: usize, off: u32) -> Result<(), String> {
        let Some(m) = m else { return self.err(off, format!("constructor {}::{}", fw.owner, fw.name)) };
        let owner = self.g.rt.ts.method(m).owner;
        let kind = self.g.rt.ts.ty(owner).kind;
        let framework = self.g.rt.ts.is_framework(self.g.rt.ts.method(m).asm);
        if kind == TypeKind::Delegate {
            if n != 2 { return self.err(off, "delegate constructor"); }
            let (stat, end, p) = (self.label(), self.label(), self.tmp(2));
            self.copy(p, a0 + 1);
            self.copy(p + 1, a0);
            self.branch_nil(a0, true, stat);
            self.intr(a0, Intrinsic::Bind, p, 2);
            self.jump(end);
            self.bind(stat);
            self.copy(a0, p);
            self.bind(end);
            self.record_delegate_type(a0, owner);
            return Ok(());
        }
        if framework && kind == TypeKind::Struct && !super::keys::from_il(&fw.owner) && matches!(self.rep_of_type(owner)?, Rep::Lib | Rep::Ref) {
            let t = self.tmp(n + 1);
            self.load(t, Const::Nil);
            self.svc(Service::NewCell, t, t, 0, 0);
            for i in 0..n { self.copy(t + 1 + i, a0 + i); }
            let mut fwc = self.fw_of(m)?;
            fwc.has_this = true;
            if !self.framework(&fwc, t, n + 1)? { return self.err(off, format!("constructor {}::.ctor({})", fw.owner, fw.params.join(", "))); }
            self.svc(Service::GetCell, a0, t, 0, 0);
            return Ok(());
        }
        if framework && self.new_framework(fw, owner, a0, n)? { return Ok(()); }
        if framework && !self.is_exception(owner) && kind != TypeKind::Struct && !super::keys::from_il(&fw.owner) {
            return self.err(off, format!("framework type {} has no mapping", fw.owner));
        }
        self.ensure_cctor(owner, false)?;
        let obj = self.tmp(1);
        if framework && self.is_exception(owner) {
            self.g.class(owner);
            let c = self.tmp(1);
            let name = self.g.rt.ts.ty(owner).name.to_string();
            self.get_global(c, &name);
            self.svc(Service::NewObject, obj, c, 0, abi::OBJECT);
        } else {
            let k = if kind == TypeKind::Struct { abi::VALUE } else { abi::OBJECT };
            self.new_instance(obj, owner, k)?;
        }
        // The receiver sits before the constructor's arguments.
        let w = self.tmp(n + 2);
        let mut key = self.g.want_ctor(m).map_err(|e| format!("{} at IL offset {off:#x}: {e}", self.name))?;
        if key.is_none() {
            let mut fwc = self.fw_of(m)?;
            fwc.has_this = true;
            let t = self.tmp(n + 1);
            self.copy(t, obj);
            for i in 0..n { self.copy(t + 1 + i, a0 + i); }
            if self.framework(&fwc, t, n + 1)? {
                self.copy(a0, obj);
                return Ok(());
            }
            if self.g.rt.ts.method(m).imp != MethodImpl::Il {
                return self.err(off, format!("constructor {}::.ctor({})", fw.owner, fw.params.join(", ")));
            }
            key = Some(self.g.want(m).map_err(|e| format!("{} at IL offset {off:#x}: {e}", self.name))?);
        }
        match key {
            Some(key) => {
                self.out.push(Step::Service { service: Service::Closure, a: w as u32, b: 0, c: 0, imm: Imm::Function(key) });
                self.copy(w + 1, obj);
                for i in 0..n { self.copy(w + 2 + i, a0 + i); }
                self.svc(Service::Call, w, n + 2, 1, 0);
            }
            None => {}
        }
        self.copy(a0, obj);
        Ok(())
    }

    /// Collections the library represents with its own tables.
    fn new_framework(&mut self, fw: &Fw, owner: TypeId, a0: usize, n: usize) -> Result<bool, String> {
        if self.sync_new(fw, a0, n)? { return Ok(true); }
        let kind = match fw.owner.as_str() {
            "System.Collections.Generic.List`1" | "System.Collections.Generic.Stack`1" | "System.Collections.Generic.Queue`1" => abi::LIST,
            "System.Collections.Generic.Dictionary`2" => abi::MAP,
            "System.Collections.Generic.HashSet`1" => abi::SET,
            "System.Text.StringBuilder" => {
                self.new_builder(fw, a0)?;
                return Ok(true);
            }
            "System.Threading.Tasks.TaskCompletionSource" | "System.Threading.Tasks.TaskCompletionSource`1" => {
                self.task_source(a0)?;
                return Ok(true);
            }
            "System.IO.StringReader" | "System.Globalization.CultureInfo" => return self.platform_framework(fw, a0, n),
            "System.Object" => {
                self.svc(Service::New, a0, a0, 0, abi::OBJECT);
                return Ok(true);
            }
            "System.String" => {
                match fw.params.as_slice() {
                    [p] if p == "char[]" => {
                        let t = self.tmp(1);
                        self.array_to_text(t, a0);
                        self.copy(a0, t);
                    }
                    [a, b] if a == "char" && b == "i4" => {
                        self.intr(a0, Intrinsic::TextFromUnits, a0, 1);
                        self.intr(a0, Intrinsic::TextRepeat, a0, 2);
                    }
                    _ => return self.string_ctor(fw, a0),
                }
                return Ok(true);
            }
            _ => return Ok(false),
        };
        let _ = owner;
        let items = fw.params.iter().position(|p| p.starts_with("System.Collections.Generic.IEnumerable"));
        let comparer = fw.params.iter().position(|p| p.starts_with("System.Collections.Generic.IEqualityComparer"));
        let dictionary_items = kind == abi::MAP && fw.params.first().is_some_and(|p| p.starts_with("System.Collections.Generic.IDictionary"));
        if let Some(c) = comparer.filter(|_| kind != abi::LIST) {
            let t = *fw.targs.first().ok_or("collection without a key type")?;
            let (cmp, src) = (self.tmp(1), self.tmp(1));
            self.copy(cmp, a0 + c);
            self.copy(src, a0);
            self.svc(Service::New, a0, a0, 0, kind);
            self.keyed_by(a0, cmp, t)?;
            if items == Some(0) && kind == abi::SET {
                let p = self.tmp(3);
                self.copy(p, a0);
                self.copy(p + 1, src);
                self.int32(p + 2, 0);
                self.intr(p, Intrinsic::SetModify, p, 3);
            } else if items == Some(0) || dictionary_items {
                self.fill_map(a0, src);
            }
            return Ok(true);
        }
        let from_items = n == 1 && items == Some(0);
        if from_items {
            let id = match kind { abi::LIST => Intrinsic::ListFrom, abi::SET => Intrinsic::SetFrom, _ => Intrinsic::MapFrom };
            self.intr(a0, id, a0, 1);
        } else if dictionary_items {
            let src = self.tmp(1);
            self.copy(src, a0);
            self.svc(Service::New, a0, a0, 0, kind);
            self.fill_map(a0, src);
        } else if kind == abi::LIST && n == 1 && fw.params[0] == "i4" {
            let t = self.tmp(2);
            self.copy(t + 1, a0);
            self.svc(Service::New, t, t, 0, kind);
            self.intr(a0, Intrinsic::ListCapacity, t, 2);
            self.copy(a0, t);
        } else {
            self.svc(Service::New, a0, a0, 0, kind);
        }
        if kind == abi::MAP || kind == abi::SET {
            let t = self.tmp(1);
            self.intr(t, Intrinsic::ReuseSlots, a0, 1);
        }
        if kind == abi::LIST {
            let name = super::tx::text(&fw.owner);
            self.name_table(a0, name);
        }
        Ok(true)
    }

    pub fn const_text(s: &str) -> Const { Const::Text(s.as_bytes().to_vec()) }

    /// `newobj`, `Get`, `Set` and `Address` of a multi-dimensional array, held as nested lists.
    fn array_method(&mut self, array: TypeId, aop: crate::types::ArrayOp, sig: &crate::metadata::MethodSignature, off: u32) -> Result<(), String> {
        use crate::types::ArrayOp;
        let TypeKind::Array { rank } = self.g.rt.ts.ty(array).kind else { return self.err(off, "array member of a vector") };
        let rank = rank as usize;
        let n = sig.params.len() + usize::from(sig.has_this && aop != ArrayOp::Ctor);
        if self.depth() < n { return self.err(off, "evaluation stack underflow at call"); }
        for _ in 0..n { self.pop()?; }
        let a0 = self.s0 + self.depth();
        self.max_reg = self.max_reg.max(a0 + n + 2);
        let elem = self.g.rt.ts.ty(array).element.ok_or("array without an element type")?;
        let rep = self.rep_of_type(elem)?;
        match aop {
            ArrayOp::Ctor => {
                if sig.params.len() != rank { return self.err(off, "array with explicit lower bounds"); }
                let dims: Vec<usize> = (0..rank).map(|i| a0 + i).collect();
                let init = if rep.is_struct() { Const::Nil } else { Self::default_const(rep) };
                let t = self.tmp(1);
                self.md_alloc(t, &dims, init, rep)?;
                self.copy(a0, t);
                self.push(K::O);
            }
            ArrayOp::Get | ArrayOp::Address => {
                self.null_check(a0);
                let cur = self.tmp(1);
                self.copy(cur, a0);
                for i in 0..rank - 1 { self.svc(Service::GetIndex, cur, cur, a0 + 1 + i, 0); }
                let last = a0 + rank;
                if aop == ArrayOp::Address {
                    if rep.is_struct() || rep == Rep::Lib { self.svc(Service::GetIndex, a0, cur, last, 0); } else { self.pair(a0, cur, last); }
                    self.push(K::O);
                } else {
                    self.svc(Service::GetIndex, a0, cur, last, 0);
                    if rep.is_struct() { self.svc(Service::CopyValue, a0, a0, 0, 0); }
                    self.push(rep.kind());
                }
            }
            ArrayOp::Set => {
                self.null_check(a0);
                let cur = self.tmp(1);
                self.copy(cur, a0);
                for i in 0..rank - 1 { self.svc(Service::GetIndex, cur, cur, a0 + 1 + i, 0); }
                let (last, v) = (a0 + rank, a0 + rank + 1);
                self.narrow(v, rep);
                self.svc(Service::SetIndex, v, cur, last, 0);
            }
        }
        Ok(())
    }

    fn md_alloc(&mut self, dst: usize, dims: &[usize], init: Const, rep: Rep) -> Result<(), String> {
        if dims.len() == 1 {
            self.svck(Service::NewFilled, dst, dims[0], 0, init);
            if let Rep::Struct(st) = rep { self.fill_array_structs(dst, dims[0], st)?; }
            return Ok(());
        }
        self.svck(Service::NewFilled, dst, dims[0], 0, Const::Nil);
        let (i, c, row, top, end) = (self.tmp(1), self.tmp(1), self.tmp(1), self.label(), self.label());
        self.int32(i, 0);
        self.bind(top);
        self.compare(c, i, dims[0], 2);
        self.branch(c, false, end);
        self.md_alloc(row, &dims[1..], init, rep)?;
        self.svc(Service::SetIndex, row, dst, i, 0);
        self.arith_k(i, i, Const::Int32(1), 0);
        self.jump(top);
        self.bind(end);
        Ok(())
    }
}

/// Calls on the default comparers, which are the absent comparer: a user comparer is dispatched normally.
fn comparer_kind(fw: &Fw) -> Option<Order> {
    let eq = matches!(fw.owner.as_str(), "System.Collections.Generic.EqualityComparer`1" | "System.Collections.Generic.IEqualityComparer`1");
    let cmp = matches!(fw.owner.as_str(), "System.Collections.Generic.Comparer`1" | "System.Collections.Generic.IComparer`1");
    match fw.name.as_str() {
        "Equals" if eq && fw.params.len() == 2 => Some(Order::Equals),
        "GetHashCode" if eq && fw.params.len() == 1 => Some(Order::Hash),
        "Compare" if cmp && fw.params.len() == 2 => Some(Order::Compare),
        _ => None,
    }
}

impl<'g, 'r> Tx<'g, 'r> {
    /// `TryGetValue` of a dictionary interface: the library answers for its own maps, the receiver's method for user types.
    fn dual_map_try_get(&mut self, decl: MethodId, fw: &Fw, a0: usize, n: usize, off: u32) -> Result<(), String> {
        let (library, end, tg, k, f) = (self.label(), self.label(), self.tmp(1), self.tmp(1), self.tmp(1));
        self.intr(tg, Intrinsic::TagOf, a0, 1);
        self.int32(k, (abi::REF + 1 + u32::from(abi::ON_MAP)) as i32);
        self.compare(f, tg, k, 0);
        self.branch(f, true, library);
        self.virtual_call_user(decl, fw, a0, n, off)?;
        self.jump(end);
        self.bind(library);
        let mut map = fw.clone();
        map.owner = "System.Collections.Generic.Dictionary`2".to_string();
        if !self.framework(&map, a0, n)? { return self.err(off, "TryGetValue on a library map"); }
        self.bind(end);
        Ok(())
    }
}

impl<'g, 'r> Tx<'g, 'r> {
    /// Adds every `[key, value]` pair of `R(src)` to the map in `R(map)`.
    pub(super) fn fill_map(&mut self, map: usize, src: usize) {
        let (it, pair, p) = (self.tmp(1), self.tmp(1), self.tmp(3));
        self.open_iter(it, src);
        self.each(it, pair, |tx, _| {
            tx.copy(p, map);
            tx.element(p + 1, pair, 0);
            tx.element(p + 2, pair, 1);
            tx.intr(p, Intrinsic::MapSet, p, 3);
        });
    }
}
