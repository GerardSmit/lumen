//! The runtime type system: descriptors for types, methods and fields, built on demand from
//! metadata.
//!
//! Ids are indices into the tables of [`TypeSystem`]; a descriptor is created the first time its
//! definition is asked for ([`TypeSystem::type_from_def`]) and never moves. What P0 fills in:
//! names, kind, `extends` (resolved on demand), the declared method and field lists, static
//! slots with their storage and `.cctor` state. What the shape reserves for P1 (the fields exist,
//! empty until the area that owns them fills them):
//!
//! - P1-1 (objects): `instance_slots` / `FieldDesc::slot` layout including base fields,
//!   `vtable` (slot numbers in `MethodDesc::vslot`), `interface_map`, casting through `base` and
//!   `interfaces`.
//! - P1-2 (value types): `TypeKind::Struct` layout and the by-value copy size.
//! - P1-4 (generics): `generic_def` / `generic_args` of instantiated types, `generic_params` of
//!   definitions; `TypeKind::GenericParam`.
//!
//! The `.cctor` hook: [`TypeDesc::init`] is the state machine, [`TypeSystem::statics_of`] the
//! storage; the runtime's `ensure_class_init` (see `runtime.rs`) runs the `.cctor` through the
//! normal call path and is invoked by static-field ops and the first call into a type.

mod byname;
mod dispatch;
mod inst;
mod layout;
mod load;
pub mod method_table;
pub use layout::{FieldLay, ObjInfo, ObjState, Store, CORELIB};
pub use method_table::MethodTable;

pub use load::{ArrayOp, Callee as CallTarget};

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use crate::metadata::assembly::Assembly;
use crate::metadata::{AsmId, DefRef, MethodSignature, SigType, Universe};
use crate::value::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TypeId(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct MethodId(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FieldId(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Prim {
    Bool,
    Char,
    I1,
    U1,
    I2,
    U2,
    I4,
    U4,
    I8,
    U8,
    R4,
    R8,
    IntPtr,
    UIntPtr,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TypeKind {
    Class,
    Struct,
    Enum,
    Interface,
    Delegate,
    Primitive(Prim),
    SzArray,
    Array { rank: u32 },
    ByRef,
    Pointer,
    GenericParam { index: u32, of_method: bool },
}

/// `.cctor` state of a type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InitState {
    /// No `.cctor`, or it ran.
    Done,
    /// A `.cctor` exists and has not started.
    Pending,
    /// Running (re-entrant accesses on the same thread see the partially initialised statics).
    Running,
    /// The `.cctor` threw: every later access throws `TypeInitializationException`.
    Failed,
}

pub struct TypeDesc {
    pub id: TypeId,
    pub kind: TypeKind,
    pub name: Rc<str>,
    pub def: Option<DefRef>,
    /// The `extends` token (of `def.asm`), resolved into `base` by [`TypeSystem::base_of`].
    pub extends: Option<cildec::Token>,
    pub base: Cell<Option<TypeId>>,
    pub interfaces: Vec<TypeId>,
    /// Array, byref and pointer element type.
    pub element: Option<TypeId>,
    pub generic_def: Option<TypeId>,
    pub generic_args: Vec<TypeId>,
    pub generic_params: u32,
    pub methods: Vec<MethodId>,
    pub fields: Vec<FieldId>,
    pub instance_slots: u32,
    pub vtable: Vec<MethodId>,
    pub interface_map: Vec<(TypeId, Vec<MethodId>)>,
    pub statics: RefCell<Vec<Value>>,
    pub cctor: Option<MethodId>,
    pub init: Cell<InitState>,
    /// The CoreCLR-layout record every object of this type points at (stable address).
    pub mt: Box<MethodTable>,
    /// Layout, dispatch and casting state (P1-1).
    pub obj: ObjInfo,
}

impl TypeDesc {
    /// A descriptor with no members yet.
    pub fn blank(id: TypeId, kind: TypeKind, name: Rc<str>, mt_flags: u32) -> TypeDesc {
        TypeDesc {
            mt: MethodTable::new(id.0, mt_flags, method_table::MIN_OBJECT_SIZE),
            id,
            kind,
            name,
            def: None,
            extends: None,
            base: Cell::new(None),
            interfaces: Vec::new(),
            element: None,
            generic_def: None,
            generic_args: Vec::new(),
            generic_params: 0,
            methods: Vec::new(),
            fields: Vec::new(),
            instance_slots: 0,
            vtable: Vec::new(),
            interface_map: Vec::new(),
            statics: RefCell::new(Vec::new()),
            cctor: None,
            init: Cell::new(InitState::Done),
            obj: ObjInfo::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MethodImpl {
    /// IL body in `MethodDesc::asm`.
    Il,
    /// Implemented by the runtime (`InternalCall` impl flag, or a native from the internal-call
    /// table).
    Internal,
    /// `abstract`, or a runtime-provided body (delegate `Invoke`): no IL.
    NoBody,
}

pub struct MethodDesc {
    pub id: MethodId,
    pub owner: TypeId,
    pub asm: AsmId,
    pub rid: u32,
    pub name: &'static str,
    pub flags: u16,
    pub impl_flags: u16,
    pub imp: MethodImpl,
    /// Vtable slot of a virtual method (P1-1).
    pub vslot: Cell<Option<u32>>,
    /// The definition and type arguments, for a method of an instantiated type or an instantiated
    /// generic method.
    pub inst: Option<crate::generics::MethodInst>,
    module: Rc<Assembly>,
    sig: OnceCell<Result<Rc<MethodSignature>, String>>,
}

impl MethodDesc {
    /// The signature, decoded when first asked for: a type has many more methods than a program
    /// uses. [`Self::check_sig`] reports a malformed one, which reads as `void ()` here.
    pub fn sig(&self) -> &Rc<MethodSignature> {
        thread_local!(static BAD: &'static Rc<MethodSignature> = Box::leak(Box::new(Rc::new(MethodSignature::empty()))));
        self.decoded_sig().unwrap_or_else(|_| BAD.with(|s| *s))
    }

    pub fn check_sig(&self) -> Result<(), String> {
        self.decoded_sig().map(|_| ()).map_err(str::to_string)
    }

    fn decoded_sig(&self) -> Result<&Rc<MethodSignature>, &str> {
        let sig = self.sig.get_or_init(|| {
            let sig = self.module.method_sig(self.rid)?;
            Ok(Rc::new(match &self.inst {
                Some(inst) => crate::generics::subst_method_sig(&sig, &inst.args),
                None => sig,
            }))
        });
        sig.as_ref().map_err(String::as_str)
    }

    pub fn is_static(&self) -> bool {
        self.flags & 0x0010 != 0
    }
    pub fn is_virtual(&self) -> bool {
        self.flags & 0x0040 != 0
    }
    pub fn is_abstract(&self) -> bool {
        self.flags & 0x0400 != 0
    }
    pub fn is_ctor(&self) -> bool {
        self.name == ".ctor"
    }
}

pub struct FieldDesc {
    pub id: FieldId,
    pub owner: TypeId,
    pub asm: AsmId,
    pub rid: u32,
    pub name: Rc<str>,
    pub flags: u16,
    pub ty: SigType,
    /// Index into the owner's `statics` (static field) or the object's slots (instance field).
    pub slot: u32,
    /// Byte offset of an instance field from the first field of its object (`reference + 8`
    /// for a class, the start of the value for a struct); set when the owner is laid out.
    pub offset: u32,
    /// How the field is stored (instance fields, after layout).
    pub store: Store,
}

impl FieldDesc {
    pub fn is_static(&self) -> bool {
        self.flags & 0x0010 != 0
    }
    pub fn is_literal(&self) -> bool {
        self.flags & 0x0040 != 0
    }
    /// `readonly`: only the type's initializer writes it.
    pub fn is_init_only(&self) -> bool {
        self.flags & 0x0020 != 0
    }
}

pub struct TypeSystem {
    pub universe: Universe,
    types: Vec<TypeDesc>,
    methods: Vec<MethodDesc>,
    fields: Vec<FieldDesc>,
    by_def: HashMap<DefRef, TypeId>,
    /// What `MemberRef` rows name: the method of the parent type (`None`), or of an instantiation.
    member_refs: HashMap<(AsmId, u32, Option<TypeId>), MethodId>,
    method_by_def: HashMap<(AsmId, u32), MethodId>,
    field_by_def: HashMap<(AsmId, u32), FieldId>,
    /// Instantiation tables, runtime dictionaries and compiled-code caches (`crate::generics`).
    pub generics: crate::generics::Generics,
    pub obj: ObjState,
}

impl Drop for TypeSystem {
    fn drop(&mut self) {
        // Objects of the thread's heap may outlive the runtime and read their method tables
        // when they die, so the descriptors are never freed.
        std::mem::forget(std::mem::take(&mut self.types));
    }
}

impl TypeSystem {
    pub fn new(universe: Universe) -> TypeSystem {
        TypeSystem {
            universe,
            types: Vec::new(),
            methods: Vec::new(),
            fields: Vec::new(),
            by_def: HashMap::new(),
            member_refs: HashMap::new(),
            method_by_def: HashMap::new(),
            field_by_def: HashMap::new(),
            generics: Default::default(),
            obj: ObjState::default(),
        }
    }

    pub fn ty(&self, id: TypeId) -> &TypeDesc {
        &self.types[id.0 as usize]
    }

    pub fn method(&self, id: MethodId) -> &MethodDesc {
        &self.methods[id.0 as usize]
    }

    /// The instantiation a method descriptor stands for: the IL source method and its arguments.
    pub fn method_inst(&self, m: MethodId) -> Option<&crate::generics::MethodInst> {
        self.method(m).inst.as_ref()
    }

    /// The method that carries the IL of `m` (the generic definition for an instantiation).
    pub fn il_method(&self, m: MethodId) -> MethodId {
        self.method_inst(m).map_or(m, |mi| mi.def)
    }

    pub fn field(&self, id: FieldId) -> &FieldDesc {
        &self.fields[id.0 as usize]
    }

    pub fn type_count(&self) -> usize {
        self.types.len()
    }

    pub fn method_name(&self, id: MethodId) -> String {
        let m = self.method(id);
        format!("{}::{}", self.ty(m.owner).name, m.name)
    }

    pub fn statics_of(&self, t: TypeId) -> &RefCell<Vec<Value>> {
        &self.ty(t).statics
    }
}
