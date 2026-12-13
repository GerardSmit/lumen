//! Calls: argument binding, native/Python dispatch, generators and coroutines.

use crate::bytecode::*;
use crate::dict::PyDict;
use crate::object::*;
use crate::vm::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

fn plural(n: usize) -> &'static str {
    if n == 1 {
        ""
    } else {
        "s"
    }
}

fn join_names(names: &[String]) -> String {
    let q: Vec<String> = names.iter().map(|n| format!("'{}'", n)).collect();
    match q.len() {
        0 => String::new(),
        1 => q[0].clone(),
        2 => format!("{} and {}", q[0], q[1]),
        n => format!("{}, and {}", q[..n - 1].join(", "), q[n - 1]),
    }
}

impl Interp {
    /// `f(*args)` without keywords (iterator callbacks such as `map`'s and `filter`'s): a Python
    /// function whose parameters `args` fill exactly skips the argument binder.
    pub(crate) fn call_pos(&mut self, f: &Value, args: Vec<Value>) -> R<Value> {
        let args = match self.call_exact_shared(f, args) {
            Ok(r) => return r,
            Err(args) => args,
        };
        self.call(f, args, Vec::new())
    }

    pub fn call(&mut self, f: &Value, args: Vec<Value>, kw: Vec<(Obj, Value)>) -> R<Value> {
        let o = match f {
            Value::Obj(o) => o,
            _ => {
                let t = self.type_name_of(f);
                return Err(
                    self.new_exc_str("TypeError", &format!("'{}' object is not callable", t))
                );
            }
        };
        if lumen_common::stack::exhausted() {
            return Err(self.new_exc_str("RecursionError", "maximum recursion depth exceeded"));
        }
        match &o.kind {
            Kind::Function(f) => self.call_shared(o, f, args, kw),
            Kind::Native(nd) => (nd.f)(self, &args, &kw),
            Kind::Method(func, this) => {
                let mut a = Vec::with_capacity(args.len() + 1);
                a.push(this.clone());
                a.extend(args);
                if let Value::Obj(fo) = func {
                    match &fo.kind {
                        Kind::Function(f) => return self.call_shared(fo, f, a, kw),
                        Kind::Native(nd) => return (nd.f)(self, &a, &kw),
                        _ => {}
                    }
                }
                self.call(&func.clone(), a, kw)
            }
            Kind::Type(_) => self.call_type(o, args, kw),
            Kind::StaticMethod(inner) => self.call(&inner.clone(), args, kw),
            _ => {
                let cls = self.type_of_obj(o);
                match self.lookup_mro(&cls, "__call__") {
                    Some(m) => {
                        let bound = self.bind_descr(&m, f, &cls)?;
                        self.call(&bound, args, kw)
                    }
                    None => {
                        let t = self.type_name_of(f);
                        Err(self
                            .new_exc_str("TypeError", &format!("'{}' object is not callable", t)))
                    }
                }
            }
        }
    }

    pub fn call_args(&mut self, f: &Value, args: &[Value]) -> R<Value> {
        self.call(f, args.to_vec(), Vec::new())
    }

    pub fn call_special(&mut self, obj: &Value, name: &str, args: Vec<Value>) -> R<Value> {
        let cls = self.type_of(obj);
        match self.lookup_mro(&cls, name) {
            Some(m) => {
                let bound = self.bind_descr(&m, obj, &cls)?;
                self.call(&bound, args, Vec::new())
            }
            None => {
                let t = self.type_name_of(obj);
                Err(self.new_exc_str(
                    "AttributeError",
                    &format!("'{}' object has no attribute '{}'", t, name),
                ))
            }
        }
    }

    pub fn call_method(&mut self, obj: &Value, name: &str, args: Vec<Value>) -> R<Value> {
        let f = self.get_attr_str(obj, name)?;
        self.call(&f, args, Vec::new())
    }

    /// Binds a call's arguments to the parameters of `func` (running `code`): `locals` (at least
    /// the parameter count long, all `None`) receives them in `varnames` order, defaults
    /// filled in; arity errors are raised as `TypeError`.
    pub(crate) fn bind_into(
        &mut self,
        func: &Function,
        code: &Code,
        args: Vec<Value>,
        kw: Vec<(Obj, Value)>,
        locals: &mut [Option<Value>],
    ) -> R<()> {
        let argcount = code.argcount as usize;
        let kwonly = code.kwonly as usize;
        let has_varargs = code.has(CO_VARARGS);
        let has_varkw = code.has(CO_VARKEYWORDS);
        let nargs = args.len();
        let mut extra: Vec<Value> = Vec::new();
        for (i, a) in args.into_iter().enumerate() {
            if i < argcount {
                locals[i] = Some(a);
            } else {
                extra.push(a);
            }
        }
        if !extra.is_empty() && !has_varargs {
            let defaults_n = func.defaults.borrow().len();
            let name = func.qualname.borrow().to_string();
            let msg = if defaults_n > 0 {
                format!(
                    "{}() takes from {} to {} positional arguments but {} were given",
                    name,
                    argcount - defaults_n,
                    argcount,
                    nargs
                )
            } else {
                format!(
                    "{}() takes {} positional argument{} but {} {} given",
                    name,
                    argcount,
                    plural(argcount),
                    nargs,
                    if nargs == 1 { "was" } else { "were" }
                )
            };
            return Err(self.new_exc_str("TypeError", &msg));
        }
        let mut kwdict: Option<Obj> = None;
        if has_varargs {
            locals[argcount + kwonly] = Some(Value::tuple(extra));
        }
        if has_varkw {
            let idx = argcount + kwonly + has_varargs as usize;
            let d = Object::new(Kind::Dict(RefCell::new(PyDict::new())));
            locals[idx] = Some(Value::Obj(d.clone()));
            kwdict = Some(d);
        }
        let posonly = code.posonly as usize;
        for (k, v) in kw {
            let kname = k.as_str_kind().unwrap_or("");
            let mut slot = None;
            for i in posonly..(argcount + kwonly) {
                if &*code.varnames[i] == kname {
                    slot = Some(i);
                    break;
                }
            }
            match slot {
                Some(i) => {
                    if locals[i].is_some() {
                        let name = func.qualname.borrow().to_string();
                        return Err(self.new_exc_str(
                            "TypeError",
                            &format!("{}() got multiple values for argument '{}'", name, kname),
                        ));
                    }
                    locals[i] = Some(v);
                }
                None => match &kwdict {
                    Some(d) => {
                        self.dict_set(d, Value::Obj(k.clone()), v)?;
                    }
                    None => {
                        let name = func.qualname.borrow().to_string();
                        let in_posonly = code.varnames[..posonly].iter().any(|n| &**n == kname);
                        let msg = if in_posonly {
                            format!(
                                "{}() got some positional-only arguments passed as keyword arguments: '{}'",
                                name, kname
                            )
                        } else {
                            format!("{}() got an unexpected keyword argument '{}'", name, kname)
                        };
                        return Err(self.new_exc_str("TypeError", &msg));
                    }
                },
            }
        }
        let defaults = func.defaults.borrow();
        let first_default = argcount - defaults.len().min(argcount);
        let mut missing: Vec<String> = Vec::new();
        for i in 0..argcount {
            if locals[i].is_none() {
                if i >= first_default {
                    locals[i] = Some(defaults[i - first_default].clone());
                } else {
                    missing.push(code.varnames[i].to_string());
                }
            }
        }
        if !missing.is_empty() {
            let name = func.qualname.borrow().to_string();
            return Err(self.new_exc_str(
                "TypeError",
                &format!(
                    "{}() missing {} required positional argument{}: {}",
                    name,
                    missing.len(),
                    plural(missing.len()),
                    join_names(&missing)
                ),
            ));
        }
        if kwonly > 0 {
            let kwd = func.kwdefaults.borrow();
            let mut missing: Vec<String> = Vec::new();
            for i in argcount..argcount + kwonly {
                if locals[i].is_none() {
                    let n = &code.varnames[i];
                    match kwd.iter().find(|(k, _)| k.as_str_kind() == Some(&**n)) {
                        Some((_, v)) => locals[i] = Some(v.clone()),
                        None => missing.push(n.to_string()),
                    }
                }
            }
            if !missing.is_empty() {
                let name = func.qualname.borrow().to_string();
                return Err(self.new_exc_str(
                    "TypeError",
                    &format!(
                        "{}() missing {} required keyword-only argument{}: {}",
                        name,
                        missing.len(),
                        plural(missing.len()),
                        join_names(&missing)
                    ),
                ));
            }
        }
        Ok(())
    }

    pub fn make_function(
        &mut self,
        code: Value,
        closure: Option<Value>,
        ann: Option<Value>,
        kwd: Option<Value>,
        defaults: Option<Value>,
    ) -> R<Value> {
        let globals = self.cur_globals().expect("make_function runs in a frame");
        self.make_function_in(globals, code, closure, ann, kwd, defaults)
    }

    /// [`Interp::make_function`] with explicit globals.
    pub fn make_function_in(
        &mut self,
        globals: Obj,
        code: Value,
        closure: Option<Value>,
        ann: Option<Value>,
        kwd: Option<Value>,
        defaults: Option<Value>,
    ) -> R<Value> {
        let code = match &code {
            Value::Obj(o) => match &o.kind {
                Kind::Code(c) => c.clone(),
                _ => {
                    return Err(
                        self.new_exc_str("SystemError", "MakeFunction expects a code object")
                    );
                }
            },
            _ => return Err(self.new_exc_str("SystemError", "MakeFunction expects a code object")),
        };
        let closure: Vec<Obj> = match closure {
            Some(c) => c
                .tuple_items()
                .unwrap_or(&[])
                .iter()
                .filter_map(|v| v.as_obj().cloned())
                .collect(),
            None => Vec::new(),
        };
        let defaults: Vec<Value> = match defaults {
            Some(d) => d.tuple_items().unwrap_or(&[]).to_vec(),
            None => Vec::new(),
        };
        let mut kwdefaults = Vec::new();
        if let Some(Value::Obj(d)) = kwd {
            if let Kind::Dict(dd) = &d.kind {
                for e in dd.borrow().iter() {
                    if let Value::Obj(k) = &e.key {
                        kwdefaults.push((k.clone(), e.val.clone()));
                    }
                }
            }
        }
        let (annotations, annotate) = match ann {
            Some(Value::Obj(d)) if matches!(d.kind, Kind::Dict(_)) => (Some(d), None),
            Some(Value::Obj(f)) => (None, Some(f)),
            _ => (None, None),
        };
        let f = Function {
            name: RefCell::new(code.name.clone()),
            qualname: RefCell::new(code.qualname.clone()),
            code: RefCell::new(code),
            globals,
            defaults: RefCell::new(defaults),
            kwdefaults: RefCell::new(kwdefaults),
            closure,
            annotations: RefCell::new(annotations),
            annotate: RefCell::new(annotate),
            type_params: RefCell::new(None),
            shared: Default::default(),
        };
        Ok(Value::Obj(Object::new(Kind::Function(Box::new(f)))))
    }

    pub fn kw_merge(&mut self, d: &Obj, src: &Value, f: &Value) -> R<()> {
        let fname = match self.get_attr_str(f, "__qualname__") {
            Ok(v) => v.as_str().unwrap_or("function").to_string(),
            Err(_) => "function".to_string(),
        };
        let is_dict = dict_of(src).is_some();
        if !is_dict && self.get_attr_str(src, "keys").is_err() {
            let t = self.type_name_of(src);
            return Err(self.type_error(&format!(
                "{}() argument after ** must be a mapping, not {}",
                fname, t
            )));
        }
        let pairs = self.dict_to_kwargs(src)?;
        for (k, v) in pairs {
            let kv = Value::Obj(k.clone());
            if self.dict_get(d, &kv)?.is_some() {
                let name = kv.as_str().unwrap_or("").to_string();
                return Err(self.type_error(&format!(
                    "{}() got multiple values for keyword argument '{}'",
                    fname, name
                )));
            }
            self.dict_set(d, kv, v)?;
        }
        Ok(())
    }

    pub fn dict_to_kwargs(&mut self, d: &Value) -> R<Vec<(Obj, Value)>> {
        let mut out = Vec::new();
        if let Some(dd) = dict_of(d) {
            for e in dd.borrow().iter() {
                match &e.key {
                    Value::Obj(k) if matches!(k.kind, Kind::Str(_)) => {
                        out.push((k.clone(), e.val.clone()))
                    }
                    _ => return Err(self.new_exc_str("TypeError", "keywords must be strings")),
                }
            }
            return Ok(out);
        }
        let kv = self.call_method(d, "keys", Vec::new())?;
        let keys = self.iterate_to_vec(&kv)?;
        for k in keys {
            let v = self.getitem(d, &k)?;
            match &k {
                Value::Obj(ko) if matches!(ko.kind, Kind::Str(_)) => out.push((ko.clone(), v)),
                _ => return Err(self.new_exc_str("TypeError", "keywords must be strings")),
            }
        }
        Ok(out)
    }

    /// Calls the class-body function with `ns` as its local namespace.
    pub fn call_body(&mut self, func: &Obj, ns: &Obj) -> R<Value> {
        let Kind::Function(f) = &func.kind else {
            return Err(self.type_error("a class body must be a function"));
        };
        let code = f.code.borrow().clone();
        self.run_ns(&code, &f.globals, ns, &f.closure)
    }

    // ---- generators ------------------------------------------------------------------------

    pub fn make_generator(&mut self, frame: Frame) -> Value {
        let kind = if frame.code.has(CO_ASYNC_GENERATOR) {
            GenKind::AsyncGen
        } else if frame.code.has(CO_COROUTINE) {
            GenKind::Coroutine
        } else {
            GenKind::Generator
        };
        let name = frame.code.name.clone();
        let qualname = frame.code.qualname.clone();
        Value::Obj(Object::new(Kind::Generator(Box::new(GenData {
            state: RefCell::new(GenState::new(Box::new(frame))),
            kind,
            name: RefCell::new(name),
            qualname: RefCell::new(qualname),
            running_async: Cell::new(false),
            hooks_inited: Cell::new(false),
        }))))
    }

    pub fn gen_send(&mut self, g: &Obj, value: Value) -> R<GenResult> {
        let gd = match &g.kind {
            Kind::Generator(gd) => gd,
            _ => return Err(self.new_exc_str("TypeError", "not a generator")),
        };
        let begun = {
            let mut st = gd.state.borrow_mut();
            if !value.is_none() && !st.started() && st.frame().is_some() {
                Err(())
            } else {
                Ok(st.begin())
            }
        };
        let (frame, first) = match begun {
            Err(()) => {
                return Err(self.new_exc_str(
                    "TypeError",
                    "can't send non-None value to a just-started generator",
                ));
            }
            Ok(Some((f, first))) => (f, first),
            Ok(None) => {
                if gd.state.borrow().running() {
                    let what = if gd.kind == GenKind::Coroutine {
                        "coroutine"
                    } else {
                        "generator"
                    };
                    return Err(
                        self.new_exc_str("ValueError", &format!("{} already executing", what))
                    );
                }
                if gd.kind == GenKind::Coroutine {
                    return Err(
                        self.new_exc_str("RuntimeError", "cannot reuse already awaited coroutine")
                    );
                }
                return Ok(GenResult::Return(Value::None));
            }
        };
        self.resume_shared(g, frame, if first { None } else { Some(value) }, None)
    }

    /// An exception escaping a generator body: `StopIteration` (`StopAsyncIteration` from an
    /// async generator) becomes `RuntimeError` (PEP 479).
    pub(crate) fn gen_escape(&mut self, kind: GenKind, e: Obj) -> Obj {
        let (stop, what) = match kind {
            GenKind::Generator => ("StopIteration", "generator"),
            GenKind::Coroutine => ("StopIteration", "coroutine"),
            _ => ("StopAsyncIteration", "async generator"),
        };
        if !self.exc_is(&e, stop) {
            return e;
        }
        let re = self.new_exc_str("RuntimeError", &format!("{} raised {}", what, stop));
        if let Kind::Exception(d) = &re.kind {
            let mut d = d.borrow_mut();
            d.cause = Some(e.clone());
            d.context = Some(e);
            d.suppress_context = true;
            d.ctx_set = true;
        }
        re
    }

    pub fn gen_throw(&mut self, g: &Obj, exc: Obj) -> R<GenResult> {
        let gd = match &g.kind {
            Kind::Generator(gd) => gd,
            _ => return Err(self.new_exc_str("TypeError", "not a generator")),
        };
        let begun = gd.state.borrow_mut().begin();
        match begun {
            None if gd.state.borrow().running() => {
                Err(self.new_exc_str("ValueError", "generator already executing"))
            }
            None => {
                gd.end();
                Err(exc)
            }
            Some((frame, true)) => {
                gd.end();
                drop(frame);
                Err(exc)
            }
            Some((frame, false)) => self.throw_shared(g, frame, exc),
        }
    }

    pub(crate) fn throw_into_iter(&mut self, it: &Value, exc: Obj, is_close: bool) -> R<GenResult> {
        if let Value::Obj(o) = it {
            if matches!(o.kind, Kind::Generator(_)) {
                return self.gen_throw(o, exc);
            }
        }
        let cls = self.type_of(it);
        if is_close {
            if let Some(m) = self.lookup_mro(&cls, "close") {
                let b = self.bind_descr(&m, it, &cls)?;
                self.call(&b, Vec::new(), Vec::new())?;
            }
            return Err(exc);
        }
        match self.lookup_mro(&cls, "throw") {
            Some(m) => {
                let b = self.bind_descr(&m, it, &cls)?;
                let ev = Value::Obj(exc);
                match self.call(&b, vec![ev], Vec::new()) {
                    Ok(v) => Ok(GenResult::Yield(v)),
                    Err(e) => {
                        if self.exc_is(&e, "StopIteration") {
                            Ok(GenResult::Return(self.stop_value(&e)))
                        } else {
                            Err(e)
                        }
                    }
                }
            }
            None => Err(exc),
        }
    }

    pub fn gen_close(&mut self, g: &Obj) -> R<()> {
        let gd = match &g.kind {
            Kind::Generator(gd) => gd,
            _ => return Ok(()),
        };
        let is_suspended = matches!(gd.state.borrow().state(), lumen_vm::exec::State::Suspended(_));
        if !is_suspended {
            let created = matches!(gd.state.borrow().state(), lumen_vm::exec::State::Created(_));
            if created {
                gd.end();
            }
            return Ok(());
        }
        let exc = self.new_exc_str("GeneratorExit", "");
        let exc = {
            if let Kind::Exception(d) = &exc.kind {
                d.borrow_mut().args = Value::tuple(Vec::new());
            }
            exc
        };
        match self.gen_throw(g, exc) {
            Ok(GenResult::Yield(_)) => Err(self.new_exc_str(
                "RuntimeError",
                if gd.kind == GenKind::Coroutine {
                    "coroutine ignored GeneratorExit"
                } else {
                    "generator ignored GeneratorExit"
                },
            )),
            Ok(GenResult::Return(_)) => Ok(()),
            Err(e) => {
                if self.exc_is(&e, "GeneratorExit") || self.exc_is(&e, "StopIteration") {
                    Ok(())
                } else {
                    Err(e)
                }
            }
        }
    }

    pub fn stop_value(&mut self, e: &Obj) -> Value {
        match &e.kind {
            Kind::Exception(d) => match d.borrow().args.tuple_items() {
                Some(t) if !t.is_empty() => t[0].clone(),
                _ => Value::None,
            },
            _ => Value::None,
        }
    }

    pub fn send_to_iter(&mut self, it: &Value, v: Value) -> R<GenResult> {
        if let Value::Obj(o) = it {
            if matches!(o.kind, Kind::Generator(_)) {
                return self.gen_send(o, v);
            }
        }
        let r = if v.is_none() {
            self.call_special(it, "__next__", Vec::new())
        } else {
            self.call_method(it, "send", vec![v])
        };
        match r {
            Ok(v) => Ok(GenResult::Yield(v)),
            Err(e) => {
                if self.exc_is(&e, "StopIteration") {
                    Ok(GenResult::Return(self.stop_value(&e)))
                } else {
                    Err(e)
                }
            }
        }
    }

    pub fn get_awaitable(&mut self, v: &Value) -> R<Value> {
        if let Value::Obj(o) = v {
            if let Kind::Generator(gd) = &o.kind {
                if gd.kind == GenKind::Coroutine {
                    return Ok(v.clone());
                }
            }
        }
        let cls = self.type_of(v);
        match self.lookup_mro(&cls, "__await__") {
            Some(m) => {
                let b = self.bind_descr(&m, v, &cls)?;
                let it = self.call(&b, Vec::new(), Vec::new())?;
                if let Value::Obj(o) = &it {
                    if let Kind::Generator(gd) = &o.kind {
                        if gd.kind == GenKind::Coroutine {
                            return Err(
                                self.new_exc_str("TypeError", "__await__() returned a coroutine")
                            );
                        }
                    }
                }
                Ok(it)
            }
            None => {
                let t = self.type_name_of(v);
                Err(self.new_exc_str("TypeError", &format!("'{}' object can't be awaited", t)))
            }
        }
    }

    pub fn lookup_context_methods(&mut self, mgr: &Value, is_async: bool) -> R<(Value, Value)> {
        let cls = self.type_of(mgr);
        let (en, ex) = if is_async {
            ("__aenter__", "__aexit__")
        } else {
            ("__enter__", "__exit__")
        };
        let enter = self.lookup_mro(&cls, en);
        let exit = self.lookup_mro(&cls, ex);
        match (enter, exit) {
            (Some(en), Some(ex)) => {
                let e = self.bind_descr(&en, mgr, &cls)?;
                let x = self.bind_descr(&ex, mgr, &cls)?;
                Ok((e, x))
            }
            _ => {
                let t = self.type_name_of(mgr);
                let proto = if is_async {
                    "asynchronous context manager protocol"
                } else {
                    "context manager protocol"
                };
                Err(self.new_exc_str(
                    "TypeError",
                    &format!("'{}' object does not support the {}", t, proto),
                ))
            }
        }
    }
}

pub fn rc_str(s: &str) -> Rc<str> {
    s.into()
}
