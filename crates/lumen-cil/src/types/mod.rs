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
//! Each closed type uses the VM's [`lumen_vm::init::Guard`]. The CIL runtime
//! chooses when to run the initializer and retains the managed exception.

mod byname;
mod dispatch;
mod inst;
mod layout;
mod load;
pub mod method_table;
pub(crate) mod type_name;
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

/// The metadata descriptor named by ldtoken. A handle to a method must
/// retain its declaration even if calls are normally bound to an intrinsic.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum TokenHandle {
    Type(TypeId),
    Method(MethodId),
    Field(FieldId),
}

impl TokenHandle {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Type(_) => "System.RuntimeTypeHandle",
            Self::Method(_) => "System.RuntimeMethodHandle",
            Self::Field(_) => "System.RuntimeFieldHandle",
        }
    }
}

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
    /// Index into this type system's interned, fully resolved signatures.
    FunctionPointer(u32),
    GenericParam { index: u32, of_method: bool },
}

impl TypeKind {
    pub(crate) fn is_pointer(self) -> bool {
        matches!(self, Self::Pointer | Self::FunctionPointer(_))
    }

    /// The VM stores managed byrefs and both pointer kinds as raw words.
    /// None of these is a reference-type generic argument or an object slot.
    pub(crate) fn is_address(self) -> bool {
        self.is_pointer() || self == Self::ByRef
    }
}

/// Read-only view for clients inspecting a type's `.cctor`.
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

/// A completed type needs no guard. Allocate a guard only on first access,
/// and keep its address stable while the constructor loads more types.
#[derive(Default)]
pub struct ClassInit(Option<OnceCell<Rc<lumen_vm::init::Guard>>>);

impl ClassInit {
    fn pending() -> Self {
        Self(Some(OnceCell::new()))
    }

    pub fn get(&self) -> InitState {
        let Some(slot) = &self.0 else { return InitState::Done };
        let Some(guard) = slot.get() else { return InitState::Pending };
        // Successful guards are released immediately after run returns.
        // A reentrant access can observe initialized bindings while running.
        if guard.read(true).is_ok() { InitState::Running } else { InitState::Failed }
    }

    pub(crate) fn guard(&self) -> Option<Rc<lumen_vm::init::Guard>> {
        Some(self.0.as_ref()?.get_or_init(Default::default).clone())
    }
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
    pub init: ClassInit,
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
            init: ClassInit::default(),
            obj: ObjInfo::default(),
        }
    }

    fn set_cctor(&mut self, method: Option<MethodId>) {
        self.cctor = method;
        self.init = if method.is_some() { ClassInit::pending() } else { ClassInit::default() };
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
    functions: inst::FunctionTypes,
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
        // when they die. Preserve the descriptors even if a host value's destructor unwinds,
        // but detach each static table before dropping its managed roots.
        let mut types = std::mem::ManuallyDrop::new(std::mem::take(&mut self.types));
        for ty in types.iter_mut() {
            drop(ty.init.0.take());
            drop(std::mem::take(ty.statics.get_mut()));
        }
    }
}

impl TypeSystem {
    pub fn new(universe: Universe) -> TypeSystem {
        TypeSystem {
            universe,
            types: Vec::new(),
            methods: Vec::new(),
            fields: Vec::new(),
            functions: Default::default(),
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

    /// Release a successful guard or discard one aborted by a VM stop.
    /// Managed failures keep their original guard and rooted exception.
    pub(crate) fn release_initializer(&mut self, id: TypeId, retry: bool) {
        self.types[id.0 as usize].init = if retry { ClassInit::pending() } else { ClassInit::default() };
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

    pub(crate) fn method_count(&self) -> usize {
        self.methods.len()
    }

    pub(crate) fn field_count(&self) -> usize {
        self.fields.len()
    }

    pub fn method_name(&self, id: MethodId) -> String {
        let m = self.method(id);
        format!("{}::{}", self.ty(m.owner).name, m.name)
    }

    pub fn statics_of(&self, t: TypeId) -> &RefCell<Vec<Value>> {
        &self.ty(t).statics
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metadata::assembly::parse_method_sig;
    use lumen_vm::heap::Gc;

    #[test]
    fn declaration_matching_keeps_generic_array_shapes_and_function_pointer_signatures() {
        let ts = TypeSystem::new(Universe::new());
        let asm = AsmId(0);
        let generic = parse_method_sig(&[0x20, 1, 1, 0x13, 0]).unwrap();
        let array = |lower| parse_method_sig(&[0x20, 1, 1, 0x14, 8, 2, 0, 2, lower, 0]).unwrap();
        let shifted = array(2);
        let args = [ts.canon_in(asm, &shifted.params[0], &[])];
        assert!(ts.sigs_match_in(asm, &generic, &args, asm, &shifted, &[]));
        assert!(!ts.sigs_match_in(asm, &generic, &args, asm, &array(0), &[]));
        let pointer = |ret| parse_method_sig(&[0x20, 1, 1, 0x1b, 0, 1, ret, 8]).unwrap();
        assert_eq!(ts.canon(asm, &pointer(8).params[0]), "fnptr");
        assert!(!ts.sigs_match(asm, &pointer(8), asm, &pointer(10)));
    }

    #[test]
    fn teardown_releases_statics_without_invalidating_live_method_tables() {
        let mut ts = TypeSystem::new(Universe::new());
        let owner = TypeDesc::blank(TypeId(0), TypeKind::Class, "Owner".into(), 0);
        let object = crate::heap::alloc_object(&owner.mt);
        owner.statics.borrow_mut().push(Value::Obj(object.clone()));
        ts.types.push(owner);
        assert_eq!(Gc::strong_count(&object), 2);
        drop(ts);
        assert_eq!(Gc::strong_count(&object), 1);
        assert_eq!(object.borrow().type_id(), TypeId(0));
    }
}
