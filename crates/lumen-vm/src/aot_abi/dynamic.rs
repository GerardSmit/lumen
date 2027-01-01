//! Contract of the dynamic tier: native code over tagged register words.
//!
//! The typed managed tier proves one representation per register. This tier
//! needs no such proof. Every bytecode register is a [`Word`] in the context's
//! register stack and owns its reference, so loops, joins, early returns and
//! exceptional edges need no per-site cleanup analysis. The compiler emits
//! native control flow and numeric fast paths, and calls one [`Service`] per
//! remaining operation.
//!
//! Every service has the same C signature:
//! `u32 service(Context *, Word *base, u32 a, u32 b, u32 c, u32 imm)`.
//! `a`, `b` and `c` are register indices unless documented otherwise. `imm`
//! is an immediate, or the index of a module constant. The result is OK or a
//! status from the parent module. Values are written to registers only.
//!
//! Every compiled body has the signature [`crate::managed::dynamic::Body`]:
//! `u32 body(Context *, Word *base, u32 pc)`. `pc` is 0 on entry, or the
//! bytecode pc to continue at after a suspension.
//!
//! # Open windows
//! A producer of a variable number of values (an open call, varargs, an open
//! yield) leaves them in the context's result pack. A consumer names its fixed
//! registers, then appends the pack when its count operand is 0.
use super::Effects;
pub use super::{BOUNDS, MISSING, TYPE};
pub use crate::kind::*;

/// One tagged value. Integers are sign extended and handles zero extended to
/// 64 bits, so compiled code never depends on byte order or pointer width.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Word {
    pub tag: u32,
    pub aux: u32,
    pub bits: u64,
}

pub const WORD_BYTES: u32 = 16;

/// The activations and registers of the open module, as compiled code finds them through the first
/// word of the context to push and pop a direct call itself.
#[repr(C)]
pub struct CallStack {
    /// The address of register word 0.
    pub cells: u64,
    /// The first register no activation holds.
    pub top: u64,
    /// Where the registers of a direct call must end: the stack less the room kept for errors.
    pub end: u64,
    /// The address of the first activation record ([`Frame`]).
    pub frames: u64,
    /// The activations live, and room for how many.
    pub depth: u64,
    pub room: u64,
    /// Compiled code pushes an activation itself while fewer than this many are live. The runtime finds room for
    /// more and measures the native stack for them. Never above `room`.
    pub limit: u64,
    /// The address of the first [`Site`], and how many there are.
    pub sites: u64,
    pub site_count: u64,
    /// Depth of the activation whose own frame a handler added to the trace of an exception, or
    /// 0. Popping that activation is the runtime's.
    pub marked: u64,
    /// The address of the module's first constant word, a constant of index `k` at `k` words on.
    pub constants: u64,
    /// The address of the first [`Method`], and how many there are.
    pub methods: u64,
    pub method_count: u64,
    /// The address of the `u32` count of changes to the tables a kept method lookup read.
    pub changes: u64,
    /// The address of the first [`Global`], and how many there are.
    pub globals: u64,
    pub global_count: u64,
    /// The address of the `u32` count of changes to the globals.
    pub writes: u64,
    /// The rule set of the running operation: its index into the image's rule sets, 0 for those of
    /// the module. Only programs with several rule sets write it, before every service call.
    pub rules: u64,
    /// The address of the [`Callee`] of function 0. Every function of the module has one.
    pub callees: u64,
    /// The bits of the result of a [`Callee::quick`] entry.
    pub result: u64,
    /// The address of the first [`Lookup`], zero before there is any, and one less than how many
    /// there are, a power of two.
    pub lookups: u64,
    pub lookup_mask: u64,
    /// The address of the first of [`Birth::COUNT`] records, zero before there is any.
    pub births: u64,
    /// The address of the first of the [`Birth`]s of closures, by how many captures they have: from none to
    /// [`CLOSURE_CAPTURES`]. Zero before there is any, and one without an `image` holds nothing. The image is of
    /// a closure whose captures are NIL, and the code that makes one stores its function at [`CLOSURE_INDEX`]
    /// and its [`closure_marker`] in the view, which is at [`RECORD_FIELDS`].
    pub closures: u64,
    /// The address of the first of the [`Birth`]s of records that the program writes with their names and of short
    /// lists, by the number the compiler gave the names, or the kind and length, and how many there are. One without an
    /// `image` holds nothing. The image is of one with other values, and the code that makes one stores its own at
    /// [`RECORD_FIELDS`].
    pub literals: u64,
    pub literal_count: u64,
    /// The address of the first of the [`Spares`] of lists that own nothing but their elements, which lie in their slot,
    /// by how many of them there is room for: from none to [`SHORT_LIST`]. Zero before there are any.
    pub lists: u64,
    /// The address of the [`Burial`] of this runtime, or zero when objects go through it alone.
    pub burial: u64,
    /// The offset from the view of an object with fields to the word with its prototype.
    pub prototype: u64,
    /// The offset from there to its kind.
    pub kind: u64,
    /// The address of the first static of the program, one word each. It stays as long as the program is open.
    pub statics: u64,
    /// The address of three `u32` that tell what is as declared. The first two are 1 while something is, and zero for good
    /// after that. The address stays the same. [`LIBRARY_MEMBERS`]: the members of the library that the program relies on,
    /// and the globals they are found through. [`LIBRARY_STEPS`]: how the library goes over its lists, texts, maps and
    /// sets, see [`Intrinsic::WatchMember`]. [`LIBRARY_METHODS`] has the bit of each kind of values whose methods are
    /// those of the library, see [`Intrinsic::WatchMethods`], and loses bits for good.
    pub library: u64,
    /// Where the entries of a map or set lie.
    pub walk: Walk,
    /// What a map and a set have for [`Direct::own_native`] while the library finds a key that is an integer by its
    /// entries alone, see [`Index`]. [`NONE`] when only the runtime knows.
    pub ready: [u32; 2],
    /// The address of `1 << PLACE_BITS` words, each a u32: the positions of entries that were found lately. That of the
    /// key `key` in the object `on` is at the number that the top [`PLACE_BITS`] bits of the product of `on ^ key`, the
    /// bits of their words, and [`KEY_FACTOR`] give, or at the one that differs from it in the last bit. Whoever takes a
    /// position looks whether the entry there has the key.
    pub places: u64,
    /// The value of what is not there. Nothing changes it.
    pub absent: Word,
}

pub const PLACE_BITS: u32 = if cfg!(target_pointer_width = "64") { 10 } else { 9 };

/// What finds the entry of a key, at the start of what has the entries of a map or set. An integer `n` has the hash
/// `(x ^ x >> 32) & (ENTRY_GONE - 1)` for the product `x` of `n` and [`KEY_FACTOR`], and its entry begins with that.
/// The search begins at the group `hash / 8 & mask`, and goes on at the 1st after it, the 2nd after that and so on.
/// A group has the numbers of eight entries, 32 bits each, and then a byte for each of them: the bits 55 to 61 of the
/// hash. A byte is 0x80 or more without an entry, and one that is 0xff ends the search.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Index {
    /// The address of the first group, or zero when there are so few entries that each is looked at.
    pub groups: u64,
    /// One less than how many groups there are, which is a power of two.
    pub mask: u64,
    /// The address of the first entry.
    pub entries: u64,
}

/// A double that is an integer nearer to zero than this is the same key as that integer. All others are keys of
/// their own.
pub const EXACT: i64 = 1 << 53;
pub const KEY_FACTOR: u64 = 0x9e37_79b9_7f4a_7c15;
pub const GROUP_BYTES: u32 = 40;
/// Offset of the eight bytes in a group.
pub const GROUP_MARKS: u32 = 32;

/// Where compiled code finds the entries of a map or set, to step over them itself. They lie next to each other in
/// their order, [`ENTRY_BYTES`] each. All of it is zero when only the runtime steps.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Walk {
    /// Offsets from the view of a map or set: of a word that is zero when it has no elements, and of the address of
    /// what has its entries, zero without any.
    pub elements: u32,
    pub table: u32,
    /// Offsets from there: of the address of the first entry, of how many there are with those that were removed,
    /// of the number of the first one, which cursors count from, and of a word that is zero while the numbers of the
    /// others count up from that. Else each entry has a u32, what its number is more than that of the first one.
    pub first: u32,
    pub count: u32,
    pub base: u32,
    pub gaps: u32,
    /// And of the address of the first of those u32, of the last cursor that stepped with them, and of the place of the
    /// entry it is before.
    pub numbers: u32,
    pub cursor: u32,
    pub place: u32,
    /// And of how many entries there are without those that were removed.
    pub live: u32,
}

/// The size of an entry, whose first word is less than [`ENTRY_GONE`] unless it was removed. The offsets of its key,
/// of an i32 that is zero when it has a value and no accessor, and of that value.
pub const ENTRY_BYTES: u32 = 48;
pub const ENTRY_GONE: u64 = 1 << 62;
pub const ENTRY_KEY: u32 = 8;
pub const ENTRY_KIND: u32 = 24;
pub const ENTRY_VALUE: u32 = 32;

/// How compiled code enters a plain closure of a function itself: one without bound values or
/// defaults of its own ([`closure_marker`] gives the function's index). It pushes an activation of
/// `size` registers, scratch included, moves the arguments to the first of them and calls `body`.
/// The call gives at least `least` arguments, counting the receiver when it is passed, and at most
/// `span` more. The parameters left stay NIL.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Callee {
    pub body: u64,
    pub size: u32,
    /// 1 when the first parameter is the receiver of a call that has one ([`RECEIVER`]).
    pub passes: u32,
    pub least: u32,
    pub span: u32,
    /// An entry without an activation, or 0: `u32 quick(Context *, Word *first)` with `quick_given`
    /// arguments at `first`, the receiver included, and the closure in the word before them. It leaves all
    /// of them alone and has no effect but its result, whose tag it returns with the bits in
    /// [`CallStack::result`]. [`NO_RESULT`] asks for the call that `body` describes.
    pub quick: u64,
    pub quick_given: u32,
    /// 1 when a call can give more arguments than the function has parameters. They get no register.
    pub drops: u32,
}

/// The entry [`Callee::quick`] holds.
pub type QuickEntry = unsafe extern "C" fn(*mut core::ffi::c_void, *mut Word) -> u32;

/// What a [`Callee::quick`] entry returns when it did nothing.
pub const NO_RESULT: u32 = u32::MAX;
/// Marks the index of a function whose [`Callee::quick`] entry `lumen_v1_module_code` is given, after its body.
pub const QUICK_CODE: u32 = 1 << 31;
/// Marks the number of the code that `lumen_v1_module_code` is given for a regular expression: four times its place in
/// the image, and the `lumen_common::regex::native::Width` of the elements that the code matches.
pub const PATTERN_CODE: u32 = 1 << 30;

impl Callee {
    /// A function that only the runtime enters: no call gives this many arguments.
    pub const NONE: Self = Self { body: 0, size: 0, passes: 0, least: u32::MAX, span: 0, quick: 0, quick_given: 0, drops: 0 };

    /// Flags of bodies a direct call cannot enter: they make a fiber or take named arguments.
    pub const GENERAL: u32 = GENERATOR_BODY | ASYNC_BODY | COLLECT_NAMED;

    /// `least` and `span` of a function with these flags, or None for one that only the runtime
    /// enters. `defaults` tells that it has constant ones, and `checked` that some
    /// operation of the program checks how many arguments a call gives.
    pub const fn arity(flags: u32, params: u32, required: u32, only_named: u32, defaults: bool, checked: bool) -> Option<(u32, u32)> {
        if flags & Self::GENERAL != 0 || only_named != 0 { return None; }
        let whole = flags & MARKS_MISSING != 0 || defaults;
        let least = if whole { params } else if !checked { 0 } else if required < params { required } else { params };
        Some((least, params - least))
    }

    /// [`Callee::drops`] of a function with these flags.
    pub const fn drops_surplus(flags: u32, checked: bool) -> bool { flags & VARARG == 0 && !checked }
}

/// What a call site of [`Service::CallSite`] learned, for the runtime's own next call there and for
/// conversions compiled code makes itself (see `spare`). Closures enter through [`Callee`]. The
/// runtime enters the closure `function` (the bits of its word) with an activation of `size`
/// registers for function `info`, moves its arguments to the first registers and calls `body`.
/// An odd identity is only evidence for a guarded scalar call. It will
/// never equal an aligned closure pointer for the ordinary frame copy.
/// A zero record matches no closure. With `passes` 1 the callee's first parameter is the receiver of a call
/// that has one ([`RECEIVER`]), in the register before the callee, and its arguments follow.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Site {
    pub function: u64,
    pub body: u64,
    pub size: u32,
    pub info: u32,
    pub passes: u32,
    /// With function zero, a nonzero spare identifies the exact native
    /// call hook of a retained callable object. In that case body is its
    /// identity and size is the watched-table change count. Earlier
    /// consumers always miss because no closure has identity zero.
    pub spare: u32,
}

impl Site {
    /// Set only for a retained, unbound closure with a nontrivial argument layout.
    pub const IDENTITY_ONLY: u64 = 1;
    pub const EMPTY: Self = Self { function: 0, body: 0, size: 0, info: 0, passes: 0, spare: 0 };
}

/// Reserved prototype key for a library method behind a checked absence.
/// Ordinary prototype keys are zero, one, [`NO_METHODS`] or an aligned object address.
/// The shape field then holds a nonzero receiver version. Both this and
/// the watched prototype counter must still match. Older readers miss.
#[cfg(target_pointer_width = "64")]
pub const VERSIONED_PROTO: u64 = u64::MAX;

/// Reserved prototype key for a library method of functions. The shape field then holds the shape of the table with the
/// properties of a function, which has no prototype: no function with that shape has a property in the method's place.
pub const FUNCTION_PROTO: u64 = u64::MAX - 1;

/// Stands for the prototype of a table that does not even have the methods of its kind. Below any address.
pub const NO_METHODS: u64 = 2;

/// What a method call site of [`Service::Method`] found: a receiver whose [`Direct`] has the shape
/// `shape` and the prototype `proto`, while the count of changes is still `changes`, finds
/// `function`, and passes itself to it when `passes` is not zero. `owner` keeps the prototype
/// alive. A zero record matches no receiver.
/// Plain field sites and [`Service::GetKept`] store a one-based slot and no function.
/// Only GetKept needs the prototype and changes guards. A plain read may also
/// record [`LENGTH_SLOT`] for a library shape. Other records have a zero slot.
/// A plain field with passes > 1 has a second nonzero layout in proto
/// and a second one-based slot in passes - 1. With MULTI_SLOT in
/// changes, function and owner are NIL words carrying up to two
/// additional (shape, one-based slot) pairs in (bits, aux). No receiver
/// is retained. The first two layouts keep their original ABI.
/// A named index bucket retains its constant text in function and uses
/// the first two layouts only. Its site range is disjoint from methods.
/// A field store that added its field has a zero slot and a NIL function word whose aux is one
/// more than the slot of the new field, and whose bits are the shape the store led to. It holds for
/// objects of `shape` and `proto` with [`Direct::field_room`] while the count is `changes`.
#[repr(C)]
pub struct Method {
    pub shape: u64,
    pub proto: u64,
    pub function: Word,
    pub changes: u32,
    pub passes: u32,
    pub owner: Word,
    pub slot: u32,
    /// For GetCalled only, a nonzero token matches the current receiver's
    /// own native field. Older runtimes and all other record kinds store 0.
    pub spare: u32,
}

/// What reading a field of the tables of one shape gives, whatever place in the program reads it. The
/// record for the shape `shape` and the name `key` ([`Lookup::key`]) can only be the one at
/// [`Lookup::index`]. A zero shape is no record.
///
/// With the kind [`LOOKUP_SLOT`] the bits of `value` are the slot that every table of the shape has the
/// field in. The other kinds hold for tables with the prototype `proto`, as [`Direct::proto`] names it,
/// while the count of changes is `changes`: [`LOOKUP_VALUE`] when the read gives `value`, NIL for a
/// field found nowhere, and [`LOOKUP_GETTER`] when it calls `value`.
/// A record with [`LOOKUP_PLACE`] is of one object, which is in place of the shape with [`Lookup::ITSELF`]: the bits of
/// `value` are the address of the word that the read gives. The aux is 1 when the object has that itself and a store
/// may replace it there.
/// A store has a key of its own ([`Lookup::STORES`]) and the kind [`LOOKUP_SETTER`]: it calls `value`, also only
/// for tables with [`Direct::grown`], which take new fields.
/// Or it has the kind [`LOOKUP_PLACE`]: it replaces the word there.
/// Or it has the kind [`LOOKUP_ADD`]: it adds the field to tables with that prototype and room for it
/// ([`Direct::field_room`]). The aux of `value` is the count of fields with it, and the bits are the shape after that.
/// A record with [`LOOKUP_COPY`] has [`Lookup::COPIES`] in the key for the name 0: the fields of a table of the shape
/// that has nothing else are all that a copy of it gets, in this order. The aux of `value` is how many there are, and
/// `proto` is the shape of new records without fields.
/// A record with [`LOOKUP_OWN`] is of one class, whose address is in place of the shape, with [`Lookup::OWN`] in the
/// key: the class itself has the function `value` under that name while the count of changes is `changes`, and
/// [`Service::InitializeEnter`] may enter it. `proto` is the number of that function then, with [`Lookup::ASKS`]
/// when it reads the class that is constructed.
#[repr(C)]
pub struct Lookup {
    pub shape: u64,
    pub key: u64,
    pub proto: u64,
    pub changes: u32,
    pub kind: u32,
    pub value: Word,
    /// Keeps the prototype alive, or the object whose address is in place of the shape.
    pub owner: Word,
}
pub const LOOKUP_SLOT: u32 = 1;
pub const LOOKUP_VALUE: u32 = 2;
pub const LOOKUP_GETTER: u32 = 3;
pub const LOOKUP_SETTER: u32 = 4;
pub const LOOKUP_OWN: u32 = 5;
pub const LOOKUP_ADD: u32 = 6;
pub const LOOKUP_COPY: u32 = 7;
pub const LOOKUP_HAS: u32 = 8;
pub const LOOKUP_INSTANCE: u32 = 9;
pub const LOOKUP_NO_INSTANCE: u32 = 10;
pub const LOOKUP_PLACE: u32 = 11;

impl Lookup {
    /// Spreads the sum of shape and key over the bits above [`Self::SHIFT`].
    pub const SPREAD: u64 = 0x9E37_79B9_7F4A_7C15;
    pub const SHIFT: u32 = 40;
    /// Set in the keys of stores.
    pub const STORES: u64 = 1 << 63;
    /// Set in the keys of what a class itself has.
    pub const OWN: u64 = 1 << 62;
    pub const ASKS: u64 = 1 << 32;
    /// Set in the keys of what copies get.
    pub const COPIES: u64 = Self::STORES | Self::OWN;
    /// Set in the keys of what tells whether an object has or inherits a field. The value is 0 or 1 for that, or
    /// [`Self::HAS_SLOTS`] more than the slot that has the field while it is no [`HOLE`].
    pub const HAS: u64 = 1 << 61;
    pub const HAS_SLOTS: u64 = 2;
    /// Set in the keys of what tells whether objects are instances of the class whose address is in place of the
    /// name. Their prototype, as [`Direct::proto`] has it, is in place of the shape, and `proto` is what kind of
    /// table they are. All other values with one tag have the prototype of an object without one there, and the tag
    /// with [`Lookup::PLAIN`]. The kind is [`LOOKUP_INSTANCE`] or [`LOOKUP_NO_INSTANCE`], and the value is the class.
    pub const INSTANCES: u64 = Self::HAS | Self::OWN;
    pub const PLAIN: u32 = 1 << 8;
    /// Where the rule set is in such a key.
    pub const INSTANCES_RULES: u32 = 48;
    /// Set in what stands for the shape of an object without one, beside its [`Direct::own_native`].
    pub const TOKEN: u64 = 1 << 62;
    /// Set in what stands for the shape of an object with neither, beside its address. Such a record keeps the object
    /// itself alive.
    pub const ITSELF: u64 = 1 << 61;
    /// The name with the constant index `name` as the operations under the rule set `rules` read it.
    pub const fn key(name: u32, rules: u64) -> u64 { rules << 32 | name as u64 }
    /// The key for the instances of the class at the address `class`, when it can have one.
    pub const fn instances(class: u64, rules: u64) -> Option<u64> {
        if class >> Self::INSTANCES_RULES != 0 || rules >> 12 != 0 { return None; }
        Some(Self::INSTANCES | rules << Self::INSTANCES_RULES | class)
    }
    pub const fn index(shape: u64, key: u64, mask: u64) -> u64 {
        (shape.wrapping_add(key).wrapping_mul(Self::SPREAD) >> Self::SHIFT) & mask
    }
    /// The other place where the record with this [index](Self::index) can be.
    pub const fn beside(index: u64, mask: u64) -> u64 { (index ^ 1) & mask }
}

/// How compiled code begins a construction of the class at the address `class` itself, while the count of changes is
/// `changes`. It takes a slot from the heap as the heap would, fills it from the image, and enters `init`, which is
/// the function with the number `unit`, with the object and the arguments.
///
/// The image is [`Birth::MOVED`] pairs of a u32, and then words. The first [`Birth::HEAD`] words are the start of the
/// slot. An object with [`RECORD_ROOM`] is complete with that. The image of any other has `rest` more words, at least
/// [`Birth::LEAST`], which go to the offset `at`, and after that the word at the first offset of each pair is the
/// address of the second one in the slot. The object has one owner then, and `proto` is an object that gets another
/// owner.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Birth {
    pub class: u64,
    pub init: Word,
    pub proto: u64,
    pub image: u64,
    pub changes: u32,
    pub unit: u32,
    /// Whether the function reads the class that is constructed: 1 or 0.
    pub asks: u32,
    pub at: u32,
    pub rest: u32,
    /// Slots of this kind are listed at the address `free`, each with the next one at [`VIEW_OFFSET`].
    pub line: u32,
    pub free: u64,
    /// The addresses of the count of objects that can be made before the heap wants to be asked, and of the
    /// count of live objects that `left` counts down from. There may not be more than `most` of them.
    pub left: u64,
    pub due: u64,
    pub most: u64,
    /// Where the heap keeps the address of its marks for new objects, and the bits that the number of a mark has.
    /// That number is an address without its last `line` bits. Zero when it has none.
    pub marks: u64,
    pub mark_bits: u64,
    /// Where chunks count their slots in use: the bits of an address that name the chunk, and the offset of the
    /// count. Zero when they do not.
    pub chunk: u64,
    pub used_at: u64,
    /// Where objects like it wait, [`Spares::AT`] behind this address: the shape of the object that the image is of
    /// when that has fields, or what stands for one of a list. Else zero.
    pub shape: u64,
    /// What compiled code found out about constructions of this class, for as long as the record holds: the number it
    /// has for an initializer with all that this adds, or zero, the shape that the object has after it, and the
    /// initializers that this one enters, of the class that this one is based on and of what each one is based on.
    pub proven: u64,
    pub ends: u64,
    pub above: [u64; Birth::LEVELS],
}

/// Where compiled code finds what an object holds that dies, and has its slot be free, as the heap would.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Burial {
    /// The bits of an address that name its chunk.
    pub chunk: u64,
    /// Offsets in a chunk: of the address of the list of free slots, that begins with the first one, of the address
    /// of a count that goes up with each object that dies, and of the count of slots in use, a u32.
    pub free: u32,
    pub left: u32,
    pub used: u32,
    /// The offset in that list of a count of what came to it, which the heap wants to see before it is `most`.
    pub pushed: u32,
    pub most: u32,
    /// Offsets from the view of an object with fields: of words that are zero when it has no elements and nothing rare.
    pub elements: u32,
    pub rest: u32,
    /// Offsets from the view of a function: of a word that is zero for a closure as written, of the object with its
    /// properties, and of its captures.
    pub extras: u32,
    pub properties: u32,
    pub captures: u32,
}

impl Birth {
    pub const COUNT: u64 = 64;
    /// The classes that one is based on that a record can say something about.
    pub const LEVELS: usize = 6;
    /// The words before the fields, which are an even number.
    pub const HEAD: u32 = RECORD_FIELDS / 8;
    pub const MOVED: u32 = 6;
    pub const LEAST: u32 = 4;
    /// Where the words of an image begin.
    pub const WORDS: u32 = Self::MOVED * 8;
    pub const fn index(class: u64) -> u64 { Lookup::index(class, 0, Self::COUNT - 1) }
}

/// Where the global named by the constant of the same index keeps its value: compiled code that
/// reads that global while the count of changes to the globals is still `writes` reads the word at
/// `cell`, and replaces the value there when `replaces` is not zero. Replacing
/// the value of a plain global is no change to the globals. A record that holds nothing has
/// `writes` at `u32::MAX`, which the count never reaches.
#[repr(C)]
pub struct Global {
    pub cell: u64,
    pub writes: u32,
    pub replaces: u32,
}

/// An activation record: the closure that runs and the class constructing it or NIL, its first
/// register with the varargs below it, the arguments the call gave, the function, and where the
/// results of the call it makes go.
#[repr(C)]
pub struct Frame {
    pub function: Word,
    pub target: Word,
    pub base: u32,
    pub varargs: u32,
    pub given: u32,
    pub info: u32,
    pub dest: u32,
    pub want: u32,
}
pub const TAG_OFFSET: u32 = 0;
pub const AUX_OFFSET: u32 = 4;
pub const BITS_OFFSET: u32 = 8;
/// The scratch register with the source position: a nil word whose other fields are the line,
/// 0 when none is recorded, and the constant naming the chunk.
pub const POSITION: u32 = 4;
/// Scratch register for field services. A [`Word::field_site`] request asks
/// the service to update the open context's [`Method`] record. Clear the
/// scratch word to NIL even for older bodies, which interpret NIL as a
/// cache miss. Never publish a shape address past its context's lifetime.
pub const SITE: u32 = 6;
/// Opt into a private list or tuple value cursor. Before Iterate the compiler
/// writes this into the first range scratch word's aux only. That word is
/// otherwise NIL or INT with zero aux. A supporting runtime can return the
/// owning source in a REF with this aux, and its zero-based position in the
/// scratch word. A NIL with this aux is permanently exhausted. No pointer to
/// the elements survives a call. Older runtimes simply create a normal cursor.
pub const FRAME_ITEMS: u32 = u32::from_le_bytes(*b"ITEM");
/// Request the same private cursor convention for live typed views as
/// well as lists. The reply still uses FRAME_ITEMS. Older runtimes use
/// an ordinary cursor when they do not recognize this request.
#[cfg(any(feature = "aot-buffer", feature = "aot-dynamic-lowering"))]
pub const FRAME_VIEWS: u32 = u32::from_le_bytes(*b"VIEW");
/// Beside one of the two requests above, in the aux of the second scratch word: the runtime may keep any
/// other cursor there too, over the entries of a map or set or the positions of a list. The iterator
/// register then holds the source with an aux of the runtime's own, which only [`Service::Next`],
/// [`Service::NextPair`], [`Service::Extend`] and [`Service::CloseIterator`] understand.
pub const FRAME_ENTRIES: u32 = u32::from_le_bytes(*b"ENTR");
/// The aux of an iterator register whose cursor gives the positions of a list, from the one in the first
/// scratch word on, each with its element.
pub const FRAME_POSITIONS: u32 = u32::from_le_bytes(*b"STP\x04");
/// The aux of an iterator register whose cursor gives the characters of a text, with how that counts its units added to
/// the high byte. The scratch words are the position in bytes, where the bytes are, unless the text is a [`SHORT`],
/// and how many there are.
pub const FRAME_CHARACTERS: u32 = u32::from_le_bytes(*b"STP\x05");
/// Scratch words of a private iterator, and behind them the two a [`Service::NextPair`] uses.
pub const ITERATOR_WORDS: u32 = 3;
pub const PAIR_WORDS: u32 = 2;
/// An immediate for [`Service::Intrinsic`]. The only consumer of ObjectEntries is
/// private iteration by value, so the runtime may give it a cursor over the snapshot.
pub const PRIVATE_ENTRIES: u32 = (1 << 31) | Intrinsic::ObjectEntries as u32;
/// The slot a field site keeps for a read that found the length of containers of the shape it
/// keeps, which their [`Direct::count`] gives.
pub const LENGTH_SLOT: u32 = u32::MAX;
/// A plain field record with extra shape identities. Method records
/// refuse to cache a saturated generation and never use this value.
pub const MULTI_SLOT: u32 = u32::MAX;
/// Registers every activation has past those of its function, from register `registers`: the
/// scratch registers above among them.
pub const SCRATCH: u32 = 7;

// What compiled code reads of an object without a service. Every field is little more than
// a cache: a miss goes to the service.
/// From the address in a [`REF`] to the 64-bit address of the [`Direct`] of a table, or of
/// the word in a cell with bit 0 set. A function's [`Direct`] has the capture address in data or zero.
/// Its length word may also carry a checked closure identity. Other
/// objects have an empty Direct.
pub const VIEW_OFFSET: u32 = 8;
/// From the address in a [`REF`] to the u64 shape of a table that has all its fields in the slot of the object,
/// at [`RECORD_FIELDS`]. It is [`Direct::shape`] then, and zero for every other object. A shape there says
/// what the view does for a read and nothing about stores.
pub const RECORD_SHAPE: u32 = 16;
/// From the address in a [`REF`] to a u32 that is zero in a new object.
pub const SCRATCH_OFFSET: u32 = 24;
/// From the address in a [`REF`] to a u32 that is [`KIND_TABLE`] in an object that is a table. Its view is that of the
/// table then.
pub const RECORD_KIND: u32 = 32;
pub const KIND_TABLE: u32 = 0;
/// From the address in a [`REF`] to what [`Direct::proto`] says of an object with a [`RECORD_SHAPE`], a u64.
pub const RECORD_PROTO: u32 = 40;
/// From the address in a [`REF`] of an object with a [`RECORD_SHAPE`] to two u32: the count of its fields, and for how
/// many there is room. The room is zero unless the object owns its prototype and its fields alone and compiled code may
/// change it here, and the count only holds with room. Then it replaces the value of a field, or adds one by its word, the count and the shape. Such an
/// object has no [`Direct`] of its own: what its view points at has the shape [`RECORD_VIEW`] and is zero apart from
/// that, whoever asks.
pub const RECORD_COUNT: u32 = 48;
pub const RECORD_ROOM: u32 = 52;
/// An odd shape that no container has.
pub const RECORD_VIEW: u64 = library_shape(OBJECT, true, false);
/// From the address in a [`REF`] to the room for the fields of a table, as words.
pub const RECORD_FIELDS: u32 = 64;
/// The most captures of a closure that lie in its object.
pub const CLOSURE_CAPTURES: u32 = 8;
/// From the address of a closure to the index of its function, a u32 behind its view.
pub const CLOSURE_INDEX: u32 = RECORD_FIELDS + core::mem::size_of::<Direct>() as u32;
/// From the address of a closure to the word with the table of its properties, NIL without any.
pub const CLOSURE_FIELDS: u32 = CLOSURE_INDEX + 8;

/// Only a closure with this image index and this exact number of
/// capture words can publish the value. No aligned address can match.
/// Receiver handling and arity are properties of the static call.
pub const fn closure_marker(index: u32, captures: u16) -> u64 {
    ((index as u64) << 32) | ((captures as u64) << 16) | 3
}

/// A library container with no prototype or hidden fields has an odd
/// shape, distinct from a layout address. Bit 63 on a bare list or tuple
/// also certifies that this runtime accepts FRAME_ITEMS without Iterate.
/// An old runtime never advertises that capability. Use exact shapes,
/// since a packed view can also have the high bit set.
pub const fn library_shape(kind: u32, empty: bool, frozen: bool) -> u64 {
    let cursor = empty && matches!(kind, LIST | TUPLE);
    1 | (empty as u64) << 1 | (frozen as u64) << 2 | (kind as u64) << 3 | (cursor as u64) << 63
}
/// The shape of a list that anything may be done to.
pub const PLAIN_LIST: u64 = library_shape(LIST, true, false);
/// The kind that such a shape is of, and whether it says that nothing of the container changes.
pub const fn library_kind(shape: u64) -> u32 { (shape >> 3) as u32 & 0xff }
pub const fn library_frozen(shape: u64) -> bool { shape & 4 != 0 }

/// The prefix of a lasting shape. Each entry names a constant and rule set in the open
/// program, with the zero-based slot in the low byte. Zero is empty. Larger keys and
/// collisions still have the ordinary site records. No object or slot address is kept.
#[derive(Default)]
#[repr(transparent)]
pub struct ShapeSlots(pub [core::cell::Cell<u32>; 32]);

impl ShapeSlots {
    pub const SLOT: u32 = u8::MAX as u32;

    pub fn key(name: u32, rules: u64) -> Option<(usize, u32)> {
        if name >= u16::MAX as u32 || rules > u8::MAX as u64 { return None; }
        Some(((name & 31) as usize, (rules as u32) << 24 | (name + 1) << 8))
    }

    /// The full lookup key for a nonempty key produced by [Self::key].
    #[cfg(feature = "aot-dynamic-lowering")]
    pub(crate) fn lookup_key(encoded: u32) -> u64 {
        Lookup::key(((encoded >> 8) & 0xffff) - 1, u64::from(encoded >> 24))
    }
}

/// Behind the [`ShapeSlots`] of a shape: objects with it that died and wait to be others. Each has all that such an
/// object has but its owner, its [`SCRATCH_OFFSET`] and its fields, which own nothing any more. The heap counts it as
/// if only a weak handle knew of it. Lists wait in the same way (see [`CallStack::lists`]), and what they say of their
/// length is of no use.
#[derive(Default)]
#[repr(C)]
pub struct Spares {
    pub count: core::cell::Cell<u32>,
    /// How many there can be. Zero until the runtime was asked for room, which it is when one dies.
    pub most: core::cell::Cell<u32>,
    /// What [`Direct::proto`] says of all of them, zero where there never are any.
    pub proto: core::cell::Cell<u64>,
    /// The address of the first of their addresses.
    pub list: core::cell::Cell<u64>,
}

impl Spares {
    /// From the address of a shape.
    pub const AT: i32 = core::mem::size_of::<ShapeSlots>() as i32;
}

/// The elements of a list, tuple or array part that no prototype or hook can affect.
#[repr(C, align(8))]
#[derive(Clone, Copy, Debug, Default)]
pub struct Direct {
    /// The address of the first element.
    pub data: u64,
    /// How many elements can be read, and replaced.
    pub readable: u32,
    pub writable: u32,
    /// One more than the length of a list or tuple, or 0 to ask the service.
    pub count: u32,
    /// How many elements fit in the allocation of a map that grows by one at its end with no
    /// hook in the way, else zero. Compiled code appends a value below it in place: it stores
    /// the value, the new length at [`Self::length`], and one more in `readable`, `writable` and
    /// `count`.
    pub room: u32,
    /// The fields of a class with a layout, as words from `data`. Its elements are not
    /// readable then. Zero for every other table.
    pub fields: u16,
    /// How many of them a store may replace without a service: none when the table is closed or frozen.
    pub stores: u16,
    /// Nonzero while the table's own native fields still match GetCalled
    /// records carrying this token. Only 64-bit targets give tokens, others have zero.
    pub own_native: u32,
    /// The shape of the table's fields: tables with the same shape hold the same names in the same
    /// slots. A nonzero even shape points at a ShapeSlots prefix. Odd values identify
    /// library containers or packed views and must never be dereferenced.
    pub shape: u64,
    /// The address of slot 0 of a table with a shape.
    pub slots: u64,
    /// The same address when a store may replace the value of a slot without a service, else zero.
    pub writes: u64,
    /// What the methods of a table whose shape names all its own fields come from: the address of
    /// its prototype, 1 when it has none, or [`NO_METHODS`]. Zero for every other table.
    pub proto: u64,
    /// The address of the length of the elements, a u64, when `room` is not zero.
    /// The reserved, unaligned value PACKED_VIEW identifies a PackedView instead.
    /// Two low bits set identify an unbound closure with no defaults.
    /// These encodings never grant element access or append permission.
    /// On a plain unfrozen LIST with room == 0, an aligned nonzero
    /// value exposes the current Items header for replacing present
    /// words and for native push. Only push may increase list length.
    pub length: u64,
    /// Where an object whose fields grow along shared shapes keeps what adding one more in place
    /// changes besides this view: its shape at [`GROWN_SHAPE_OFFSET`], as the address of a lasting
    /// shape with [`GROWN_LASTING`] set, and its u64 count of fields at [`GROWN_COUNT_OFFSET`].
    /// Such an object owns its prototype and its fields, and nothing else.
    /// Zero, as `field_room`, for every other table and on a 32-bit target.
    pub grown: u64,
    /// How many fields fit at `slots` while a store may add one in place, else zero.
    pub field_room: u64,
}

pub const GROWN_SHAPE_OFFSET: i32 = 0;
pub const GROWN_COUNT_OFFSET: i32 = 16;
pub const GROWN_LASTING: u64 = 1;

const _: () = {
    use core::mem::{offset_of, size_of};
    assert!(offset_of!(Direct, own_native) == 28);
    assert!(offset_of!(Direct, shape) == 32);
    assert!(size_of::<Direct>() == 88);
};

/// From the address in a [`REF`] to the address of the first element of a list or tuple that is no more than its
/// elements, a u64. The object has no [`Direct`] of its own. What it says for a [`RECORD_SHAPE`] is its
/// [`library_shape`], which has the highest bit set, as no other object has that there, and [`LIST_LENT`]. Compiled
/// code may replace an element of a list that is not frozen and not lent, append one while there is room, or take the
/// last one.
pub const LIST_ITEMS: u32 = RECORD_PROTO;
/// Set in the [`RECORD_SHAPE`] of such a list whose elements also are those of others. Only the runtime changes it.
pub const LIST_LENT: u64 = 1 << 62;
/// Offsets from there, or from the address in [`Direct::length`], to the u64 count of elements and to the u64 that says
/// for how many there is room.
pub const LIST_LENGTH_OFFSET: i32 = 8;
pub const LIST_CAPACITY_OFFSET: i32 = 16;
/// Set in the capacity when the elements lie in the slot of the object.
pub const LIST_IN_SLOT: u64 = 1 << 63;
/// New lists with room for at most so many elements have them in the slot of the object, at [`RECORD_FIELDS`].
pub const SHORT_LIST: u32 = 16;

#[cfg(any(feature = "aot-buffer", feature = "aot-dynamic-lowering"))]
pub const PACKED_VIEW: u64 = 1;
/// What an object has for [`Direct::length`] whose own fields are entries, as those of a map are, see [`Walk`]. A text that
/// is the key of an entry with a value reads that value, and a store under it replaces the value and nothing else,
/// besides [`Direct::own_native`], which becomes zero.
pub const KEYED_VIEW: u64 = 2;
/// An integer-indexed view with no own named fields. Distinct from a
/// lasting (aligned) shape and all ordinary odd library shapes. A length
/// hit also needs the prototype and the watched-table change counter.
#[cfg(any(feature = "aot-buffer", feature = "aot-dynamic-lowering"))]
pub const PACKED_SHAPE: u64 = u64::MAX;

/// A mutable typed view on a 64-bit target. The Direct prefix advertises
/// no word slots or elements. Its optional shape and prototype support
/// length lookups. Both addresses point into the backing object's
/// stable vector header, so an access sees reallocations.
#[cfg(any(feature = "aot-buffer", feature = "aot-dynamic-lowering"))]
#[repr(C)]
#[derive(Default)]
pub struct PackedView {
    pub direct: Direct,
    pub pointer: u64,
    pub bytes: u64,
    pub offset: u64,
    /// Maximum element count, capped at the ABI's index limit.
    pub limit: u32,
    pub kind: u32,
    /// TYPED_* conversion and range semantics for stores.
    pub flags: u32,
}

/// What an increment by `by` adds to a float: `x + -0.0` is `x` for every `x`.
pub fn float_step(by: i32) -> f64 {
    if by == 0 { -0.0 } else { f64::from(by) }
}

/// Absent value: nil, None, undefined. A zeroed register is NIL.
pub const NIL: u32 = 0;
/// A second, distinct empty value (a null beside an undefined).
pub const NULL: u32 = 1;
/// An uninitialized binding or an array hole. Never reaches a program.
pub const HOLE: u32 = 2;
pub const BOOL: u32 = 3;
pub const INT: u32 = 4;
pub const NUM: u32 = 5;
pub const INT32: u32 = 6;
pub const FLOAT32: u32 = 7;
/// An [`Intrinsic`] as a first-class function. `bits` is its id.
pub const NATIVE: u32 = 8;
/// A text of at most [`SHORT_BYTES`] bytes held in the word itself. `bits` has its bytes from the
/// lowest and, in the top byte, its length and unit mode (`len | mode << 4`); `aux` is as a
/// [`TEXT`]'s, never a symbol. Every text that short is held so, which makes two of them equal
/// exactly when their tags and bits are. Not counted.
pub const SHORT: u32 = 9;
/// A nonnegative arbitrary-precision integer that fits in the payload.
/// Unlike INT this retains the language's BigInt identity and unsigned
/// magnitude. Larger magnitudes and negative BigInts have a counted handle.
pub const BIG_UINT: u32 = 10;
/// The most bytes a [`SHORT`] text holds.
pub const SHORT_BYTES: usize = 7;
/// A counted handle. The payload kind identifies table, function, ...
pub const REF: u32 = 16;
/// A text: `bits` point at its string buffer. `aux` holds its unit mode ([`TEXT_MODE`]),
/// [`TEXT_SYMBOL`] for a symbol, and from bit [`TEXT_NAME_SHIFT`] one more than its index when
/// it is a constant of the module. Counted as a reference is.
pub const TEXT: u32 = 17;
pub const TEXT_MODE: u32 = 3;
pub const TEXT_SYMBOL: u32 = 4;
pub const TEXT_NAME_SHIFT: u32 = 4;
/// A module's one-based GetIndex base reserves this many adjacent
/// Method records. Constant indices choose a bucket only. A complete
/// key word and an object shape must still match.
pub const INDEX_SLOTS: u32 = 128;
/// Whether a word of this tag owns a count, kept where [`STRONG_OFFSET`] says from its `bits`.
pub const fn counted(tag: u32) -> bool { tag >= REF }
/// A reference or an inline value with the same language operations as
/// its heap representation. Only counted tags carry an owning pointer.
pub const fn compound(tag: u32) -> bool { tag >= REF || tag == SHORT || tag == BIG_UINT }
/// Where the `u32` count of owners of a counted word's object lives, from its `bits`.
pub const STRONG_OFFSET: i32 = 0;
/// A count of owners that no longer changes: the object lives until the program ends.
pub const STRONG_STICKY: u32 = u32::MAX;

impl Word {
    pub const NIL: Self = Self { tag: NIL, aux: 0, bits: 0 };
    pub const fn num(n: f64) -> Self { Self { tag: NUM, aux: 0, bits: n.to_bits() } }
    pub const fn int(n: i64) -> Self { Self { tag: INT, aux: 0, bits: n as u64 } }
    #[cfg(feature = "aot-bigint")]
    pub const fn big_uint(n: u64) -> Self { Self { tag: BIG_UINT, aux: 0, bits: n } }
    /// Promoting languages use an ordinary signed word whenever it fits.
    #[cfg(feature = "aot-bigint")]
    pub const fn unsigned_integer(n: u64, distinct: bool) -> Self {
        if !distinct && n <= i64::MAX as u64 { Self::int(n as i64) } else { Self::big_uint(n) }
    }
    pub const fn int32(n: i32) -> Self { Self { tag: INT32, aux: 0, bits: n as i64 as u64 } }
    pub const fn float32(n: f32) -> Self { Self { tag: FLOAT32, aux: 0, bits: n.to_bits() as u64 } }
    pub const fn bool(b: bool) -> Self { Self { tag: BOOL, aux: 0, bits: b as u64 } }
    pub const fn native(id: u32) -> Self { Self { tag: NATIVE, aux: 0, bits: id as u64 } }
    /// Inline text, in the module's byte spelling and text mode.
    pub(crate) fn short(mode: u32, bytes: &[u8]) -> Option<Self> {
        if bytes.len() > SHORT_BYTES { return None; }
        let last = bytes.len() as u8 | (mode as u8) << 4;
        Some(Self { tag: SHORT, aux: mode & TEXT_MODE, bits: lumen_common::scan::few(bytes) | u64::from(last) << 56 })
    }

    /// Encode a one-based name hint when it fits above the text flags.
    pub(crate) fn name_constant(&mut self, index: usize) {
        if !matches!(self.tag, TEXT | SHORT) { return; }
        if let Some(n) = u32::try_from(index).ok().and_then(|i| i.checked_add(1)).filter(|n| *n < 1 << (32 - TEXT_NAME_SHIFT)) {
            self.aux = self.aux & ((1 << TEXT_NAME_SHIFT) - 1) | n << TEXT_NAME_SHIFT;
        }
    }

    /// One-based field site requested through [`SITE`]. The odd signature
    /// above the range of library shapes cannot be a legacy shape or slot
    /// response. A zero site never requests a record.
    pub const fn field_site(site: u32) -> Self {
        Self { tag: NIL, aux: site, bits: !((site as u64) << 1) }
    }
    pub const fn is_ref(self) -> bool { self.tag == REF }
}

macro_rules! rules {
    ($( $(#[$m:meta])* $name:ident = $shift:literal ; )+) => {
        impl Rules {
            $( $(#[$m])* pub const $name: Self = Self(1 << $shift); )+
            /// Every flag with its name, for messages.
            pub const FLAGS: &'static [(&'static str, Self)] = &[ $( (stringify!($name), Self(1 << $shift)) ),+ ];
        }
        /// Every flag has a bit of its own, above the policy fields.
        const _: () = {
            let mut taken = 0x3fff_u128;
            $( assert!(taken & (1 << $shift) == 0, "two rules share a bit"); taken |= 1 << $shift; )+
            let _ = taken;
        };
    };
}

/// What the source language decides. Services read these bits and never ask
/// which language a module came from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rules(pub u128);

impl Rules {
    pub const fn has(self, bit: Self) -> bool { self.0 & bit.0 != 0 }
    pub const fn with(self, bit: Self) -> Self { Self(self.0 | bit.0) }
    pub const fn without(self, bit: Self) -> Self { Self(self.0 & !bit.0) }
    /// Whether a conversion to a number takes true as one and false as zero.
    pub const fn counts_bools(self) -> bool { self.has(Self::BOOL_IS_INT.with(Self::COERCES_TO_NUMBER).with(Self::BOOL_CONVERTS)) }
    /// Whether the two only differ in what becomes of a store that fails.
    pub const fn stores_alike(self, other: Self) -> bool { self.without(Self::IGNORED_WRITES).0 == other.without(Self::IGNORED_WRITES).0 }
    /// Bits 0..4 hold an index policy, bits 4..8 a text unit mode, bits 8..12
    /// a number format. See the parent module and [`NumberFormat`].
    pub const fn new(index: u32, units: u32, format: NumberFormat) -> Self {
        Self(index as u128 | (units as u128) << 4 | (format as u128) << 8)
    }
    pub const fn index(self) -> u32 { (self.0 & 15) as u32 }
    pub const fn units(self) -> u32 { ((self.0 >> 4) & 15) as u32 }
    pub const fn format(self) -> NumberFormat { NumberFormat::from_bits((self.0 >> 8) as u64 & 15) }
    /// Bits 12..14 hold the [`DisplayStyle`]; bits 14 and 15 are rule bits.
    pub const fn display(self) -> DisplayStyle { DisplayStyle::from_bits((self.0 >> 12) as u64 & 3) }
    pub const fn with_display(self, style: DisplayStyle) -> Self { Self(self.0 | (style as u128) << 12) }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum NumberFormat {
    /// Shortest round trip, with an exponent from 1e21 and below 1e-6, integral without point.
    Shortest = 0,
    /// Shortest round trip with a trailing `.0` for integral doubles.
    Repr = 1,
    /// Shortest round trip, integral without point, `nan`, `inf`.
    Plain = 2,
    /// Invariant .NET round trip spelling.
    Invariant = 3,
    /// Rounded to 15 significant digits without trailing zeros: positional
    /// while the decimal point lies between -3 and 15 digits after the first
    /// one, else the digits with `E` and the exponent, signed only when
    /// negative and unpadded. Zero is `0` for either sign. `NAN`, `INF`, `-INF`.
    Significant15 = 4,
    /// Whole numbers within the 64-bit range as integer digits and `.0`, other numbers rounded to 14 digits in total without trailing zeros; `nan`, `inf`.
    Rounded14 = 5,
}

/// How values print as text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum DisplayStyle {
    /// Lists join their elements with commas and hide absent ones. Other tables are opaque names.
    Join = 0,
    /// Literal spellings: `[1, 'a']`, `(1,)`, `{'k': 1}`.
    Literal = 1,
    /// Text and numbers only. Tables and functions print their kind and address.
    Plain = 2,
    /// Tables print their elements in brackets, text inside them quoted: `[1, "a"]`, `{ "k": 1 }`.
    Bracketed = 3,
}

impl DisplayStyle {
    const fn from_bits(n: u64) -> Self {
        match n { 1 => Self::Literal, 2 => Self::Plain, 3 => Self::Bracketed, _ => Self::Join }
    }
}

impl NumberFormat {
    const fn from_bits(n: u64) -> Self {
        match n { 1 => Self::Repr, 2 => Self::Plain, 3 => Self::Invariant, 4 => Self::Significant15, 5 => Self::Rounded14, _ => Self::Shortest }
    }
}

rules! {
    /// Zero is false.
    FALSY_ZERO = 16;
    /// NaN is false. Needs FALSY_ZERO.
    FALSY_NAN = 17;
    /// Empty text is false.
    FALSY_EMPTY_TEXT = 18;
    /// Empty lists, maps and sets are false.
    FALSY_EMPTY_TABLE = 19;
    /// Reading an absent index, key or field throws MISSING or BOUNDS
    /// instead of producing NIL.
    MISSING_THROWS = 20;
    /// Writing past the end of a list extends it (with holes when needed).
    /// Otherwise such a write throws BOUNDS.
    SPARSE_LISTS = 21;
    /// Fields and map keys share one namespace on a table.
    FIELDS_ARE_KEYS = 22;
    /// Integral doubles and integers are the same key.
    NUMERIC_KEYS_UNIFY = 23;
    /// Numeric keys of an object are converted to text.
    TEXT_KEYS = 24;
    /// Writing NIL removes the key.
    NIL_REMOVES = 25;
    /// Add joins two text operands.
    ADD_TEXT = 26;
    /// Add formats the other operand when one is text. Needs ADD_TEXT.
    ADD_FORMATS = 27;
    /// Add joins two lists.
    ADD_LISTS = 28;
    /// Mul repeats text and lists.
    MUL_REPEATS = 29;
    /// Dividing integers yields a double. Otherwise it truncates.
    TRUE_DIVISION = 30;
    /// Dividing by zero throws for doubles too. Integers always throw.
    ZERO_DIVISION_THROWS = 31;
    /// Mod and IDiv take the sign of the divisor. Otherwise of the dividend.
    FLOOR_MOD = 32;
    /// Integer overflow throws OVERFLOW. Otherwise it wraps.
    CHECKED_INTEGERS = 33;
    /// Text converts to a number in arithmetic other than Add.
    TEXT_TO_NUMBER = 34;
    /// NIL equals NULL, and text, booleans and numbers compare by value.
    LOOSE_EQUALITY = 35;
    /// A call with a wrong argument count throws ARITY. Otherwise absent
    /// parameters are NIL and extra ones are dropped or become varargs.
    CHECKED_ARITY = 36;
    /// Lists and maps compare by contents.
    STRUCTURAL_EQUALITY = 37;
    /// Maps iterate keys. Otherwise a generic for yields key and value.
    ITERATES_KEYS = 38;
    /// Every value stands for a number: booleans are 0 or 1, NULL is 0, NIL and text that is no
    /// number are NaN, and an object is the number of its text. Bitwise operators
    /// take the low 32 bits after number conversion, including on integer words.
    COERCES_TO_NUMBER = 39;
    /// Booleans are integers in arithmetic and comparison.
    BOOL_IS_INT = 40;
    /// Iterating a list yields its one-based position and its element.
    ITERATES_PAIRS = 41;
    /// Bitwise operators and intrinsics produce unsigned 32-bit results.
    UNSIGNED_BITS = 42;
    /// Rounding functions return integers when the result is integral and fits.
    INTEGRAL_ROUNDING = 51;
    /// Math functions raise DOMAIN for a NaN result of non-NaN inputs, and
    /// OVERFLOW for an infinite result of finite inputs. Negative shift counts raise DOMAIN.
    MATH_DOMAIN_ERRORS = 43;
    /// Calling an async function that is not a promise body creates a task
    /// that starts when awaited or run to completion. Otherwise it runs to its
    /// first suspension at the call.
    LAZY_ASYNC = 45;
    /// Pow of two integers with a non-negative exponent is an integer.
    /// Otherwise Pow always produces a double.
    INTEGER_POWER = 46;
    /// Instances made from a class or constructor function inherit from its
    /// `prototype` field when it holds an object. Otherwise from the class itself.
    PROTOTYPE_FIELD = 47;
    /// Concat accepts only text and numbers. Other operands use the Concat
    /// hook or throw TYPE. Otherwise every operand is formatted.
    STRICT_CONCAT = 48;
    /// Arithmetic on VALUE tables with equal field names applies componentwise;
    /// a number operand applies to every field. Equality of equal kinds is by fields.
    COMPONENTWISE_VALUES = 49;
    /// Iterating a number yields the integers from 0 below its ceiling.
    ITERATES_INTEGERS = 50;
    /// Every number is a double: counts, indices and other integer results of
    /// library functions are NUM. Otherwise they are INT.
    DOUBLE_NUMBERS = 60;
    /// Messages raised by the program or on its behalf with text carry the
    /// position of the calling function, as recorded by [`Service::Line`].
    SOURCE_POSITIONS = 61;
    /// NIL is the empty value: it has length 0, displays as empty text, and
    /// iterates, slices and joins as an empty list.
    NIL_IS_EMPTY = 52;
    /// Booleans display as True and False.
    TITLE_BOOLEANS = 53;
    /// Reading a function found on a prototype or class through a field binds
    /// the receiver. Otherwise the plain function is returned.
    BINDS_METHODS = 54;
    /// A Next hook returns a record with the fields named by the `done` and
    /// `value` roles. Otherwise it returns the value and finishes by raising
    /// [`STOPPED`].
    ITERATOR_RECORDS = 55;
    /// Mod with a text left operand formats it with the right operand as a
    /// printf-style template (`TextFormatPercent`).
    PERCENT_FORMATS = 62;
    /// A text split without a separator splits on runs of whitespace and
    /// drops empty pieces.
    SPLIT_WHITESPACE = 63;
    /// A number with a fraction used as a position in a list truncates toward zero.
    TRUNCATED_POSITIONS = 56;
    /// The fields of VALUE tables hold single-precision numbers: componentwise results are rounded to them.
    FLOAT32_VALUES = 44;
    /// Lists used as keys hash and compare by their elements, as tuples do.
    STRUCTURAL_KEYS = 57;
    /// Assigning a field a class does not hold itself, but a base class does, updates the base class.
    SHARED_CLASS_FIELDS = 64;
    /// Reading a global name that was never defined raises MISSING_NAME, except for a
    /// GetGlobal whose operand `c` is 1.
    UNBOUND_NAMES_THROW = 67;
    /// A range of a text or list (`TextSlice`, `ListSlice`) counts a negative position from
    /// the end even when plain element access does not.
    RANGES_FROM_END = 68;
    /// A parameter skipped by a named call holds HOLE, so the function can bind
    /// its default itself. Otherwise it takes the function's default or NIL.
    HOLE_PARAMETERS = 58;
    /// Integer arithmetic that overflows 64 bits yields an arbitrary-precision
    /// integer (feature `aot-bigint`) instead of throwing or wrapping. Results
    /// that fit 64 bits are plain integers again.
    PROMOTE_INTEGERS = 59;
    /// An object returned by a constructor replaces the new instance.
    CONSTRUCTOR_RESULT = 15;
    /// Calling a class as a function, rather than constructing it, throws NOT_CALLABLE.
    CLASS_NEEDS_NEW = 14;
    /// Arbitrary-precision integers are a type of their own (feature `aot-bigint`). A big
    /// constant stays big whatever its size, big arithmetic with big stays big (division and
    /// remainder truncate), and big arithmetic with another number raises TYPE. Comparison and
    /// loose equality mix numerically; strict equality does not.
    DISTINCT_BIGINTS = 70;
    /// A failed call names its callee: the module's call-site table spells it.
    NAMES_CALLEES = 71;
    /// The mutating methods of lists, maps and sets (`ListPush`, `ListInsert`, `ListExtend`,
    /// `ListReverse`, `ListClear`, `ListRemoveValue`, `MapClear`, `MapUpdate`, `SetAdd`, `MapDelete`)
    /// return nothing instead of a count, the container or a flag.
    NIL_MUTATORS = 72;
    /// An iterator over a map or set raises CHANGED when the table changes size.
    MUTATION_CHECK = 73;
    /// Field access consults the roles `FieldRead`, `FieldWrite`, `FieldErase` and `MemberRead`,
    /// `MemberWrite`, `MemberErase` of the prototypes. A class is read without binding the
    /// functions it holds, and a class table names the table in its metaclass link as the holder of
    /// the roles that apply to the class itself. Errors that name an object name its class.
    FIELD_ROLES = 74;
    /// An exception records the names of the frames it passes (functions with [`TRACED`]) in its
    /// `$trace` field, one per line, innermost first.
    TRACE_FRAMES = 75;
    /// A search that finds nothing yields -1 (or NIL for one based lists) even when `MISSING_THROWS` is set.
    SEARCH_MISS_IS_ABSENT = 76;
    /// `Sum` adds floats with compensated summation once the total is a float.
    COMPENSATED_SUM = 77;
    /// A write to a locked table, or a new key on a closed one, is silently ignored.
    IGNORED_WRITES = 78;
    /// A list, map or set that can change is no key: hashing one raises MSG_UNHASHABLE.
    FROZEN_KEYS = 79;
    /// Programs use both NIL and NULL: the null of a document reads as NULL, entries holding NIL are
    /// not written to one, and NIL sorts after everything else.
    DISTINCT_NULL = 80;
    /// Sorting without a comparator or key orders by displayed text.
    ORDERS_BY_TEXT = 81;
    /// Printing shows the structure of tables and functions, the sign of a zero and the suffix of an
    /// arbitrary-precision integer.
    INSPECTS_VALUES = 82;
    /// Parsing takes the longest start of the text that is a number, and yields a double. Otherwise
    /// the whole text has to be one.
    PARSES_PREFIXES = 83;
    /// One raised to an infinite power is NaN. Otherwise it is 1.
    INDEFINITE_POWER = 84;
    /// A function without a name has an empty one. Otherwise it has NIL.
    EMPTY_NAMES = 85;
    /// Converting text that is no number gives zero.
    UNPARSABLE_IS_ZERO = 86;
    /// Converting a bool gives one or zero.
    BOOL_CONVERTS = 87;
    /// A number stored in a field of a value becomes the kind of number the field holds.
    FIELDS_KEEP_KIND = 88;
    /// TextUnitAt reads one unit, ignoring further arguments and returning
    /// NaN for an absent unit. Otherwise it can return a range or NIL.
    SINGLE_TEXT_UNIT = 89;
    /// Operations on numbers or text take an object or a function as the primitive that it gives through its
    /// ToPrimitive role, or else its ToFloat and ToText roles, in the order the operation prefers.
    OBJECT_PRIMITIVES = 91;
    /// List callbacks see the initial length but read each position
    /// just before visiting it. A search also visits missing items as
    /// NIL. Other frontends keep their snapshot semantics.
    LIVE_CALLBACK_ITEMS = 90;
    /// BufferNew accepts an optional maximum. Only buffers created with
    /// that argument can resize. Views omitting their length follow it.
    RESIZABLE_BUFFERS = 92;
    /// A non-iterable object passed to a sequence constructor supplies
    /// length once and ordinary indexed properties as each item is read.
    /// Other values that are not iterable have no items, and one given as
    /// the size of a view converts to a number. The arguments of
    /// `ApplyWithReceiver` are read the same way and must be an object.
    ARRAY_LIKE_INPUTS = 93;
    /// Normalize all coordinates by their largest magnitude, then
    /// take one square root, instead of folding a binary norm.
    SCALED_HYPOT = 94;
    /// When an async function that is not a promise body finishes, the functions
    /// that await it continue at once, inside its last step. Otherwise they
    /// continue from the job queue.
    COMPLETION_RESUMES = 95;
    /// In the default mode only what an Iterate or Next hook, a sequence, a map, a set or a text
    /// gives values for can be iterated, and a map is made from entries that are any objects, read
    /// at their first two positions. Otherwise an object also gives its entries, and a function is
    /// called for its values.
    ITERABLES_ONLY = 96;
    /// The functions that list or test own keys (`ObjectKeys`, `ObjectValues`, `ObjectEntries`,
    /// `OwnKeys`, `AllKeys`, `HasOwn`) take every value but NIL and NULL: a text has its positions,
    /// spelled as texts, and a length, a function the fields it was given, and other values without
    /// a table have no keys and count as frozen. `HasAttribute` of a value that is no object raises TYPE.
    PRIMITIVE_KEYS = 97;
    /// Asking for a list, a text or a buffer larger than the program can ever have raises DOMAIN,
    /// which it can catch. Otherwise the program ends as when its memory runs out.
    IMPOSSIBLE_SIZES_THROW = 98;
    /// A library function takes text from an argument of any type, also an
    /// absent one, and a count given as NIL is zero. Otherwise only numbers
    /// become text and a NIL argument is one that was not given.
    CONVERTS_ARGUMENTS = 99;
    /// Everything that constructs can be the base of a class, also a function, whose fields the class
    /// then has, and nothing else can. NULL is no base. Otherwise the bases are tables.
    BASES_CONSTRUCT = 100;
    /// Nothing but an explicit conversion to text takes a symbol as a number or a text.
    SYMBOLS_DO_NOT_CONVERT = 101;
    /// Maps and sets of the library keep their own properties apart from their entries.
    COLLECTION_FIELDS = 102;
    /// Delete reports success, including an absent property. Refusing to remove
    /// an own property returns false under IGNORED_WRITES and otherwise throws.
    DELETE_RESULT = 103;
    /// Text literals already use the unit mode's internal spelling of
    /// lone surrogates and reserved scalars. Source ranges are plain UTF-8.
    SPELLED_LITERALS = 104;
    /// The white space around a text and around a number in one includes the byte order mark
    /// and leaves out NEXT LINE (U+0085).
    MARK_IS_SPACE = 105;
    /// The functions that trim a text take off white space, whatever else they are given. Otherwise the
    /// argument after the text has the characters that they take off.
    TRIMS_SPACE_ONLY = 106;
}

impl Rules {
    /// The flags that describe data: how it is spelled, printed, numbered, hashed and compared.
    /// Values cross functions, so one program cannot have two answers to them.
    pub const DATA: Self = Self(
        0x3fff
            | Self::FIELDS_ARE_KEYS.0 | Self::NUMERIC_KEYS_UNIFY.0 | Self::TEXT_KEYS.0 | Self::NIL_REMOVES.0
            | Self::STRUCTURAL_EQUALITY.0 | Self::STRUCTURAL_KEYS.0 | Self::FROZEN_KEYS.0 | Self::BOOL_IS_INT.0
            | Self::DOUBLE_NUMBERS.0 | Self::FLOAT32_VALUES.0 | Self::COMPONENTWISE_VALUES.0 | Self::DISTINCT_BIGINTS.0
            | Self::DISTINCT_NULL.0 | Self::FIELD_ROLES.0 | Self::TITLE_BOOLEANS.0 | Self::INSPECTS_VALUES.0
            | Self::TRUNCATED_POSITIONS.0,
    );

    /// The name of the first rule describing data on which the two sets disagree.
    pub fn data_difference(self, other: Self) -> Option<&'static str> {
        if self.index() != other.index() { return Some("index base"); }
        if self.units() != other.units() { return Some("text units"); }
        if self.format() != other.format() { return Some("number format"); }
        if self.display() != other.display() { return Some("display style"); }
        let differing = (self.0 ^ other.0) & Self::DATA.0;
        Self::FLAGS.iter().find(|(_, flag)| differing & flag.0 != 0).map(|(name, _)| *name)
    }
}

/// Additional errors of this tier. The parent module holds the shared ones.
pub const OVERFLOW: u32 = 0x4c00_0801;
pub const ZERO_DIVISION: u32 = 0x4c00_0802;
pub const ARITY: u32 = 0x4c00_0803;
pub const NOT_CALLABLE: u32 = 0x4c00_0804;
/// The type code of a symbol in `TypeCode`.
pub const SYMBOL_CODE: i64 = 15;
pub const NOT_ITERABLE: u32 = 0x4c00_0805;
pub const THROWN_VALUE: u32 = 0x4c00_0806;
pub const STACK_LIMIT: u32 = 0x4c00_0807;
pub const MALFORMED: u32 = 0x4c00_0808;
/// An argument of the right kind outside the accepted range.
pub const DOMAIN: u32 = 0x4c00_0809;
/// A fiber is being closed. Raised by `Resumed` at the suspension point. Only
/// a finally-like handler may run for it: every other handler must leave it
/// pending and propagate it. The fiber then finishes normally.
pub const CANCELLED: u32 = 0x4c00_080a;
/// A yield or await outside a fiber that can suspend here.
pub const NOT_YIELDABLE: u32 = 0x4c00_080b;
/// Every promise of an `Any` combination was rejected.
pub const AGGREGATE: u32 = 0x4c00_080c;
/// An iterator has no further value. A class registered for this code is the
/// one a Next hook raises to finish.
pub const STOPPED: u32 = 0x4c00_080d;
/// Unpacking found a different number of values than the pattern requires.
pub const UNPACK_COUNT: u32 = 0x4c00_080e;
/// Refinements of MISSING for languages that name them apart: a map key or
/// sequence position, a field of a table, and a global or captured name.
pub const MISSING_KEY: u32 = 0x4c00_080f;
pub const MISSING_FIELD: u32 = 0x4c00_0810;
pub const MISSING_NAME: u32 = 0x4c00_0811;
/// A variable that was read before anything set it.
pub const UNSET_NAME: u32 = 0x4c00_0814;
/// A run that continued after errors the program already reported.
pub const REPORTED: u32 = 0x4c00_0812;
/// A table changed size while an iterator walked it.
pub const CHANGED: u32 = 0x4c00_0813;
/// A native failed in a way no other kind names.
pub const FAILED: u32 = 0x4c00_0815;
/// [`NATIVE`] bits from here up name a function of a native module (see
/// [`Intrinsic::BoundModule`]): the bits less this are its index among those the program made.
pub const BOUND_NATIVE: u32 = 0x4000_0000;

/// In the immediate of the `RunsNative` service: the library function. A bit for each of the kinds of tables that have it
/// as a method follows, by the number of the kind.
pub const RUNS_ID: u32 = 0xffff;
/// Function flags in a module image.
pub const VARARG: u32 = 1;
pub const GENERATOR_BODY: u32 = 2;
pub const ASYNC_BODY: u32 = 4;
/// In the bits of a library method looked up for a call: the call passes its [`RECEIVER`] first.
pub const NATIVE_METHOD: u64 = 1 << 32;
/// With [`NATIVE_METHOD`]: a method read as a value from what lists have. It makes lists, whatever sequence it is called on.
pub const LIST_METHOD: u64 = 1 << 33;
/// Entered with the receiver in register 0, counted as a parameter.
pub const METHOD_BODY: u32 = 8;
/// Flag in `c` of the `Call` service.
pub const RECEIVER: u32 = 1 << 9;
/// In a list call's `c`: some of the arguments are named.
pub const NAMED: u32 = 1;
/// [`Service::Call`] `c` bits 10 and up: the call site, an index plus one into the image's
/// callee table, or 0. Only modules with NAMES_CALLEES have sites.
pub const SITE_SHIFT: u32 = 10;
/// An async body resolves a promise whose jobs run from the host's queue.
/// Otherwise the call returns a task that the awaiting caller resumes.
pub const PROMISE_BODY: u32 = 16;
/// Named arguments that match no parameter name arrive as a map in the register
/// after the declared parameters (NIL when there are none), before anything else
/// uses that register. Otherwise such a name is a TYPE error.
pub const COLLECT_NAMED: u32 = 32;
/// The upvalue after the free variables is the tuple of positional defaults.
pub const DEFAULTS_UPVALUE: u32 = 64;
/// The upvalue after those is the map of named defaults.
pub const NAMED_DEFAULTS_UPVALUE: u32 = 128;
/// A frame of the function shows in the trace of an exception (with [`Rules::TRACE_FRAMES`]).
pub const TRACED: u32 = 256;
/// Parameters the caller did not supply and that have no default arrive as HOLE, and so do
/// parameters the caller skipped by naming later ones.
pub const MARKS_MISSING: u32 = 512;
/// The function reads the class whose construction called it ([`Service::NewTarget`]). Only
/// calls of such functions keep it in their frame.
pub const READS_NEW_TARGET: u32 = 1024;
/// A generator body that runs at its call up to its first yield, whose values nobody sees.
pub const PRIMED_BODY: u32 = 2048;
/// The function is only called: constructing it is an error, and unless it is a generator it has no
/// `prototype` of its own (with [`Rules::PROTOTYPE_FIELD`]).
pub const ONLY_CALLED: u32 = 4096;
/// A range of retained source follows the defaults in this function record.
pub const HAS_SOURCE: u32 = 8192;
/// Every flag a function record may carry.
pub const FUNCTION_FLAGS: u32 = HAS_SOURCE * 2 - 1;
/// [`Service::Throw`] `imm`: the value was thrown before and keeps the frames it recorded.
pub const THROW_KEEPS_FRAMES: u32 = 1;

/// [`Service::Arith`] immediate: low 8 bits select the operator, in the order
/// of `bytecode::ArithOp`, then And, Or, Xor, Shl, Shr, UShr. With CONSTANT
/// set, `c` is a module constant instead of a register.
pub const ARITH_AND: u32 = 7;
pub const ARITH_OR: u32 = 8;
pub const ARITH_XOR: u32 = 9;
pub const ARITH_SHL: u32 = 10;
pub const ARITH_SHR: u32 = 11;
pub const ARITH_USHR: u32 = 12;

impl Rules {
    /// Whether Iterate over a list or tuple yields its values. Keys and
    /// pairs are explicit modes. The language controls the default mode.
    pub(crate) const fn item_values(self, mode: u32) -> bool {
        mode == 0 || mode >= 3 && !self.has(Self::ITERATES_PAIRS)
    }

    /// Binary operations on numbers use wrapping 32-bit operands and return a double.
    pub(crate) const fn number_bits(self) -> bool {
        self.has(Self::COERCES_TO_NUMBER) || self.has(Self::UNSIGNED_BITS)
    }

    /// The narrow operators check the converted right operand before dispatch.
    pub(crate) const fn checks_bit_rhs(self) -> bool {
        self.has(Self::MATH_DOMAIN_ERRORS) || self.has(Self::CHECKED_INTEGERS)
    }

    /// The narrow operation shared by constant folding and the managed runtime.
    /// None leaves a domain error to the original instruction.
    pub(crate) fn bitwise_i32(self, op: u32, l: i32, r: i32) -> Option<i32> {
        if r < 0 && self.checks_bit_rhs() { return None; }
        let count = (r as u32) & 31;
        Some(match op {
            ARITH_AND => l & r,
            ARITH_OR => l | r,
            ARITH_XOR => l ^ r,
            ARITH_SHL => l.wrapping_shl(count),
            ARITH_SHR => l >> count,
            ARITH_USHR => ((l as u32) >> count) as i32,
            _ => return None,
        })
    }

    pub(crate) fn bitwise_number(self, op: u32, x: f64, y: f64) -> Option<f64> {
        use lumen_common::arithmetic::trunc_i32_wrapping;
        let result = self.bitwise_i32(op, trunc_i32_wrapping(x), trunc_i32_wrapping(y))?;
        Some(if op == ARITH_USHR || self.has(Self::UNSIGNED_BITS) { f64::from(result as u32) } else { f64::from(result) })
    }

    pub(crate) fn invert_number(self, x: f64) -> f64 {
        let result = !lumen_common::arithmetic::trunc_i32_wrapping(x);
        if self.has(Self::UNSIGNED_BITS) { f64::from(result as u32) } else { f64::from(result) }
    }
}

pub const CONSTANT: u32 = 1 << 8;
/// [`Service::Arith`] immediate flag: an assignment form. Adding to a list with ADD_LISTS
/// extends it in place with any iterable and returns the same list.
pub const IN_PLACE: u32 = 1 << 9;
/// A table label (the key label of `Intrinsic::TypeLabel`) with this bit set marks a list that is copied
/// when it is stored into, as a value-kind table is, and is not shared by identity.
pub const LABEL_COPIED: u32 = 1 << 31;
/// A flag of the immediate of `Accessor`: iteration and the functions that list keys skip the property.
pub const ACCESSOR_HIDDEN: u32 = 2;
/// An entry of the error section whose code has this bit names a message template
/// for the variant in the other bits. `{0}`, `{1}`, ... stand for the operands the
/// raising operation names. Without a template the error has its generic text.
pub const MESSAGE: u32 = 1 << 31;
/// Variants. Operands: the callee kind, then its spelling at the call site (the kind
/// again when the module has none, see NAMES_CALLEES).
pub const MSG_CALL: u32 = 1;
/// A call with a receiver whose method is not callable. Operands: the callee kind, the
/// method name, the receiver kind. A module without this template uses MSG_CALL's.
pub const MSG_CALL_METHOD: u32 = 16;
/// Operator name, then the operand kinds.
pub const MSG_ARITH: u32 = 2;
/// Operand kinds of different types, then the operator.
pub const MSG_COMPARE: u32 = 3;
/// The kind of two operands of the same type.
pub const MSG_COMPARE_SAME: u32 = 4;
/// Subject kind, then the key.
pub const MSG_INDEX: u32 = 5;
/// Subject kind, then the key.
pub const MSG_STORE: u32 = 6;
/// The kinds of the two operands.
pub const MSG_CONCAT: u32 = 7;
/// The operand kind.
pub const MSG_LENGTH: u32 = 8;
/// The operand kind of a unary minus.
pub const MSG_NEGATE: u32 = 9;
/// The name nothing is bound to.
pub const MSG_NAME: u32 = 10;
/// The kind of the object and the missing field.
pub const MSG_FIELD: u32 = 11;
/// The missing key, spelled like a literal.
pub const MSG_KEY: u32 = 12;
/// The position of a library argument, the kind it needs and the kind it got.
pub const MSG_ARGUMENT: u32 = 13;
/// A complete message text for the code, chosen by the library function.
pub const MSG_DETAIL: u32 = 14;
/// The position of a missing library argument, the kind it needs and the function.
pub const MSG_MISSING: u32 = 15;
/// Text that reads as no number, spelled like a literal.
pub const MSG_NOT_NUMBER: u32 = 24;
/// Text that reads as no integer in a radix: the text spelled like a literal, then the radix.
pub const MSG_NOT_INTEGER: u32 = 25;
/// Unpacking found too few values: what was expected (a count, or `at least` and a count), then the count given.
pub const MSG_UNPACK_SHORT: u32 = 26;
/// Unpacking found too many values: the count expected, then `, got N` for a list or tuple and nothing else.
pub const MSG_UNPACK_LONG: u32 = 27;
/// A position outside a sequence: the kind of the sequence.
pub const MSG_POSITION: u32 = 28;
/// A value that is not a number where one is required: the kind of the value.
pub const MSG_NUMBER_REQUIRED: u32 = 29;
/// An item deletion on a value without items: the kind of the value.
pub const MSG_DELETE: u32 = 30;
/// A deletion position outside a sequence: the kind of the sequence.
pub const MSG_DELETE_POSITION: u32 = 31;
/// CHANGED for a keyed table.
pub const MSG_CHANGED_KEYED: u32 = 32;
/// CHANGED for a table of unique values.
pub const MSG_CHANGED_UNIQUE: u32 = 33;
/// A field missing from a class table (FIELD_ROLES): the class name, then the field.
pub const MSG_CLASS_FIELD: u32 = 36;
/// Text added to something that is not text: the type name of the other operand.
pub const MSG_CONCAT_TEXT: u32 = 37;
/// A value that can change, used as a key (FROZEN_KEYS): its kind.
pub const MSG_UNHASHABLE: u32 = 38;
/// Parameters a call did not supply, which the caller cannot leave out. Operands: the callee name,
/// then the parameter names spelled as literals: one name (`_ONE`), two (`_TWO`), or the count,
/// all but the last joined by `, ` and the last one (`_MANY`).
pub const MSG_ARGS_MISSING_ONE: u32 = 40;
pub const MSG_ARGS_MISSING_TWO: u32 = 41;
pub const MSG_ARGS_MISSING_MANY: u32 = 42;
/// The same for parameters that can only be given by name.
pub const MSG_NAMED_MISSING_ONE: u32 = 43;
pub const MSG_NAMED_MISSING_TWO: u32 = 44;
pub const MSG_NAMED_MISSING_MANY: u32 = 45;
/// More positional arguments than a function takes. Operands: the callee name, the number of
/// parameters that take one, the number given. `_ONE` is for one parameter (operands: callee, given),
/// `_ONE_GIVEN` for one argument given to a function with another number of parameters (callee, parameters),
/// `_RANGE` for a function with optional parameters (callee, required, parameters, given).
pub const MSG_ARGS_TOO_MANY: u32 = 46;
pub const MSG_ARGS_TOO_MANY_ONE: u32 = 47;
pub const MSG_ARGS_TOO_MANY_ONE_GIVEN: u32 = 48;
pub const MSG_ARGS_TOO_MANY_RANGE: u32 = 49;
/// A name that no parameter takes. Operands: the callee name, the name spelled as a literal.
pub const MSG_NAME_UNKNOWN: u32 = 50;
/// A parameter given twice, by position and name. Operands as for [`MSG_NAME_UNKNOWN`].
pub const MSG_NAME_REPEATED: u32 = 51;
/// Reading, and assigning, a private member of something that is no instance of the class.
pub const MSG_PRIVATE_GET: u32 = 52;
pub const MSG_PRIVATE_SET: u32 = 53;
/// A variable that was read before anything set it. Operand: its name.
pub const MSG_UNSET: u32 = 54;
/// An integer result of a native function that a double may not hold exactly. Operand: the integer.
pub const MSG_INEXACT_INTEGER: u32 = 55;
/// An awaited value without the `Await` role. Operands: its kind.
pub const MSG_NOT_AWAITABLE: u32 = 56;
/// A value that cannot be iterated. Operand: its kind, with the value behind that of a number or bool.
pub const MSG_ITERATE: u32 = 57;
/// Constructing something that makes no instances. Operand: its kind.
pub const MSG_CONSTRUCT: u32 = 58;
/// A key looked for in a value that is no object. Operands: the key, the value.
pub const MSG_PRESENCE: u32 = 59;
/// NIL or NULL where an object is needed.
pub const MSG_NO_OBJECT: u32 = 60;
/// An impossible size (IMPOSSIBLE_SIZES_THROW). Operand: what has it.
pub const MSG_OVERSIZE: u32 = 61;
/// An item that is no entry of a map. Operand: the item.
pub const MSG_ENTRY: u32 = 62;
/// The arguments of a call given as something that is no object. Operand: its kind.
pub const MSG_ARGUMENT_LIST: u32 = 63;
/// Instances looked for of a value that is no object. Without this template nothing is an instance of it, and
/// likewise for the next two.
pub const MSG_CLASS_VALUE: u32 = 64;
/// Instances looked for of an object that makes none.
pub const MSG_CLASS_OBJECT: u32 = 65;
/// Instances looked for of a class that names no object as their prototype (PROTOTYPE_FIELD). Operand: what it names.
pub const MSG_CLASS_PROTOTYPE: u32 = 66;
/// What the `Next` role of an iterator answered, where that is no record (ITERATOR_RECORDS). Operand: the answer.
/// Without this template its fields are looked up like those of any other value.
pub const MSG_STEP: u32 = 68;
/// A division by zero, when it raises.
pub const MSG_ZERO_DIVISION: u32 = 69;
/// A call of a library function that only constructs.
pub const MSG_ONLY_CONSTRUCTS: u32 = 70;
/// What a new object is to inherit from is no object. Operand: what it is.
pub const MSG_PROTOTYPE: u32 = 67;
/// An object that gives no primitive (OBJECT_PRIMITIVES).
pub const MSG_NO_PRIMITIVE: u32 = 71;
/// A ToPrimitive role that cannot be called. Operands: its kind and the value.
pub const MSG_PRIMITIVE_ROLE: u32 = 72;
/// A symbol where a number or a text is needed. Operand: "number" or "string".
pub const MSG_SYMBOL_OPERAND: u32 = 73;
/// A big integer where a number is needed (DISTINCT_BIGINTS).
pub const MSG_BIG_OPERAND: u32 = 74;
/// A value that is no big integer and does not become one (DISTINCT_BIGINTS). Operand: the value.
pub const MSG_NOT_BIG: u32 = 75;
/// A number with a fraction, or without end, where a big integer is made of it. Operand: the number.
pub const MSG_BIG_FRACTION: u32 = 76;
/// [`Service::GetPrivate`] and [`Service::SetPrivate`] immediate flag: the class holds the member.
pub const SHARED_MEMBER: u32 = 1 << 31;
/// [`Service::SetRun`] immediate flag: the open pack continues the run.
pub const OPEN_PACK: u32 = 1 << 31;
/// [`Service::Check`] types.
pub const CHECK_TEXT: u32 = 1;
pub const CHECK_OBJECT: u32 = 2;
/// [`Service::SetSlot`] flag beside the slot: convert the value to what the field declares.
pub const SLOT_CONVERTS: u32 = 1 << 31;
/// [`Service::New`] flag beside the kind: nothing reads the registers of the items any more.
pub const TAKES_ITEMS: u32 = 1 << 31;
/// [`Service::New`] flag beside the kind, for an [`OBJECT`]: the register before the pairs holds its prototype.
pub const INHERITS: u32 = 1 << 30;
/// [`Service::New`] can have the number of the names of an [`OBJECT`] in the bits of the kind from here on, with 1
/// added: the pairs have exactly those names, in this order, and [`CallStack::literals`] may keep what it makes. A
/// [`LIST`] or [`TUPLE`] has the number of its kind and how many elements it gets or has room for.
pub const LITERAL_SHIFT: u32 = 8;
/// How many different ones get such a number.
pub const LITERALS: u32 = 2048;
/// The most fields a layout can have: a [`Direct`] counts them in 16 bits.
pub const MAX_FIELDS: usize = u16::MAX as usize;
/// [`Service::Compare`] immediate, after the order of `bytecode::CmpOp`.
pub const CMP_IDENTITY: u32 = 6;
/// Strict equality regardless of LOOSE_EQUALITY.
pub const CMP_STRICT: u32 = 7;

/// What a table represents. Services select ordering, mutability, key and
/// display behavior from this and [`Rules`].
pub const LIST: u32 = 0;
pub const MAP: u32 = 1;
pub const SET: u32 = 2;
/// Fixed length and immutable.
pub const TUPLE: u32 = 3;
/// Named fields, a prototype chain and identity.
pub const OBJECT: u32 = 4;
/// Like OBJECT, and callable to construct an instance.
pub const CLASS: u32 = 5;
/// Named or positional fields copied on assignment.
pub const VALUE: u32 = 6;

macro_rules! services {
    ($( $(#[$m:meta])* $kind:ident = $id:literal, $feature:literal, $name:ident, $bits:expr; )+) => {
        #[derive(Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
        #[repr(u32)]
        pub enum Service { $( $(#[$m])* $kind = $id, )+ }

        impl Service {
            pub const ALL: &'static [Self] = &[$(Self::$kind,)+];
            pub const fn symbol(self) -> &'static str {
                match self { $(Self::$kind => stringify!($name),)+ }
            }
            pub const fn feature(self) -> &'static str {
                match self { $(Self::$kind => $feature,)+ }
            }
            pub const fn effects(self) -> Effects {
                match self { $(Self::$kind => Effects($bits),)+ }
            }
        }
        // The runtime function must exist with the uniform signature.
        $(
            #[cfg(feature = $feature)]
            const _: crate::managed::dynamic::ServiceFn = crate::managed::dynamic::$name;
        )+
    };
}

const PURE: u16 = Effects::READ | Effects::WRITE;
const MAY_THROW: u16 = PURE | Effects::THROW;
const ANY: u16 = Effects::UNKNOWN.0;

impl Service {
    /// With a valid context and a verified frame these services always return OK.
    /// Dropping the old value can still invoke callbacks, so retain all effects.
    pub const fn always_ok(self) -> bool {
        matches!(self, Self::Copy | Self::Clear | Self::Load)
    }
}

services! {
    /// `R(a) = R(b)`, sharing references.
    Copy = 1, "aot-dynamic", lumen_d1_copy, PURE | Effects::DESTROY | Effects::CALLBACK;
    /// `R(a..=a+b) = NIL`.
    Clear = 2, "aot-dynamic", lumen_d1_clear, PURE | Effects::DESTROY | Effects::CALLBACK;
    /// `R(a) = K(imm)`.
    Load = 3, "aot-dynamic", lumen_d1_load, PURE | Effects::DESTROY | Effects::CALLBACK;
    /// `R(a) = R(b) op R(c)`, or `K(c)` with [`CONSTANT`] in `imm`.
    Arith = 4, "aot-dynamic", lumen_d1_arith, ANY;
    Neg = 5, "aot-dynamic", lumen_d1_neg, ANY;
    /// Bitwise complement.
    Invert = 6, "aot-dynamic", lumen_d1_invert, ANY;
    /// `R(a) = BOOL(truthy(R(b)) != (imm != 0))`.
    Test = 7, "aot-dynamic", lumen_d1_test, ANY;
    /// `R(a) = BOOL(R(b) op R(c))`, `imm` in `bytecode::CmpOp` order.
    Compare = 8, "aot-dynamic", lumen_d1_compare, ANY;
    /// `R(a) = BOOL(kind(R(b)) in imm != (c != 0))`, see `ir::Op::IsKind`.
    IsKind = 14, "aot-dynamic", lumen_d1_is_kind, PURE;
    /// `R(a) = BOOL(a call of R(b) runs the library function imm)`. With `c` set, `R(b)` was found on
    /// `R(c - 1)`: see `ir::Op::RunsNative`.
    RunsNative = 15, "aot-dynamic", lumen_d1_runs_native, PURE;
    /// `R(a) = length of R(b)`.
    Len = 9, "aot-dynamic", lumen_d1_len, ANY;
    /// `R(a) = R(b) .. R(b+1) .. ... .. R(c)`, formatted and joined once.
    /// With `imm = 1` the first operand dies here and its buffer may be taken on success.
    Concat = 10, "aot-dynamic", lumen_d1_concat, ANY;
    /// `R(a) = R(b)` converted to the tag `imm` (NUM, INT, BOOL, INT32,
    /// FLOAT32, or REF for text). `c` selects a saturating (1), wrapping (0)
    /// or checked (2) narrowing.
    Convert = 11, "aot-dynamic", lumen_d1_convert, ANY;
    /// `R(a) = R(b) + imm` as a signed integer, in the kind of number `R(b)` is. Other values are
    /// converted to a number first.
    Increment = 12, "aot-dynamic", lumen_d1_increment, ANY;

    /// `R(a) = R(b)[R(c)]`.
    GetIndex = 16, "aot-dynamic", lumen_d1_get_index, ANY;
    /// `R(b)[R(c)] = R(a)`.
    SetIndex = 17, "aot-dynamic", lumen_d1_set_index, ANY;
    /// `R(a) = R(b).K(imm)`.
    /// With bit 0 of `c` set the result is only called, with `R(b)` as its [`RECEIVER`]. The rest
    /// of `c`, when not zero, is the scratch register the service tells the site's cache in, see [`SITE`].
    GetField = 18, "aot-dynamic", lumen_d1_get_field, ANY;
    /// `R(a) = R(b).K(imm)`, a value that is only called, with `R(b)` as its [`RECEIVER`]. `c`,
    /// when not zero, is one more than the number of the call site, whose last lookup on the
    /// prototypes the service keeps, in the [`Method`] record of that number, as [`Service::Method`].
    GetCalled = 31, "aot-dynamic", lumen_d1_get_called, ANY;
    /// `R(a) = R(b).K(imm)` where fields go through roles. `c`, when not zero, is one more than the
    /// number of the site, whose last read of an own field the service keeps, in the [`Method`]
    /// record of that number, while the classes that read went through stay as they are.
    GetKept = 13, "aot-dynamic", lumen_d1_get_kept, ANY;
    /// `R(b).K(imm) = R(a)`. `c`, when not zero, is the scratch register for the site's cache.
    SetField = 19, "aot-dynamic", lumen_d1_set_field, ANY;
    /// `R(a+1) = R(b); R(a) = method R(b).K(imm)`.
    /// With FIELD_ROLES, `R(a+1)` is a hole when the method takes no receiver, and a call drops a first
    /// argument that is a hole. `c`, when not zero, is one more than the number of the call site,
    /// whose last lookup the service keeps, in the [`Method`] record of that number.
    Method = 20, "aot-dynamic", lumen_d1_method, ANY;
    GetGlobal = 21, "aot-dynamic", lumen_d1_get_global, ANY;
    /// `globals[K(imm)] = R(a)`.
    SetGlobal = 22, "aot-dynamic", lumen_d1_set_global, ANY;
    /// Remove `R(a)[R(b)]`. `R(c) = BOOL(existed)`.
    Delete = 23, "aot-dynamic", lumen_d1_delete, ANY;
    /// `R(a) = BOOL(R(b) in R(c))`, including the prototype chain for objects. With imm = 1, what
    /// `HasAttribute` gives for the object `R(c)` and the key `R(b)`.
    Contains = 24, "aot-dynamic", lumen_d1_contains, ANY;
    /// `R(a) = R(b)[R(c) : R(c+1) : R(c+2)]`. NIL selects the default.
    Slice = 25, "aot-dynamic", lumen_d1_slice, ANY;
    /// `R(a)[R(c) : R(c+1) : R(c+2)] = R(b)`.
    SetSlice = 26, "aot-dynamic", lumen_d1_set_slice, ANY;
    /// `R(a) =` the property K(imm) found after the prototype `R(c)`, bound to
    /// the receiver `R(b)`.
    GetSuper = 27, "aot-dynamic", lumen_d1_get_super, ANY;
    /// [`Service::GetSuper`] with the numbers of both registers in `b`, that of the receiver in the lower half and that
    /// of the prototype in the upper. `c` is one more than the number of the site. What all objects that have the parent
    /// of that prototype for theirs inherit is kept in the [`Method`] record of the site.
    GetSuperAt = 134, "aot-dynamic", lumen_d1_get_super_at, ANY;

    /// `R(a) =` the private member of `R(b)` that the class `R(c)` declares under the key K(imm).
    /// [`SHARED_MEMBER`] in `imm`: the class holds it.
    GetPrivate = 29, "aot-dynamic", lumen_d1_get_private, ANY;
    /// Store `R(a)` in the private member of `R(b)`. Operands as for `GetPrivate`.
    SetPrivate = 30, "aot-dynamic", lumen_d1_set_private, ANY;

    /// `R(a) =` a table of kind `imm` holding `c` registers from `b`. A map
    /// takes `c` key and value pairs. With `c` 0, `b` is how many elements, or entries of a
    /// map, to make room for. With [`TAKES_ITEMS`] in `imm`, for a list or an object, the registers are NIL after.
    /// See [`LITERAL_SHIFT`] and [`INHERITS`], too.
    New = 32, "aot-dynamic", lumen_d1_new, ANY;
    /// `R(a) =` an object of kind `imm` whose prototype is `R(b)`.
    NewObject = 33, "aot-dynamic", lumen_d1_new_object, ANY;
    /// Append `c` registers from `b`, then the open pack when `imm != 0`.
    Append = 34, "aot-dynamic", lumen_d1_append, ANY;
    /// Append every value of the iterable `R(b)` to `R(a)`, or merge a map. With `c` set, that is the scratch operand of the
    /// [`Service::Iterate`] that made the iterator in `R(b)`, which is at its end after.
    Extend = 35, "aot-dynamic", lumen_d1_extend, ANY;
    /// `R(a) =` the prototype of `R(b)`.
    GetPrototype = 36, "aot-dynamic", lumen_d1_get_prototype, ANY;
    /// Set the prototype of `R(a)` to `R(b)`.
    SetPrototype = 37, "aot-dynamic", lumen_d1_set_prototype, ANY;
    /// `R(a) =` a class named K(imm) with `c` bases from `b`.
    NewClass = 38, "aot-dynamic", lumen_d1_new_class, ANY;
    /// Define `R(a)[R(b)]` as an accessor calling `R(c)`. `imm`: 0 getter, 1 setter.
    Accessor = 39, "aot-dynamic", lumen_d1_accessor, ANY;
    /// Store `R(c)` as the own property `R(b)` of `R(a)`, without setters and prototypes. With `imm` 0
    /// the property is skipped by enumeration.
    /// The bits of `imm` from the second on are a scratch register with the site of a named field, as [`Service::SetField`]
    /// has it, or 0.
    Define = 28, "aot-dynamic", lumen_d1_define, ANY;
    /// `R(a) =` the field `K(imm)`, an [`OWN_NAME`], that `R(b)` itself has. Raises TYPE when it has none.
    /// `c` is as for [`Service::GetField`].
    GetOwn = 93, "aot-dynamic", lumen_d1_get_own, ANY;
    /// Replace the field `K(imm)`, an [`OWN_NAME`], that `R(b)` itself has with `R(a)`, also when the object is frozen.
    /// Raises TYPE when it has none. `c` is as for [`Service::SetField`].
    SetOwn = 94, "aot-dynamic", lumen_d1_set_own, ANY;
    /// Give `R(a)` the field `R(b)`, an [`OWN_NAME`], with the value `R(c)`. Raises TYPE when it has one or takes no
    /// more fields. `imm` is as for [`Service::Define`].
    AddOwn = 95, "aot-dynamic", lumen_d1_add_own, ANY;
    /// `R(a) = BOOL(R(b) is an instance of R(c))`, or of any class in a tuple.
    InstanceOf = 40, "aot-dynamic", lumen_d1_instance_of, ANY;
    /// `R(a) =` a copy of the value table `R(b)`. Other values are shared.
    CopyValue = 41, "aot-dynamic", lumen_d1_copy_value, ANY;
    /// `R(a) =` a list of `R(b)` elements, each a copy of `K(imm)`.
    NewFilled = 42, "aot-dynamic", lumen_d1_new_filled, ANY;
    /// Raw stores `R(a)[first + i] = R(b + i)` for `i < c`, with `first` in
    /// the low bits of `imm`. With [`OPEN_PACK`] in `imm` the open pack
    /// continues the run after the `c` registers. NIL values are skipped.
    SetRun = 43, "aot-dynamic", lumen_d1_set_run, ANY;
    /// `R(a) =` a table of kind `imm` with `R(b)` elements, each a copy of the
    /// value `R(c)` (a value table is copied, anything else shared).
    NewRepeated = 44, "aot-dynamic", lumen_d1_new_repeated, ANY;
    /// Record the source position of the running activation: line `a`, in the
    /// chunk named by the text constant `K(imm)`.
    Line = 45, "aot-dynamic", lumen_d1_line, PURE;

    /// `R(a) = cell(R(b))`.
    NewCell = 48, "aot-dynamic", lumen_d1_new_cell, ANY;
    /// `R(a) = *R(b)`. A HOLE throws MISSING unless `c` is 1.
    GetCell = 49, "aot-dynamic", lumen_d1_get_cell, MAY_THROW | Effects::DESTROY;
    /// `*R(a) = R(b)`.
    SetCell = 50, "aot-dynamic", lumen_d1_set_cell, ANY;
    /// `R(a) = U(b)`.
    GetUpvalue = 51, "aot-dynamic", lumen_d1_get_upvalue, ANY;
    /// `R(a) = *U(b)`.
    GetUpvalueCell = 52, "aot-dynamic", lumen_d1_get_upvalue_cell, ANY;
    /// `*U(b) = R(a)`.
    SetUpvalueCell = 53, "aot-dynamic", lumen_d1_set_upvalue_cell, ANY;
    /// `R(a) = S(b)`. A HOLE throws MISSING unless `c` is 1.
    GetStatic = 56, "aot-dynamic", lumen_d1_get_static, ANY;
    /// `S(b) = R(a)`.
    SetStatic = 57, "aot-dynamic", lumen_d1_set_static, ANY;
    /// `R(a) = closure(F(imm))`.
    Closure = 54, "aot-dynamic", lumen_d1_closure, ANY;
    /// Upvalue `b` of the closure `R(a)` is `R(c)` (`imm` 0) or `U(c)` (1).
    Capture = 55, "aot-dynamic", lumen_d1_capture, ANY;

    /// Instances of the class `R(a)` keep their fields in fixed slots, named by the list `K(imm)`
    /// in slot order, base class fields first. A last element that is a list tells what each field
    /// declares: NIL for any value, the tag of a number or bool, [`TEXT`], or the names of the fields
    /// of a class. A store converts to a number or bool and raises TYPE for anything else.
    UseLayout = 60, "aot-dynamic", lumen_d1_use_layout, ANY;
    /// Raise TYPE unless `R(a)` has the type `b`: [`CHECK_TEXT`], or [`CHECK_OBJECT`] for NIL or an
    /// instance of a class whose slots start with the names of the list `K(imm)`.
    Check = 61, "aot-dynamic", lumen_d1_check, ANY;
    /// `R(a) = R(b).K(imm)` where `c` is the slot of that name in the layout of `R(b)`.
    GetSlot = 62, "aot-dynamic", lumen_d1_get_slot, ANY;
    /// `R(b).K(imm) = R(a)` where `c` is the slot of that name in the layout of `R(b)`. With
    /// [`SLOT_CONVERTS`] in `c` the value may have another type than the field declares.
    SetSlot = 63, "aot-dynamic", lumen_d1_set_slot, ANY;

    /// Call `R(a)` with `b - 1` arguments from `a+1` and store `c - 1`
    /// results from `a`. `b == 0`: arguments run up to register `imm`, then
    /// the pack. `c == 0`: leave all results in the pack. With [`RECEIVER`] in
    /// `c`, `R(a-1)` is passed first to a function with [`METHOD_BODY`].
    Call = 64, "aot-dynamic", lumen_d1_call, ANY;
    /// [`Service::Call`] with `b - 1` arguments and one result wanted or none (`c` 1 or 2,
    /// with [`RECEIVER`]), through call site `imm - 1`: the site keeps the closure it called last
    /// and calls its body directly while it calls that closure again.
    CallSite = 74, "aot-dynamic", lumen_d1_call_site, ANY;
    /// Finish a call compiled code made directly through a [`Site`]: the callee's body returned
    /// status `imm`. Pops its activation and stores the result as [`Service::CallSite`] does.
    Leave = 75, "aot-dynamic", lumen_d1_leave, ANY;
    /// [`Service::CallSite`] where `R(a)` holds a [`NATIVE`]: the intrinsic runs at once, and the
    /// site learns nothing.
    CallNative = 76, "aot-dynamic", lumen_d1_call_native, ANY;
    /// Call `R(a)` with the arguments in the `b` registers from `a+1`, where those that `imm` has a bit for hold
    /// lists of them. `R(a)` receives the result. With [`RECEIVER`] in `c` as [`Service::Call`], and with [`NAMED`]
    /// the register behind the arguments holds a map from names to values.
    CallList = 65, "aot-dynamic", lumen_d1_call_list, ANY;
    /// Construct `R(a)` with arguments as [`Service::CallList`] has them into `R(a)`.
    ConstructList = 90, "aot-dynamic", lumen_d1_construct_list, ANY;
    /// Run the initializer that the class `R(a+1)` itself has under the name `K(c)` on the object `R(a)`, as a part of
    /// constructing the class `R(a+2)`, with arguments from `a+3` as [`Service::CallList`] has them. `R(a)` receives
    /// what it returned where that replaces the object, and `R(a+1)` whether it ran. Nothing happened where it did not.
    InitializeList = 92, "aot-dynamic", lumen_d1_initialize_list, ANY;
    /// `R(a)` = a new list of what iterating `R(b)` yields.
    Expand = 91, "aot-dynamic", lumen_d1_expand, ANY;
    /// Construct `R(a)` with `b - 1` arguments from `a+1` into `R(a)`.
    Construct = 66, "aot-dynamic", lumen_d1_construct, ANY;
    /// Begin [`Service::Construct`] for compiled code to finish: the instance replaces the class
    /// in `R(a)`, the activation of the class's initializer is pushed at the top of the stack with
    /// the instance in its register 0 and the arguments after it, and `R(c)` gets a nil word whose
    /// `bits` are the address of the initializer's body. Returns [`crate::aot_abi::UNSUPPORTED`],
    /// with nothing changed, when it does not begin so.
    ConstructEnter = 77, "aot-dynamic", lumen_d1_construct_enter, ANY;
    /// Finish a construction [`Service::ConstructEnter`] began, whose initializer's body returned
    /// status `imm`: pops its activation, and stores in `R(a)` what the body returned where that
    /// replaces the instance.
    ConstructLeave = 78, "aot-dynamic", lumen_d1_construct_leave, ANY;
    /// Begin to run the initializer that a class itself has under the name `K(imm)` on the object `R(a)`, with
    /// `b - 1` arguments from `a+1`, for compiled code to finish with [`Service::ConstructLeave`]. The low half of
    /// `c` is the register of that class, the high half that of the class being constructed. The activation is
    /// pushed as by [`Service::ConstructEnter`], and the address of the body is in [`CallStack::result`]. Returns
    /// [`crate::aot_abi::UNSUPPORTED`], with nothing changed, when it does not begin so.
    InitializeEnter = 89, "aot-dynamic", lumen_d1_initialize_enter, ANY;
    /// Return `b - 1` registers from `a`. `b == 0`: registers up to `imm`,
    /// then the pack. A body that returns one value may instead move it to its register 0 and
    /// return [`crate::aot_abi::RETURNED`]. The service does that itself, with that status, when
    /// the pack alone holds one value.
    Return = 67, "aot-dynamic", lumen_d1_return, ANY;
    /// `R(a..a+b-1)` = varargs, or leave them in the pack when `b == 0`.
    Varargs = 68, "aot-dynamic", lumen_d1_varargs, ANY;
    /// `R(a) =` a list (`imm` 0) or tuple (1) of the varargs.
    RestList = 69, "aot-dynamic", lumen_d1_rest_list, ANY;
    /// `R(a) =` the number of arguments the running call was given, receiver included.
    ArgCount = 70, "aot-dynamic", lumen_d1_arg_count, ANY;
    /// `R(a) =` the class whose construction called the running function, or NIL. Only functions
    /// with [`READS_NEW_TARGET`] have one.
    NewTarget = 73, "aot-dynamic", lumen_d1_new_target, ANY;
    /// `R(a) =` the running function.
    Running = 79, "aot-dynamic", lumen_d1_running, ANY;

    /// OK when `R(a)` is function `imm` of the module, neither bound nor with bound arguments.
    /// Any other status says no and leaves nothing pending.
    Runs = 71, "aot-dynamic", lumen_d1_runs, PURE;

    /// Raise [`UNSET_NAME`] for the variable `K(imm)`.
    Unset = 72, "aot-dynamic", lumen_d1_unset, ANY;

    /// Numeric `for` prologue on limit, step and index at `a`.
    /// `R(b) = BOOL(runs)`.
    ForPrep = 80, "aot-dynamic", lumen_d1_for_prep, ANY;
    /// Advance the index. `R(b) = BOOL(continues)`.
    ForLoop = 81, "aot-dynamic", lumen_d1_for_loop, ANY;
    /// `R(a) =` an iterator over `R(b)`. `imm` is 0 values, 1 keys, 2 pairs or
    /// 3 the language default. With `c` set, a new range of integers goes to the registers
    /// from `c - 1` as its next value, end and step, and leaves a hole in `R(a)`.
    /// The same scratch space can opt into [`FRAME_ITEMS`] for a private cursor.
    Iterate = 82, "aot-dynamic", lumen_d1_iterate, ANY;
    /// `R(a) =` next value of the iterator `R(b)`. `R(c) = BOOL(has value)`.
    /// `imm` is the Iterate scratch operand for [`FRAME_ITEMS`], otherwise ignored.
    Next = 83, "aot-dynamic", lumen_d1_next, ANY;
    /// Generic `for` over generator, state and control at `a`: normalize them.
    ForInPrep = 84, "aot-dynamic", lumen_d1_for_in_prep, ANY;
    /// `R(a+3..a+3+b) =` the next values. `R(a+3)` is NIL when finished.
    ForInNext = 85, "aot-dynamic", lumen_d1_for_in_next, ANY;
    /// Spread the iterable `R(b)` into `c` registers from `a`. `imm` is 0 to
    /// pad with NIL, 1 to require an exact count, or 2 + n to collect a list
    /// in register `a + n` that takes every value the others do not.
    Unpack = 86, "aot-dynamic", lumen_d1_unpack, ANY;
    /// Close an unfinished iterator `R(a)`. With `imm` 1, `R(b)` receives what closing returned
    /// (a promise for an asynchronous generator) and `R(c)` whether anything was called.
    CloseIterator = 87, "aot-dynamic", lumen_d1_close_iterator, ANY;
    /// [`Service::Next`] for a value that is only taken apart. A step that makes a pair does not build it:
    /// its parts go to the [`PAIR_WORDS`] behind the scratch words of the iterator and `R(a)` is a HOLE,
    /// which no other value of an iterator is.
    NextPair = 88, "aot-dynamic", lumen_d1_next_pair, ANY;

    /// Raise `R(a)`. Always returns EXCEPTION or an uncatchable status. `imm`: [`THROW_KEEPS_FRAMES`].
    Throw = 96, "aot-dynamic", lumen_d1_throw, ANY;
    /// Take the pending exception into `R(a)`. Runtime errors become an object
    /// of the class registered for the code in `message` and `code` fields.
    /// With `b` set, CANCELLED stays pending and EXCEPTION is returned.
    Catch = 97, "aot-dynamic", lumen_d1_catch, ANY;
    /// Raise the runtime error `imm`.
    Fail = 98, "aot-dynamic", lumen_d1_fail, MAY_THROW;

    /// Call the intrinsic `imm` with `c` arguments from `b` into `R(a)`.
    Intrinsic = 112, "aot-dynamic", lumen_d1_intrinsic, ANY;
    /// `R(a) =` text of `R(b)`. `imm` 0 display, 1 quoted representation.
    /// `c != 0` names a register with a format specification.
    Format = 113, "aot-dynamic", lumen_d1_format, ANY;

    /// Park this activation with `b - 1` values from `a` (`b == 0`: up to
    /// `c`, then the pack). Returns SUSPENDED. `imm` is the continuation pc.
    /// The body then delivers the resume values with [`Service::Resumed`].
    Yield = 128, "aot-fiber", lumen_d1_yield, ANY;
    /// Store `b - 1` resume values from `a`, or leave the pack (`b == 0`).
    /// Returns EXCEPTION when the host resumed with an error.
    Resumed = 129, "aot-fiber", lumen_d1_resumed, ANY;
    /// Await `R(b)`. `R(a)` receives an immediate result with OK. Otherwise
    /// park, and continue at `imm` with one resume value for `R(a)`.
    Await = 130, "aot-fiber", lumen_d1_await, ANY;
    /// Delegate to the iterator `R(b)` until it finishes. Parks like Yield.
    /// `R(a)` receives the delegate's result.
    Delegate = 131, "aot-fiber", lumen_d1_delegate, ANY;
    /// `R(a) =` the iterator of `R(b)` for asynchronous iteration: an asynchronous generator, the
    /// result of the `IterateAsync` hook, or else the ordinary iterator.
    IterateAsync = 132, "aot-fiber", lumen_d1_iterate_async, ANY;
    /// One step of the iterator `R(b)` for asynchronous iteration, in two phases. With `imm` 0
    /// `R(a)` receives what the body awaits and `R(c)` how to read it: BOOL false when the iterator
    /// is finished, else 1 for a value, 2 for a `(value, done)` tuple. With `imm` 1 `R(a)` holds
    /// the awaited result, read as `R(c)` says, and receives the value, and `R(c)` BOOL whether
    /// there was one.
    NextAsync = 133, "aot-fiber", lumen_d1_next_async, ANY;
}

/// First-class library functions. A frontend maps its own names to these in
/// the module image, so no name table of any language is linked into the target.
/// Arguments follow the receiver when there is one.
macro_rules! intrinsics {
    ($( $(#[$m:meta])* $name:ident = $id:literal; )+) => {
        #[derive(Copy, Clone, PartialEq, Eq, Debug)]
        #[repr(u32)]
        pub enum Intrinsic { $( $(#[$m])* $name = $id, )+ }
        // Generate the cases from the ABI itself. The constant guards remove
        // unused instantiations before code generation, even for sparse IDs.
        #[cfg(feature = "aot-specialize")]
        macro_rules! dispatch_selected {
            ($ctx:expr, $op:expr, $args:expr, $method:ident, $owned:expr) => {
                match $op {
                    $(Intrinsic::$name if const { SELECTED[$id] && Intrinsic::$name.takes_list() == $owned } =>
                        $ctx.$method::<$id>($args),)+
                    _ => $ctx.raise(UNSUPPORTED),
                }
            };
        }
        #[cfg(feature = "aot-specialize")]
        pub(crate) use dispatch_selected;

        impl Intrinsic {
            pub const ALL: &'static [Self] = &[$(Self::$name,)+];
            pub const fn from_id(id: u32) -> Option<Self> {
                match id { $( $id => Some(Self::$name), )+ _ => None }
            }
            /// The one that has this name here.
            pub fn from_name(name: &str) -> Option<Self> {
                const NAMES: &[&str] = &[$(stringify!($name),)+];
                NAMES.iter().position(|n| *n == name).map(|at| Self::ALL[at])
            }
            /// The function that does with a list what this one does with a text, where a method of either can have the
            /// same name in a language. Any other one for itself.
            pub fn for_lists(self) -> Self {
                match self {
                    Self::TextFind => Self::ListIndexOf,
                    Self::TextFindLast => Self::ListLastIndexOf,
                    Self::TextContains => Self::ListContains,
                    Self::TextSlice => Self::ListSlice,
                    Self::TextConcat => Self::ListConcat,
                    Self::TextAt => Self::ListAt,
                    id => id,
                }
            }
        }
    };
}

intrinsics! {
    /// Display every argument separated by a space, then a newline, on channel 0.
    Print = 1;
    /// As Print with tabs.
    PrintTabs = 2;
    /// Write every argument without separators or newline.
    Write = 3;
    /// Print to channel 1.
    PrintError = 4;
    /// Throw the second argument (or a default message) unless the first is truthy.
    Assert = 5;
    ToText = 6;
    ToRepresentation = 7;
    ToNumber = 8;
    /// ToNumber of argument 0. Further arguments, which a call of it for each element gives, are ignored.
    NumberOf = 699;
    ToInteger = 9;
    ToBool = 10;
    /// Type name from the module's kind names.
    TypeName = 11;
    Length = 12;
    Throw = 13;
    /// Call argument 0 with the rest. Returns true and results, or false and the error.
    ProtectedCall = 14;
    /// ProtectedCall with a handler as argument 1.
    ProtectedCallWith = 15;
    /// argument 0 `.call(this, ...)`.
    CallWithReceiver = 16;
    /// argument 0 `.apply(this, list)`.
    ApplyWithReceiver = 17;
    /// `(function, receiver, list, class)`: argument 0 `.apply(receiver, list)` as part of the construction of `class`,
    /// which `NewTarget` gives in the function. The result is what replaces the object: nil when that gives no object.
    ConstructorCall = 697;
    /// argument 0 `.bind(this, ...)`.
    Bind = 18;
    /// Convert a value to a property key: text and numbers stay, everything else is displayed.
    ToKey = 23;
    /// Call argument 0 with the rest and return its first result.
    Invoke = 19;
    /// Display every argument without separators, then a newline, on channel 0.
    PrintJoined = 20;
    /// Display a VALUE table as its field values in a parenthesized, comma separated list.
    ComponentsText = 21;
    /// An integer naming the representation of argument 0: its tag for a
    /// scalar, and 16 plus its `ON_*` receiver kind for a reference.
    TypeCode = 22;
    /// Call argument 0 with the elements of the list in argument 1, return the first result.
    InvokeList = 516;
    /// The name of the function in argument 0, following bound wrappers: text, or nil when it has none.
    FunctionName = 517;
    /// The retained text of this function, or NIL when unavailable.
    FunctionSource = 695;
    /// How many arguments the function in argument 0 takes after its bound ones (a receiver counts as bound).
    FunctionArity = 518;
    /// How many arguments a caller must give the function in argument 0 after its bound ones. A receiver never counts.
    FunctionRequired = 696;
    /// Record that the run failed. The host entry reports REPORTED when it returns.
    RecordFailure = 512;
    /// `(function, values...)`: the function with `values` bound after the arguments of each call.
    BindTrailing = 515;
    /// `(list)`: the list with every integer element replaced by the double of the same value.
    ListCoerceNumbers = 519;
    /// `(table, key, value, key mode, value mode)`: label the table with the element type codes of its keys and values (a list has values only), convert the elements of a list as the value mode says (1 integers to doubles, 2 symbols to text, 3 text to symbols), and return the table. A sixth argument is the class of object elements (of the values of a map).
    TypeLabel = 520;
    /// `(table)`: the label of the keys, 0 when unlabelled.
    TypeLabelKey = 521;
    /// `(table)`: the label of the values, 0 when unlabelled.
    TypeLabelValue = 522;
    /// `(value, model)`: `value` as a number of the kind of `model` (an integer truncates, a double widens), or unchanged when either is no number.
    SameNumberKind = 523;
    /// `(value)`: whether the value is a list, map or object table, shared by identity, not a value-kind table.
    IsShared = 524;
    /// `(table)`: whether the table carries a type label.
    IsLabelled = 525;
    /// `(list, source)`: replace the elements of `list` with those of `source`; the label is kept.
    ListAssign = 526;
    /// `(list)`: the list with every double element replaced by its truncation to an integer.
    ListTruncateNumbers = 527;
    /// `(text, names, lenient)`: the components `[red, green, blue, alpha]`, each 0 to 1, of a color named in the map `names` (spelled in lowercase without spaces, `_` or `-`) or written as a hexadecimal code; NIL when it is neither, or an empty list when `lenient` is true.
    ParseHexColor = 528;
    /// `(table)`: the class the elements of a labelled list or map are labelled with, or NIL.
    TypeLabelClass = 529;
    /// `(value)`: the value as source text with nested lists and maps spread as a literal does: lists on one line, maps one entry a line.
    VariantText = 514;
    /// `(object, name, arguments...)`: call the method of that name, bound to the object.
    CallMethod = 513;
    /// `(separator, end, ...values)`: display the values joined by the separator, then the
    /// end text, on channel 0. NIL selects a space and a newline.
    PrintWith = 31;
    /// Seconds from the host clock's monotonic source, or 0 without a clock.
    ClockMonotonic = 24;
    /// Whole seconds since 1970-01-01 UTC, or 0 without a clock. With a table of `year`, `month`,
    /// `day` and optional `hour`, `min`, `sec` fields: the seconds of that UTC date.
    ClockWall = 25;
    /// Seconds since 1970-01-01 UTC with their fraction, or 0 without a clock.
    ClockEpoch = 28;
    /// `(format, seconds)`: for the format `*t` or `!*t`, a table of `year`, `month`, `day`, `hour`,
    /// `min`, `sec`, `wday` (1 is Sunday), `yday` and `isdst` of the UTC time. Other formats are C `strftime` conversions in UTC; a negative or out of range time gives NIL.
    DateParts = 26;
    /// `(a, b)`: the whole seconds `a - b`.
    DateDifference = 27;

    Floor = 32; Ceil = 33; Round = 34; RoundEven = 35; Truncate = 36; Sqrt = 37; Abs = 38;
    Min = 39; Max = 40; Sin = 41; Cos = 42; Tan = 43; Asin = 44; Acos = 45; Atan = 46; Atan2 = 47;
    Exp = 48; Log = 49; Log2 = 50; Log10 = 51; Pow = 52; Hypot = 53; Sign = 54; Fmod = 55;
    IsNan = 56; IsFinite = 57; IsInteger = 58; DivMod = 59; Cbrt = 60; Sinh = 61; Cosh = 62; Tanh = 63;
    Modf = 64; Frexp = 65; Ldexp = 66; Clamp = 67; Lerp = 68;
    /// Round half away from zero.
    RoundAway = 69;
    Degrees = 70; Radians = 71;
    /// Next pseudo random number: none: a double in [0, 1); `(n)`: an integer in 1..=n;
    /// `(low, high)`: an integer in low..=high.
    /// `(description)`: a text key no other value equals, made new on every call. It starts with
    /// NUL, so enumeration skips it.
    UniqueKey = 567;
    /// True for an integer whose magnitude is below 2^53.
    IsSafeInteger = 568;
    /// `(symbol)`: the description a symbol was made with, or NIL for none.
    SymbolDescription = 569;
    /// `(object)`: the own keys of an object that are symbols, also those that enumeration skips.
    SymbolKeys = 570;
    /// `(object)`: the own keys of an object that are no symbols, also those that enumeration skips.
    OwnKeys = 698;
    /// `(text, ...)`: the text followed by the display of every other argument.
    TextConcat = 571;
    /// `(base, exponent, modulus)`: `base ** exponent` modulo `modulus` with the sign of the modulus.
    /// A negative exponent or a zero modulus raises DOMAIN.
    ModPow = 575;
    /// `(n)`: the integer square root, rounded down. A negative value raises DOMAIN.
    IntegerSqrt = 576;
    /// `(a, b)`: the greatest common divisor, never negative.
    Gcd = 577;
    /// `(n)`: how many bits the magnitude of an integer takes.
    BitLength = 578;
    /// `(text, radix)`: the integer written in the radix (2 to 36, optional sign), or NIL when malformed.
    IntegerParse = 579;
    /// `(n, radix)`: the digits of an integer in the radix (2 to 36), with a leading `-` when negative.
    IntegerFormat = 580;
    /// `(x)`: the integer part of a finite number, exactly. NaN and infinities raise DOMAIN.
    IntegerFromFloat = 581;
    /// `(x)`: the arbitrary-precision integer of text (decimal, or `0x`, `0o`, `0b` prefixed; blank is 0),
    /// of an integral number, of a boolean, or of a big integer. A fraction or an infinity raises DOMAIN
    /// and malformed text raises MALFORMED.
    ToBig = 582;
    /// `(bits, n)`: `n` wrapped to a signed integer of that many bits.
    BigAsIntN = 583;
    /// `(bits, n)`: `n` wrapped to an unsigned integer of that many bits.
    BigAsUintN = 584;
    RandomNext = 72;
    RandomSeed = 73;
    /// True for a positive or negative infinity.
    IsInfinite = 74;
    /// `(x)`: the whole part, then the fraction, both with the sign of `x`.
    SplitWhole = 78;
    /// `(x, from_low, from_high, to_low, to_high)`: x moved linearly between two ranges.
    Remap = 75;

    TextUnitAt = 96; TextAt = 97; TextFromUnits = 98; TextSlice = 99; TextFind = 100; TextFindLast = 101;
    TextContains = 102; TextStartsWith = 103; TextEndsWith = 104; TextSplit = 105; TextSplitWhitespace = 106;
    TextJoin = 107; TextReplace = 108; TextReplaceFirst = 109; TextUpper = 110; TextLower = 111;
    TextTrim = 112; TextTrimStart = 113; TextTrimEnd = 114; TextRepeat = 115; TextPadStart = 116;
    TextPadEnd = 117; TextReverse = 118; TextCompare = 119; TextCount = 120; TextIsDigit = 121;
    TextIsAlpha = 122; TextIsSpace = 123; TextIsUpper = 124; TextIsLower = 125; TextCodePointAt = 126;
    TextInsert = 127; TextRemove = 128; TextSubstring = 129; TextCapitalize = 130; TextSplitLines = 131;
    /// Positional `{}` and `{0:spec}` template.
    TextFormatBraces = 132;
    /// printf-style template.
    TextFormatPercent = 133;
    /// `ParseInteger(text, radix, prefix, fallback)` and `ParseNumber(text, fallback)`: the
    /// optional fallback is the result for text that does not parse, instead of the
    /// module's missing-number outcome.
    ///
    /// `NumberToFixed(number, digits)` takes up to 100 digits. More are a DOMAIN error, like none at all for
    /// `NumberToPrecision`, which looks at a number without digits first, as `NumberToExponential` does.
    NumberToFixed = 134; NumberToRadix = 135; ParseInteger = 136; ParseNumber = 137;
    TextTrimPrefix = 138; TextTrimSuffix = 139; TextCenter = 140; TextPartition = 141;
    /// Pattern search `(text, pattern, start, plain)`: the first and last unit
    /// of the match, then its captures. Nothing when there is no match.
    TextPatternFind = 142;
    /// `(text, pattern, start)`: the captures of the first match, or the whole match.
    TextPatternMatch = 143;
    /// `(text, pattern)`: an iterator over the matches, yielding their captures.
    TextPatternIterate = 144;
    /// `(text, pattern, replacement, limit)`: the replaced text and the match count.
    /// The replacement is text, a table or a function.
    TextPatternReplace = 145;
    /// `(text, first, last)`: the units from `first` through `last`, both
    /// inclusive, a negative position counting from the end and out of range
    /// positions clamped. A missing `last` is the final unit.
    TextSliceInclusive = 146;
    /// `(number, digits)`: exponential form with `digits` fraction digits, or the shortest
    /// digits without the argument.
    NumberToExponential = 147;
    /// `(number, digits)`: `digits` significant digits, in exponential form when the exponent requires it.
    NumberToPrecision = 148;
    /// `(text)`: the same characters as a symbol, which equals the text but is its own kind of value.
    ToSymbol = 150;
    /// `(table)`: the name of the class the elements of a labelled list or map are labelled with, or empty text.
    TypeLabelClassName = 151;
    /// `(text, start, end)`: the units between two positions, in either order, each clamped to
    /// the text; a missing end is the length and a missing start is 0.
    TextBetween = 158;
    /// `(text, position)`: the unit at `position` as text, or empty text outside the text.
    TextCharAt = 159;
    /// `(a, b)`: the difference of the first differing units, or the difference of the lengths
    /// in units when one text is a prefix of the other.
    TextDifference = 154;
    /// `(value)`: what adding the value to a text adds to that: a text or a number itself, and of anything else a
    /// text. Runs and raises what the addition does. Needs [`Rules::ADD_FORMATS`].
    TextAddend = 155;

    ListPush = 160; ListPop = 161; ListShift = 162; ListUnshift = 163; ListInsert = 164; ListRemoveAt = 165;
    ListRemoveValue = 166; ListIndexOf = 167; ListLastIndexOf = 168;
    /// `(list, value, from)`: whether an element at or after position `from` is the same as the value,
    /// a NaN matching a NaN.
    ListContains = 169;
    ListReverse = 170;
    ListSort = 171; ListSorted = 172; ListSlice = 173; ListSplice = 174; ListConcat = 175; ListFill = 176;
    ListClear = 177; ListCopy = 178; ListResize = 179; ListMap = 180; ListFilter = 181; ListReduce = 182;
    ListForEach = 183; ListFind = 184; ListFindIndex = 185; ListSome = 186; ListEvery = 187; ListFlat = 188;
    ListCount = 189; ListSum = 190; ListAverage = 191; ListFrom = 192; ListFlatMap = 193; ListReduceRight = 194;
    ListFirst = 195; ListLast = 196; ListReversed = 197; ListExtend = 198; ListOf = 199; ListPack = 200;
    /// Leaves its values in the result pack.
    ListUnpack = 201;
    /// `(from, first, last, to, into)`: copy elements `first..=last` to position `to`.
    ListMove = 202;
    /// `(count, value)`: a list of `count` copies of `value`.
    ListCreate = 203;
    /// A list of the arguments, or with one number argument a list of that many holes.
    ListConstruct = 204;
    /// `(list, index)`: the element at `index`, a negative index counting from the end, or NIL
    /// outside the list.
    ListAt = 210;
    /// `(list, function)`: as `ListFind` and `ListFindIndex`, from the end.
    ListFindLast = 211;
    ListFindLastIndex = 212;
    /// `(list)`: the positions, and the position and element pairs, of the list as lists.
    ListKeys = 213;
    ListEntries = 214;
    /// `(list)`: the elements of the list, however the program iterates it.
    ListValues = 217;
    /// `(list, target, start, end)`: copy the elements from `start` up to `end` onto `target`, in place.
    ListCopyWithin = 215;
    /// `(list, index, value)`: a copy with one element replaced; a negative index counts from the end.
    ListWith = 216;
    /// `(list, start, count, items...)`: a copy with `count` elements from `start` replaced by the items.
    ListToSpliced = 703;
    /// `(text)`: true when the text holds no lone surrogate.
    /// `(code points...)`: the text of those code points; one beyond U+10FFFF raises BOUNDS.
    TextFromCodePoints = 713;
    /// `(text, form)`: the text in the normalization form named `NFC`, `NFD`, `NFKC` or `NFKD`; BOUNDS for another name.
    TextNormalizeForm = 714;
    RegexGlobal = 706;
    RegexIgnoreCase = 707;
    RegexMultiline = 708;
    RegexSticky = 709;
    RegexUnicode = 710;
    RegexDotAll = 711;
    /// `(regex)`: whether the expression has the flag of that name.
    RegexHasIndices = 712;
    TextIsWellFormed = 704;
    /// `(text)`: the text with each lone surrogate replaced by U+FFFD.
    TextToWellFormed = 705;

    MapGet = 224; MapSet = 225; MapHas = 226; MapDelete = 227; MapClear = 228; MapSize = 229; MapKeys = 230;
    MapValues = 231; MapEntries = 232; MapForEach = 233; MapGetOr = 234; MapPop = 235; MapUpdate = 236;
    MapCopy = 237; MapSetDefault = 238; MapFrom = 239; SetAdd = 240; SetFrom = 241; SetUnion = 242;
    SetIntersection = 243; SetDifference = 244; SetSymmetricDifference = 245; SetIsSubset = 246;
    MapTryGet = 247;
    /// `(set, other)`: whether the set has everything that `other` has.
    SetIsSuperset = 252;
    /// `(set, other)`: whether the two have nothing in common.
    SetIsDisjoint = 253;
    /// `(map, function)`: call `function(key, value)` for each entry and return the first result that is not NIL.
    MapVisit = 248;
    /// `(map, function)`: as MapVisit over the positions 1 up to the border, with the element.
    MapVisitSequence = 249;
    /// The largest positive integer key of the map, 0 when it has none.
    MapMaxIndex = 250;
    /// `(iterable)`: a set of the elements that rejects writes, as `SetFrom` builds one.
    FrozenSetFrom = 251;

    Range = 256; Enumerate = 257; Zip = 258; Map = 259; Filter = 260; Reversed = 261; Sorted = 262; Any = 263;
    All = 264; Sum = 265; NextEntry = 266; Pairs = 267; IndexedPairs = 268; ToTuple = 269; Iterator = 270;
    Next = 271;
    /// `(table, index)`: the next positional index and element, or nothing.
    IndexStep = 272;

    GetMetatable = 288; SetMetatable = 289; RawGet = 290; RawSet = 291; RawEqual = 292; RawLength = 293;
    Freeze = 294; IsFrozen = 295; ObjectKeys = 296; ObjectValues = 297; ObjectEntries = 298; ObjectAssign = 299;
    ObjectCreate = 300; HasOwn = 301; IsList = 302; IsInstance = 303; IsSubclass = 304; IsCallable = 305;
    GetAttribute = 306; SetAttribute = 307; HasAttribute = 308; DeleteAttribute = 309; Identity = 310; Hash = 311;
    Select = 312;
    /// Run a collection. With the text `count` as argument 0, the live heap in
    /// kilobytes. Otherwise 0.
    Collect = 313;
    /// `(object)`: enumerable keys along the prototype chain, shadowed even by hidden own keys.
    /// With a second argument, take the union of visible keys instead, skipping prototypes
    /// that have the supplied non-nil marker. A program only reads the list: others can have it, too.
    AllKeys = 314;
    /// `(class, list)`: construct `class` with the elements of `list` as arguments.
    ConstructList = 317;
    /// The table that holds the global variables.
    Globals = 315;
    /// Always raises the unsupported-operation error when called.
    Unavailable = 316;
    /// `(share)`: an empty object. A true `share` gives it its own empty prototype, an object `share` reuses that object's prototype.
    NewProxy = 318;
    /// The live heap in kilobytes.
    HeapKilobytes = 319;
    /// `(class)`: the name the class was made with, or NIL.
    ClassName = 610;
    /// `(class)`: a list of the class followed by its ancestors in resolution order.
    ClassChain = 611;
    /// (target, source, excluded keys...): define the own enumerable properties
    /// that remain on target as data. Unlike assignment, never call a target setter.
    CopyProperties = 612;
    /// (target, key, descriptor): define an own data or accessor property
    /// without going through a setter inherited from the prototype.
    DefineProperty = 613;
    /// `(object, key, cell)`: the element `key` of `object` and the captured variable in `cell` are one
    /// from here on, until the element is removed or defined again.
    ShareElement = 614;
    /// `(cell, receiver, value)`: what storing into such an element runs.
    ShareStore = 615;
    /// `(name)`: whether there is a global variable of that name.
    HasGlobal = 616;
    /// `(object, key)`: the plain entry of the object itself. Raises TYPE when it has none.
    GetOwn = 617;
    /// `(object, key, value)`: replaces the plain entry of the object itself, also when it is frozen.
    /// Raises TYPE when it has none.
    SetOwn = 618;
    /// `(object, key, value)`: gives the object an entry of its own that enumeration skips. Raises TYPE
    /// when it has one already or takes no more fields.
    AddOwn = 619;
    /// `(text)`: a new [`OWN_NAME`], different from all others, that has the text in it.
    OwnName = 912;
    /// `(value[, prototype])`: the object that a value stands for where only an object will do.
    /// A wrapper around text presents its units and length as fixed own properties.
    /// Raises TYPE for nil and null.
    ToObject = 620;
    /// `([value])`: the same, but a new object without fields for nil and null.
    ObjectOf = 913;
    /// `(error)`: whether what a handler received is no error but the end of a suspended function that
    /// is being closed.
    IsClosing = 621;
    /// `(object, key, receiver)`: the field of `object`, whose getter works on `receiver`. What
    /// [`crate::ir::Op::GetParent`] does for a parent that was looked up before, with [`crate::ir::Op::GetPrototype`].
    GetFieldFor = 622;
    /// `(function, key)`: the function, which gets the name that `key` spells unless it has one.
    NameFunction = 623;
    /// `(name, function)`: give the global `name` the function a declaration made. A function the host
    /// gave out for it before the program ran becomes the same as this one.
    DeclareFunction = 624;
    /// `(object, key)`: what the object itself has under `key`, without running a getter: a list of
    /// whether enumeration sees it and its value, or of that, its getter and its setter.
    /// A non-configurable accessor adds a fourth element, false. Fixed data adds false for
    /// writable and false for configurable (a setter can never be false). NIL for an absent key.
    OwnEntry = 625;
    /// `(object, name)`: the field by the default procedure of FIELD_ROLES (members found on
    /// prototypes apply, `FieldRead` and the missing-field hook do not). Raises MISSING_FIELD.
    FieldGet = 660;
    /// `(object, name, value)`: the default assignment: a `MemberWrite` member of a prototype takes it,
    /// else the object's own entry is written. `FieldWrite` does not run.
    FieldSet = 661;
    /// `(object, name)`: the default deletion. True when something was removed.
    FieldDelete = 662;
    /// `(object, name)`: a deletion through `FieldErase` when a prototype has one, else `FieldDelete`.
    FieldRemove = 663;
    /// `(object, name)`: removes the object's own entry only. True when there was one.
    RawRemove = 664;
    /// `(name, bases, metaclass)`: a class table whose resolution order follows the list `bases`. The
    /// metaclass is NIL or a class table. A conflicting order raises TYPE.
    ClassCreate = 665;
    /// `(class)`: the metaclass link of a class, or NIL.
    ClassMeta = 666;
    /// `(class)` or `(class, flags)`: the flags of a class table, which the program defines. Bit 0 closes
    /// its instances to new fields.
    ClassFlags = 667;
    /// `(class, name)`: renames the class.
    SetClassName = 668;
    /// `(cell, value)`: stores into a captured variable.
    CellSet = 669;
    /// `(class, arguments...)`: constructs an instance of the class without asking its metaclass.
    Instantiate = 670;
    /// `(class)`: a new object that inherits from the class. Closed to new fields when the class is.
    Allocate = 671;
    /// `(home, receiver, name)`: the attribute `name` found after `home` in the resolution order of
    /// the receiver, as `GetSuper` finds it.
    SuperGet = 672;
    /// `(object)`: the flags of an object table; bit 0 closes it to new fields.
    ObjectFlags = 673;
    /// Takes anything and returns nothing. The role of a constructor that has no work to do.
    Ignore = 674;
    /// `(function)`: a tuple of the free-variable cells (or NIL), the positional defaults and the named defaults of a
    /// function, as its flags place them in its upvalues. NIL for what it has not.
    FunctionParts = 675;
    /// `(cell)`: the value in a captured variable. Raises when it is unbound.
    CellGet = 676;
    /// `(function)`: a tuple of the bound receiver and the function it wraps, or NIL for a function that is not bound.
    FunctionBound = 677;
    /// `(function)`: the table of the own fields of a function, created when it has none.
    FunctionFields = 678;
    /// `(value)`: `(kind, status, started)` of a generator, coroutine or other fiber, the kind being 1 for a generator, 2 for a
    /// coroutine and 17 for a generator that also awaits, the status `suspended`, `running`, `normal` or `dead`, and whether it ran at all; NIL for
    /// anything else.
    FiberInfo = 679;

    BitAnd = 320; BitOr = 321; BitXor = 322; BitNot = 323; BitShiftLeft = 324; BitShiftRight = 325;
    BitArithmeticShiftRight = 326; BitCountLeadingZeros = 327; BitCountTrailingZeros = 328; BitPopCount = 329;
    MultiplyInt32 = 330; ToFloat32 = 331;
    /// `(number)`: the leading zero bits of the number wrapped to an unsigned 32-bit integer, 32 for zero.
    BitCountLeadingZeros32 = 337;
    /// `(n, position, width)`, `(n, value, position, width)` on 32 bit fields.
    BitExtract = 340; BitReplace = 341;
    BitRotateLeft = 342; BitRotateRight = 343; BitByteSwap = 344;
    /// True when the bitwise and of every argument is not zero.
    BitTest = 345;

    CoroutineCreate = 352; CoroutineResume = 353; CoroutineWrap = 354; CoroutineStatus = 355;
    CoroutineRunning = 356; CoroutineYield = 357; CoroutineClose = 358; IteratorNext = 359;
    IteratorThrow = 360; IteratorReturn = 361; PromiseNew = 362; PromiseResolve = 363; PromiseReject = 364;
    PromiseThen = 365; PromiseCatch = 366; PromiseFinally = 367; PromiseAll = 368; PromiseRace = 369;
    PromiseAllSettled = 370; PromiseAny = 371; SignalNew = 372; SignalConnect = 373; SignalEmit = 374;
    CoroutineIsYieldable = 375; TaskWait = 376; RunUntilComplete = 377;
    /// Internal: `(promise, token, value)` resolves the promise once per token.
    PromiseResolver = 378;
    /// Internal: `(promise, token, reason)` rejects the promise once per token.
    PromiseRejecter = 379;
    /// Internal: `(fiber, values...)` resumes a wrapped coroutine and
    /// propagates its errors.
    CoroutineStep = 380;
    /// `(promise)`: 0 while pending, 1 once fulfilled, 2 once rejected. Any other value counts as fulfilled.
    PromiseState = 381;
    /// `(signal)`: the name the signal was created with, or nil.
    SignalName = 382;
    /// `(object, name, values...)`: emit the signal the object holds under `name`.
    SignalEmitNamed = 383;
    /// The tag of a word. A reference gives `REF + 1 + ON_*` of its receiver kind, and a symbol is no text.
    TagOf = 332;
    /// 64-bit operands read as unsigned. Compare gives -1, 0 or 1.
    UnsignedDivide = 333; UnsignedRemainder = 334; UnsignedCompare = 335; UnsignedToFloat = 336;

    /// UTF-8 over byte texts with one based signed positions: `(codes...)` to text,
    /// `(text, i, j)` code points, `(text, i, j)` character count or nil and the
    /// malformed position, `(text, n, i)` position of a character, `(text, previous)`
    /// next position and code point.
    Utf8Char = 410; Utf8CodePoint = 411; Utf8Length = 412; Utf8Offset = 413; Utf8Next = 414;
    /// `(text)`: the generic for triple `Utf8Next`, the text and 0.
    Utf8Codes = 418;
    /// Binary packing: `(format, values...)` to text, `(format, text, position)` to
    /// values and the next position, `(format)` to the packed size.
    BinaryPack = 415; BinaryUnpack = 416; BinarySize = 417;

    /// `(text, reviver, options)`: the value of a JSON document. `reviver` is NIL or a
    /// function called as `reviver(key, value)` with the holder as receiver, bottom up; it
    /// replaces the value, or deletes the entry when it returns NIL. `options` are `JSON_*`
    /// parse bits. Malformed input raises MALFORMED, deep nesting STACK_LIMIT. Needs `aot-json`.
    JsonParse = 448;
    /// `(value, replacer, indent, flags, separators, method, fallback)`: the JSON text of a
    /// value, or NIL when the value itself has none. `replacer` is NIL, a function called as
    /// `replacer(key, value)` with the holder as receiver, or a list of the keys to keep.
    /// `indent` is a count or a text. `flags` are `JSON_*` bits and default to
    /// [`JSON_DEFAULT_WRITE`]. `separators` is a list of the item and key separators.
    /// `method` names a method of tables called as `method(key)` that may replace them.
    /// `fallback` converts values that have no JSON form. Needs `aot-json`.
    JsonStringify = 449;

    /// `(pattern, flags)`: a compiled regular expression. `pattern` is text or a regular
    /// expression to copy, `flags` text of `d g i m s u v y` or NIL. Raises MALFORMED for an
    /// invalid pattern. Needs `aot-regex`.
    RegexCompile = 464;
    /// `(regex, text, start, mode, end)`: the match record `[captures, index, end, groups,
    /// spans]` of the first match at or after `start`, or NIL. `captures` lists the texts of
    /// the groups, NIL for those that did not take part. `index` and `end` are positions of
    /// the whole match, `groups` maps group names to captures (NIL without names) and `spans`
    /// lists `[index, end]` per group when the regex has the `d` flag, else NIL. `mode` is
    /// 0 to search (anchored at `start` for a `y` regex), 1 to match at `start`, 2 to match
    /// from `start` through the optional bound `end`. Raises STACK_LIMIT when the match
    /// exceeds its backtracking budget.
    RegexExec = 465;
    /// `(regex, text, start, mode, end)`: whether `RegexExec` finds a match.
    RegexTest = 466;
    /// `(regex, text, replacement, flags, limit)`: the text with its matches replaced and the
    /// number of replacements (second result). `replacement` is text or a function called
    /// with the captures, the index, the text and the groups, or per `REGEX_LIST_ARGUMENTS`.
    /// `flags` are `REGEX_*` bits; without `REGEX_ALL` only the first match is replaced.
    RegexReplace = 467;
    /// `(regex, text, limit, flags)`: the list of pieces between matches, each followed by the
    /// captures of its separating match. Empty matches next to the ends or to the previous
    /// match do not split, unless `REGEX_EVERY_MATCH` is set.
    RegexSplit = 468;
    /// `(regex, text, start)`: the list of the match records of every match.
    RegexMatchAll = 469;
    /// `(code, groups)`: a regular expression from the matcher program `code` (a list of
    /// integers) with `groups` capture groups.
    RegexBuild = 470;
    /// `(regex)`: the pattern text.
    RegexSource = 471;
    /// `(regex)`: the canonical flags text.
    RegexFlags = 472;
    /// `(kind, source, offset, length, prototype, flags)`: a typed view. `kind` is an `ELEM_*` code.
    /// `source` is a count (a new zeroed buffer of that many elements), a buffer (a view of it
    /// from byte `offset`, over `length` elements or to its end), another view or an iterable
    /// (their elements converted). `flags` are `TYPED_*` bits. Needs `aot-buffer`.
    TypedNew = 473;
    /// `(kind, source, mapper, prototype, flags)`: a new view of the elements of an iterable,
    /// each passed through `mapper` (with its position) when it is given.
    TypedFrom = 474;
    /// `(view, start, end)`: a new view over a copy of the range; negative positions count from the end.
    TypedSlice = 475;
    /// `(view, start, end)`: a view of the same buffer over the range.
    TypedSubarray = 476;
    /// `(view, source, offset)`: store the elements of a view or an iterable from the position
    /// `offset`. Raises BOUNDS when they do not fit.
    TypedSet = 477;
    /// `(view, value, start, end)`: store `value` at every position of the range.
    TypedFill = 478;
    /// `(view)`: the elements as a list.
    TypedToList = 479;
    /// `(text, pattern, replacement, all)`: a text with the first match of `pattern`, a regular
    /// expression or a text, replaced, or every match when `all` is true or the expression is
    /// global. The replacement is a text with `$` templates or a function. Needs `aot-regex`.
    PatternReplace = 560;
    /// `(text, separator, limit)`: the pieces of `text` between matches of the separator, a
    /// regular expression or a text, each followed by the captures of its match.
    PatternSplit = 561;
    /// `(text, pattern)`: the captures of the first match as a list, or for a global expression
    /// the text of every match, or the empty value when nothing matches.
    PatternMatch = 562;
    /// `(text, pattern)`: an iterator yielding the capture list of each match.
    PatternMatchAll = 563;
    /// `(text, pattern)`: the position of the first match or -1.
    PatternSearch = 564;
    /// `(regex, text)`: the captures of the first match as a list, or the empty value.
    PatternExec = 565;
    /// As `PatternReplace` with `all` set.
    PatternReplaceAll = 566;
    /// `(regex, text)`: whether the next match exists; a global or sticky expression resumes from its position.
    PatternTest = 572;
    /// `(regex)`: the position a global or sticky expression resumes from.
    RegexLastIndex = 573;
    /// `(text, keep)`: the UTF-8 bytes of the text as `%XX`, except ASCII letters, digits,
    /// `-_.!~*'()` and the characters of `keep`.
    UriEncode = 700;
    /// `(text, reserved)`: the text with `%XX` sequences decoded as UTF-8, except those that
    /// stand for a character of `reserved`. Raises MALFORMED for a bad sequence.
    UriDecode = 701;
    /// `(object, key, getter, setter)`: define the key as an accessor with the given functions,
    /// each of which may be NIL, and return the object.
    DefineAccessor = 702;
    /// `(value)`: the global table when the value is NIL or NULL, else the value.
    NilToGlobals = 715;

    /// `(size[, maximum])`: a buffer of that many zero bytes. Needs `aot-buffer`.
    BufferNew = 480;
    /// `(text)`: a buffer holding the bytes of the text.
    BufferFromText = 481;
    /// `(buffer, offset, count)`: the bytes as text; the whole buffer without the range.
    BufferToText = 482;
    /// `(buffer)`: the size in bytes.
    BufferLength = 483;
    /// `(target, target_offset, source, source_offset, count)`: copy bytes. Offsets are zero based.
    /// Raises BOUNDS for a range outside either buffer.
    BufferCopy = 484;
    /// `(buffer, offset, byte, count)`: set bytes to `byte`; to the end without a count.
    BufferFill = 485;
    /// `(buffer, offset, text, count)`: store the bytes of the text.
    BufferWriteText = 486;
    /// `(buffer, bit_offset, bit_count)`: up to 32 bits as an unsigned number, least significant first.
    BufferReadBits = 487;
    /// `(buffer, bit_offset, bit_count, value)`: the inverse of `BufferReadBits`.
    BufferWriteBits = 488;
    /// `(buffer, offset)`: a little-endian element at a zero based byte offset. Raises BOUNDS.
    BufferReadI8 = 490; BufferReadU8 = 491; BufferReadI16 = 492; BufferReadU16 = 493;
    BufferReadI32 = 494; BufferReadU32 = 495; BufferReadF32 = 496; BufferReadF64 = 497;
    /// `(buffer, offset, value)`: the inverse. Integers wrap to the element size.
    BufferWriteI8 = 498; BufferWriteU8 = 499; BufferWriteI16 = 500; BufferWriteU16 = 501;
    BufferWriteI32 = 502; BufferWriteU32 = 503; BufferWriteF32 = 504; BufferWriteF64 = 505;

    /// `(view)`: the buffer a view reads and writes.
    TypedBuffer = 731;
    /// `(view)`: the byte position of its first element in the buffer.
    TypedByteOffset = 732;
    /// `(view)`: the size of its elements in bytes times their count.
    TypedByteLength = 733;
    /// `(view)`: the size of one element in bytes.
    TypedElementSize = 734;
    /// `(a, b)`: whether two views or buffers are backed by the same buffer.
    TypedSameBuffer = 735;
    /// `(a, b)`: -1, 0 or 1 comparing the elements of two views one by one.
    TypedCompare = 736;
    /// `(source, byte_offset, kind, little)`: the element of an `ELEM_*` kind at a byte position of a
    /// buffer or view, in the given byte order. Raises BOUNDS outside the bytes.
    TypedGet = 737;
    /// `(target, byte_offset, kind, little, value)`: the inverse of `TypedGet`; integers wrap.
    TypedPut = 738;
    /// `(buffer, start, end)`: a new buffer with a copy of the byte range.
    TypedBufferSlice = 739;

    /// `(view, value)`: append an element to a view that tracks its buffer.
    TypedAppend = 800;
    /// `(view, source)`: append the elements of a view or an iterable.
    TypedExtend = 801;
    /// `(view, index)`: remove and return an element; the last without an index. Raises BOUNDS.
    TypedPop = 802;
    /// `(view, index, value)`: insert an element, the index clamped to the view.
    TypedInsert = 803;
    /// `(view, kind, prototype)`: a view of the same bytes read as another element kind (an
    /// `ELEM_*` code or a format character) and a new prototype, each kept when absent.
    TypedCast = 804;
    /// `(view)`: end the view; its length becomes 0.
    TypedRelease = 805;
    /// `(view)`: the bytes it covers, as fixed bytes.
    TypedToBytes = 806;
    /// `(view)`: the format character of its element kind.
    TypedFormat = 807;
    /// `(view)`: whether its buffer cannot change.
    TypedReadOnly = 808;
    /// `(view, bytes)`: append raw bytes to a view that tracks its buffer.
    TypedFromBytes = 809;
    /// `(view, target, start, end)`: copy the elements of a range to `target` within the view.
    TypedCopyWithin = 810;
    /// `(buffer, length)`: change the size of a buffer in place; new bytes are zero.
    BufferResize = 811;
    /// `(buffer, length)`: a new buffer with the contents, resized; the old buffer becomes empty.
    BufferTransfer = 812;
    /// `(buffer, encoding, start, end)`: the bytes as text in `utf8`, `utf16le`, `latin1`, `ascii`, `hex`,
    /// `base64` or `base64url`.
    BufferEncode = 813;
    /// `(text, encoding)`: the inverse of `BufferEncode`; a new buffer.
    BufferDecode = 814;
    /// `(buffer)`: whether the buffer has an explicit resize limit.
    BufferResizable = 815;
    /// `(buffer)`: the limit of a resizable buffer or the fixed byte count.
    BufferMaxLength = 816;
    /// `(function, kind, prototype, flags)`: the function, whose constructions make what
    /// `TypedNew(kind, source, offset, length, prototype, flags)` makes of their first three arguments,
    /// without running it. A call that constructs nothing still runs it.
    TypedConstructs = 817;

    /// `(bytes, kind)`: a memory reference to a new zeroed buffer of that many bytes, read as
    /// elements of `kind` (an `ELEM_*` code or format character; bytes without it).
    MemNew = 820;
    /// `(backing, byte_offset, kind, stored, count)`: a memory reference into a buffer (`stored`
    /// absent) or a list of numbers of the element kind `stored`, viewed as `count` elements of
    /// `kind`; unbounded without `count`.
    MemOf = 821;
    /// `(address, kind, stored)`: a memory reference from an element address `[list, index]` of
    /// a list of elements of kind `stored`, or another memory reference viewed as `kind`.
    MemFromAddress = 822;
    /// `(memory, kind, byte_offset)`: the number of an element kind at a byte position. Small
    /// integers are 32 bit words, 64 bit integers INT, `f32` FLOAT32 and other floats NUM.
    MemLoad = 823;
    /// `(memory, kind, value, byte_offset)`: the inverse of `MemLoad`; integers wrap.
    MemStore = 824;
    /// `(target, source, bytes)`: copy bytes between memory references, buffers or views.
    MemCopy = 825;
    /// `(target, byte, bytes)`: set bytes.
    MemFill = 826;
    /// `(memory, kind)`: the same position viewed as elements of another kind.
    MemCast = 827;

    /// `(table, hash, equal)`: the callables that hash and compare the keys of a map or set from now on:
    /// `hash(key)`, an integer, and `equal(a, b)`, a boolean. NIL for both restores the default. Returns the table.
    TableKeying = 760;
    /// `(set, value)`: adds the value as a key; true when it was not there.
    SetInsert = 761;
    /// `(map, key, value)`: stores the entry unless the key exists; true when it was added.
    MapInsert = 762;
    /// `(list, value, first, count, last)`: the position of the first element, or with `last` the last one, that
    /// equals the value as keys do, among `count` elements from `first` (to the end by default). -1 when none does.
    ListSearch = 763;
    /// `(list, index, delete, items)`: removes `delete` elements at `index` and inserts the elements of the
    /// iterable `items` there. Returns the removed elements as a list. A range outside the list raises BOUNDS.
    ListReplace = 764;
    /// `(list, first, count, value, compare)`: binary search of a sorted range with `compare(a, b)`, a number.
    /// The position of an equal element, else the complement of the position where the value belongs.
    ListBinarySearch = 765;
    /// `(table, key)`: the element or entry at the key by the module's rules for absent keys.
    TableGet = 766;
    /// `(table, key, value)`: stores the element or entry at the key by the module's rules.
    TableSet = 767;
    /// `(set, other, op)`: changes the set by the elements of the iterable `other`, keeping the set's keying:
    /// op 0 unites, 1 intersects, 2 subtracts, 3 keeps what only one side holds.
    SetModify = 768;
    /// `(set, other, op)`: whether the set relates to the iterable `other`: op 0 subset, 1 proper subset,
    /// 2 superset, 3 proper superset, 4 overlap, 5 same elements.
    SetRelation = 769;
    /// `(map, value)`: whether some value of the map equals `value` as keys do.
    MapContainsValue = 770;
    /// `(table, predicate)`: removes the elements of a list or set for which the predicate holds. Returns how many.
    TableRemoveIf = 771;
    /// `(list)`: the capacity of the list. `(list, capacity)`: reserves exactly that capacity, or shrinks to it
    /// when it is not below the length, and returns the capacity.
    ListCapacity = 772;
    /// `(value)`: the hash of a value as a key, by the `Hash` role of an object. `(a, b)` of `KeyEqual`: whether
    /// two values are equal as keys.
    KeyHash = 773;
    KeyEqual = 774;
    /// `(map, key)`: the value stored under `key`, or a new empty list when there is none.
    MapGetOrEmpty = 775;
    /// `(list, first, count)`: resets the elements to the zero of their own kind: numbers and booleans to zero, anything else to NIL.
    ListClearRange = 776;
    /// `(keys, items, compare)`: sorts `items` by `keys`, stably, with a comparison function or the default order, and `keys` along.
    ListSortPaired = 777;
    /// `(a, b)`: the difference of the first UTF-16 units that differ in two texts, else the difference of their lengths in units.
    UnitsDifference = 778;
    /// `(table)`: removed entries of a map or set leave a slot the next new key takes, most recently removed first. Call on an empty table.
    ReuseSlots = 779;
    /// `(seed)`: the state list of the subtractive generator of .NET's `Random(seed)`.
    SubtractiveSeed = 780;
    /// `(state)`: the next non-negative 31-bit integer. `(state, max)`: one in `0..max`. `(state, min, max)`: one in `min..max`.
    SubtractiveNext = 781;
    /// `(state)`: the next double in `[0, 1)`.
    SubtractiveDouble = 782;
    /// `(promise)`: the reason a rejected promise holds, or nil.
    PromiseReason = 783;
    /// `(milliseconds)`: a promise that is fulfilled once the scheduler has run out of other work and its
    /// virtual clock, which jumps to the earliest pending delay, has reached the delay.
    PromiseTimer = 784;
    /// Runs one queued job or fires the earliest pending delay, waiting for it. True when anything ran.
    RunJob = 795;
    /// `(words)`: the state list of an MT19937 generator seeded from a list of 32-bit words: 624 words and the position.
    TwisterSeed = 785;
    /// `(state)`: the next 32 random bits.
    TwisterNext = 786;
    /// `(state)`: the next double in `[0, 1)` with 53 random bits.
    TwisterDouble = 787;
    /// `(state, k)`: `k` random bits as a list of little-endian 32-bit words.
    TwisterBits = 788;
    /// `(text)`: the pieces of a brace format string as a list of `(literal, field name, spec, conversion)` tuples; the last three are NIL for a literal alone. Raises DOMAIN for malformed text.
    FormatPieces = 789;
    /// `(name)`: a tuple of the first part of a field name and a list of `(is_attribute, key)` tuples. Keys that are all digits are integers.
    FieldSplit = 790;

    /// `(x)`: `e^x - 1`, `ln(1 + x)`, and the inverse hyperbolic sine, cosine and tangent.
    Expm1 = 640; Log1p = 641; Asinh = 642; Acosh = 643; Atanh = 644;
    /// `(x, y)`: the magnitude of `x` with the sign of `y`, negative zero included.
    Copysign = 645;
    /// `(x)`: the error function, its complement, the gamma function and the log of its magnitude.
    Erf = 646; Erfc = 647; Gamma = 648; Lgamma = 649;
    /// `(x, y)`: the float next to `x` toward `y`.
    Nextafter = 585;
    /// `(x)`: `2^x`.
    Exp2 = 586;
    /// `(x, y, z)`: `x * y + z` rounded once.
    Fma = 587;
    /// `(x, y)`: the IEEE remainder of `x` by `y`.
    Remainder = 593;
    /// `(x)`: the hexadecimal text of a float (`0x1.8000000000000p+1`).
    FloatHex = 594;
    /// `(text)`: the float of hexadecimal float text, NIL when malformed. Text beyond the largest float gives infinity.
    FloatFromHex = 595;
    /// `(mode, bytes, level_or_limit)`: zlib (0 compress, 1 decompress), raw deflate (2, 3) or gzip (4, 5) of the bytes.
    /// Compression takes a level 0 to 9 or -1, decompression an output limit or NIL. Raises DOMAIN with the failure.
    /// Needs `aot-compress`.
    Zlib = 596;
    /// `(bytes, seed)`: the Adler-32 of the bytes continued from `seed` (1 when absent). Needs `aot-compress`.
    Adler32 = 597;
    /// `(operation, bytes, a, b)`: a binary-to-text codec of `lumen_common::codec` on bytes. Operations: 0 hex encode,
    /// 1 hex decode, 2 base64 encode (`a` url alphabet, `b` padded), 3 base64 decode as `binascii` (`a` strict),
    /// 4 uu encode a line (`a` backtick), 5 uu decode a line, 6 `crc_hqx` from `a`, 7 quoted-printable encode
    /// (`a` bit 0 quote tabs, bit 1 text, bit 2 header), 8 quoted-printable decode (`a` header). Raises DOMAIN on
    /// malformed input. Needs `aot-buffer`.
    BytesCodec = 598;
    /// `(bytes, seed)`: the CRC-32 (zlib polynomial) of the bytes continued from `seed`. Needs `aot-buffer`.
    Crc32 = 590;
    /// `(name, chunks, key, size, salt, person)`: the message digest of a byte string or a list of byte strings
    /// (OpenSSL names; `blake2b` and `blake2s` take the parameters). A key other than NIL makes it an HMAC (BLAKE2:
    /// the keyed hash). `size` is the length of the extendable-output functions and of BLAKE2. Raises DOMAIN for an
    /// unknown name or parameter out of range. Needs `aot-digest`.
    Digest = 599;
    /// `(operation, context, a, b, c)`: decimal arithmetic of `lumen_common::decimal`. Decimals travel as their
    /// scientific text. `context` is `(prec, emax, emin, rounding, clamp, capitals)` with the rounding an index
    /// into up, down, half-up, half-even, half-down, ceiling, floor, 05up, or NIL for the exact context.
    /// Operations 0 to 41 return `(result_text, status)` with the specification's condition bits (`divmod`: a
    /// pair of texts): add, sub, mul, div, divint, rem, rem_near, fma, pow, pow_mod, plus, minus, abs, sqrt, exp,
    /// ln, log10, quantize, to_integral_exact, to_integral_value, normalize, logb, scaleb, next_minus, next_plus,
    /// next_toward, compare, compare_signal, max, min, max_mag, min_mag, compare_total, compare_total_mag, and,
    /// or, xor, invert, rotate, shift, divmod, fit. Queries: 50 class name, 51 is_normal, 52 is_subnormal,
    /// 53 numeric hash or NIL, 54 float or NIL, 55 exact decimal text of a float, 56 integer ratio texts, 57 and 58
    /// integer texts (truncated, rounded), 59 canonical text or NIL when malformed, 60 `(a, spec)` formatted
    /// text (raises DOMAIN or OVERFLOW), 61 `(sign, digits, exponent)` with exponent `F`, `n` or `N` for specials,
    /// 62 flag bits (1 negative, 2 infinite, 4 quiet NaN, 8 signaling NaN, 16 zero, 32 integral, 64 even),
    /// 63 adjusted exponent, 64 same quantum, 65 numeric order or NIL, 66 engineering text, 67 digit count.
    /// Needs `aot-decimal`.
    DecimalOp = 600;
    /// `(format, values)`: the bytes of a list of numbers and byte strings under a `BinaryPack` format, integers
    /// exact up to 64 bits. Raises DOMAIN with the failure. Needs `aot-buffer`.
    BytesPack = 591;
    /// `(format, bytes, position)`: the tuple of the values a `BinaryPack` format reads from the bytes, integers
    /// exact up to 64 bits. Raises DOMAIN with the failure. Needs `aot-buffer`.
    BytesUnpack = 592;
    /// `(items)`: the exactly rounded sum of the numbers of a list or tuple.
    Fsum = 650;
    /// `(source, changeable)`: bytes from a count (zeros), an iterable of integers 0 to 255 or other bytes;
    /// changeable bytes can be assigned to. Needs `aot-buffer`.
    BytesMake = 651;
    /// `(bytes)`: the literal spelling `b'...'`, or `bytearray(b'...')` for changeable bytes.
    BytesRepr = 652;
    /// `(text, encoding, errors)`: the bytes of the text in utf-8, ascii, latin-1, utf-16 or utf-32
    /// (`-le` and `-be` forms too). Errors: strict, ignore, replace, backslashreplace, xmlcharrefreplace.
    TextEncode = 653;
    /// `(bytes, encoding, errors)`: the inverse of `TextEncode`.
    BytesDecode = 654;
    /// `(value)`: 0 for anything but bytes, 1 for fixed bytes, 2 for changeable bytes.
    BytesKind = 655;
    /// `(bytes, start, stop, source)`: replace the range of changeable bytes with the bytes of `source`;
    /// the positions are clamped to the length.
    BytesSplice = 656;
    /// `(n, length, little, signed)`: the integer as that many bytes. Raises DOMAIN when it does not fit.
    IntToBytes = 657;
    /// `(bytes, little, signed)`: the integer the bytes spell.
    IntFromBytes = 658;
    /// `(bytes, needle, start, stop, last)`: the first (or last) position of the needle, or -1.
    BytesFind = 659;

    /// `(x, y, z, w)`: a VALUE of up to four numeric components named `x y z w` for the arguments
    /// given. Its prototype is the module global `@value` when there is one.
    ValueNew = 506;
    /// `(value)`: the field values as text separated by `, `.
    ValueJoin = 507;
    /// `(a, b)`: the sum of the products of the matching fields of two VALUEs.
    ValueDot = 508;
    /// `(a, b)`: the cross product of two VALUEs with fields `x y z`.
    ValueCross = 509;
    /// `(value)`: the square root of the sum of the squared fields.
    ValueMagnitude = 510;
    /// `(value)`: the VALUE divided by its magnitude.
    ValueNormalize = 511;
    /// `(value)`: each field rounded down, rounded up, made positive, or reduced to -1, 0 or 1.
    ValueFloor = 545; ValueCeil = 546; ValueAbs = 547; ValueSign = 548;
    /// `(a, b, ...)`: the smallest or largest of each field over VALUEs with the same fields.
    ValueMin = 549; ValueMax = 550;
    /// `(value, low, high)`: each field limited to the matching fields of `low` and `high`.
    ValueClamp = 551;
    /// `(a, b, axis)`: the angle between two VALUEs in radians, signed by the optional axis.
    ValueAngle = 552;
    /// `(object, class)`: whether the object is an instance of the class. Raises for a missing
    /// argument or a second argument that is not a class.
    ClassIsInstance = 680;
    /// `(object)`: the class of an instance, NIL for any other value.
    ClassOf = 681;
    /// `(object, source)`: for each name in the comma separated text stored in the object's field
    /// `\0props`, store `source[name]` in the object when it is not NIL. Raises for a source that
    /// cannot be indexed and when `source` is missing.
    ClassInit = 682;
    /// `(pattern, seconds)`: the UTC time `seconds` since 1970-01-01 as text by a pattern of
    /// `d`, `m`, `y`, `h`, `n`, `s`, `z`, `am/pm` letters (`yyyy-mm-dd hh:nn:ss`), where `m`
    /// is the minute after `h` or before `s`.
    DateFormat = 530;
    /// `(year, month, day)`: the days since 1970-01-01 of a proleptic Gregorian date, or nothing
    /// when the month or the day does not exist.
    DateFromParts = 531;
    /// `(template, values[, mode])`: `Format`-style directives `%d %u %x %s %f %e %g %n %m` with
    /// index specifiers (`%2:s`), `*` width and precision, over the elements of `values`. Mode 0
    /// gives the text, or NIL when the template or an argument is invalid; mode 1 gives the
    /// message of that error, or NIL when there is none.
    TextFormatDirectives = 532;
    /// `(value, field, origin)`: a part of a date and time given in days from `origin` days after
    /// 1970-01-01; the time of day of a negative value counts forward from midnight. Fields: 0
    /// year, 1 month, 2 day, 3 weekday (1 is Sunday), 4 hour, 5 minute, 6 second, 7 millisecond, 8
    /// whole days, 9 milliseconds of the day.
    DateField = 534;
    /// `(value, amount, unit)`: `value` days moved by `amount` times `unit` milliseconds.
    DateShift = 535;
    /// `(a, b, unit)`: the whole `unit` milliseconds between two values in days.
    DateBetween = 536;
    /// `(value, months, origin)`: the date moved by months with the day clamped to the month and the
    /// time of day kept, or NIL when the year leaves 1 to 9999.
    DateShiftMonths = 537;
    /// `(text, delimiter, quote, strict)`: the items of delimited text as a list. An item may be
    /// wrapped in `quote` (doubled inside it); unless `strict`, blanks also separate items.
    TextParseDelimited = 538;
    /// `(items, delimiter, quote, strict)`: the items as delimited text, an item that is empty or
    /// holds the delimiter, the quote or (unless `strict`) a blank wrapped in the quote.
    TextJoinDelimited = 539;

    /// `(number, specification, kind)`: the number as text under a numeric format specification: the
    /// named formats `C D E F G N P R X B` with an optional precision, or a digit placeholder picture
    /// (`0.00`, `#,##0.###`, `0.0E+00`, `;` sections, quoted text). An integer is read as `kind & 255`
    /// bits, unsigned with bit 8 set, and defaults to its tag's width. A specification that does not
    /// apply to the number raises MALFORMED. A value that is no number is displayed. With bit 13 of
    /// `kind` the specification is only a picture, with `NAN` and `INF` for those values
    /// and `.` and `,` as separators, and the number is read as a double.
    NumberFormatPicture = 740;
    /// `(text, styles, kind)`: the number a text spells under style flags (leading and trailing white
    /// space 1 and 2, leading and trailing sign 4 and 8, parentheses 16, decimal point 32, thousands 64,
    /// exponent 128, currency 256, hexadecimal 512). `kind` is the bit width in its low byte, unsigned
    /// with bit 8, floating point with bit 9, a result of NIL instead of an error with bit 10.
    /// Malformed text raises MALFORMED and an integer out of range OVERFLOW.
    NumberParse = 741;
    /// `(x, width)`: the IEEE bits of `x` as a float of 32 or 64 bits, as an integer.
    FloatBits = 743;
    /// `(bits, width)`: the float of 32 or 64 bits with those IEEE bits.
    FloatFromBits = 744;
    /// `(x, digits, mode)`: `x` rounded to `digits` fraction digits (0 to 15) with mode 0 to nearest even,
    /// 1 to nearest away from zero, 2 toward zero, 3 toward negative infinity, 4 toward positive infinity.
    RoundDigits = 745;
    /// `(text, encoding)`: the bytes of the text as a list of integers; encoding 0 utf-8, 1 ascii, 2 utf-16
    /// little endian, 3 utf-16 big endian, 4 utf-32 little endian, 5 utf-32 big endian, 6 latin-1. What the
    /// encoding cannot hold becomes `?`.
    TextToBytes = 746;
    /// `(bytes, encoding, start, count)`: the inverse of `TextToBytes`; what is not valid becomes U+FFFD.
    TextFromBytes = 747;
    /// `(bytes, format, start, count)`: the bytes as text; format 0 upper-case hexadecimal, 1 base64, 2
    /// upper-case hexadecimal pairs joined by `-`, 3 lower-case hexadecimal.
    BytesToText = 748;
    /// `(text, format)`: the inverse of `BytesToText` for formats 0 and 1, as a list of integers. Malformed
    /// text raises MALFORMED.
    BytesFromText = 749;
    /// `(number, kind)`: the bytes of an integer or float, little endian, or big endian with bit 11 of
    /// `kind`; `kind` as for `NumberParse`.
    NumberToBytes = 750;
    /// `(bytes, start, kind)`: the number the bytes from `start` spell; `kind` as for `NumberToBytes`.
    NumberFromBytes = 751;
    /// `(integer, kind)`: the integer with its bytes in the opposite order.
    ReverseBytes = 752;
    /// `(kind, flags, high, low, specification)`: a number wider than 64 bits as text under a numeric format
    /// specification. Kind 1 is a decimal with its flag word (sign in bit 31, scale in bits 16 to 23), the
    /// high 32 bits and the low 64 bits of its integer; kind 2 a signed and kind 3 an unsigned 128-bit
    /// integer, with the flag word ignored and the high and low 64 bits.
    WideNumberFormat = 753;
    /// `(ticks)`: a time span of 100 ns ticks in the invariant constant form `[-][d.]hh:mm:ss[.fffffff]`.
    TimeSpanFormat = 754;
    /// `(ticks, specification)`: a date and time of 100 ns ticks since 0001-01-01 under a standard or custom pattern.
    DateTimeFormat = 755;
    /// `(text, form)`: the text in a Unicode normalization form, 1 composed, 2 decomposed, 5 compatibility composed, 6 compatibility decomposed.
    TextNormalize = 756;
    /// `(code unit, class)`: whether the character is in a general category class of Latin-1, with 0 punctuation, 1 symbol, 2 separator, 3 number, 4 control, 5 surrogate, 6 high surrogate, 7 low surrogate. Raises UNSUPPORTED for punctuation and symbols beyond Latin-1.
    CharClass = 757;
    /// `(code unit)`: the numeric value of a digit or fraction character, or -1.
    CharNumericValue = 758;
    /// `(text, styles, attempt)`: the list `[flags, high 32 bits, low 64 bits]` of the decimal number the text spells, in the layout of a .NET decimal, or nil when `attempt` is 1 and the text is not one.
    DecimalParse = 759;
    /// `(a, b)`: the remainder of the integers with the sign of `b`. Raises DOMAIN for a zero `b`.
    FloorModInt = 830;
    /// `(a, b)`: the remainder with the sign of `b`, as a float.
    FloorModFloat = 831;
    /// `(value, low, high)`: the value brought into the range by repetition; an integer when all three are.
    Wrap = 832;
    /// `(value, low, high)`: as `Wrap`, always a float.
    WrapFloat = 833;
    /// `(x, step)`: x rounded to a multiple of step; an integer when both are.
    Snap = 834;
    /// `(x, step)`: as `Snap`, always a float.
    SnapFloat = 835;
    /// `(x, step)`: as `Snap`, truncated to an integer.
    SnapInt = 836;
    /// `(from, to, value)`: where the value lies between the two, as a fraction.
    InverseLerp = 837;
    /// `(from, to, x)`: the cubic Hermite step of x between the edges.
    SmoothStep = 838;
    /// `(from, to, delta)`: from moved toward to by at most delta.
    MoveToward = 839;
    /// `(x, curve)`: x in 0..1 shaped by an easing curve.
    Ease = 840;
    /// `(value, length)`: the value bouncing between 0 and length.
    PingPong = 841;
    /// `(from, to, pre, post, weight)`: cubic interpolation.
    CubicInterpolate = 842;
    /// `(n)`: the smallest power of two that is at least n, or 0.
    NearestPowerOfTwo = 843;
    /// `(step)`: the digits after the point of a step written in decimal.
    StepDecimals = 844;
    /// `()`: the next 32 random bits as an integer.
    RandomBits = 845;
    /// `(low, high)`: a float from low up to, not including, high, drawn like `RandomNext` with no arguments.
    RandomSpan = 846;
    /// `(a, b)`: an integer from the lower to the higher of the two, both included, in either order.
    RandomIntBetween = 847;
    /// `(list)`: the elements moved into a random order, in place.
    ListShuffle = 848;
    /// `(list)`: a random element, or NIL for an empty list.
    ListPickRandom = 849;
    /// `(list, value, before)`: the position where the value belongs in a sorted list, before or after equal elements.
    ListBisect = 850;
    /// `(value)`: whether a text, list or map has no elements.
    IsEmpty = 851;
    /// `(value, deep)`: a copy of a list or map; with `deep` set its nested lists and maps are copied too.
    Duplicate = 852;
    /// `(map, other, overwrite)`: the entries of `other` added to the map; an existing key keeps its value unless `overwrite` is set.
    MapMerge = 853;
    /// `(text, delimiter, keep_empty, limit)`: the pieces of the text split at the delimiter, at most `limit` splits when positive, an empty delimiter splitting into characters, empty pieces dropped unless `keep_empty`.
    TextSplitFiltered = 854;
    /// `(prefix, list)`: the prefix and the elements of the list displayed without separators and a newline on channel 1, and the run recorded as failed.
    PrintListError = 855;
    /// `(values...)`: the display of every value, without separators, as one text.
    TextJoined = 856;
    /// `(number, decimals)`: whole numbers with `.0`, others to 14 digits; with a non-negative `decimals`, fixed to that many digits. Zeros after the point and a bare point are removed, so a whole number has no `.0` for a given `decimals` or for none.
    NumberText = 858;
    /// `(code)`: the character of a code point, empty text when it is none.
    TextFromCode = 859;
    /// `(text)`: the words of the text capitalized and joined by spaces.
    TextTitleWords = 898;
    /// `(text, pattern)`: the text matches the wildcard pattern (`*`, `?`) ignoring case.
    TextWildcardFolded = 899;
    /// `(map, keys)`: every key of the list is in the map.
    MapHasAll = 900;
    /// `(map, value)`: the first key whose value is the same, or NIL.
    MapFindKey = 901;
    /// `(map, other, overwrite)`: a copy of the map with the entries of `other` added.
    MapMerged = 902;
    /// `(object, name, value, receiver?)`: store the field as `SetAttribute` does. False, storing nothing, when the
    /// object refuses the write because it is locked or closed to a name it does not hold; true otherwise.
    /// With a receiver, that is what the setters of `object` work on, and what gets the field without them. `object`
    /// can then be what `GetPrototype` gives for objects that inherit from the library alone.
    TrySetAttribute = 905;
    /// `(table, key)`: what `table` holds under `key` now is how the library goes over values, for as long as it holds
    /// that: see [`CallStack::library`]. The table is the one of what all values of a kind inherit, or their iterators.
    WatchMember = 906;
    /// `(function, receiver, values...)`: the function with `values` bound before the arguments of each call, and with
    /// `receiver` where it takes one, as [`Intrinsic::CallWithReceiver`] gives it. Its name tells that it is bound.
    BindReceiver = 907;
    /// `(list)`: a new list of the elements that a sort of `list` compares: where NIL is no value, those that are neither
    /// NIL nor missing.
    SortValues = 908;
    /// `(count)`: a list of the numbers from zero up to `count`, with room for as many numbers behind them.
    SortPlaces = 909;
    /// `(list, values, places, first, length)`: ends the sort of a list that had `length` elements. `values` is the result of
    /// [`Intrinsic::SortValues`], and `places` holds their positions in order from position `first` on, or is NIL when
    /// they are in order themselves. The elements of
    /// `list` are put in that order, with those that were not compared last, and `list` is the result. Without
    /// a list the result is a new one. Nothing is left in `values` and `places`.
    SortDone = 910;
    /// `(text, other, locales, options)`: the order of two texts for people, see `lumen_common::collate`, as -1, 0 or 1.
    /// `options` can be an object with the fields `sensitivity` (`base`, `accent`, `case` or `variant`), `numeric`,
    /// `caseFirst` and `ignorePunctuation`. The order is the same for all locales.
    TextCollate = 911;
    /// `(text, start, length)`: as [`Intrinsic::TextSubstring`], with a negative start counted from the end.
    TextSubstringBack = 914;
    /// Always raises NOT_CALLABLE: what the call of a library class that has to be constructed does.
    OnlyConstructs = 915;
    /// `(time, field)`: a field of a time in milliseconds since 1970 UTC: the year (0), month from 0, day, hour, minute, second,
    /// millisecond, or weekday from Sunday (7). NaN for NaN.
    TimeField = 916;
    /// `(time, field, values)`: the time with the numbers of the list `values` for its fields from `field` on. What is too much
    /// for one carries into the next. NaN when there is no such time.
    TimeWith = 917;
    /// `(text)`: the time that a text tells, or NaN, see `lumen_common::time_value::parse`.
    TimeParse = 918;
    /// `(time, form, zone)`: the text of a time: in ISO 8601 (0), its date (1), its clock and the name of the zone (2), these two (3),
    /// or as the headers of messages have it (4). NIL for NaN.
    TimeText = 919;
    /// `(value, preferred, ordinary)`: the primitive an object stands for under OBJECT_PRIMITIVES, another value as it is. Its
    /// ToPrimitive role has no say when `ordinary` is true.
    ToPrimitive = 920;
    /// `(value, all)`: what the language calls the kind of `value` (see [`NAME_LABEL`]), NIL when it has no name for it. Only
    /// with `all` for a text that is no symbol, and for a function whose body runs at once when it is called.
    KindLabel = 921;
    /// `(table, kind)`: `table` is what all values of the kind with this number inherit from. It gets the methods that the
    /// library has for them as members that enumeration skips, unless it has members of these names. What the program puts
    /// there from now on under such a name comes before the method, see [`CallStack::library`].
    WatchMethods = 922;
    /// `(value)`: what `value` inherits from: its prototype, or else the table of what all values of its kind inherit, which
    /// is that of objects for a kind without one. NULL for that last table itself.
    InheritsFrom = 923;
    /// `(text, delimiter, keep_empty, limit)`: the pieces, splitting from the end when a limit is given.
    TextSplitReverse = 903;
    /// `()`: stop in the debugger attached to the running program, if there is one. Nothing happens without one.
    BreakIntoDebugger = 1100;
    /// `(code, parts...)`: a geometry operation (`lumen_common::geometry::Op` in the low 16 bits of `code`, bit 16 set for integer results) on the flattened components of its arguments. Each part is a list of numbers, a number, a boolean or NIL. Returns a number, a boolean, text or a list of numbers.
    ShapeOp = 857;
    /// `(text, count)`: the first count characters, all but the last -count for a negative count.
    TextLeft = 860;
    /// `(text, count)`: the last count characters, all but the first -count for a negative count.
    TextRight = 861;
    /// `(a, b)`: -1, 0 or 1 by code point order.
    TextCompareCodes = 862;
    /// `(a, b)`: as `TextCompareCodes` with both lowercased.
    TextCompareFolded = 863;
    /// `(text)`: whether the text is an optional sign and decimal digits.
    TextIsInteger = 864;
    /// `(text)`: whether the text is a decimal number with optional fraction and exponent.
    TextIsReal = 865;
    /// `(text)`: whether the text is a letter or underscore followed by letters, digits and underscores.
    TextIsIdentifier = 866;
    /// `(text, prefixed)`: whether the text is hexadecimal digits, with a required `0x` when prefixed.
    TextIsHexNumber = 867;
    /// `(text)`: the value of hexadecimal text, 0 when malformed.
    TextHexValue = 868;
    /// `(text)`: the value of binary text, 0 when malformed.
    TextBinaryValue = 869;
    /// `(text)`: the words of the text in snake case.
    TextSnakeCase = 870;
    /// `(text)`: the words of the text in camel case.
    TextCamelCase = 871;
    /// `(text)`: the words of the text capitalized and joined.
    TextPascalCase = 872;
    /// `(text, digits)`: the integer part of a number text padded with zeros.
    TextPadZeros = 873;
    /// `(text, digits)`: the fraction of a number text cut or padded with zeros.
    TextPadDecimals = 874;
    /// `(text, length, fill)`: the text padded in front to a length with the fill, a space by default.
    TextPadFront = 875;
    /// `(text, length, fill)`: the text padded at the end to a length with the fill, a space by default.
    TextPadBack = 876;
    /// `(text, position, count)`: the text without count characters from position; count defaults to 1.
    TextErase = 877;
    /// `(text, delimiter, index)`: the piece at index of the text split by the delimiter, or empty text.
    TextPieceAt = 878;
    /// `(text, delimiter)`: the number of pieces of the text split by the delimiter.
    TextPieceCount = 879;
    /// `(text, quote)`: the text between two copies of the quote, `"` by default.
    TextQuote = 880;
    /// `(text)`: the text without a pair of matching surrounding quotes.
    TextUnquote = 881;
    /// `(text)`: the text without control characters.
    TextStripControls = 882;
    /// `(text, other)`: whether the characters of the text occur in the other in order.
    TextIsSubsequence = 883;
    /// `(text)`: the multiplicative hash of the code points.
    TextHashCodes = 884;
    /// `(text, pattern, folded)`: whether the text matches a pattern with `*` and `?` wildcards.
    TextWildcard = 885;
    /// `(text, other)`: the share of two-character pairs the texts have in common.
    TextSimilarity = 886;
    /// `(path)`: the extension of the last component.
    PathExtension = 887;
    /// `(path)`: the path without its extension.
    PathStem = 888;
    /// `(path)`: the last component.
    PathFile = 889;
    /// `(path)`: the path without its last component.
    PathDirectory = 890;
    /// `(path, part)`: two parts joined by one slash.
    PathJoin = 891;
    /// `(path)`: whether the path starts at a root, a scheme or a drive.
    PathIsAbsolute = 892;
    /// `(text, prefix)`: the text with a prefix on every non-empty line.
    TextIndent = 893;
    /// `(text, part)`: whether the lowercased text contains the lowercased part.
    TextContainsFolded = 894;
    /// `(text, part)`: the number of non-overlapping lowercased occurrences.
    TextCountFolded = 895;
    /// `(text, part, from)`: the position of the lowercased part in the lowercased text, or -1.
    TextFindFolded = 896;
    /// `(text, sep, limit)`: as `TextSplit`, where the limit counts splits rather than pieces.
    TextSplitMax = 897;
    /// `(name, host, record kind, camel, exact doubles)`: the object of the native module `name` the embedder
    /// registered (`lumen_bind` `#[module]`, feature `aot-bind`), or NIL when there is none.
    /// `host` is the `lumen_bind` host name its `only`, `skip` and `rename` lists use. Records
    /// come back as tables of `record kind`, and are read from those, OBJECT and VALUE tables.
    /// VALUE records keep their fields as elements, in declaration order.
    /// `camel` is true where members and record fields are spelled in camelCase. With `exact doubles`
    /// integer results are doubles, and one that a double may not hold exactly raises DOMAIN
    /// ([`MSG_INEXACT_INTEGER`]).
    BoundModule = 904;
    /// `(index, body, name, member, host, record kind, camel, exact doubles)`: give a function of that module that has
    /// this text for its body the number `index` under [`BOUND_NATIVE`]. A program does so before anything else, for each number from zero. One that is
    /// missing leaves its number unused.
    BoundFunction = 924;
    /// The 64-bit number that arithmetic takes the argument for, or the error it raises for one that is none.
    ToDouble = 925;
}

// `JsonParse` options.
/// Accept `NaN`, `Infinity` and `-Infinity`.
pub const JSON_ALLOW_CONSTANTS: u32 = 1;
/// Accept control characters in strings.
pub const JSON_LENIENT_STRINGS: u32 = 2;
/// Accept comments and trailing commas.
pub const JSON_COMMENTS: u32 = 4;

// `JsonStringify` flags.
/// Write object members in the order of their key texts.
pub const JSON_SORT_KEYS: u32 = 1;
/// Escape every character outside printable ASCII.
pub const JSON_ASCII_ONLY: u32 = 2;
/// Write NaN and the infinities as `NaN`, `Infinity` and `-Infinity`. Otherwise `null`.
pub const JSON_NAN_CONSTANTS: u32 = 4;
/// Raise DOMAIN for NaN and the infinities.
pub const JSON_NAN_ERRORS: u32 = 8;
/// Raise TYPE for a value without a JSON form. Otherwise it is skipped in objects and null in lists.
pub const JSON_UNSUPPORTED_ERRORS: u32 = 16;
/// Maps are objects.
pub const JSON_MAPS_AS_OBJECTS: u32 = 32;
/// Objects are objects.
pub const JSON_OBJECTS_AS_OBJECTS: u32 = 64;
/// Tables that are no object are written as an empty object.
pub const JSON_OPAQUE_AS_EMPTY: u32 = 128;
/// A cycle raises TYPE. Otherwise DOMAIN.
pub const JSON_CYCLE_IS_TYPE_ERROR: u32 = 256;
/// An indent is at most ten units wide.
pub const JSON_CLAMP_INDENT: u32 = 512;
/// A key that is no text, number, boolean or empty value is skipped. Otherwise TYPE.
pub const JSON_SKIP_BAD_KEYS: u32 = 1024;
/// The flags of `JsonStringify` when absent.
pub const JSON_DEFAULT_WRITE: u32 = JSON_OBJECTS_AS_OBJECTS | JSON_OPAQUE_AS_EMPTY | JSON_CYCLE_IS_TYPE_ERROR | JSON_CLAMP_INDENT;

// `RegexReplace` and `RegexSplit` flags.
/// Replace every match.
pub const REGEX_ALL: u32 = 1;
/// A text replacement expands `$$`, `$&`, `` $` ``, `$'`, `$n` and `$<name>`.
pub const REGEX_TEMPLATE: u32 = 2;
/// A function replacement receives `(captures, index, text, groups)`.
pub const REGEX_LIST_ARGUMENTS: u32 = 4;
/// `RegexSplit` splits at every match, empty ones included, and `limit` counts splits.
pub const REGEX_EVERY_MATCH: u32 = 8;

/// Element kinds of a typed view, in the order of the shared element table.
pub const ELEM_I8: u32 = 0;
pub const ELEM_U8: u32 = 1;
pub const ELEM_U8_CLAMPED: u32 = 2;
pub const ELEM_I16: u32 = 3;
pub const ELEM_U16: u32 = 4;
pub const ELEM_I32: u32 = 5;
pub const ELEM_U32: u32 = 6;
pub const ELEM_F16: u32 = 7;
pub const ELEM_F32: u32 = 8;
pub const ELEM_F64: u32 = 9;
pub const ELEM_I64: u32 = 10;
pub const ELEM_U64: u32 = 11;
/// Flags of a typed view. A lenient view converts stored numbers by wrapping, ignores writes
/// outside it and reads nothing there; otherwise they raise. A tracking view takes its length
/// from its buffer.
pub const TYPED_LENIENT: u32 = 1;
pub const TYPED_TRACKING: u32 = 2;
/// Set once a view is released.
pub const TYPED_RELEASED: u32 = 4;
/// An out-of-range integer store signals overflow instead of a domain error.
pub const TYPED_RANGE_OVERFLOW: u32 = 8;
/// Kind name of a class table in literal text: `<name 'Class'>`. A language that names none keeps the object form.
pub const NAME_CLASS: u8 = 32;

/// With an `ON_*` kind added: what the language calls values of the kind where that differs from the name of their type.
pub const NAME_LABEL: u8 = 64;
/// With an `ON_*` kind added: the same for what steps over a value of the kind. With `ON_FIBER`, for a generator that waits.
pub const NAME_STEPS: u8 = 96;
/// With an `ELEM_*` kind added: the same for a view over numbers of the kind.
pub const NAME_VIEW: u8 = 128;
/// With `GENERATOR_BODY` and `ASYNC_BODY` added: the same for a function with such a body.
pub const NAME_BODY: u8 = 160;

/// Roles in the kind names section that name fields of results built by the
/// runtime. An absent role uses the plain English word: `value`, `done`,
/// `then`, `status`, `reason`, `errors`, `fulfilled`, `rejected`.
pub const NAME_VALUE: u8 = 240;
/// With FIELD_ROLES: the field whose assignment replaces the prototype of an object. Reads are the program's to answer.
pub const NAME_PROTOTYPE: u8 = 248;
/// With FIELD_ROLES: the own field of an object that holds the value it stands for. Numbers, text, lists and
/// other builtin operations take that value in place of the object when the object has no role of its own for them.
pub const NAME_BOXED: u8 = 249;
/// The name of the type of nil in error messages and type names, when it differs from how nil is written.
pub const NAME_NIL_TYPE: u8 = 250;
/// The name of the type of a library function.
pub const NAME_NATIVE: u8 = 251;
pub const NAME_DONE: u8 = 241;
pub const NAME_THEN: u8 = 242;
pub const NAME_STATUS: u8 = 243;
pub const NAME_REASON: u8 = 244;
pub const NAME_ERRORS: u8 = 245;
pub const NAME_FULFILLED: u8 = 246;
pub const NAME_REJECTED: u8 = 247;

/// The TypeName category for words that need neither a payload lookup nor
/// a hook. The method table may group these categories differently.
pub(crate) fn simple_type_kind(tag: u32) -> Option<u8> {
    Some(match tag {
        NIL | HOLE => ON_NIL,
        NULL => ON_NULL,
        BOOL => ON_BOOL,
        INT | INT32 => ON_INTEGER,
        NUM | FLOAT32 => ON_NUMBER,
        NATIVE => ON_FUNCTION,
        SHORT => ON_TEXT,
        _ => return None,
    })
}

/// Resolve the same language-specific spelling in the runtime and compiler.
pub(crate) fn declared_type_name<T>(kind: u8, tag: u32, named: impl Fn(u8) -> Option<T>) -> Option<T> {
    (kind == ON_NIL).then(|| named(NAME_NIL_TYPE)).flatten()
        .or_else(|| (tag == NATIVE).then(|| named(NAME_NATIVE)).flatten())
        .or_else(|| named(kind))
        .or_else(|| (kind == ON_INTEGER).then(|| named(ON_NUMBER)).flatten())
        .or_else(|| (kind == ON_NULL).then(|| named(ON_NIL)).flatten())
}


/// Hook names are resolved by role. A frontend maps its spelling of a role
/// (a metamethod, dunder or well-known method) to one of these.
pub const HOOKS: usize = 64;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Hook {
    Add, Sub, Mul, Div, IDiv, Mod, Pow, And, Or, Xor, Shl, Shr,
    /// The same operators with a foreign left operand.
    ReflectedAdd, ReflectedSub, ReflectedMul, ReflectedDiv,
    Neg, Invert, Eq, Lt, Le, Gt, Ge, Len, Concat,
    GetIndex, SetIndex, DeleteIndex, GetMissing, Call, Construct, Initialize,
    Iterate, Next, Contains, ToText, ToRepresentation, Truth,
    /// Whether a class has the instance: `role(value)`, with the class as its receiver. It replaces
    /// [`Service::InstanceOf`].
    HasInstance,
    /// Assigning a key the object does not hold. SetIndex runs for every assignment.
    SetMissing,
    /// A value that replaces the prototype for readers, and forbids replacing it.
    Protect,
    /// A text naming the weak parts of a table: `k` keys, `v` values.
    Weak,
    /// Closing an iterator that stops early. Its result is awaited by an asynchronous loop.
    Return,
    /// With FIELD_ROLES, replaces the field read of objects whose prototypes define it: `(object, name)`.
    /// A MISSING_FIELD error then falls through to `GetMissing`.
    FieldRead,
    /// With FIELD_ROLES, replaces field assignment: `(object, name, value)`.
    FieldWrite,
    /// With FIELD_ROLES, replaces field deletion: `(object, name)`.
    FieldErase,
    /// With FIELD_ROLES, a member found on a prototype whose own prototypes define this role is replaced
    /// by `role(member, receiver, owner)`: the receiver is NIL for a read through a class, and the owner is
    /// the class that was asked.
    MemberRead,
    /// With FIELD_ROLES, a member with this role takes assignments before the receiver's own entries:
    /// `role(member, receiver, value)`.
    MemberWrite,
    /// With FIELD_ROLES, a member with this role takes deletions: `role(member, receiver)`.
    MemberErase,
    /// The hash of an object that is a key: `role(object)`, an integer. Keys of such objects compare
    /// with `Eq`.
    Hash,
    /// The equality of objects that are keys or searched for as values, next to `Hash`: `role(a, b)`, a
    /// boolean. Without it, keys with a `Hash` role compare with `Eq`.
    KeyEq,
    /// A number asked of an object: `role(object)`, a float.
    ToFloat,
    /// An integer asked of an object: `role(object)`, an integer.
    ToInteger,
    /// An integer asked of an object where only exact integers are accepted; tried after `ToInteger`.
    ToIndex,
    /// The name of a global function that answers an arithmetic operation no rule covers: `(op, a, b)`, a
    /// one element tuple holding the result, or NIL when it does not apply.
    ArithOther,
    /// The name of a global function that builds the key an object receives for a slice: `(start, stop, step)`, each
    /// NIL when omitted.
    SliceKey,
    /// The name of a global function that runs an in-place operation on an object: `(op, a, b)`, a one element tuple
    /// holding the result, or NIL when the object has no such operation.
    InplaceOp,
    /// How an object formats itself: `role(object, spec)`, the text. `spec` is empty when none was given.
    Format,
    /// The absolute value of an object: `role(object)`.
    Abs,
    /// The iterator for asynchronous iteration: `role(object)`. Its `Next` hook returns what the loop awaits:
    /// a record with the `done` and `value` roles (ITERATOR_RECORDS), or else the value, and the iteration
    /// ends when that is rejected with [`STOPPED`].
    IterateAsync,
    /// The name of a global function that answers the read of a field which nothing else has: `(object, name)`.
    Absent,
    /// An error sent to an iterator that something delegates to: `role(object, error)`, answered as `Next`
    /// is. Where a language names it, an iterator without it is closed and the delegation fails.
    Throw,
    /// The iterator an object is awaited through: `role(object)`. The awaiting function suspends with every
    /// value it yields and continues with its result. Where a language names it, awaiting an object without
    /// it raises MSG_NOT_AWAITABLE. Otherwise such an object is its own result.
    Await,
    /// The number, text or other primitive that an object stands for (OBJECT_PRIMITIVES): `role(object, preferred)`,
    /// where the operation prefers "number", "string" or neither ("default").
    ToPrimitive,
}
const _: () = assert!(Hook::ToPrimitive as usize + 1 == HOOKS);
// A table keeps the hooks it lacks as one bit each.
const _: () = assert!(HOOKS <= 64);

/// Section tags of a module image. All integers are little endian.
///
/// `MAGIC u32, VERSION u32, rules u128`, then counts and records in this order:
/// * constants: `u32 n`, each `u8 tag` and: nothing (NIL, NULL, HOLE), `u8`
///   (BOOL), `u64` (INT, NUM or BIG_UINT with the bigint service),
///   `u32` (INT32, FLOAT32, NATIVE), or
///   `u32 length, bytes` (REF: text in the module's unit mode), or one of the
///   `CONST_*` records below. A composite refers to constants that come before it.
/// * functions: `u32 n`, each `u32 name constant, u32 flags, u16 registers,
///   u16 parameters, u16 required, u16 upvalues, u16 parameter names,
///   u16 positional-only parameters, u16 named-only parameters, u16 defaults`, then one
///   `u32` constant per parameter name, then one `u32` constant per default ([`NONE`] for a
///   parameter without a constant default; the default of parameter `i` is entry `i`).
///   With [`HAS_SOURCE`], three more `u32` words give a text constant, the starting byte
///   and the exclusive ending byte of the function within it.
/// * globals: `u32 n`, each `u32 name constant, u32 value word`. The value
///   word is [`NONE`] for a library (an empty map), `NONE - 1` for an error
///   class, `NONE - 2` for a callable library, a function index with
///   [`FUNCTION_GLOBAL`] set, or a constant. A callable library is a table
///   whose prototype carries the Call and Construct hooks. Two more records
///   follow it, with the same name and the constants of the Call intrinsic and
///   of the Construct intrinsic (NIL for none). A hook that is an intrinsic
///   receives only the arguments. A
///   name containing a zero byte is a path: `library\0field` defines `field`
///   in the library map defined by an earlier record (nested further by more
///   zero bytes). An error class spelled `name\0\0base` is named `name` and
///   derives from the global `base` (a path too) defined by an earlier record.
/// * methods: `u32 n`, each `u8 receiver kind, u32 name constant, u32 intrinsic`
/// * hooks: `u32 n`, each `u8 hook, u32 name constant`
/// * kind names: `u32 n`, each `u8 receiver kind, u32 name constant`
/// * error classes: `u32 n`, each `u32 error code, u32 name constant`
/// * callees: `u32 n`, each a text constant spelling the callee of a call site
///   (a call's `c` holds the site plus one from [`SITE_SHIFT`] up)
/// * exports: `u32 n`, each `u32 name constant`, resolved as a global
/// * rule sets: `u32 n`, each a `u128` that differs from the header's only in flags that do not
///   describe data ([`Rules::DATA`]). Set `k` of [`RULES`] is the header's for 0, else record `k - 1`.
/// * statics: `u32`, how many words of its own the program has, at most [`STATICS`]
/// * members relied on: `u32 n`, each `u32 name constant` of a global, `u32 name constant` of a member and the
///   `u32 constant` that it holds, see [`CallStack::library`]
/// * sites: `u32`, how many [`Method`] records the program uses
/// * regular expressions: `u32 n`, each `u32 text constant` of the source and `u32 text constant` of the flags, in
///   order. `lumen_v1_module_code` can be given code for them, see [`PATTERN_CODE`]
///
/// Constant tags beyond the word tags. BIG: `u8 sign (1 negative), u32 length,
/// little endian magnitude`. BYTES: `u32 length, bytes`. LIST, TUPLE, SET and
/// FROZEN_SET: `u32 count`, then a `u32` constant each. MAP: `u32 count`, then a
/// key and a value constant each. Every composite is immutable and created once at load.
pub const CONST_BIG: u32 = 0x40;
pub const CONST_BYTES: u32 = 0x41;
/// The description of a symbol, as the text record spells text.
pub const CONST_SYMBOL: u32 = 0x47;
pub const CONST_LIST: u32 = 0x42;
pub const CONST_TUPLE: u32 = 0x43;
pub const CONST_SET: u32 = 0x44;
pub const CONST_FROZEN_SET: u32 = 0x45;
pub const CONST_MAP: u32 = 0x46;
pub const CONST_SPELLED: u32 = 0x48;

/// Which word [`CallStack::library`] has for the members of the library.
pub const LIBRARY_MEMBERS: usize = 0;
/// Which one it has for how values are gone over.
pub const LIBRARY_STEPS: usize = 1;
/// Which one it has for the methods of the library.
pub const LIBRARY_METHODS: usize = 2;
/// How many there are.
pub const LIBRARY_WORDS: usize = 3;

pub const MAGIC: u32 = 0x3144_4d4c;
pub const IMAGE_VERSION: u32 = 21;

/// Optional records of a managed program. The encoder reports their union in
/// the runtime manifest. The loader still checks the corresponding counts,
/// flags and tags before accepting an image with a specialized runtime.
#[cfg(any(feature = "aot-runtime-manifest", feature = "aot-dynamic-base"))]
pub mod image_requirements {
    pub const SCALARS: u32 = 1 << 0;
    pub const COMPOSITES: u32 = 1 << 1;
    pub const SYMBOLS: u32 = 1 << 2;
    pub const ESCAPES: u32 = 1 << 3;
    pub const ARGUMENTS: u32 = 1 << 4;
    pub const SOURCE: u32 = 1 << 5;
    pub const GLOBALS: u32 = 1 << 6;
    pub const METHODS: u32 = 1 << 7;
    pub const HOOKS: u32 = 1 << 8;
    pub const KINDS: u32 = 1 << 9;
    /// Diagnostic names and message templates share one section.
    pub const TEMPLATES: u32 = 1 << 10;
    pub const CALLEES: u32 = 1 << 11;
    pub const EXPORTS: u32 = 1 << 12;
    pub const SETS: u32 = 1 << 13;
    pub const STATICS: u32 = 1 << 14;
    pub const RELIED: u32 = 1 << 15;
    pub const SITES: u32 = 1 << 16;
    pub const PATTERNS: u32 = 1 << 17;
    pub const UNNAMED: u32 = 1 << 18;

    pub const fn arguments(params: u16, upvalues: u16, flags: u32) -> bool {
        params != 0 || upvalues != 0 || flags & (super::Callee::GENERAL | super::MARKS_MISSING | super::VARARG) != 0
    }

    /// A runtime without an image selection reads the complete ABI.
    #[inline(always)]
    pub const fn enabled(flag: u32) -> bool {
        #[cfg(feature = "aot-specialize")]
        const MASK: u32 = match option_env!("LUMEN_AOT_IMAGE") {
            Some(s) => match u32::from_str_radix(s, 10) {
                Ok(n) => n,
                Err(_) => panic!("invalid LUMEN_AOT_IMAGE"),
            },
            None => u32::MAX,
        };
        #[cfg(not(feature = "aot-specialize"))]
        const MASK: u32 = u32::MAX;
        MASK & flag != 0
    }
}

/// How the name of a field starts that objects only have themselves: nothing inherits it or lists it, and reading or
/// replacing it where it is missing fails, as does adding it where it is not. No text of a program
/// starts like this: the two halves of a character stand apart here, which every text has as that character.
pub const OWN_NAME: &[u8] = "\0\u{10f800}\u{10fc00}".as_bytes();
/// The most statics of a program.
pub const STATICS: u32 = 1 << 16;
/// Index of no constant.
pub const NONE: u32 = u32::MAX;
/// Bit of an intrinsic word in the methods section: evaluate on field read.
pub const PROPERTY: u32 = 1 << 31;
/// Bit of a global's value word: the low bits are a function index. Checked
/// after NONE, NONE - 1 and NONE - 2.
pub const FUNCTION_GLOBAL: u32 = 1 << 30;

/// Entry points with their own signatures, called by generated wrappers and
/// by the host.
/// * `u32 lumen_v1_module_open(Context *, const u8 *image, u32 length)`
/// * `u32 lumen_v1_module_code(Context *, u32 function, Body body)`
/// * `u32 lumen_v1_module_run(Context *, u32 function)`: run module code
/// * `u32 lumen_v1_module_call(Context *, u32 export, const f64 *, u32 count, f64 *out)`
/// * `const Word *lumen_v1_lookup_identity(const Context *, const Word *map, const Word *key)`
///   gives generated scalar code a borrowed plain map hit, or null.
///   Keep both inputs alive. Do not retain it across any guest effect,
///   mutation, release or collection.
/// * `const Word *lumen_v1_lookup_name(const Context *, const Word *on, const Word *key)`
///   applies the same lifetime contract to a plain named read. A proven
///   absence yields a NIL word. Null requires ordinary lookup.
/// * `u32 lumen_v1_entry_method(Context *, Word *callee, u32 c)`: run a method of a map or set called
///   with its receiver, or return 0 when the general call has to
/// * `const Word *lumen_v1_entry_get(const Context *, const Word *map, const Word *key)`: what the method of
///   the library that reads a map gives, under the rules of `lumen_v1_lookup_identity`
/// * `u32 lumen_v1_entry_edit(Context *, u32 id, u32 kinds, const Word *on, const Word *key, const Word *value)`:
///   the other methods of maps and sets, 0 when the call has to run
/// * `u32 lumen_v1_entry_put_at(Context *, u32 kinds, const Word *on, i64 key, const Word *value)`: the same for what
///   puts a value for a key that is an integer into an ordinary container. A set takes no value
/// * `u32 lumen_v1_method(const Context *, u32 id, u32 kinds, const Word *on, const Word *first, const Word *second,
///   Word *result)`: what a method of the library does with a text, a number or a list of nothing but elements, when
///   `kinds` has that kind and where that runs no code of the program. For a list `id` is that for texts, see
///   [`Intrinsic::for_lists`]. Arguments that are not given are null, and `result` is null when nothing takes that. 0
///   with nothing done requests the original call
/// * `u32 lumen_v1_search(const Context *, u32 id, u32 kinds, const Word *on, const Word *needle)`: a plain search in a
///   text or, when `kinds` has that kind, in the elements of a list. 0 requests the original call, otherwise position
///   plus 2, a boolean (1 false, 2 true) or an order plus 3
/// * `double lumen_v1_read_number(const Context *, u32 id, const Word *text, const Word *radix)`: the number that the
///   conversion `id` of the library reads in a text. `radix` is null without that argument. NaN requests the original
///   call, also where the text spells no number
/// * `u32 lumen_v1_entry_next(Context *, const Word *iterator, Word *scratch, Word *first, Word *second)`: a step
///   of a private cursor over a map or set. The parts of a pair go to `first` and `second`, and anything else to
///   `first`, with `second` null. It returns 0, with nothing changed, when [`Service::Next`] has to tell
/// * `const Word *lumen_v1_item_get(const Context *, const void *object, i64 index)`: what a read of the object of a
///   [`REF`] at an index counted from zero gives, under the rules of `lumen_v1_lookup_identity`: the field of an
///   ordinary object that the index spells, or NIL where a list or such an object has nothing
/// * `u32 lumen_v1_list_grow(void *object)`: have the list that is the object of a [`REF`] make room for one more element.
///   0, with nothing changed, when what appends one has to do that
/// * `u32 lumen_v1_module_status(Context *, char *out, u32 capacity)`: format the
///   pending exception for a host as `ClassName: message`. It returns the
///   bytes written (zero-terminated), or the length needed when `out` is null
///   or `capacity` is 0, and consumes the exception only when it wrote it
/// * `void lumen_v1_set_output(Context *, Output)` with
///   `void output(u32 channel, const u8 *bytes, u32 length)`
/// * `void lumen_v1_set_clock(Context *, Clock)` with `double clock(u32 source)`: source 0 is a
///   monotonic clock and 1 the wall clock, both in seconds. Without one the clocks read 0
/// * `void lumen_v1_set_stack(Context *, u32 bytes)`: native stack the program may use below the
///   caller, 512 KiB when unset. Deeper calls raise STACK_LIMIT
/// * `u32 lumen_v1_run_jobs(Context *, u32 limit, u32 *ran)`
pub const ENTRY_POINTS: &[&str] = &[
    "lumen_v1_module_open", "lumen_v1_module_code", "lumen_v1_module_run", "lumen_v1_module_call",
    "lumen_v1_lookup_identity", "lumen_v1_lookup_name", "lumen_v1_entry_method", "lumen_v1_entry_get", "lumen_v1_entry_edit",
    "lumen_v1_entry_put_at", "lumen_v1_entry_next", "lumen_v1_item_get", "lumen_v1_list_grow", "lumen_v1_method", "lumen_v1_search",
    "lumen_v1_read_number",
    "lumen_v1_module_status", "lumen_v1_set_output", "lumen_v1_set_clock", "lumen_v1_set_stack", "lumen_v1_run_jobs",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_and_intrinsic_ids_are_unique() {
        assert!(Intrinsic::from_id(PRIVATE_ENTRIES).is_none());
        for (i, s) in Service::ALL.iter().enumerate() {
            assert!(s.symbol().starts_with("lumen_d1_"));
            assert!(Service::ALL[..i].iter().all(|o| *o as u32 != *s as u32 && o.symbol() != s.symbol()));
        }
        for &f in Intrinsic::ALL {
            assert_eq!(Intrinsic::from_id(f as u32), Some(f));
        }
    }

    #[test]
    fn packed_rules_do_not_overlap_the_flags() {
        let r = Rules::new(2, 2, NumberFormat::Invariant).with(Rules::FALSY_ZERO);
        assert_eq!((r.index(), r.units(), r.format()), (2, 2, NumberFormat::Invariant));
        assert!(r.has(Rules::FALSY_ZERO) && !r.has(Rules::FALSY_NAN));
    }
}

impl Intrinsic {
    /// Whether it is a method of functions that calls them with a receiver.
    pub fn calls_receiver(self) -> bool { matches!(self, Self::CallWithReceiver | Self::ApplyWithReceiver) }

    /// The optional runtime Cargo feature of `lumen-vm` that implements this intrinsic, when it is not part of
    /// the base dynamic runtime. A target runtime built without it raises UNSUPPORTED.
    pub fn runtime_feature(self) -> Option<&'static str> {
        let id = self as u32;
        Some(match area(id) {
            Area::BindModule | Area::BindFunction => "aot-bind",
            Area::Json => "aot-json",
            Area::Regex | Area::Patterns => "aot-regex",
            Area::Extra if (706..=712).contains(&id) => "aot-regex",
            Area::BytesOps if matches!(id, 596 | 597) => "aot-compress",
            Area::BytesOps if id == 599 => "aot-digest",
            Area::DecimalOps => "aot-decimal",
            Area::Big => "aot-bigint",
            _ if matches!(id, 714 | 756 | 911) => "aot-normalize",
            Area::BytesOps | Area::MemoryOps | Area::Buffer | Area::TypedOps => "aot-buffer",
            _ if self.takes_list() => "aot-fiber",
            Area::Math | Area::Bits => "aot-lib-math",
            Area::Collections => "aot-lib-collections",
            Area::Random => "aot-lib-rng",
            Area::Scalar => "aot-lib-scalar",
            Area::Braces => "aot-lib-braces",
            Area::Codec => "aot-lib-codec",
            Area::Numeric => "aot-lib-numeric",
            Area::Classes => "aot-lib-classes",
            Area::Value => "aot-lib-value",
            Area::Iteration if self == Self::Sorted => "aot-lib-sort",
            Area::Sorts => "aot-lib-sort",
            Area::Clock => "aot-lib-clock",
            Area::Times => "aot-lib-times",
            Area::Output => "aot-lib-output",
            Area::Basic | Area::Number => "aot-lib-basic",
            Area::Lists => "aot-lib-lists",
            Area::Maps => "aot-lib-maps",
            Area::Objects => "aot-lib-objects",
            Area::Concat | Area::Text => "aot-lib-text",
            Area::Iteration => "aot-lib-iteration",
            Area::Extra => "aot-lib-extra",
            _ => return None,
        })
    }

    pub(crate) const fn takes_list(self) -> bool { matches!(self as u32, 352..=399 | 783..=784 | 795) }

    /// Separator, line ending and output channel of plain display operations.
    pub(crate) const fn output(self) -> Option<(&'static str, &'static str, u32)> {
        Some(match self {
            Self::Print => (" ", "\n", 0),
            Self::PrintJoined => ("", "\n", 0),
            Self::PrintTabs => ("\t", "\n", 0),
            Self::Write => ("", "", 0),
            Self::PrintError => (" ", "\n", 1),
            _ => return None,
        })
    }
}

/// The parts of the library that run the intrinsics. A build without a feature has none in some of them.
#[allow(dead_code)]
#[derive(Clone, Copy)]
pub(crate) enum Area {
    Absent, Output, Sorts, Patterns, Objects, Concat, Lists, Extra, Collections, Random, Scalar, Braces, Math,
    BytesOps, DecimalOps, Big, Text, Maps, Iteration, Bits, Codec, Json, Regex, MemoryOps, TypedOps, Buffer,
    Value, Classes, Basic, Numeric, Nothing, Clock, Times, Number, BindModule, BindFunction,
}

pub(crate) const fn area(id: u32) -> Area {
    if let Some(op) = Intrinsic::from_id(id) {
        if op.output().is_some() || matches!(op, Intrinsic::PrintWith) { return Area::Output; }
    }
    match id {
        24 | 28 => Area::Clock,
        171 | 172 | 777 | 908..=910 => Area::Sorts,
        560..=566 | 572 | 573 => Area::Patterns,
        567 | 569 | 570 => Area::Objects,
        571 => Area::Concat,
        703 => Area::Lists,
        700..=730 => Area::Extra,
        760..=779 => Area::Collections,
        780..=782 | 785..=788 => Area::Random,
        830..=903 => Area::Scalar,
        789..=790 => Area::Braces,
        568 => Area::Math,
        585..=587 | 593..=595 => Area::Math,
        640..=650 => Area::Math,
        590..=592 | 596..=598 => Area::BytesOps,
        651..=659 => Area::BytesOps,
        599 => Area::BytesOps,
        600 => Area::DecimalOps,
        575..=584 => Area::Big,
        32..=95 => Area::Math,
        96..=159 | 911 | 914 => Area::Text,
        160..=223 => Area::Lists,
        224..=255 => Area::Maps,
        256..=287 => Area::Iteration,
        288..=319 | 612..=625 => Area::Objects,
        320..=351 => Area::Bits,
        400..=447 => Area::Codec,
        448..=463 => Area::Json,
        464..=472 => Area::Regex,
        820..=827 => Area::MemoryOps,
        473..=479 | 731..=739 | 800..=817 => Area::TypedOps,
        480..=505 => Area::Buffer,
        506..=511 | 545..=552 => Area::Value,
        680..=682 | 698 => Area::Objects,
        660..=679 => Area::Classes,
        1..=31 | 512..=659 | 680..=699 | 907 => Area::Basic,
        740..=759 => Area::Numeric,
        1100 => Area::Nothing,
        905 | 906 | 912 | 913 | 915 | 920..=923 => Area::Objects,
        916..=919 => Area::Times,
        925 => Area::Number,
        904 => Area::BindModule,
        924 => Area::BindFunction,
        _ => Area::Absent,
    }
}
