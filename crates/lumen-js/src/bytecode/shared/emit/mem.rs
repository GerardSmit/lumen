//! Alias classes of the JS emitters' memory accesses (see [`super::layout`] and the binding
//! reads of [`super`]), so the optimizer can keep loads across stores and calls that cannot
//! touch them.
//!
//! Object memory is the codegen's `HEAP`; the emitters mark their accesses with its parts, so
//! that writing a property's value does not invalidate what is known of the object's structure:
//!
//! | class     | memory                                                                      |
//! |-----------|-----------------------------------------------------------------------------|
//! | [`OBJ`]   | an object's box (borrow state, `Object` and `Props` header fields), its     |
//! |           | `Shape`, property descriptor (meta) words and accessor pairs                |
//! | [`VAL`]   | properties' value words, but for what [`LEN`] has                           |
//! | [`LEN`]   | the value words of the lengths of arrays                                    |
//! | [`COUNT`] | how many packed elements arrays have and have room for                      |
//! | [`ELEM`]  | the words of packed elements                                                |
//! | [`DENSE`] | element storage bookkeeping: the `DenseBuffers` / classic storage headers,  |
//! |           | the classic slot map, mirror flags                                          |
//! | [`STR`]   | string headers and bytes                                                    |
//! | [`ICS`]   | the chunks' inline cache cells and the prototype epoch                      |
//! | [`SCOPE`] | environments: `Env` words, scopes' borrow flags, generations, parent links  |
//! |           | and bindings                                                                |
//! | [`CELL`]  | the value words of variables' cells                                         |
//!
//! Reference counts of boxes are [`RC`]. Unmarked object accesses stay `HEAP`, which overlaps
//! every part.

use lumen_codegen::ir::{AliasClass, MemFlags};
use lumen_codegen::FunctionBuilder;

/// Strong and weak counts of reference-counted boxes.
pub(super) const RC: AliasClass = AliasClass(6);

/// Object structure (see the module docs).
pub(super) const OBJ: AliasClass = AliasClass(16);
/// Property value words.
pub(super) const VAL: AliasClass = AliasClass::FIELDS;
/// Element value words.
pub(super) const ELEM: AliasClass = AliasClass(26);
/// The value words of arrays' lengths. What may be one or a [`VAL`] is `HEAP`.
pub(super) const LEN: AliasClass = AliasClass(27);
/// The counts of packed elements.
pub(super) const COUNT: AliasClass = AliasClass(28);
/// Element storage bookkeeping.
pub(super) const DENSE: AliasClass = AliasClass(18);
/// Strings.
pub(super) const STR: AliasClass = AliasClass(19);
/// Inline cache cells and the prototype epoch.
pub(super) const ICS: AliasClass = AliasClass(20);
/// Environments.
pub(super) const SCOPE: AliasClass = AliasClass(21);
/// Which objects have records of typed-array elements, and those (`builtins::typedarray`).
pub(super) const TAW: AliasClass = AliasClass(22);
/// Header fields of a typed array's byte store.
pub(super) const TST: AliasClass = AliasClass(23);
/// The entries of Maps and Sets.
pub(super) const MAPS: AliasClass = AliasClass(24);
/// The value words of variables' cells.
pub(super) const CELL: AliasClass = AliasClass(25);
/// The bytes of typed arrays; outside `HEAP`, nothing else lives there.
pub(super) const TAB: AliasClass = AliasClass(7);

/// The proof that packed elements hold no handles. Compiled code only ends it.
pub(super) const PROOF: AliasClass = AliasClass(30);
/// What making a list, a text or another object without named properties writes besides the memory it takes:
/// the counts of values.
pub(crate) const LIST_WRITES: &[AliasClass] = &[RC];
/// What copying an array writes besides that: the elements of the one that is copied may lie elsewhere, being borrowed
/// from then on.
pub(crate) const COPY_WRITES: &[AliasClass] = &[RC, DENSE, COUNT];
/// What an op that changes nothing writes where it gives a value: it may have copied an array, or made an object
/// a prototype.
pub(crate) const PURE_WRITES: &[AliasClass] = &[RC, DENSE, COUNT, lumen_vm::bytecode::jit::STEADY_CLASS];
/// What making an object of values writes besides that: its shape may be told of one of a new kind.
pub(crate) const RECORD_WRITES: &[AliasClass] = &[RC, lumen_vm::bytecode::jit::STEADY_CLASS];
/// What making a function writes: the first one of its kind may make an object a prototype.
pub(crate) const MAKE_WRITES: &[AliasClass] = &[RC, lumen_vm::bytecode::jit::STEADY_CLASS];
/// What matching with a pattern writes: the `lastIndex` of that, and counts.
pub(crate) const MATCH_WRITES: &[AliasClass] = &[OBJ, VAL, RC, lumen_vm::bytecode::jit::STEADY_CLASS];
/// What joining texts writes: a text joined before may move to one place.
pub(crate) const TEXT_WRITES: &[AliasClass] = &[STR, RC];
/// What adding an element to an array writes.
pub(crate) const ELEMENT_WRITES: &[AliasClass] = &[OBJ, VAL, LEN, COUNT, ELEM, DENSE, RC];
/// What adding a property to an object writes, a prototype maybe.
pub(crate) const PROPERTY_WRITES: &[AliasClass] = &[OBJ, VAL, LEN, COUNT, ELEM, DENSE, RC, ICS, lumen_vm::bytecode::jit::STEADY_CLASS];
/// The memory a store under any key writes, also of a typed array.
pub(crate) const PUT_WRITES: &[AliasClass] = &[OBJ, VAL, LEN, COUNT, ELEM, DENSE, RC, ICS, TAW, TST, TAB, lumen_vm::bytecode::jit::STEADY_CLASS];
/// What an entry new to a Map or Set writes.
pub(crate) const ENTRY_WRITES: &[AliasClass] = &[MAPS, RC];
/// What writing elements of a typed array writes.
pub(crate) const VIEW_WRITES: &[AliasClass] = &[TAB];
/// The memo of the slots of keys.
pub(crate) const KEY_MEMO: &[AliasClass] = &[ICS];
/// What the start of a loop writes: the counts of its sequence and of what it replaces, which may
/// go.
pub(crate) const LOOP_WRITES: &[AliasClass] = &[OBJ, VAL, LEN, COUNT, ELEM, DENSE, RC];

const _: () = {
    assert!(
        *AliasClass::HEAP_PARTS.start() <= OBJ.0
            && COUNT.0 <= *AliasClass::HEAP_PARTS.end()
            && TAB.0 < *AliasClass::HEAP_PARTS.start()
    );
};

/// The emitters find an object's memory through its header, whose shape, counts and flags they
/// test first, off the same address.
pub(super) fn obj() -> MemFlags {
    MemFlags::new(OBJ).stable()
}

pub(super) fn val() -> MemFlags {
    MemFlags::new(VAL).stable()
}

/// The value of the property that `fb` is at ([`FunctionBuilder::name_field`]).
pub(super) fn named(fb: &FunctionBuilder<'_>) -> MemFlags {
    MemFlags::new(fb.field_class()).stable()
}

pub(super) fn len() -> MemFlags {
    MemFlags::new(LEN).stable()
}

/// What each object has at the same place.
pub(super) fn head() -> MemFlags {
    obj().header()
}

/// How many packed elements there are, or have room.
pub(super) fn count() -> MemFlags {
    MemFlags::new(COUNT).header()
}

pub(super) fn elem() -> MemFlags {
    MemFlags::new(ELEM).stable()
}

pub(super) fn proof() -> MemFlags {
    MemFlags::new(PROOF)
}

/// What giving the elements of an array another place writes.
pub(super) fn moved() -> lumen_codegen::ir::AliasSet {
    [ELEM, DENSE, COUNT].into_iter().fold(lumen_codegen::ir::AliasSet::NONE, lumen_codegen::ir::AliasSet::with)
}

pub(super) fn dense() -> MemFlags {
    MemFlags::new(DENSE).stable().header()
}

pub(super) fn str() -> MemFlags {
    MemFlags::new(STR).stable()
}

pub(super) fn ics() -> MemFlags {
    MemFlags::new(ICS).stable()
}

/// What the engine keeps as the running function's environment and realm: a call puts them back.
pub(super) fn own_scope() -> MemFlags {
    MemFlags::new(SCOPE).readonly().notrap()
}

/// The parts of environments a name's lookup went by.
pub(super) fn scope() -> MemFlags {
    MemFlags::new(SCOPE).stable()
}

pub(super) fn cell() -> MemFlags {
    MemFlags::new(CELL).stable()
}

/// What a closure keeps.
pub(super) fn closure() -> MemFlags {
    MemFlags::new(lumen_vm::bytecode::jit::CLOSURE_CLASS).stable()
}

pub(super) fn rc() -> MemFlags {
    MemFlags::new(RC)
}

pub(super) fn taw() -> MemFlags {
    MemFlags::new(TAW).stable()
}

/// The store a record points to, which the record keeps alive.
pub(super) fn tst() -> MemFlags {
    MemFlags::new(TST).stable()
}

/// Entries of a Map or Set, and what finds them, behind the test that the object is one.
pub(super) fn maps() -> MemFlags {
    MemFlags::new(MAPS).stable()
}

pub(super) fn tab() -> MemFlags {
    MemFlags::new(TAB)
}
