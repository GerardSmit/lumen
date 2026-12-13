//! Alias classes for the translated code's memory accesses, so the optimizer can keep loads
//! across stores and calls that cannot touch them (and hoist loop-invariant guards, see
//! `lumen_codegen::version`).
//!
//! Most accesses are classified after translation by where their address comes from: the
//! unit's own [`JitFrame`] header, its slots and operand stack (always dereferenceable), its
//! constants, the interpreter, frames laid out on the shadow stack, and
//! everything else (object memory). The few accesses whose memory those rules cannot tell
//! apart are marked where they are emitted: reference counts ([`RC`]) and the [`Shadow`]
//! header ([`SHADOW_HDR`]). An address mixing origins keeps the default class, which may
//! alias anything.
//!
//! Object memory is the codegen's `HEAP`; the inline fast paths (`layout`) mark their accesses
//! with its parts, so that writing a property's value does not invalidate what is known of
//! the object's structure:
//!
//! | class     | memory                                                                      |
//! |-----------|-----------------------------------------------------------------------------|
//! | [`OBJ`]   | an object's box (borrow state, `Object` and `Props` header fields), its     |
//! |           | `Shape`, property descriptor (meta) words and accessor pairs                |
//! | [`VAL`]   | value words: properties' NaN-boxed words, packed elements, the numeric       |
//! |           | mirror's `f64`s                                                             |
//! | [`DENSE`] | element storage bookkeeping: the `DenseBuffers` / classic storage headers,  |
//! |           | the classic slot map, mirror flags                                          |
//! | [`STR`]   | string headers and bytes                                                    |
//! | [`ICS`]   | the chunks' inline cache cells and the prototype epoch                      |
//! | [`SCOPE`] | environments: `Env` words, scopes' borrow flags, generations, parent links  |
//! |           | and bindings                                                                |
//!
//! Unmarked object accesses stay `HEAP`, which overlaps every part. Native code writes `OBJ`
//! only where it creates a property inline; the runtime writes all of them, which is what the
//! helpers' [`CallEffects`](lumen_codegen::ir::CallEffects) declare (see `helpers::effects`).

use super::*;
use lumen_codegen::ir::{AliasClass, Function, MemFlags};

/// The unit's own frame's slots.
pub(super) const SLOTS: AliasClass = AliasClass(10);
/// The unit's own frame's operand stack.
pub(super) const STACK: AliasClass = AliasClass::STACK;
/// The unit's own [`JitFrame`] header.
pub(super) const HEADER: AliasClass = AliasClass::FRAME;
/// The `this` value the unit's own frame points at (`JitFrame::this_val`): its caller's, which
/// only the runtime writes (binding a derived constructor's `this`).
pub(super) const THIS: AliasClass = AliasClass(11);
const CONSTS: AliasClass = AliasClass(5);
/// Strong and weak counts of reference-counted boxes.
pub(super) const RC: AliasClass = AliasClass(6);
/// Frames laid out above the shadow stack's top (inlined and direct calls).
pub(super) const SHADOW: AliasClass = AliasClass(7);
/// The [`Shadow`] header (`top`, `end`).
pub(super) const SHADOW_HDR: AliasClass = AliasClass(8);
/// The `Interp` the unit's frame points at.
pub(super) const INTERP: AliasClass = AliasClass(9);

/// Object structure (see the module docs).
pub(super) const OBJ: AliasClass = AliasClass(16);
/// Property and element value words.
pub(super) const VAL: AliasClass = AliasClass(17);
/// Element storage bookkeeping.
pub(super) const DENSE: AliasClass = AliasClass(18);
/// Strings.
pub(super) const STR: AliasClass = AliasClass(19);
/// Inline cache cells and the prototype epoch.
pub(super) const ICS: AliasClass = AliasClass(20);
/// Environments.
pub(super) const SCOPE: AliasClass = AliasClass(21);

const _: () = {
    assert!(
        *AliasClass::HEAP_PARTS.start() <= OBJ.0 && SCOPE.0 <= *AliasClass::HEAP_PARTS.end()
    );
};

pub(super) fn obj() -> MemFlags {
    MemFlags::new(OBJ)
}

pub(super) fn val() -> MemFlags {
    MemFlags::new(VAL)
}

pub(super) fn dense() -> MemFlags {
    MemFlags::new(DENSE)
}

pub(super) fn str() -> MemFlags {
    MemFlags::new(STR)
}

pub(super) fn ics() -> MemFlags {
    MemFlags::new(ICS)
}

pub(super) fn scope() -> MemFlags {
    MemFlags::new(SCOPE)
}

pub(super) fn rc() -> MemFlags {
    MemFlags::new(RC)
}

pub(super) fn shadow_hdr() -> MemFlags {
    MemFlags::new(SHADOW_HDR).notrap()
}

/// Give each unclassified load and store of `func` (whose entry parameter is the unit's
/// frame) the class its address's origin determines.
pub(super) fn classify(func: &mut Function) {
    use lumen_vm::exec::mem_class::{Field, Origins};
    const SHADOW_FIELD: usize = 3;
    const INTERP_FIELD: usize = 4;
    let fields = [
        Field { offset: FRAME_SLOTS, class: SLOTS, notrap: true },
        Field { offset: FRAME_STACK, class: STACK, notrap: true },
        Field { offset: FRAME_CONSTS, class: CONSTS, notrap: true },
        Field { offset: i32::MIN, class: SHADOW, notrap: false },
        Field { offset: FRAME_INTERP, class: INTERP, notrap: true },
        Field { offset: FRAME_THIS, class: THIS, notrap: true },
    ];
    // The head of the pending call records lives on the shadow stack.
    let jit_frames = std::mem::offset_of!(crate::interpreter::Interp, jit_frames) as i32;
    lumen_vm::exec::mem_class::classify(
        func,
        &Origins {
            header: HEADER,
            fields: &fields,
            derived: &[(INTERP_FIELD, jit_frames, SHADOW_FIELD)],
            marked: &[(SHADOW_HDR, SHADOW_FIELD)],
            // A frame on the shadow stack holds pointers into it.
            inward: 1 << SHADOW_FIELD,
        },
    );
    // Slots and stack entries are tags over payloads.
    let cell = std::mem::size_of::<crate::value::Value>() as u8;
    func.set_cell(SLOTS, cell);
    func.set_cell(STACK, cell);
}
