//! Private C contract between the standalone emitter and the selected VM
//! services. No host VM layout, Rust enum or process address is serialized.
#[cfg(any(feature = "aot-dynamic-base", feature = "ir"))]
pub mod dynamic;

pub const VERSION: u32 = 1;
pub const OK: u32 = 0;
pub const EXCEPTION: u32 = 1;
pub const RESOURCE: u32 = 2;
pub const UNSUPPORTED: u32 = 3;
pub const INVALID: u32 = 4;
pub const LIVE: u32 = 5;
pub const SUSPENDED: u32 = 6;
/// A body returned one value, left in its register 0, instead of filling the result pack. Its
/// other registers are NIL: it released what they held.
pub const RETURNED: u32 = 7;
pub const BOUNDS: u32 = 0x4c000401;
pub const ALLOCATION: u32 = 0x4c000402;
pub const TYPE: u32 = 0x4c000403;
pub const ENCODING: u32 = 0x4c000501;
pub const MISSING: u32 = 0x4c000502;
pub const THROWN_NUMBER: u32 = 0x4c000601;
pub const THROWN_OBJECT: u32 = 0x4c000602;
pub const SIGNATURE: u32 = 0x4c000603;
pub const METHOD: u32 = 0x4c000604;
pub const CALL_DEPTH: u32 = 0x4c000605;
pub const MAX_CALL_DEPTH: u32 = 32;
pub const FRAME_LIMIT: u32 = 0x4c000701;
pub const JOB_LIMIT: u32 = 0x4c000702;
pub const UNHANDLED: u32 = 0x4c000703;
pub const FRAME_STATE: u32 = 0x4c000704;

// Source semantics select the lifetime and delivery contract. A synchronous
// generator and a stack of parked Lua calls allocate no job queue.
pub const GENERATOR: u32 = 1;
pub const COROUTINE: u32 = 2;
pub const TASK: u32 = 3;
pub const PROMISE: u32 = 4;
pub const NEXT: u32 = 0;
pub const THROW: u32 = 1;
pub const CLOSE: u32 = 2;
pub const YIELDED: u32 = 1;
pub const WAITING: u32 = 2;
pub const READY_JOB: u32 = 3;

/// A versioned, fixed C entry with two argument lanes. The arity in the
/// signature describes the language boundary. Unused lanes contain +0.0.
pub const fn call_signature(arity: usize) -> Option<u32> {
    if arity <= 2 { Some(0x0001_0600 | arity as u32) } else { None }
}


/// A closed record shape travels as an integer, independent of byte order.
/// Bits 31..21 identify the type in this program, 20..16 give the number
/// of slots and 15..0 select counted fields. Other fields are binary64.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Shape(u32);

impl Shape {
    pub const MAX_FIELDS: usize = 16;

    pub const fn new(id: u32, count: u32, references: u32) -> Option<Self> {
        if id == 0 || id >= 2048 || count > Self::MAX_FIELDS as u32 || references >> count != 0 {
            return None;
        }
        Some(Self((id << 21) | (count << 16) | references))
    }

    pub const fn decode(word: u32) -> Option<Self> {
        Self::new(word >> 21, (word >> 16) & 31, word & 0xffff)
    }

    pub const fn word(self) -> u32 { self.0 }
    pub const fn count(self) -> usize { ((self.0 >> 16) & 31) as usize }
    pub const fn reference(self, index: usize) -> bool {
        index < self.count() && self.0 & (1 << index) != 0
    }
}

/// Unit and index semantics are chosen by a language adapter, never a target.
pub const BYTES: u32 = 0;
pub const UTF16: u32 = 1;
pub const CODE_POINTS: u32 = 2;
pub const ZERO_BASED: u32 = 0;
pub const FROM_END: u32 = 1;
pub const ONE_BASED: u32 = 2;

/// Resolve signed language indices without negating i32::MIN.
pub fn position(policy: u32, index: u32, length: u32) -> Option<u32> {
    let pos = match policy {
        ZERO_BASED => index,
        FROM_END if (index as i32) < 0 => length.checked_add_signed(index as i32)?,
        FROM_END => index,
        ONE_BASED => index.checked_sub(1)?,
        _ => return None,
    };
    (pos < length).then_some(pos)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AbiType {
    Context,
    Borrow,
    BorrowMut,
    Owner,
    OutOwner,
    Callback,
    ResumeEntry,
    Methods,
    Slot,
    Bytes,
    OutU32,
    U32,
    F64,
    OutF64,
    Status,
    Void,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Effects(pub u16);

impl Effects {
    pub const READ: u16 = 1;
    pub const WRITE: u16 = 2;
    pub const ALLOCATE: u16 = 4;
    pub const CALLBACK: u16 = 8;
    pub const THROW: u16 = 16;
    pub const SUSPEND: u16 = 32;
    pub const POLL: u16 = 64;
    pub const DESTROY: u16 = 128;
    pub const UNKNOWN: Self = Self(u16::MAX);

    pub const fn has(self, bits: u16) -> bool { self.0 & bits != 0 }

    pub fn names(self) -> impl Iterator<Item = &'static str> {
        [(Self::READ, "read"), (Self::WRITE, "write"), (Self::ALLOCATE, "allocate"),
         (Self::CALLBACK, "callback"), (Self::THROW, "throw"), (Self::SUSPEND, "suspend"),
         (Self::POLL, "poll"), (Self::DESTROY, "destroy")]
            .into_iter().filter_map(move |(bit, name)| self.has(bit).then_some(name))
    }
}

#[derive(Debug)]
pub struct Descriptor {
    pub name: &'static str,
    pub feature: &'static str,
    pub args: &'static [AbiType],
    pub result: AbiType,
    pub effects: Effects,
}

const RW: u16 = Effects::READ | Effects::WRITE;

// Keep the symbol spelling, semantic types, effects and C signature together.
// Compile-time function pointer assignments check the actual runtime wrapper
// against the same table used to build the LLVM imports.
macro_rules! services {
    ($( $kind:ident = $id:literal, $feature:literal, $name:ident
        ($($param:ident),*) -> $ret:ident, $bits:expr; )+) => {
        #[derive(Copy, Clone, PartialEq, Eq, Debug)]
        #[repr(u32)]
        pub enum Helper { $($kind = $id,)+ }

        impl Helper {
            pub const ALL: &'static [Self] = &[$(Self::$kind,)+];

            pub const fn descriptor(self) -> Descriptor {
                match self { $(Self::$kind => Descriptor {
                    name: stringify!($name), feature: $feature, args: &[$(AbiType::$param),*],
                    result: AbiType::$ret, effects: Effects($bits),
                },)+ }
            }
        }
        $(
            #[cfg(feature = $feature)]
            const _: unsafe extern "C" fn($(types::$param),*) -> types::$ret = crate::managed::$name;
        )+
    };
}

#[cfg(feature = "aot-managed")]
mod types {
    use crate::managed::{Context as Ctx, Handle};
    pub type Context = *mut Ctx;
    pub type Borrow = Handle;
    #[cfg(any(feature = "aot-array", feature = "aot-table", feature = "aot-record"))]
    pub type BorrowMut = Handle;
    pub type Owner = Handle;
    pub type OutOwner = *mut Handle;
    #[cfg(feature = "aot-call")]
    pub type Callback = Option<crate::managed::Entry>;
    #[cfg(feature = "aot-call")]
    pub type Methods = *const crate::managed::Method;
    #[cfg(feature = "aot-resume")]
    pub type ResumeEntry = Option<crate::managed::ResumeEntry>;
    pub type Slot = *const Handle;
    #[cfg(feature = "aot-string")]
    pub type Bytes = *const u8;
    #[cfg(any(feature = "aot-string", feature = "aot-table", feature = "aot-array", feature = "aot-resume"))]
    pub type OutU32 = *mut u32;
    #[cfg(any(feature = "aot-array", feature = "aot-table", feature = "aot-record", feature = "aot-string"))]
    pub type U32 = u32;
    #[cfg(any(feature = "aot-array", feature = "aot-table", feature = "aot-record", feature = "aot-exception"))]
    pub type F64 = f64;
    #[cfg(any(feature = "aot-array", feature = "aot-table", feature = "aot-record", feature = "aot-exception"))]
    pub type OutF64 = *mut f64;
    pub type Status = u32;
    pub type Void = ();
}

services! {
    BorrowSlot = 1, "aot-managed", lumen_v1_borrow_slot(Slot) -> Borrow, Effects::READ;
    // Final frame release can run the close entry. All callback effects
    // are possible, but cleanup reports through the unhandled hook and
    // cannot propagate a new exception or a suspended return to its caller.
    Release = 2, "aot-managed", lumen_v1_release(Context, Owner) -> Void, RW | Effects::DESTROY | Effects::CALLBACK | Effects::POLL | Effects::ALLOCATE;
    Retain = 3, "aot-managed", lumen_v1_retain(Context, Borrow, OutOwner) -> Status, RW;
    Poll = 4, "aot-managed", lumen_v1_poll(Context) -> Status, RW | Effects::POLL | Effects::DESTROY;
    Observe = 5, "aot-observe", lumen_v1_observe(Context, Borrow) -> Status, RW | Effects::POLL | Effects::DESTROY | Effects::CALLBACK;
    ArrayNew = 16, "aot-array", lumen_v1_array_new_f64(Context, U32, OutOwner) -> Status, RW | Effects::ALLOCATE;
    ArrayGet = 17, "aot-array", lumen_v1_array_get_f64(Context, Borrow, U32, OutF64) -> Status, RW | Effects::THROW;
    ArraySet = 18, "aot-array", lumen_v1_array_set_f64(Context, BorrowMut, U32, F64) -> Status, RW | Effects::THROW;
    ArrayIndex = 19, "aot-array", lumen_v1_array_index(Context, Borrow, U32, U32, OutU32) -> Status, RW | Effects::THROW;
    ArraySum = 20, "aot-array-sum", lumen_v1_array_sum_f64(Context, Borrow, U32, OutF64) -> Status, RW | Effects::THROW;
    RecordNew = 32, "aot-record", lumen_v1_record_new(Context, U32, OutOwner) -> Status, RW | Effects::ALLOCATE;
    RecordGet = 33, "aot-record", lumen_v1_record_get_f64(Context, Borrow, U32, U32, OutF64) -> Status, RW | Effects::THROW;
    RecordSet = 34, "aot-record", lumen_v1_record_set_f64(Context, BorrowMut, U32, U32, F64) -> Status, RW | Effects::THROW;
    RecordLoad = 35, "aot-record", lumen_v1_record_get_ref(Context, Borrow, U32, U32, OutOwner) -> Status, RW | Effects::THROW;
    RecordStore = 36, "aot-record", lumen_v1_record_set_ref(Context, BorrowMut, U32, U32, Borrow) -> Status, RW | Effects::THROW | Effects::DESTROY;
    StringNew = 48, "aot-string", lumen_v1_string_new(Context, U32, Bytes, U32, OutOwner) -> Status, RW | Effects::ALLOCATE | Effects::THROW;
    StringLen = 49, "aot-string", lumen_v1_string_len(Context, Borrow, OutU32) -> Status, RW | Effects::THROW;
    StringUnit = 50, "aot-string", lumen_v1_string_unit(Context, Borrow, U32, U32, OutU32) -> Status, RW | Effects::THROW;
    StringConcat = 51, "aot-string", lumen_v1_string_concat(Context, Borrow, Borrow, OutOwner) -> Status, RW | Effects::ALLOCATE | Effects::THROW;
    StringEqual = 52, "aot-string", lumen_v1_string_equal(Context, Borrow, Borrow, OutU32) -> Status, RW | Effects::THROW;
    MapNew = 64, "aot-table", lumen_v1_map_new(Context, U32, OutOwner) -> Status, RW | Effects::ALLOCATE;
    MapGet = 65, "aot-table", lumen_v1_map_get(Context, Borrow, U32, OutF64) -> Status, RW | Effects::THROW;
    MapSet = 66, "aot-table", lumen_v1_map_set(Context, BorrowMut, U32, F64) -> Status, RW | Effects::THROW;
    MapEntry = 67, "aot-table", lumen_v1_map_entry(Context, Borrow, U32, OutU32, OutF64) -> Status, RW | Effects::THROW;
    NumberMapNew = 68, "aot-number-map", lumen_v1_number_map_new(Context, U32, OutOwner) -> Status, RW | Effects::ALLOCATE;
    NumberMapGet = 69, "aot-number-map", lumen_v1_number_map_get(Context, Borrow, F64, OutF64) -> Status, RW | Effects::THROW;
    NumberMapSet = 70, "aot-number-map", lumen_v1_number_map_set(Context, BorrowMut, F64, F64) -> Status, RW | Effects::THROW;
    NumberMapHas = 71, "aot-number-map", lumen_v1_number_map_has(Context, Borrow, F64, OutU32) -> Status, RW | Effects::THROW;
    NumberMapLen = 72, "aot-number-map", lumen_v1_number_map_len(Context, Borrow, OutU32) -> Status, RW | Effects::THROW;
    ThrowNumber = 80, "aot-exception", lumen_v1_throw_f64(Context, F64) -> Status, RW | Effects::THROW;
    CatchNumber = 81, "aot-exception", lumen_v1_catch_f64(Context, OutF64) -> Status, RW;
    ThrowObject = 82, "aot-exception", lumen_v1_throw_ref(Context, Borrow) -> Status, RW | Effects::THROW;
    CatchObject = 83, "aot-exception", lumen_v1_catch_ref(Context, OutOwner) -> Status, RW;
    Bind = 96, "aot-call", lumen_v1_bind(Context, Borrow, U32, Callback, OutOwner) -> Status, RW | Effects::ALLOCATE;
    Invoke = 97, "aot-call", lumen_v1_invoke(Context, Borrow, U32, F64, F64, OutF64) -> Status, Effects::UNKNOWN.0;
    Dispatch = 98, "aot-call", lumen_v1_dispatch(Context, Borrow, Methods, U32, U32, U32, F64, F64, OutF64) -> Status, Effects::UNKNOWN.0;
    FrameNew = 112, "aot-resume", lumen_v1_frame_new(Context, Borrow, U32, ResumeEntry, OutOwner) -> Status, Effects::UNKNOWN.0;
    Pause = 113, "aot-resume", lumen_v1_suspend(Context, Borrow, U32, U32, F64) -> Status, RW | Effects::SUSPEND;
    Resume = 114, "aot-resume", lumen_v1_resume(Context, Borrow, U32, F64, OutF64) -> Status, Effects::UNKNOWN.0;
    Delegate = 115, "aot-delegate", lumen_v1_delegate(Context, Borrow, Borrow, U32, OutF64) -> Status, Effects::UNKNOWN.0;
    TaskResult = 116, "aot-resume", lumen_v1_task_result(Context, Borrow, OutF64) -> Status, RW | Effects::THROW;
    Paused = 117, "aot-resume", lumen_v1_paused(Context, Borrow, OutU32, OutF64) -> Status, RW;
    FrameBank = 118, "aot-resume", lumen_v1_frame_bank(Context, U32, OutOwner) -> Status, RW | Effects::ALLOCATE;
    Enqueue = 120, "aot-jobs", lumen_v1_enqueue(Context, Borrow, U32, F64) -> Status, RW;
    PollJobs = 121, "aot-jobs", lumen_v1_poll_jobs(Context, U32, OutU32) -> Status, Effects::UNKNOWN.0;
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shapes_cannot_alias_a_different_field_kind_or_count() {
        for n in 0..=16 {
            let mask = (1 << n) - 1;
            let shape = Shape::new(2047, n, mask).unwrap();
            assert_eq!(Shape::decode(shape.word()), Some(shape));
            assert_eq!(shape.count(), n as usize);
            assert!(!shape.reference(shape.count()));
            assert!(!shape.reference(usize::MAX));
            assert!(Shape::new(1, n, mask + 1).is_none());
        }
        for word in [0, 1, (1 << 21) | 2, (1 << 21) | (17 << 16)] {
            assert!(Shape::decode(word).is_none());
        }
        assert!(Shape::new(2048, 1, 0).is_none());
        assert!(Shape::new(1, u32::MAX, 0).is_none());
    }

    #[test]
    fn signed_positions_are_checked_before_conversion() {
        assert_eq!(position(ONE_BASED, 0, 3), None);
        assert_eq!(position(ONE_BASED, 3, 3), Some(2));
        assert_eq!(position(ZERO_BASED, 3, 3), None);
        assert_eq!(position(FROM_END, (-3i32) as u32, 3), Some(0));
        assert_eq!(position(FROM_END, (-4i32) as u32, 3), None);
        assert_eq!(position(FROM_END, i32::MIN as u32, 3), None);
        assert_eq!(position(FROM_END, 0, 0), None);
        assert_eq!(position(47, 1, 3), None);
    }

    /// The C declarations of every service and the constants a C caller needs.
    fn header() -> std::string::String {
        use std::{fmt::Write, string::String, vec::Vec};
        let spelled = |ty: &AbiType| match ty {
            AbiType::Context => "Context *",
            AbiType::Borrow => "const Handle *",
            AbiType::BorrowMut | AbiType::Owner => "Handle *",
            AbiType::OutOwner => "Handle **",
            AbiType::Callback => "Status (*)(Context *, const Handle *, double, double, double *)",
            AbiType::ResumeEntry => "Status (*)(Context *, const Handle *, const Handle *, uint32_t, uint32_t, double, double *)",
            AbiType::Methods => "const Method *",
            AbiType::Slot => "Handle *const *",
            AbiType::Bytes => "const uint8_t *",
            AbiType::OutU32 => "uint32_t *",
            AbiType::U32 => "uint32_t",
            AbiType::F64 => "double",
            AbiType::OutF64 => "double *",
            AbiType::Status => "Status",
            AbiType::Void => "void",
        };
        let mut out = String::from("/* The managed runtime services. Written by the test of crates/lumen-vm/src/aot_abi.rs with\n   LUMEN_WRITE_SERVICES=1. Context, Handle and Status are declared by the includer. */\nenum {\n");
        macro_rules! constants {
            ($($name:ident)+) => { $(let _ = writeln!(out, "    {} = {:#x},", stringify!($name), $name);)+ };
        }
        constants! {
            OK EXCEPTION RESOURCE UNSUPPORTED INVALID LIVE SUSPENDED
            BOUNDS ALLOCATION TYPE ENCODING MISSING THROWN_NUMBER THROWN_OBJECT SIGNATURE METHOD CALL_DEPTH
            FRAME_LIMIT JOB_LIMIT UNHANDLED FRAME_STATE
            GENERATOR COROUTINE TASK PROMISE NEXT THROW CLOSE YIELDED WAITING READY_JOB
            BYTES UTF16 CODE_POINTS ZERO_BASED FROM_END ONE_BASED
        }
        for arity in 0..=2 {
            let _ = writeln!(out, "    CALL_{arity} = {:#x},", call_signature(arity).unwrap());
        }
        let _ = writeln!(out, "}};\n\ntypedef struct {{\n    uint32_t shape, slot, signature;\n    {};\n}} Method;\n",
            spelled(&AbiType::Callback).replace("(*)", "(*entry)"));
        for helper in Helper::ALL {
            let d = helper.descriptor();
            let args: Vec<_> = d.args.iter().map(spelled).collect();
            let _ = writeln!(out, "extern {} {}({});", spelled(&d.result), d.name, args.join(", "));
        }
        out
    }

    #[test]
    fn the_c_header_declares_the_services() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples/console-gc/managed/services.h");
        if std::env::var_os("LUMEN_WRITE_SERVICES").is_some() { std::fs::write(path, header()).unwrap(); }
        assert_eq!(std::fs::read_to_string(path).unwrap().replace("\r\n", "\n"), header());
    }

    #[test]
    fn descriptors_match_ownership_and_have_unique_symbols_and_ids() {
        for (i, &helper) in Helper::ALL.iter().enumerate() {
            let d = helper.descriptor();
            assert!(d.name.starts_with("lumen_v1_"));
            assert!(d.feature.starts_with("aot-"));
            assert!(Helper::ALL[..i].iter().all(|&h| h != helper && h.descriptor().name != d.name));
            if d.args.contains(&AbiType::OutOwner) {
                assert_eq!(d.result, AbiType::Status);
                assert!(d.effects.has(Effects::WRITE));
            }
            if helper == Helper::Release {
                assert_eq!(d.result, AbiType::Void);
                assert!(d.effects.has(Effects::CALLBACK));
                assert!(!d.effects.has(Effects::THROW | Effects::SUSPEND));
            } else if d.effects.has(Effects::THROW | Effects::ALLOCATE | Effects::POLL | Effects::SUSPEND) {
                assert_eq!(d.result, AbiType::Status);
            }
        }
        assert!(Helper::Observe.descriptor().effects.has(Effects::CALLBACK));
        assert!(Helper::Release.descriptor().args.contains(&AbiType::Owner));
        assert!(!Helper::ArrayGet.descriptor().effects.has(Effects::ALLOCATE));
    }
}
