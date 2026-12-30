//! Luau classes (`lclass.cpp`): class objects, instances, inheritance, construction and private
//! members, plus the class extension ops.
//!
//! A class has instance members (public properties first, then private ones, which have no
//! name) and static members (public methods, then private methods). Instances hold one slot per
//! instance member; static members live on the class. Inheriting flattens the parent's members
//! into a new class ahead of the child's own.

use crate::compile::ClassShape;
use crate::error::{LResult, LuauError};
use crate::extops;
use crate::obj::{alloc, entry_of, new_steps_native, new_table, table, table_mut, Obj, ObjKind};
use crate::ops::{self, type_name};
use crate::runtime::{Runtime, VmThread};
use crate::saved::{Loader, Reader, Saver, Writer};
use crate::steps::{keeps, Given, Keep, Last, Steps};
use crate::table::Table;
use crate::value::Value;
use lumen_common::fasthash::FastMap;
use lumen_vm::bytecode::{ExtCtx, ExtFlow};
use lumen_vm::heap::{Gc, Ref, RefMut};
use std::ops::{Deref, DerefMut};
use lumen_vm::string::ByteStr;

pub struct LuauClass {
    pub name: ByteStr,
    pub sup: Option<Gc<Obj>>,
    /// Public static members, then private ones.
    pub statics: Vec<Value>,
    pub n_private_statics: usize,
    /// Public member name to offset (instance members first, then statics).
    offsets: FastMap<Box<[u8]>, u32>,
    /// Offset to name; `None` for private fields. Private methods have no entry.
    names: Vec<Option<ByteStr>>,
    /// The class object's metatable (`__call` constructs).
    pub meta: Option<Gc<Obj>>,
    /// The instances' metatable, made when the first metamethod is added.
    pub inst_meta: Option<Gc<Obj>>,
    pub n_inst: u32,
    pub n_members: u32,
    pub n_private_fields: u32,
    /// Where this class's own private fields start among the instance members.
    pub own_private_start: u32,
    pub is_open: bool,
    /// This class or an ancestor defines `__init`.
    pub has_user_init: bool,
}

pub struct LuauObject {
    pub class: Gc<Obj>,
    pub members: Vec<Value>,
}

impl LuauClass {
    fn blank(name: ByteStr, is_open: bool) -> LuauClass {
        LuauClass {
            name,
            sup: None,
            statics: Vec::new(),
            n_private_statics: 0,
            offsets: FastMap::default(),
            names: Vec::new(),
            meta: None,
            inst_meta: None,
            n_inst: 0,
            n_members: 0,
            n_private_fields: 0,
            own_private_start: 0,
            is_open,
            has_user_init: false,
        }
    }

    pub fn offset(&self, key: &Value) -> Option<u32> {
        match key {
            Value::Str(s) => self.offsets.get(s.as_bytes()).copied(),
            _ => None,
        }
    }

    /// The public instance property names in declaration order.
    pub fn property_names(&self) -> Vec<Vec<u8>> {
        self.names.iter().take(self.n_inst as usize).flatten().map(|n| n.as_bytes().to_vec()).collect()
    }

    /// The bytes of the lists of its members.
    pub(crate) fn names_bytes(&self) -> usize {
        self.offsets.capacity() * size_of::<(Box<[u8]>, u32)>()
            + self.offsets.keys().map(|name| lumen_vm::footprint::block(name.len())).sum::<usize>()
            + self.names.capacity() * size_of::<Option<ByteStr>>()
    }

    fn name_str(&self) -> String {
        String::from_utf8_lossy(&self.name).into_owned()
    }

    pub(crate) fn save(&self, to: &mut Saver<'_>, w: &mut Writer) -> Result<(), String> {
        self.name.save(to, w)?;
        self.sup.save(to, w)?;
        self.statics.save(to, w)?;
        self.names.save(to, w)?;
        self.meta.save(to, w)?;
        self.inst_meta.save(to, w)?;
        w.usize(self.n_private_statics);
        for n in [self.n_inst, self.n_members, self.n_private_fields, self.own_private_start] {
            w.uv(n.into());
        }
        w.bool(self.is_open);
        w.bool(self.has_user_init);
        Ok(())
    }

    pub(crate) fn load(from: &mut Loader<'_>, r: &mut Reader<'_>) -> Result<LuauClass, String> {
        let mut c = LuauClass::blank(Keep::load(from, r)?, false);
        c.sup = r.bool()?.then(|| from.class(r)).transpose()?;
        c.statics = Keep::load(from, r)?;
        c.names = Keep::load(from, r)?;
        c.meta = r.bool()?.then(|| from.table(r)).transpose()?;
        c.inst_meta = r.bool()?.then(|| from.table(r)).transpose()?;
        c.n_private_statics = r.usize()?;
        (c.n_inst, c.n_members, c.n_private_fields, c.own_private_start) = (r.u32()?, r.u32()?, r.u32()?, r.u32()?);
        c.is_open = r.bool()?;
        c.has_user_init = r.bool()?;
        let named = c.names.iter().zip(0..).filter_map(|(name, i)| Some((name.as_ref()?.as_bytes().into(), i)));
        c.offsets = named.collect();
        let fits = c.n_inst as usize + c.statics.len() == c.n_members as usize
            && c.names.len() + c.n_private_statics == c.n_members as usize;
        if !fits {
            return Err("a class that does not have its members".into());
        }
        Ok(c)
    }

    /// The public members in offset order (`offsettomember` without the private methods).
    fn public_len(&self) -> u32 {
        self.n_members - self.n_private_statics as u32
    }

    fn private_statics_start(&self) -> usize {
        self.statics.len() - self.n_private_statics
    }
}

macro_rules! payload_ref {
    ($name:ident, $guard:ident, $fn:ident, $borrow:ident, $kind:ident, $t:ty) => {
        pub struct $name<'a>($guard<'a, Obj>);

        pub fn $fn(g: &Gc<Obj>) -> $name<'_> {
            $name(g.$borrow())
        }

        impl Deref for $name<'_> {
            type Target = $t;
            fn deref(&self) -> &$t {
                match &self.0.kind {
                    ObjKind::$kind(c) => c,
                    _ => unreachable!(concat!("not a ", stringify!($kind))),
                }
            }
        }
    };
}

payload_ref!(ClassRef, Ref, class_ref, borrow, Class, LuauClass);
payload_ref!(ClassMut, RefMut, class_mut, borrow_mut, Class, LuauClass);
payload_ref!(ObjectRef, Ref, object_ref, borrow, Object, LuauObject);
payload_ref!(ObjectMut, RefMut, object_mut, borrow_mut, Object, LuauObject);

impl DerefMut for ClassMut<'_> {
    fn deref_mut(&mut self) -> &mut LuauClass {
        match &mut self.0.kind {
            ObjKind::Class(c) => c,
            _ => unreachable!("not a class"),
        }
    }
}

impl DerefMut for ObjectMut<'_> {
    fn deref_mut(&mut self) -> &mut LuauObject {
        match &mut self.0.kind {
            ObjKind::Object(c) => c,
            _ => unreachable!("not an object"),
        }
    }
}

/// The class object of a declaration's shape (`LBC_CONSTANT_CLASS_SHAPE` + `luaR_newclass`).
pub fn from_shape(shape: &ClassShape<'_>) -> Value {
    let n_props = shape.props.len() + shape.private_props;
    let mut c = LuauClass::blank(ByteStr::from(shape.name), false);
    c.names = vec![None; n_props + shape.methods.len()];
    for (i, p) in shape.props.iter().enumerate() {
        c.names[i] = Some(ByteStr::from(*p));
        c.offsets.insert((*p).into(), i as u32);
    }
    for (j, m) in shape.methods.iter().enumerate() {
        let i = n_props + j;
        c.names[i] = Some(ByteStr::from(*m));
        c.offsets.insert((*m).into(), i as u32);
    }
    let n_statics = shape.methods.len() + shape.private_methods;
    c.statics = vec![Value::Nil; n_statics];
    c.n_private_statics = shape.private_methods;
    c.n_inst = n_props as u32;
    c.n_members = (n_props + n_statics) as u32;
    c.n_private_fields = shape.private_props as u32;
    c.own_private_start = (n_props - shape.private_props) as u32;
    let g = alloc(ObjKind::Class(Box::new(c)));
    setup_constructor(&g);
    Value::Class(g)
}

/// The shape a class constant was made from ([`from_shape`]): name, public properties, private
/// property count, public methods, private method count. Only meaningful for a class nothing
/// has extended or changed yet (a compiled constant).
pub fn shape_of(v: &Value) -> Option<(Vec<u8>, Vec<Vec<u8>>, usize, Vec<Vec<u8>>, usize)> {
    let Value::Class(g) = v else { return None };
    let o = g.borrow();
    let ObjKind::Class(c) = &o.kind else { return None };
    let n_props = c.n_inst as usize;
    let public = n_props.checked_sub(c.n_private_fields as usize)?;
    let name = |i: usize| c.names.get(i).and_then(|n| n.as_ref()).map(|s| s.as_bytes().to_vec());
    let props = (0..public).map(name).collect::<Option<Vec<_>>>()?;
    let methods = (n_props..c.names.len()).map(name).collect::<Option<Vec<_>>>()?;
    Some((c.name.as_bytes().to_vec(), props, c.n_private_fields as usize, methods, c.n_private_statics))
}

/// `luaR_setupconstructor`: the class metatable's `__call` and the default `__init`.
fn setup_constructor(g: &Gc<Obj>) {
    let mut mt = Table::new();
    mt.set_str("__call", new_steps_native("luaR_constructobject", entry_of!(construct_object), Vec::new()));
    mt.readonly = true;
    let ctor = new_steps_native("luaR_defaultcreateobject", entry_of!(default_create_object), vec![Value::Class(g.clone())]);
    let Value::Table(mt) = new_table(mt) else { unreachable!() };
    let mut c = class_mut(g);
    c.meta = Some(mt);
    let init = c.offsets.get(&b"__init"[..]).copied().expect("every class has __init");
    let i = (init - c.n_inst) as usize;
    c.statics[i] = ctor;
}

/// `luaR_inheritclass`: a new class with `parent`'s members flattened ahead of `child`'s.
fn inherit(child: &Gc<Obj>, parent: &Gc<Obj>) -> LResult<Value> {
    let ch = class_ref(child);
    let pa = class_ref(parent);
    if !pa.is_open {
        return Err(LuauError::rt(format!("Non-open class '{}' cannot be extended", pa.name_str())));
    }
    for name in pa.names[..pa.n_inst as usize].iter().flatten() {
        if ch.offsets.contains_key(name.as_bytes()) {
            return Err(LuauError::rt(format!(
                "Cannot override instance member '{}' of parent class '{}' in child class '{}'",
                String::from_utf8_lossy(name),
                pa.name_str(),
                ch.name_str()
            )));
        }
    }
    let mut c = LuauClass::blank(ch.name.clone(), ch.is_open);
    c.sup = Some(parent.clone());
    c.has_user_init = pa.has_user_init;
    let parent_statics = pa.n_inst..pa.public_len();
    let inherited: Vec<u32> = parent_statics
        .filter(|&i| {
            let n = pa.names[i as usize].as_ref().expect("public statics are named");
            !ch.offsets.contains_key(n.as_bytes())
        })
        .collect();
    let add = |c: &mut LuauClass, name: Option<ByteStr>| {
        let off = c.names.len() as u32;
        if let Some(n) = &name {
            c.offsets.insert(n.as_bytes().into(), off);
        }
        c.names.push(name);
    };
    for n in &pa.names[..pa.n_inst as usize] {
        add(&mut c, n.clone());
    }
    for n in &ch.names[..ch.n_inst as usize] {
        add(&mut c, n.clone());
    }
    c.n_inst = c.names.len() as u32;
    c.n_private_fields = ch.n_private_fields + pa.n_private_fields;
    c.own_private_start = ch.own_private_start + pa.n_inst;
    for &i in &inherited {
        add(&mut c, pa.names[i as usize].clone());
        c.statics.push(pa.statics[(i - pa.n_inst) as usize].clone());
    }
    for i in ch.n_inst..ch.public_len() {
        add(&mut c, ch.names[i as usize].clone());
        c.statics.push(ch.statics[(i - ch.n_inst) as usize].clone());
    }
    c.statics.extend(ch.statics[ch.private_statics_start()..].iter().cloned());
    c.n_private_statics = ch.n_private_statics;
    c.n_members = c.n_inst + c.statics.len() as u32;
    c.inst_meta = pa.inst_meta.as_ref().map(|m| {
        let Value::Table(t) = new_table(table(m).shallow_clone()) else { unreachable!() };
        t
    });
    drop((ch, pa));
    let g = alloc(ObjKind::Class(Box::new(c)));
    setup_constructor(&g);
    Ok(Value::Class(g))
}

/// `luaR_addpublicstaticmember`.
fn add_public_static(g: &Gc<Obj>, name: &ByteStr, f: Value) -> LResult<()> {
    let mut c = class_mut(g);
    let off = c.offsets.get(name.as_bytes()).copied().expect("declared method");
    let i = (off - c.n_inst) as usize;
    c.statics[i] = f.clone();
    let n = name.as_bytes();
    c.has_user_init |= n == b"__init";
    let is_tm = n == b"__tostring" || crate::table::TM_NAMES.contains(&std::str::from_utf8(n).unwrap_or(""));
    if !is_tm {
        return Ok(());
    }
    match &c.inst_meta {
        None => {
            let Value::Table(t) = new_table(Table::new()) else { unreachable!() };
            c.inst_meta = Some(t);
        }
        Some(m) => {
            if matches!(n, b"__eq" | b"__lt" | b"__le") && !table(m).get_str(n).is_nil() {
                return Err(LuauError::rt(format!(
                    "Overriding comparison metamethods is not allowed ('{}' in class '{}')",
                    String::from_utf8_lossy(n),
                    c.name_str()
                )));
            }
        }
    }
    let m = c.inst_meta.clone().expect("made above");
    drop(c);
    let _ = table_mut(&m).set(Value::Str(name.clone()), f);
    Ok(())
}

fn add_private_static(g: &Gc<Obj>, index: usize, f: Value) {
    let mut c = class_mut(g);
    let i = c.private_statics_start() + index;
    c.statics[i] = f;
}

pub fn is_instance(obj: &Gc<Obj>, cls: &Gc<Obj>) -> bool {
    let mut cur = Some(object_ref(obj).class.clone());
    while let Some(c) = cur {
        if Gc::ptr_eq(&c, cls) {
            return true;
        }
        cur = class_ref(&c).sup.clone();
    }
    false
}

pub fn is_subclass(child: &Gc<Obj>, ancestor: &Gc<Obj>) -> bool {
    let mut cur = Some(child.clone());
    while let Some(c) = cur {
        if Gc::ptr_eq(&c, ancestor) {
            return true;
        }
        cur = class_ref(&c).sup.clone();
    }
    false
}

/// `luaR_constructobject`, the class objects' `__call`: a blank instance passed to `__init`.
pub(crate) fn construct_object(rt: &mut Runtime, args: &[Value], out: &mut Vec<Value>) -> LResult<()> {
    let Some(Value::Class(g)) = args.first() else {
        return Err(LuauError::rt("attempt to call a non-class value"));
    };
    let init = {
        let c = class_ref(g);
        let off = c.offsets.get(&b"__init"[..]).copied().expect("every class has __init");
        c.statics[(off - c.n_inst) as usize].clone()
    };
    let n = class_ref(g).n_inst as usize;
    let obj = Value::Object(alloc(ObjKind::Object(LuauObject { class: g.clone(), members: vec![Value::Nil; n] })));
    let mut call = Vec::with_capacity(args.len());
    call.push(obj.clone());
    call.extend_from_slice(&args[1..]);
    out.extend(rt.call_then::<Constructed>(&init, &call, obj)?);
    Ok(())
}

/// The object that an `__init` was called for.
pub(crate) struct Constructed;

impl Last for Constructed {
    const NAME: &'static str = "construct";
    type Kept = Value;

    fn then(_: &mut Runtime, object: Value, _: Vec<Value>) -> LResult<Vec<Value>> {
        Ok(vec![object])
    }
}

/// `luaR_defaultcreateobject`: fill the public instance members from the second argument.
pub(crate) fn default_create_object(rt: &mut Runtime, args: &[Value], _out: &mut Vec<Value>) -> LResult<()> {
    let g = match rt.callee_upvals().into_iter().next().unwrap_or_default() {
        Value::Class(g) => g,
        _ => unreachable!("the default constructor holds its class"),
    };
    let (name, has_init, private, sup) = {
        let c = class_ref(&g);
        (c.name_str(), c.has_user_init, c.n_private_fields, c.sup.is_some())
    };
    if has_init {
        return Err(LuauError::rt(format!(
            "Class {name} must define a constructor because it is derived from a class that defines one"
        )));
    }
    if private != 0 {
        return Err(LuauError::rt(if sup {
            format!("Class {name} must define a constructor because it or a class it inherits from has private fields")
        } else {
            format!("Class {name} must define a constructor because it has private fields")
        }));
    }
    if args.len() != 2 {
        return Err(LuauError::rt(format!(
            "The constructor of {name} must be called with 2 arguments.  Got {}",
            args.len()
        )));
    }
    let Value::Object(o) = &args[0] else {
        return Err(LuauError::rt(format!(
            "{name}.__init must be called with an instance of the class as its first argument"
        )));
    };
    let oc = object_ref(o).class.clone();
    if !Gc::ptr_eq(&oc, &g) {
        return Err(LuauError::rt(format!(
            "Cannot call {name}.__init on an instance of class {}",
            class_ref(&oc).name_str()
        )));
    }
    let fields: Vec<(usize, ByteStr)> = {
        let c = class_ref(&g);
        c.names[..c.n_inst as usize]
            .iter()
            .enumerate()
            .filter_map(|(i, n)| n.clone().map(|n| (i, n)))
            .collect()
    };
    rt.run_steps(Filling { object: o.clone(), from: args[1].clone(), fields, next: 0 }).map(|_| ())
}

/// The members `fields` of an object, filled up to `next` with what `from` has.
pub(crate) struct Filling {
    object: Gc<Obj>,
    from: Value,
    fields: Vec<(usize, ByteStr)>,
    next: usize,
}

keeps! { Filling { object, from, fields, next } }

impl Steps for Filling {
    const NAME: &'static str = "fill members";

    fn go(&mut self, rt: &mut Runtime, mut given: Given) -> LResult<Vec<Value>> {
        while let Some((i, name)) = self.fields.get(self.next) {
            let v = rt.step(&mut given, |rt| ops::index(rt, &self.from, &Value::Str(name.clone())))?;
            object_mut(&self.object).members[*i] = v;
            self.next += 1;
        }
        Ok(Vec::new())
    }
}

/// `luaG_missingmembererror`.
fn missing_member(rt: &Runtime, t: &Value, k: &Value) -> LuauError {
    match k {
        Value::Str(s) => LuauError::rt(format!(
            "this {} does not have a key named '{}'",
            type_name(rt, t),
            String::from_utf8_lossy(s)
        )),
        _ => LuauError::rt(format!("cannot index {} with a {}", type_name(rt, t), type_name(rt, k))),
    }
}

/// `obj[k]` / `cls[k]` (`luaV_gettable` on objects and classes).
pub fn index(rt: &Runtime, t: &Value, k: &Value) -> LResult<Value> {
    match t {
        Value::Object(o) => {
            let ob = object_ref(o);
            let c = class_ref(&ob.class);
            let Some(off) = c.offset(k) else { return Err(missing_member(rt, t, k)) };
            Ok(if off < c.n_inst {
                ob.members[off as usize].clone()
            } else {
                c.statics[(off - c.n_inst) as usize].clone()
            })
        }
        Value::Class(g) => {
            let c = class_ref(g);
            match c.offset(k) {
                Some(off) if off >= c.n_inst => Ok(c.statics[(off - c.n_inst) as usize].clone()),
                _ => Err(missing_member(rt, t, k)),
            }
        }
        _ => unreachable!("class::index on a non-class value"),
    }
}

/// `obj[k] = v` (`luaV_settable` on objects); classes have no `__newindex`.
pub fn set_index(rt: &Runtime, t: &Value, k: &Value, v: Value) -> LResult<()> {
    match t {
        Value::Object(o) => {
            let off = {
                let ob = object_ref(o);
                let c = class_ref(&ob.class);
                let Some(off) = c.offset(k) else { return Err(missing_member(rt, t, k)) };
                if off >= c.n_inst {
                    return Err(ops::index_error(rt, t, k));
                }
                off
            };
            object_mut(o).members[off as usize] = v;
            Ok(())
        }
        _ => Err(ops::index_error(rt, t, k)),
    }
}

fn type_error(rt: &Runtime, v: &Value, op: &str) -> LuauError {
    LuauError::rt(format!("attempt to {op} a {} value", type_name(rt, v)))
}

/// Run a class extension op.
pub fn ext(rt: &mut Runtime, th: &mut VmThread, cx: &ExtCtx<'_, Runtime>) -> LResult<ExtFlow<Value>> {
    let i = cx.insn;
    let r = |x: usize| cx.base + x;
    match i.opcode() {
        extops::NEW_CLASS => {
            let Value::Class(k) = cx.proto.consts[i.aux as usize].clone() else {
                unreachable!("NEW_CLASS without a class constant")
            };
            class_mut(&k).is_open = i.c() & extops::CLASS_OPEN as usize != 0;
            let v = if i.b() == extops::NO_SUPER as usize {
                Value::Class(k)
            } else {
                match th.slot(r(i.b())).clone() {
                    Value::Class(p) => inherit(&k, &p)?,
                    v => return Err(type_error(rt, &v, "extend")),
                }
            };
            th.set_slot(r(i.a()), v);
        }
        extops::CLASS_METHOD => {
            let Value::Class(g) = th.slot(r(i.a())).clone() else {
                unreachable!("CLASS_METHOD on a non-class")
            };
            let f = th.slot(r(i.c())).clone();
            if i.b() == extops::VIS_PUBLIC as usize {
                let Value::Str(name) = cx.proto.consts[i.aux as usize].clone() else {
                    unreachable!("method name constant")
                };
                add_public_static(&g, &name, f)?;
            } else {
                add_private_static(&g, (i.aux & 0xff) as usize, f);
            }
        }
        extops::DEFINE => {
            let (Value::Class(g), Value::Str(name)) = (th.slot(r(i.a())).clone(), th.slot(r(i.b())).clone()) else {
                unreachable!("DEFINE on a non-class")
            };
            add_public_static(&g, &name, th.slot(r(i.c())).clone())?;
        }
        extops::GET_PRIVATE => {
            let src = th.slot(r(i.b())).clone();
            let clsv = th.slot(r(i.c())).clone();
            if !matches!(src, Value::Object(_) | Value::Class(_)) {
                return Err(type_error(rt, &src, "access private field of"));
            }
            let Value::Class(cls) = &clsv else {
                return Err(type_error(rt, &clsv, "verify object is an instance of"));
            };
            let index = (i.aux & 0xff) as usize;
            let is_static = i.aux & extops::PRIVATE_STATIC != 0;
            let v = match &src {
                Value::Object(o) => {
                    if !is_instance(o, cls) {
                        return Err(LuauError::rt("attempt to illegally access private field"));
                    }
                    let c = class_ref(cls);
                    if is_static {
                        c.statics[c.private_statics_start() + index].clone()
                    } else {
                        object_ref(o).members[c.own_private_start as usize + index].clone()
                    }
                }
                Value::Class(s) => {
                    if !is_subclass(s, cls) {
                        return Err(LuauError::rt("attempt to illegally access private field of a class"));
                    }
                    if !is_static {
                        return Err(LuauError::rt("attempt to access private instance field of a class"));
                    }
                    let c = class_ref(cls);
                    c.statics[c.private_statics_start() + index].clone()
                }
                _ => unreachable!(),
            };
            if i.aux & extops::PRIVATE_NAMECALL != 0 {
                th.set_slot(r(i.a()) + 1, src);
            }
            th.set_slot(r(i.a()), v);
        }
        extops::SET_PRIVATE => {
            let v = th.slot(r(i.a())).clone();
            let dst = th.slot(r(i.b())).clone();
            let clsv = th.slot(r(i.c())).clone();
            let Value::Object(o) = &dst else {
                return Err(type_error(rt, &dst, "assign private field of"));
            };
            let Value::Class(cls) = &clsv else {
                return Err(type_error(rt, &clsv, "assign private field of"));
            };
            if !is_instance(o, cls) {
                return Err(LuauError::rt("attempt to assign private field of an object with a different class"));
            }
            let at = class_ref(cls).own_private_start as usize + (i.aux & 0xff) as usize;
            object_mut(o).members[at] = v;
        }
        _ => unreachable!("not a class op"),
    }
    Ok(ExtFlow::Next)
}

/// The metamethod `tm` of an object or class value (`luaT_gettmbyobj`).
pub fn metatable_of(v: &Value) -> Option<Gc<Obj>> {
    match v {
        Value::Class(g) => class_ref(g).meta.clone(),
        Value::Object(o) => class_ref(&object_ref(o).class).inst_meta.clone(),
        _ => None,
    }
}

#[lumen_bind::module(name = "class")]
pub mod classlib {
    use super::*;
    use crate::bind::{AnyArg, ClassArg};

    /// `class.isinstance(obj, cls)`.
    #[op]
    pub fn isinstance(obj: AnyArg, cls: ClassArg) -> bool {
        match &obj.0 {
            Value::Object(o) => is_instance(o, &cls.0),
            _ => false,
        }
    }

    /// `class.classof(obj)`: the class of an instance, else `nil`.
    #[op]
    pub fn classof(obj: AnyArg) -> Value {
        match &obj.0 {
            Value::Object(o) => Value::Class(object_ref(o).class.clone()),
            _ => Value::Nil,
        }
    }
}
