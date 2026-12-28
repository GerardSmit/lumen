//! The JS slot classes of the object slab ([`lumen_vm::heap`]): plain boxes, boxes followed by
//! two to thirty-two cells of a word that an ordinary object uses as its entry storage
//! (see `EntryVec`'s inline mode), so `new C()` / `{x, y}` / `{}` allocate one block, not two,
//! and array boxes: `length` with its attributes, the element sidecar (see `DenseStorage`) and
//! up to four element slots, so `[a, b]` is one block too. The slab itself (chunks, free lists,
//! trimming) is language-neutral; this module only describes the tails ([`SLOT_SIZES`], handed
//! to it through `GcPayload for Object`) and where they start in a box.

use super::props::DenseBuffers;
use super::{Callable, GcBox, Object, PackedValue, UserCallable, Value, GC_VALUE_OFFSET};

/// Cells trailing a [`SlotClass::Inline2`] box. Each holds the value of a property. Properties that
/// are not all plain need as many again (see `EntryVec`).
pub(crate) const INLINE_PROPS_NARROW: usize = 2;
/// Cells trailing a [`SlotClass::Inline`] box.
pub(crate) const INLINE_PROPS: usize = 4;
/// Cells trailing a [`SlotClass::Inline6`] box.
pub(crate) const INLINE_PROPS_MID: usize = 6;
/// Cells trailing a [`SlotClass::Inline8`] box.
pub(crate) const INLINE_PROPS_WIDE: usize = 8;
/// The most cells a box has ([`SlotClass::Inline32`]).
pub(crate) const INLINE_PROPS_MAX: usize = 32;
/// Cells of an array box: its `length` and what attributes that has (more named keys spill to the heap).
pub(crate) const ARRAY_CELLS: usize = 2;
/// The element slots of the box of an array that is made empty ([`SlotClass::Array4`]).
const ARRAY_SLOTS: usize = 4;
/// Number of slot classes.
pub(crate) const CLASSES: usize = 13;
/// Slot class names, by index (the `LUMEN_MEM_STATS` report).
pub(crate) const CLASS_NAMES: [&str; CLASSES] = [
    "plain", "inline2", "inline4", "inline8", "array0", "array2", "array4", "inline6", "inline12", "inline16",
    "inline24", "inline32",
    "inline48",
];

const fn round_up(n: usize, align: usize) -> usize {
    n.div_ceil(align) * align
}
const fn max(a: usize, b: usize) -> usize {
    if a > b { a } else { b }
}
/// Offset of the inline property area from the start of its box. Sizes and alignments differ
/// by pointer width (on wasm32 / armv7 a value can be more aligned than `GcBox`'s size), so
/// both the offset and the slot size are rounded rather than assumed.
pub(super) const INLINE_OFF: usize = round_up(
    std::mem::size_of::<GcBox>(),
    std::mem::align_of::<PackedValue>(),
);
/// Alignment every inline-property slot start must satisfy.
const SLOT_ALIGN: usize = max(
    std::mem::align_of::<GcBox>(),
    std::mem::align_of::<PackedValue>(),
);

/// Offset of the element sidecar of a box that has one behind `cells` cells.
const fn dense_off(cells: usize) -> usize {
    round_up(INLINE_OFF + cells * std::mem::size_of::<PackedValue>(), std::mem::align_of::<DenseBuffers>())
}
/// Offset of an array box's element sidecar.
const DENSE_OFF: usize = dense_off(ARRAY_CELLS);
/// Offset of the first element slot of an array box.
pub(super) const ARRAY_ELEMENTS: usize = DENSE_OFF + std::mem::size_of::<DenseBuffers>();
/// Offset of the word with how many elements an array box has, and has room for.
pub(super) const ARRAY_COUNTS: usize = DENSE_OFF + std::mem::offset_of!(DenseBuffers, packed) + lumen_vm::table::packed_vec::PACKED_LEN;
const _: () = assert!(lumen_vm::table::packed_vec::PACKED_CAP == lumen_vm::table::packed_vec::PACKED_LEN + 4);
/// The most elements that an array which is made with them has in its box.
pub(crate) const ARRAY_BOX_MAX: usize = (SlotClass::Inline32.size() - ARRAY_ELEMENTS) / std::mem::size_of::<PackedValue>();

/// Offset of what a function is of in the box of its object.
pub(super) const FUNCTION_OFF: usize = round_up(std::mem::size_of::<GcBox>(), std::mem::align_of::<UserCallable>());
/// Offset of the values that a function captured, if its box has them.
pub(super) const CAPTURED_OFF: usize = round_up(FUNCTION_OFF + std::mem::size_of::<UserCallable>(), std::mem::align_of::<Value>());
/// The most values that a function captured and has in its box.
#[cfg_attr(not(feature = "compiler"), allow(dead_code))]
pub(super) const CAPTURED_MAX: usize = (SlotClass::Inline48.size() - CAPTURED_OFF) / std::mem::size_of::<Value>();
/// From where the object of a function keeps the address of what it is of to that in its box.
pub(super) const FUNCTION_AWAY: usize = FUNCTION_OFF - GC_VALUE_OFFSET - std::mem::offset_of!(Object, call) - Callable::HELD_AT;
/// The bytes of the largest box.
#[cfg(feature = "jit")]
pub(super) const BOX_MAX: usize = SlotClass::Inline48.size();
/// Alignment every slot start must satisfy (`GcPayload::SLOT_ALIGN`).
pub(super) const SLOT_ALIGN_ALL: usize = max(SLOT_ALIGN, std::mem::align_of::<DenseBuffers>());

const fn inline_size(n: usize) -> usize {
    round_up(INLINE_OFF + n * std::mem::size_of::<PackedValue>(), SLOT_ALIGN)
}
/// An array box: the sidecar, then `k` element slots (see `DenseStorage::write_in_box`).
const fn array_size(k: usize) -> usize {
    round_up(
        DENSE_OFF + std::mem::size_of::<DenseBuffers>() + k * std::mem::size_of::<PackedValue>(),
        SLOT_ALIGN_ALL,
    )
}

/// The box sizes; the discriminant is the slab's class index.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum SlotClass {
    /// A bare [`GcBox`]: every object built around an existing map.
    Plain = 0,
    /// A [`GcBox`] followed by [`INLINE_PROPS_NARROW`] cells: objects known to get
    /// one or two properties (a literal or constructor template that size).
    Inline2 = 1,
    /// A [`GcBox`] followed by [`INLINE_PROPS`] uninitialized cells.
    Inline = 2,
    /// A [`GcBox`] followed by [`INLINE_PROPS_WIDE`] cells: objects of seven or
    /// eight properties (a literal or constructor template that size) in one block.
    Inline8 = 3,
    /// An array: a [`GcBox`], [`ARRAY_CELLS`] cells and the element sidecar
    /// ([`DenseBuffers`]), whose packed elements live in a heap buffer.
    Array0 = 4,
    /// An [`Array0`](SlotClass::Array0) box followed by two element slots its packed elements
    /// start out in: a small array is one block.
    Array2 = 5,
    /// As [`Array2`](SlotClass::Array2) with [`ARRAY_SLOTS`] element slots.
    Array4 = 6,
    /// A [`GcBox`] followed by [`INLINE_PROPS_MID`] cells: objects of five or six
    /// properties (a six-field value class such as a matrix) without the two spare slots of
    /// [`Inline8`](SlotClass::Inline8).
    Inline6 = 7,
    /// A [`GcBox`] followed by as many cells as the name says: records of many fields,
    /// and what the makers of an object are known to add to it later (see [`Rooms`]).
    Inline12 = 8,
    Inline16 = 9,
    Inline24 = 10,
    Inline32 = 11,
    /// Functions that captured many values.
    Inline48 = 12,
}

/// Bytes per slot of each class, by class index (`GcPayload::SLOT_SIZES`).
pub(super) const SLOT_SIZES: [usize; CLASSES] = [
    SlotClass::Plain.size(),
    SlotClass::Inline2.size(),
    SlotClass::Inline.size(),
    SlotClass::Inline8.size(),
    SlotClass::Array0.size(),
    SlotClass::Array2.size(),
    SlotClass::Array4.size(),
    SlotClass::Inline6.size(),
    SlotClass::Inline12.size(),
    SlotClass::Inline16.size(),
    SlotClass::Inline24.size(),
    SlotClass::Inline32.size(),
    SlotClass::Inline48.size(),
];

impl SlotClass {
    pub(super) const fn size(self) -> usize {
        match self {
            SlotClass::Plain => std::mem::size_of::<GcBox>(),
            SlotClass::Inline2 => inline_size(INLINE_PROPS_NARROW),
            SlotClass::Inline => inline_size(INLINE_PROPS),
            SlotClass::Inline8 => inline_size(INLINE_PROPS_WIDE),
            SlotClass::Inline6 => inline_size(INLINE_PROPS_MID),
            SlotClass::Inline12 => inline_size(12),
            SlotClass::Inline16 => inline_size(16),
            SlotClass::Inline24 => inline_size(24),
            SlotClass::Inline32 => inline_size(INLINE_PROPS_MAX),
            SlotClass::Inline48 => inline_size(48),
            SlotClass::Array0 | SlotClass::Array2 | SlotClass::Array4 => {
                array_size(self.array_slots())
            }
        }
    }
    /// Cells trailing a box of this class (see [`inline_cells`]).
    #[inline(always)]
    pub(super) const fn inline_cells(self) -> usize {
        match self {
            SlotClass::Plain => 0,
            SlotClass::Inline2 => INLINE_PROPS_NARROW,
            SlotClass::Inline => INLINE_PROPS,
            SlotClass::Inline8 => INLINE_PROPS_WIDE,
            SlotClass::Inline6 => INLINE_PROPS_MID,
            SlotClass::Inline12 => 12,
            SlotClass::Inline16 => 16,
            SlotClass::Inline24 => 24,
            SlotClass::Inline32 => INLINE_PROPS_MAX,
            SlotClass::Inline48 => 48,
            SlotClass::Array0 | SlotClass::Array2 | SlotClass::Array4 => ARRAY_CELLS,
        }
    }
    /// Element slots following an array box's sidecar.
    #[inline(always)]
    pub(super) const fn array_slots(self) -> usize {
        match self {
            SlotClass::Array2 => 2,
            SlotClass::Array4 => ARRAY_SLOTS,
            _ => 0,
        }
    }
    /// The inline class for an object expected to get `n` named properties (at most
    /// [`INLINE_PROPS_MAX`]). Zero means unknown: room for a few properties added one by one.
    #[inline(always)]
    pub(super) const fn inline_for(n: usize) -> SlotClass {
        if n == 0 {
            SlotClass::Inline
        } else if n <= INLINE_PROPS_NARROW {
            SlotClass::Inline2
        } else if n <= INLINE_PROPS {
            SlotClass::Inline
        } else if n <= INLINE_PROPS_MID {
            SlotClass::Inline6
        } else if n <= INLINE_PROPS_WIDE {
            SlotClass::Inline8
        } else if n <= 12 {
            SlotClass::Inline12
        } else if n <= 16 {
            SlotClass::Inline16
        } else if n <= 24 {
            SlotClass::Inline24
        } else {
            SlotClass::Inline32
        }
    }
    /// The class of a function that captured `n` values (at most [`CAPTURED_MAX`]): what it is of
    /// and those lie where another object has its properties.
    #[inline(always)]
    pub(super) const fn function_for(n: usize) -> SlotClass {
        use SlotClass::*;
        const FITS: [SlotClass; CAPTURED_MAX + 1] = {
            let by_size = [Inline2, Inline, Inline6, Inline8, Inline12, Inline16, Inline24, Inline32, Inline48];
            let (mut fits, mut n) = ([Inline48; CAPTURED_MAX + 1], 0);
            while n <= CAPTURED_MAX {
                let mut k = 0;
                while by_size[k].size() < CAPTURED_OFF + n * std::mem::size_of::<Value>() {
                    k += 1;
                }
                fits[n] = by_size[k];
                n += 1;
            }
            fits
        };
        FITS[n]
    }
    /// The class of a box with a sidecar for `n` elements behind `CELLS` cells, and how many places for
    /// elements there are behind that: none if so many do not fit in a box.
    #[inline(always)]
    pub(super) fn listed<const CELLS: usize>(n: usize) -> (SlotClass, usize) {
        use SlotClass::*;
        const MOST: usize = INLINE_PROPS_MAX;
        const fn table(cells: usize) -> [(SlotClass, u8); MOST + 1] {
            let by_size = [Inline2, Inline, Inline6, Inline8, Inline12, Inline16, Inline24, Inline32];
            let behind = dense_off(cells) + std::mem::size_of::<DenseBuffers>();
            let mut first = 0;
            while by_size[first].size() < behind {
                first += 1;
            }
            let (mut fits, mut n) = ([(by_size[first], 0); MOST + 1], 0);
            while n < MOST {
                let mut k = first;
                while k < by_size.len() && by_size[k].size() < behind + n * std::mem::size_of::<PackedValue>() {
                    k += 1;
                }
                if k < by_size.len() {
                    let room = (by_size[k].size() - behind) / std::mem::size_of::<PackedValue>();
                    fits[n] = (by_size[k], room as u8);
                }
                n += 1;
            }
            fits
        }
        let (class, room) = const { table(CELLS) }[n.min(MOST)];
        (class, room as usize)
    }
    /// The class for an array of `n` initial elements, and its element slots: the smallest that holds
    /// them, and room for a few pushes for an empty array. More than [`ARRAY_BOX_MAX`] are kept elsewhere.
    #[inline(always)]
    pub(super) fn array_for(n: usize) -> (SlotClass, usize) {
        let class = match n {
            1 | 2 => SlotClass::Array2,
            0..=ARRAY_SLOTS => SlotClass::Array4,
            _ if n > ARRAY_BOX_MAX => SlotClass::Array0,
            _ => return Self::listed::<ARRAY_CELLS>(n),
        };
        (class, class.array_slots())
    }
}

/// The inline property area of a box of any class but [`SlotClass::Plain`].
#[inline(always)]
pub(super) fn inline_cells(b: *mut GcBox) -> *mut PackedValue {
    unsafe { b.cast::<u8>().add(INLINE_OFF).cast::<PackedValue>() }
}

/// The element sidecar area of an array class box.
#[inline(always)]
pub(super) fn inline_dense(b: *mut GcBox) -> *mut DenseBuffers {
    dense_behind(b, ARRAY_CELLS)
}

/// The element sidecar area behind `cells` cells.
#[inline(always)]
pub(super) fn dense_behind(b: *mut GcBox, cells: usize) -> *mut DenseBuffers {
    unsafe { b.cast::<u8>().add(dense_off(cells)).cast::<DenseBuffers>() }
}

/// Where a function box has what its function is of.
#[inline(always)]
pub(super) fn function(b: *mut GcBox) -> *mut UserCallable {
    unsafe { b.cast::<u8>().add(FUNCTION_OFF).cast::<UserCallable>() }
}

/// Where the values lie that a function captured which has them in its box, from what [`function`] gives.
#[cfg(feature = "compiler")]
#[inline(always)]
pub(super) fn captured(of: *mut UserCallable) -> *mut Value {
    unsafe { of.cast::<u8>().add(CAPTURED_OFF - FUNCTION_OFF).cast::<Value>() }
}

const _: () = assert!(CLASSES <= lumen_vm::heap::MAX_CLASSES);
const _: () = assert!(std::mem::align_of::<UserCallable>() <= SLOT_ALIGN_ALL && std::mem::align_of::<Value>() <= SLOT_ALIGN_ALL);
const _: () = assert!(lumen_vm::heap::SLOTS_OFF.is_multiple_of(SLOT_ALIGN_ALL));
const _: () = assert!(SlotClass::Inline48 as usize + 1 == CLASSES);
// Inline storage must stay within `EntryVec`'s reach check (see `props::entries`).
const _: () = assert!(INLINE_OFF <= 224);
// The slots of a box lie behind the entry vector of its object (see `EntryVec`'s split mode).
#[cfg(target_pointer_width = "64")]
const _: () = assert!(
    INLINE_OFF
        == super::GC_VALUE_OFFSET
            + std::mem::offset_of!(super::Object, props)
            + std::mem::offset_of!(super::Props, entries)
            + std::mem::size_of::<super::props::EntryVec>()
);

/// The slots in the box of an object made for `n` properties, zero when they are somewhere else.
#[cfg(feature = "jit")]
pub(crate) const fn cells_for(n: usize) -> usize {
    if n > INLINE_PROPS_MAX { 0 } else { SlotClass::inline_for(n).inline_cells() }
}

/// How many properties the objects of a site that makes them get in the end, by the number the site has
/// (more than one may have the same): what outgrew its box is remembered for a while.
pub(crate) struct Rooms {
    of: [Room; 256],
    next: std::cell::Cell<u8>,
}

struct Room {
    slots: std::cell::Cell<u8>,
    /// For how many more objects `slots` counts, and how many that were at first.
    left: std::cell::Cell<u16>,
    given: std::cell::Cell<u16>,
    /// The most that one had when its constructor was done.
    built: std::cell::Cell<u8>,
}

/// For how many objects a site remembers at most what one of them needed.
const ROOM_KEPT: u16 = 1 << 12;

impl Room {
    const fn new() -> Room {
        use std::cell::Cell;
        Room { slots: Cell::new(0), left: Cell::new(0), given: Cell::new(8), built: Cell::new(0) }
    }
}

impl Rooms {
    pub(crate) const fn new() -> Rooms {
        Rooms { of: [const { Room::new() }; 256], next: std::cell::Cell::new(0) }
    }

    /// The number of a new site. Zero stands for none.
    pub(crate) fn site(&self) -> u8 {
        let site = self.next.get() % 255 + 1;
        self.next.set(site);
        // What it was before has it to learn again.
        let room = &self.of[site as usize];
        room.slots.set(0);
        room.left.set(0);
        room.built.set(0);
        site
    }

    /// The most properties that an object of `site` had when its constructor was done, zero if none is known.
    #[inline(always)]
    pub(crate) fn built(&self, site: u8) -> usize {
        self.of[site as usize].built.get() as usize
    }

    /// The constructor of an object of `site` is done, which has `n` properties.
    #[inline(always)]
    pub(crate) fn note_built(&self, site: u8, n: usize) {
        let room = &self.of[site as usize];
        if n > room.built.get() as usize && site != 0 {
            room.built.set(n.min(u8::MAX as usize) as u8);
        }
    }

    /// How many slots the next object of `site` should have, which gets `n` properties at once.
    #[inline(always)]
    pub(crate) fn take(&self, site: u8, n: usize) -> usize {
        let room = &self.of[site as usize];
        let left = room.left.get();
        if left == 0 {
            // This one shows whether they still get more.
            room.slots.set(0);
            return n;
        }
        room.left.set(left - 1);
        n.max(room.slots.get() as usize)
    }

    /// [`Rooms::take`] without counting it as an object, for code that makes many.
    #[cfg(feature = "jit")]
    pub(crate) fn seen(&self, site: u8, n: usize) -> usize {
        n.max(self.of[site as usize].slots.get() as usize)
    }

    /// An object of `site` had no slot for its property number `n`.
    #[cold]
    pub(crate) fn outgrown(&self, site: u8, n: usize) {
        if site == 0 {
            return;
        }
        let room = &self.of[site as usize];
        if n > INLINE_PROPS_MAX {
            room.left.set(0);
            room.slots.set(0);
            return;
        }
        if room.left.get() == 0 {
            room.given.set((room.given.get() * 2).min(ROOM_KEPT));
        }
        room.left.set(room.given.get());
        room.slots.set(room.slots.get().max(n as u8));
    }
}
