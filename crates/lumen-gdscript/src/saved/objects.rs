//! The objects of a saved state, each with what it holds.

use std::any::Any;
use std::collections::HashMap;
use std::ptr::NonNull;
use std::rc::Rc;

use lumen_bind::read_stored;
use lumen_common::image::wire::{Reader, Writer};
use lumen_vm::bytecode::image::{Decode, Encode};
use lumen_vm::bytecode::saved::Parked;
use lumen_vm::bytecode::Closure;
use lumen_vm::heap::Gc;

use crate::builtins::{class_new, drop_receiver};
use crate::class::{class_ref, Conn, Instance, MethodInfo};
use crate::image::{host_bytes, host_from_bytes, read_class, read_method, read_opt_type, read_packed, write_class, write_method, write_opt_type, write_packed, ClassReader, ClassWriter};
use crate::obj::{
    payload, ArrayObj, CallableObj, DictObj, FuncState, GdFn, HostObj, NativeEntry, NativeFn, Obj, ObjKind,
    PackedData, PackedKind, PackedObj, SignalObj,
};
use crate::ops;
use crate::runtime::Runtime;
use crate::value::{vt, Value};

use super::{address, Entries, Loader, Saver, CLASS};

const ARRAY_OBJ: u8 = 0;
const CLOSURE: u8 = 1;
const COCLOSURE: u8 = 2;
const DICT_OBJ: u8 = 3;
const PACKED_OBJ: u8 = 4;
const INSTANCE_OBJ: u8 = 5;
const CLASS_OBJ: u8 = 6;
const CALLABLE_OBJ: u8 = 7;
const SIGNAL_OBJ: u8 = 8;
/// A function in Rust that a script made of one that the runtime has.
const BOUND: u8 = 9;
const CELL_OBJ: u8 = 10;
const HOST_OBJ: u8 = 11;
const STATE: u8 = 12;

/// The functions in Rust that are made while scripts run.
const BOUND_ENTRIES: [NativeEntry; 2] = [class_new, drop_receiver];

/// The first byte of a packed array of host values, after those of [`write_packed`].
const PACKED_VALUES: u8 = 6;

/// The most nested a dictionary key can be, and the most that it can hold: it is hashed as a whole.
const MOST_NESTED_KEY: usize = 1000;
const MOST_IN_KEY: u64 = 10_000_000;

/// The closure of the function in the slot of a frame.
pub(super) fn frame_closure(f: &Value) -> Option<NonNull<Closure<Runtime>>> {
    let Value::Func(g) = f else { return None };
    // SAFETY: a function object never changes kind.
    match unsafe { &payload(g).kind } {
        ObjKind::Closure(f) | ObjKind::CoClosure(f) => Some(NonNull::from(&f.cl)),
        _ => None,
    }
}

impl ClassWriter for Saver<'_> {
    fn constant(&mut self, w: &mut Writer, v: &Value) -> Result<(), String> {
        self.value(w, v);
        Ok(())
    }

    fn class_object(&mut self, w: &mut Writer, g: &Gc<Obj>) {
        self.object(w, g, CLASS);
    }

    fn method(&mut self, w: &mut Writer, m: &Rc<MethodInfo>) -> Result<(), String> {
        let at = Rc::as_ptr(m) as usize;
        if !self.methods.refer(w, at) {
            write_method(self, w, m)?;
            self.methods.add(at);
        }
        Ok(())
    }
}

impl ClassReader for Loader<'_> {
    fn constant(&mut self, r: &mut Reader<'_>) -> Result<Value, String> {
        self.value(r)
    }

    fn class_object(&mut self, r: &mut Reader<'_>) -> Result<Gc<Obj>, String> {
        self.object(r, CLASS)
    }

    fn method(&mut self, r: &mut Reader<'_>) -> Result<Rc<MethodInfo>, String> {
        if let Some(m) = self.methods.refer(r)? {
            return Ok(m);
        }
        let m = Rc::new(read_method(self, r)?);
        Ok(self.methods.add(m))
    }
}

impl Saver<'_> {
    /// Write what the object `g` holds.
    pub(super) fn write(&mut self, w: &mut Writer, g: &Gc<Obj>) -> Result<(), String> {
        let object = g.try_borrow().map_err(|_| "it is in use")?;
        match &object.kind {
            ObjKind::Array(a) => {
                w.u8(ARRAY_OBJ);
                write_opt_type(self, w, a.elem.as_ref());
                w.bool(a.read_only);
                self.values(w, &a.items);
            }
            ObjKind::Closure(f) | ObjKind::CoClosure(f) => {
                w.u8(if matches!(object.kind, ObjKind::Closure(_)) { CLOSURE } else { COCLOSURE });
                self.encode_child(w, &f.cl.proto, 0)?;
                w.usize(f.cl.upvals.len());
                f.cl.upvals.iter().for_each(|v| self.value(w, v));
            }
            ObjKind::Dict(d) => {
                w.u8(DICT_OBJ);
                write_opt_type(self, w, d.key.as_ref());
                write_opt_type(self, w, d.val.as_ref());
                w.bool(d.read_only);
                w.usize(d.map.len());
                for e in d.map.iter() {
                    self.keys.look(&e.key, |g| parts(g, &[], &HashMap::new()))?;
                    self.value(w, &e.key);
                    self.value(w, &e.val);
                }
            }
            ObjKind::Packed(p) => {
                w.u8(PACKED_OBJ);
                if !write_packed(w, &p.data) {
                    if let PackedData::Vals(kind, values) = &p.data {
                        w.u8(PACKED_VALUES);
                        w.usize(PackedKind::ALL.iter().position(|k| k == kind).expect("one of all"));
                        self.values(w, values);
                    }
                }
            }
            ObjKind::Instance(i) => {
                w.u8(INSTANCE_OBJ);
                self.instance(w, i)?;
            }
            ObjKind::Class(c) => {
                if !c.is_script {
                    return Err("it is a class of the host, which needs `set_permanent`".into());
                }
                if c.host.is_some() {
                    return Err("it is a script class with a host value class".into());
                }
                w.u8(CLASS_OBJ);
                write_class(self, w, c)?;
                let mut natives: Vec<_> = c.natives.iter().collect();
                natives.sort_by(|a, b| a.0.cmp(b.0));
                w.usize(natives.len());
                for (name, f) in natives {
                    w.str(name);
                    self.value(w, f);
                }
            }
            ObjKind::Callable(c) => {
                w.u8(CALLABLE_OBJ);
                self.callable(w, c);
            }
            ObjKind::Signal(s) => {
                w.u8(SIGNAL_OBJ);
                self.value(w, &s.obj);
                self.text(w, &s.name);
            }
            ObjKind::Native(n) => {
                let entry = BOUND_ENTRIES.iter().position(|f| *f as usize == n.f as usize);
                let Some(entry) = entry.filter(|_| n.upvals.len() == 1) else {
                    return Err("it is a function of the host, which needs `set_permanent`".into());
                };
                w.u8(BOUND);
                w.usize(entry);
                w.str(&n.name);
                self.value(w, &n.upvals[0]);
            }
            ObjKind::Cell(v) => {
                w.u8(CELL_OBJ);
                self.value(w, v);
            }
            ObjKind::Host(h) => {
                w.u8(HOST_OBJ);
                // SAFETY: classes are not mutably borrowed once built.
                let name = &unsafe { class_ref(&h.class) }.name;
                let math = vt::by_name(name).is_some_and(|id| (vt::VECTOR2..=vt::COLOR).contains(&id));
                if math && lumen_bind::stored_class_of(&*h.data).is_none() {
                    w.bool(false);
                    w.str(name);
                    w.bytes(host_bytes(&*h.data));
                } else {
                    w.bool(true);
                    write_stored(w, &*h.data)?;
                }
            }
            ObjKind::State(s) => {
                w.u8(STATE);
                w.str(&s.name);
                w.bool(s.done);
                self.value(w, &s.result);
                self.values(w, &s.waiters);
                w.bool(s.th.is_some());
                if let Some(th) = &s.th {
                    th.save(w, self, frame_closure)?;
                }
            }
        }
        Ok(())
    }

    fn values(&mut self, w: &mut Writer, values: &[Value]) {
        w.usize(values.len());
        values.iter().for_each(|v| self.value(w, v));
    }

    fn instance(&mut self, w: &mut Writer, i: &Instance) -> Result<(), String> {
        self.class_object(w, &i.class);
        self.values(w, &i.fields);
        w.usize(i.conns.len());
        for c in &i.conns {
            self.text(w, &c.signal);
            self.value(w, &c.callable);
            w.iv(c.flags);
        }
        w.bool(i.freed);
        w.iv(i.id);
        w.usize(i.meta.len());
        for (name, v) in &i.meta {
            self.text(w, name);
            self.value(w, v);
        }
        w.bool(i.native.is_some());
        if let Some(native) = &i.native {
            write_stored(w, &**native)?;
        }
        Ok(())
    }

    fn callable(&mut self, w: &mut Writer, c: &CallableObj) {
        match c {
            CallableObj::Null => w.u8(0),
            CallableObj::Method { obj, name } => {
                w.u8(1);
                self.value(w, obj);
                self.text(w, name);
            }
            CallableObj::Lambda { func, this, name } => {
                w.u8(2);
                self.value(w, func);
                self.value(w, this);
                self.text(w, name);
            }
            CallableObj::Native { func, this, name } => {
                w.u8(3);
                self.value(w, func);
                w.bool(this.is_some());
                if let Some(this) = this {
                    self.value(w, this);
                }
                self.text(w, name);
            }
            CallableObj::Bound { inner, args } => {
                w.u8(4);
                self.value(w, inner);
                self.values(w, args);
            }
            CallableObj::Unbound { inner, n } => {
                w.u8(5);
                self.value(w, inner);
                w.usize(*n);
            }
        }
    }
}

/// Write an object of the host, which its type has to know how to.
fn write_stored(w: &mut Writer, data: &dyn Any) -> Result<(), String> {
    let written = lumen_bind::write_stored(w, data);
    written.unwrap_or_else(|| Err("it is an object of the host, which needs `register_stored` or `set_permanent`".into()))
}

impl Loader<'_> {
    /// Read what the object `g` holds.
    pub(super) fn read(&mut self, r: &mut Reader<'_>, g: &Gc<Obj>) -> Result<(), String> {
        let object = match r.u8()? {
            ARRAY_OBJ => {
                let elem = read_opt_type(self, r)?;
                let read_only = r.bool()?;
                ObjKind::Array(ArrayObj { items: self.values(r)?, elem, read_only })
            }
            kind @ (CLOSURE | COCLOSURE) => {
                let proto = self.decode_child(r, 0)?;
                let captured = self.values(r)?;
                // A coroutine runs on its thread as a plain closure.
                if captured.len() != proto.nupvals as usize || (kind == COCLOSURE && !proto.data.coroutine) {
                    return Err("a function without its variables".into());
                }
                let f = GdFn { cl: Closure::new(proto, captured.into()) };
                if kind == CLOSURE { ObjKind::Closure(f) } else { ObjKind::CoClosure(f) }
            }
            DICT_OBJ => {
                let key = read_opt_type(self, r)?;
                let val = read_opt_type(self, r)?;
                let read_only = r.bool()?;
                let mut entries = Vec::new();
                for _ in 0..r.count()? {
                    entries.push((self.value(r)?, self.value(r)?));
                }
                self.dicts.push((g.clone(), entries));
                ObjKind::Dict(DictObj { map: Default::default(), key, val, read_only })
            }
            PACKED_OBJ => {
                let data = match r.u8()? {
                    PACKED_VALUES => {
                        let kind = *PackedKind::ALL.get(r.usize()?).ok_or("an unknown packed array")?;
                        if kind.host_elem().is_none() {
                            return Err("a packed array of another kind".into());
                        }
                        let values = self.values(r)?;
                        if !values.iter().all(|v| matches!(v, Value::Host(_))) {
                            return Err("a packed array of another kind".into());
                        }
                        PackedData::Vals(kind, values)
                    }
                    kind => read_packed(r, kind)?,
                };
                ObjKind::Packed(PackedObj { data })
            }
            INSTANCE_OBJ => {
                self.instances.push(g.clone());
                ObjKind::Instance(self.read_instance(r)?)
            }
            CLASS_OBJ => {
                let mut class = read_class(self, r)?;
                class.natives.clear();
                for _ in 0..r.count()? {
                    let name = r.str()?.into();
                    class.natives.insert(name, self.value(r)?);
                }
                self.classes.push(g.clone());
                ObjKind::Class(class)
            }
            CALLABLE_OBJ => ObjKind::Callable(self.read_callable(r)?),
            SIGNAL_OBJ => ObjKind::Signal(SignalObj { obj: self.value(r)?, name: self.text(r)? }),
            BOUND => {
                let f = *BOUND_ENTRIES.get(r.usize()?).ok_or("an unknown function")?;
                let name = r.str()?.into();
                let upvals = vec![self.value(r)?];
                ObjKind::Native(NativeFn { f, name, upvals, arity: None, raw: None, leaf: false })
            }
            CELL_OBJ => ObjKind::Cell(self.value(r)?),
            HOST_OBJ => ObjKind::Host(self.read_host(r)?),
            STATE => {
                let name = r.str()?.into();
                let done = r.bool()?;
                let result = self.value(r)?;
                let waiters = self.values(r)?;
                if r.bool()? {
                    let parked = Parked::read(r, self)?;
                    self.parked.push((g.clone(), parked));
                }
                ObjKind::State(FuncState { th: None, waiters, done, result, name })
            }
            _ => return Err("an unknown kind of object".into()),
        };
        g.borrow_mut().kind = object;
        Ok(())
    }

    fn read_instance(&mut self, r: &mut Reader<'_>) -> Result<Instance, String> {
        let class = self.class_object(r)?;
        let fields = self.values(r)?;
        let mut conns = Vec::new();
        for _ in 0..r.count()? {
            conns.push(Conn { signal: self.text(r)?, callable: self.value(r)?, flags: r.iv()? });
        }
        let freed = r.bool()?;
        let id = r.iv()?;
        let mut meta = Vec::new();
        for _ in 0..r.count()? {
            meta.push((self.text(r)?, self.value(r)?));
        }
        let native = if r.bool()? { Some(read_stored(r)?.1) } else { None };
        Ok(Instance { class, fields, conns, freed, id, meta, native })
    }

    fn read_callable(&mut self, r: &mut Reader<'_>) -> Result<CallableObj, String> {
        Ok(match r.u8()? {
            0 => CallableObj::Null,
            1 => CallableObj::Method { obj: self.value(r)?, name: self.text(r)? },
            2 => CallableObj::Lambda { func: self.value(r)?, this: self.value(r)?, name: self.text(r)? },
            3 => {
                let func = self.value(r)?;
                let this = if r.bool()? { Some(self.value(r)?) } else { None };
                CallableObj::Native { func, this, name: self.text(r)? }
            }
            4 => CallableObj::Bound { inner: self.value(r)?, args: self.values(r)? },
            5 => CallableObj::Unbound { inner: self.value(r)?, n: r.usize()? },
            _ => return Err("an unknown kind of callable".into()),
        })
    }

    fn read_host(&mut self, r: &mut Reader<'_>) -> Result<HostObj, String> {
        let (class, data) = if r.bool()? {
            let (name, data) = read_stored(r)?;
            let class = self.rt.host_classes.get(&(*data).type_id()).cloned();
            (class.ok_or_else(|| format!("the state has a {name}, which this runtime does not have"))?, data)
        } else {
            let name = r.str()?;
            let math = vt::by_name(name).is_some_and(|id| (vt::VECTOR2..=vt::COLOR).contains(&id));
            let class = self.rt.class(name).filter(|_| math);
            let class = class.ok_or_else(|| format!("the state has a {name}, which this runtime does not have"))?;
            let made = host_from_bytes(self.rt, &class, r.bytes()?)?;
            let Value::Host(made) = made else { return Err("host value constructor failed".into()) };
            let mut made = made.borrow_mut();
            let ObjKind::Host(h) = std::mem::replace(&mut made.kind, ObjKind::Cell(Value::Nil)) else {
                return Err("host value constructor failed".into());
            };
            (class, h.data)
        };
        // SAFETY: classes are not mutably borrowed once built.
        let type_id = vt::by_name(&unsafe { class_ref(&class) }.name).unwrap_or(vt::OBJECT);
        Ok(HostObj { type_id, class, data })
    }
}

/// The values that `g` holds and that are hashed with it, if it is a container.
fn parts(g: &Gc<Obj>, waiting: &[Entries], at: &HashMap<usize, usize>) -> Vec<Value> {
    if let Some(&i) = at.get(&address(g)) {
        return waiting[i].1.iter().flat_map(|(k, v)| [k.clone(), v.clone()]).collect();
    }
    // SAFETY: only inspected.
    match unsafe { &payload(g).kind } {
        ObjKind::Array(a) => a.items.clone(),
        ObjKind::Dict(d) => d.map.iter().flat_map(|e| [e.key.clone(), e.val.clone()]).collect(),
        _ => Vec::new(),
    }
}

fn container(v: &Value) -> Option<&Gc<Obj>> {
    match v {
        Value::Array(g) | Value::Dict(g) => Some(g),
        _ => None,
    }
}

/// What was found out about the containers in dictionary keys.
#[derive(Default)]
pub(super) struct Keys {
    /// How deep and how large each one is, by address. `None` while what is in it is looked at.
    seen: HashMap<usize, Option<(usize, u64)>>,
    /// Their addresses, each after those of what is in it.
    order: Vec<usize>,
}

impl Keys {
    /// Look at all that is in `key`, without recursion. This refuses one that cannot be hashed.
    fn look(&mut self, key: &Value, parts: impl Fn(&Gc<Obj>) -> Vec<Value>) -> Result<(), String> {
        let Some(key) = container(key) else { return Ok(()) };
        let mut stack = vec![(key.clone(), false)];
        while let Some((g, looked)) = stack.pop() {
            let here = address(&g);
            if !looked {
                match self.seen.get(&here) {
                    Some(Some(_)) => continue,
                    Some(None) => return Err("a dictionary key that holds itself".into()),
                    None => {}
                }
                self.seen.insert(here, None);
                stack.push((g.clone(), true));
                stack.extend(parts(&g).iter().filter_map(container).map(|g| (g.clone(), false)));
                continue;
            }
            let (mut depth, mut size) = (1, 1_u64);
            for part in parts(&g) {
                size = size.saturating_add(1);
                if let Some(g) = container(&part) {
                    let (d, s) = self.seen.get(&address(g)).copied().flatten().ok_or("a dictionary key that holds itself")?;
                    depth = depth.max(d + 1);
                    size = size.saturating_add(s);
                }
            }
            if depth > MOST_NESTED_KEY || size > MOST_IN_KEY {
                return Err("a dictionary key that is too large".into());
            }
            self.seen.insert(here, Some((depth, size)));
            self.order.push(here);
        }
        Ok(())
    }
}

/// The dictionaries of `waiting` in an order in which each can be filled: after all those that are in one of
/// its keys.
pub(super) fn filling_order(waiting: Vec<Entries>) -> Result<Vec<Entries>, String> {
    let at: HashMap<usize, usize> = waiting.iter().enumerate().map(|(i, (g, _))| (address(g), i)).collect();
    let mut found = Keys::default();
    for (key, _) in waiting.iter().flat_map(|(_, entries)| entries) {
        found.look(key, |g| parts(g, &waiting, &at))?;
    }
    let mut waiting: Vec<Option<Entries>> = waiting.into_iter().map(Some).collect();
    let mut all: Vec<Entries> = found.order.iter().filter_map(|here| waiting[*at.get(here)?].take()).collect();
    all.extend(waiting.into_iter().flatten());
    Ok(all)
}

/// Put `entries` into the empty dictionary `g`, in their order.
pub(super) fn fill(g: &Gc<Obj>, entries: Vec<(Value, Value)>) {
    for (k, v) in entries {
        let hash = ops::key_hash(&k);
        ops::with_dict_mut(g, |d| {
            d.map.insert_new(hash, k, v);
        });
    }
}

/// Add the step from `parent` to `child` to the `way` to it.
pub(super) fn step(way: &mut String, parent: &Gc<Obj>, child: &Gc<Obj>) {
    let is = |v: &Value| v.as_obj().is_some_and(|g| Gc::ptr_eq(g, child));
    let step = match &parent.borrow().kind {
        ObjKind::Array(a) => match a.items.iter().position(is) {
            Some(i) => format!("[{i}]"),
            None => " (the type of its elements)".into(),
        },
        ObjKind::Dict(d) => match d.map.iter().find(|e| is(&e.val) || is(&e.key)) {
            Some(e) if is(&e.key) => " (a key)".into(),
            Some(e) => match e.key.as_string_like() {
                Some(name) if identifier(name) => format!(".{name}"),
                _ if e.key.as_obj().is_none() => format!("[{:?}]", e.key),
                _ => " (something in it)".into(),
            },
            None => " (something in it)".into(),
        },
        ObjKind::Instance(i) => {
            if Gc::ptr_eq(&i.class, child) {
                " (its class)".into()
            } else if let Some(at) = i.fields.iter().position(is) {
                // SAFETY: classes are not mutably borrowed once built.
                let field = unsafe { class_ref(&i.class) }.fields.get(at).map(|f| f.name.clone());
                field.map_or_else(|| " (a variable of it)".into(), |name| format!(".{name}"))
            } else if let Some(c) = i.conns.iter().find(|c| is(&c.callable)) {
                format!(" (a connection of its signal '{}')", c.signal.as_str())
            } else if let Some((name, _)) = i.meta.iter().find(|(_, v)| is(v)) {
                format!(" (its meta '{}')", name.as_str())
            } else {
                " (something in it)".into()
            }
        }
        ObjKind::Class(c) => {
            if let Some(s) = c.statics.iter().find(|s| is(&s.value)) {
                format!(".{}", s.name)
            } else if let Some((name, _)) = c.constants.iter().find(|(_, v)| is(v)) {
                format!(".{name}")
            } else if let Some((name, _)) = c.methods.iter().find(|(_, m)| is(&m.func)) {
                format!(".{name}()")
            } else if c.base.as_ref().is_some_and(|b| Gc::ptr_eq(b, child)) {
                " (its base class)".into()
            } else {
                " (something in it)".into()
            }
        }
        ObjKind::Closure(f) | ObjKind::CoClosure(f) => match f.cl.upvals.iter().position(is) {
            Some(i) => match f.cl.proto.debug.upvals.get(i) {
                Some(variable) => format!(" (its variable '{}')", variable.name),
                None => " (a variable of it)".into(),
            },
            None => " (something in it)".into(),
        },
        // What a variable holds has its name.
        ObjKind::Cell(_) => return,
        ObjKind::Callable(c) => match c {
            CallableObj::Method { .. } => " (its object)".into(),
            CallableObj::Lambda { this, .. } if is(this) => " (its object)".into(),
            CallableObj::Native { this: Some(this), .. } if is(this) => " (its object)".into(),
            CallableObj::Bound { args, .. } if args.iter().any(is) => " (a bound argument)".into(),
            _ => " (its function)".into(),
        },
        ObjKind::Signal(_) => " (its object)".into(),
        ObjKind::State(s) if s.waiters.iter().any(is) => " (what waits for it)".into(),
        ObjKind::State(s) if is(&s.result) => " (its result)".into(),
        ObjKind::State(s) => format!(" (something in its suspended function {})", s.name),
        _ => " (something in it)".into(),
    };
    way.push_str(&step);
}

/// Whether a script can write `.name` for the key `name` of a dictionary.
fn identifier(name: &str) -> bool {
    !name.is_empty() && !name.starts_with(|c: char| c.is_ascii_digit()) && name.chars().all(|c| c.is_alphanumeric() || c == '_')
}
