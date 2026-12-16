//! Classes (script classes and native classes) and object instances.

use std::collections::HashMap;
use std::rc::Rc;

use lumen_vm::heap::{Gc, Visitor};

use crate::obj::{payload, Obj, ObjKind};
use crate::types::TypeSpec;
use crate::value::{GStr, Value};

#[derive(Clone)]
pub struct FieldInfo {
    pub name: Rc<str>,
    pub ty: TypeSpec,
    /// Accessor functions (methods of the class, possibly hidden ones for inline bodies).
    pub setter: Option<Rc<str>>,
    pub getter: Option<Rc<str>>,
}

#[derive(Clone)]
pub struct MethodInfo {
    pub name: Rc<str>,
    /// The function value (`Value::Func`); `Nil` for an abstract method.
    pub func: Value,
    pub is_static: bool,
    pub params: Vec<TypeSpec>,
    pub param_names: Vec<Rc<str>>,
    /// Parameters without a default.
    pub required: u32,
    pub rest: bool,
    pub ret: TypeSpec,
    pub is_coroutine: bool,
    pub is_abstract: bool,
    /// Declared by a script (as opposed to the native base).
    pub script: bool,
}

#[derive(Clone)]
pub struct StaticVar {
    pub name: Rc<str>,
    pub ty: TypeSpec,
    pub value: Value,
    pub setter: Option<Rc<str>>,
    pub getter: Option<Rc<str>>,
}

pub struct ClassObj {
    /// The name messages use (`class_name`, the inner class name, or the script file name).
    pub name: Rc<str>,
    pub global_name: Option<Rc<str>>,
    /// The script's path (for error positions and `resource_path`); empty for native classes.
    pub path: Rc<str>,
    pub is_script: bool,
    pub base: Option<Gc<Obj>>,
    /// The native class every instance ultimately is (`Object`, `RefCounted`, `Node`, ...).
    pub native: Rc<str>,
    pub ref_counted: bool,
    pub is_abstract: bool,
    pub is_tool: bool,
    /// Instance fields, base fields first.
    pub fields: Vec<FieldInfo>,
    pub field_map: HashMap<Rc<str>, u32>,
    /// Methods by name, inherited ones included (a derived class's override wins).
    pub methods: HashMap<Rc<str>, Rc<MethodInfo>>,
    /// Static variables declared by this class.
    pub statics: Vec<StaticVar>,
    /// Constants, enums and inner classes declared by this class.
    pub constants: HashMap<Rc<str>, Value>,
    /// Signals by name with their parameter names, inherited ones included.
    pub signals: HashMap<Rc<str>, Vec<Rc<str>>>,
    /// The function initializing this class's own fields (`self` only).
    pub init: Option<Value>,
    /// The class this one is declared in (inner classes).
    pub outer: Option<Gc<Obj>>,
    /// Inner classes in declaration order.
    pub inner: Vec<Gc<Obj>>,
    /// A host value class's operators and constructor live in its members.
    pub host: Option<Rc<crate::bind::HostClass>>,
    /// Native methods by name (native classes; inherited ones included).
    pub natives: HashMap<Rc<str>, Value>,
    /// Whether instances may be constructed with `new()` (engine singletons and abstract
    /// native classes may not).
    pub instantiable: bool,
}

impl ClassObj {
    pub fn native(name: &str, base: Option<Gc<Obj>>) -> ClassObj {
        let (ref_counted, natives, signals) = match &base {
            Some(b) => match &b.borrow().kind {
                ObjKind::Class(c) => (c.ref_counted, c.natives.clone(), c.signals.clone()),
                _ => (false, HashMap::new(), HashMap::new()),
            },
            None => (false, HashMap::new(), HashMap::new()),
        };
        ClassObj {
            name: name.into(),
            global_name: Some(name.into()),
            path: "".into(),
            is_script: false,
            base,
            native: name.into(),
            ref_counted: ref_counted || name == "RefCounted",
            is_abstract: false,
            is_tool: false,
            fields: Vec::new(),
            field_map: HashMap::new(),
            methods: HashMap::new(),
            statics: Vec::new(),
            constants: HashMap::new(),
            signals,
            init: None,
            outer: None,
            inner: Vec::new(),
            host: None,
            natives,
            instantiable: true,
        }
    }

    pub(crate) fn trace_len(&self) -> usize {
        self.methods.len() + self.statics.len() + self.constants.len() + self.natives.len() + self.inner.len()
    }

    pub(crate) fn trace<V: Visitor<Obj>>(&self, from: usize, limit: usize, v: &mut V) -> Option<usize> {
        if from == 0 {
            for g in self.base.iter().chain(&self.outer).chain(self.init.as_ref().and_then(Value::as_obj)) {
                v.strong(g);
            }
        }
        // Inheritance and external descriptors can share one MethodInfo.
        // Its function owns a single count regardless of the number of maps.
        // Keep that count external until only one class owns the descriptor.
        let methods = self.methods.values().map(|m| {
            if Rc::strong_count(m) == 1 { m.func.as_obj() } else { None }
        });
        let edges = methods
            .chain(self.statics.iter().map(|s| s.value.as_obj()))
            .chain(self.constants.values().map(Value::as_obj))
            .chain(self.natives.values().map(Value::as_obj))
            .chain(self.inner.iter().map(Some));
        lumen_vm::collect::trace_slice(edges, from, limit, |edge| {
            if let Some(g) = edge {
                v.strong(g);
            }
        })
    }

    pub(crate) fn clear(&mut self) {
        self.base = None;
        self.outer = None;
        self.inner.clear();
        self.methods.clear();
        self.statics.clear();
        self.constants.clear();
        self.init = None;
        self.natives.clear();
    }

    /// A constant of this class or one of its bases.
    pub fn constant(&self, name: &str) -> Option<Value> {
        if let Some(v) = self.constants.get(name) {
            return Some(v.clone());
        }
        let b = self.base.as_ref()?;
        // SAFETY: classes are only borrowed mutably while they are built.
        match unsafe { &payload(b).kind } {
            ObjKind::Class(c) => c.constant(name),
            _ => None,
        }
    }

    /// The class declaring static variable `name` (this one or a base) and its index there.
    pub fn static_slot(this: &Gc<Obj>, name: &str) -> Option<(Gc<Obj>, usize)> {
        let mut cur = Some(this.clone());
        while let Some(c) = cur {
            // SAFETY: as above.
            let ObjKind::Class(k) = (unsafe { &payload(&c).kind }) else { return None };
            if let Some(i) = k.statics.iter().position(|s| &*s.name == name) {
                return Some((c.clone(), i));
            }
            cur = k.base.clone();
        }
        None
    }

    pub fn has_signal(&self, name: &str) -> bool {
        self.signals.contains_key(name)
    }
}

pub struct Conn {
    pub signal: GStr,
    pub callable: Value,
    pub flags: i64,
}

pub struct Instance {
    pub class: Gc<Obj>,
    pub fields: Vec<Value>,
    pub conns: Vec<Conn>,
    pub freed: bool,
    pub id: i64,
    pub meta: Vec<(GStr, Value)>,
    /// State of a host-provided native base class.
    pub native: Option<Box<dyn std::any::Any>>,
}

impl Instance {
    pub(crate) fn trace_len(&self) -> usize {
        self.fields.len() + self.conns.len() + self.meta.len()
    }

    pub(crate) fn trace<V: Visitor<Obj>>(&self, from: usize, limit: usize, v: &mut V) -> Option<usize> {
        if from == 0 {
            v.strong(&self.class);
        }
        let values = self.fields.iter()
            .chain(self.conns.iter().map(|c| &c.callable))
            .chain(self.meta.iter().map(|(_, m)| m));
        lumen_vm::collect::trace_slice(values, from, limit, |value| {
            if let Some(g) = value.as_obj() {
                v.strong(g);
            }
        })
    }

    pub(crate) fn clear(&mut self) {
        self.fields.clear();
        self.conns.clear();
        self.meta.clear();
    }
}

/// The class object behind a `Value::Class` / class handle.
///
/// # Safety
/// The class is not mutably borrowed while the reference lives.
#[inline]
pub unsafe fn class_ref(g: &Gc<Obj>) -> &ClassObj {
    match &payload(g).kind {
        ObjKind::Class(c) => c,
        _ => unreachable!("not a class"),
    }
}

/// The instance behind a `Value::Object` handle, if it is one.
///
/// # Safety
/// The instance is not mutably borrowed while the reference lives.
#[inline]
pub unsafe fn instance_ref(g: &Gc<Obj>) -> Option<&Instance> {
    match &payload(g).kind {
        ObjKind::Instance(i) => Some(i),
        _ => None,
    }
}
