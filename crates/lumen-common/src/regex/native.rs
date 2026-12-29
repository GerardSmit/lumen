//! Machine code for patterns: what it is called with, when a pattern gets some, and what helps it while
//! it runs. An embedder with a code generator gives a pattern its [`Maker`], which makes the code from
//! the [`Form`] of the pattern. A program that was compiled ahead of time has the code of its patterns already, and
//! hands that over ([`Regex::with_code`](super::Regex::with_code)).

use super::form::{Form, Like, Needed, Set};
use super::ir::Node;
use super::limits::{self, BacktrackLimit};
use super::matcher::{ExecOptions, Mode, ReInput, STEP_BASE, STEP_PER_ELEM};
use super::program::Options;
pub use super::runner::UNSET;
use crate::abort::Abort;
use crate::search::Needle;
use alloc::{boxed::Box, vec::Vec};
use core::cell::{Cell, OnceCell};
use core::ffi::c_void;

/// The bytes of an element of the input.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Width {
    One,
    Two,
    Four,
}

/// What the code of a pattern is called with.
#[repr(C)]
pub struct Call {
    pub input: *const c_void,
    /// The elements of the input, fewer than [`UNSET`].
    pub end: usize,
    /// The first and the last position to begin a match at.
    pub start: usize,
    pub last: usize,
    /// A match ends here or behind it,
    pub least_end: usize,
    /// and not here.
    pub not_at: usize,
    /// The tables that the code came with.
    pub tables: *const u8,
    /// Memory for the ways that are left to try, and how much of it there is in bytes.
    pub stack: *mut u32,
    pub room: usize,
    /// The work to do until [`poll`] is asked.
    pub fuel: isize,
    left: u64,
    memory: *mut Vec<u32>,
    /// The start and the end of each group, as many as there are; all [`UNSET`] at first.
    pub slots: [u32; 0],
}

/// The code gives back whether there is a match, or [`STOPPED`].
pub type Entry = unsafe extern "C" fn(*mut Call) -> u64;
pub const STOPPED: u64 = 2;

/// The code of a pattern, or a compile to it that is under way.
pub trait Native {
    /// Where to call it and its tables, once it is there; `Some(None)` when it never will be.
    fn ready(&self) -> Option<Option<(Entry, *const u8)>>;
}

/// What makes the code of a pattern.
#[derive(Clone, Copy)]
pub struct Maker {
    /// Makes it for inputs of a width.
    pub make: fn(Form, Width) -> Option<Box<dyn Native>>,
    /// The steps that a pattern takes without it first.
    pub steps: u32,
}

/// What a pattern knows of its code.
pub(super) struct Natives {
    node: Node,
    pub maker: Option<Maker>,
    steps: Cell<u32>,
    widths: [Slot; 3],
    lead: OnceCell<Option<Lead>>,
}

#[derive(Default)]
struct Slot {
    code: Cell<Option<(Entry, *const u8)>>,
    /// None when there is none to be.
    asked: OnceCell<Option<Box<dyn Native>>>,
}

impl Natives {
    pub fn new(node: Node) -> Natives {
        Natives { node, maker: None, steps: Cell::new(0), widths: Default::default(), lead: OnceCell::new() }
    }

    pub fn form(&self, groups: usize, options: &Options) -> Option<Form> {
        Form::of(&self.node, groups, options)
    }

    /// Of a pattern with code.
    #[inline(always)]
    pub fn lead(&self) -> Option<&Lead> {
        self.lead.get()?.as_ref()
    }

    /// Have this code for inputs of a width, which needs no tables but its own.
    pub fn give(&self, width: Width, entry: Entry, groups: usize, options: &Options) {
        self.lead.get_or_init(|| self.form(groups, options)?.needed().map(Lead::new));
        self.widths[width as usize].code.set(Some((entry, core::ptr::null())));
    }

    /// The matcher took so many steps.
    pub fn worked(&self, steps: u64) {
        self.steps.set(self.steps.get().saturating_add(steps.min(1 << 30) as u32));
    }

    #[inline(always)]
    pub fn code(&self, width: Width, groups: usize, options: &Options) -> Option<(Entry, *const u8)> {
        let slot = &self.widths[width as usize];
        match slot.code.get() {
            None => self.look(slot, width, groups, options),
            some => some,
        }
    }

    #[cold]
    fn look(&self, slot: &Slot, width: Width, groups: usize, options: &Options) -> Option<(Entry, *const u8)> {
        let asked = match slot.asked.get() {
            Some(asked) => asked.as_ref()?,
            None => {
                let maker = self.maker?;
                if self.steps.get() < maker.steps {
                    return None;
                }
                let asked = self.form(groups, options).and_then(|form| {
                    self.lead.get_or_init(|| form.needed().map(Lead::new));
                    (maker.make)(form, width)
                });
                slot.asked.get_or_init(|| asked).as_ref()?
            }
        };
        slot.code.set(asked.ready()?);
        slot.code.get()
    }
}

/// How much work is done between two looks at the limits.
const FUEL: isize = 1 << 16;
/// The words of the memory for ways left to try at first, those kept between calls, and the most.
const STACK_FIRST: usize = 1 << 10;
const STACK_KEPT: usize = 1 << 14;
const STACK_MOST: usize = 1 << 27;

/// What the code of patterns works in.
#[derive(Default)]
pub(super) struct Memory {
    /// The call, and the slots behind it.
    call: Vec<u64>,
    stack: Vec<u32>,
}

impl Memory {
    /// Make room for a call of so many words.
    #[cold]
    fn make(&mut self, words: usize) {
        self.call.resize(words, 0);
        if self.stack.is_empty() {
            self.stack.resize(STACK_FIRST, 0);
        }
    }

    #[cold]
    fn shrink(&mut self) {
        self.stack = alloc::vec![0; STACK_FIRST];
    }
}

/// Run `code` over the first `end` elements of `input`, which are at `data`: the slots of a match.
///
/// # Safety
/// `code` was made for a pattern with so many slots and for elements as wide as these.
#[inline(always)]
pub(super) unsafe fn run<'m, I: ReInput>(
    code: (Entry, *const u8), input: I, (data, end): (*const c_void, usize), opts: &ExecOptions, lead: Option<&Lead>, slots: usize,
    memory: &'m mut Memory,
) -> Result<Option<&'m [u32]>, BacktrackLimit> {
    let words = size_of::<Call>() / 8 + slots.max(FEW).div_ceil(2);
    if memory.call.len() < words {
        memory.make(words);
    }
    let search = opts.mode == Mode::Search;
    let call = memory.call.as_mut_ptr().cast::<Call>();
    let given = Call {
        input: data,
        end,
        start: opts.start,
        last: if search { end } else { opts.start },
        least_end: if opts.mode == Mode::FullMatch { end } else { 0 },
        not_at: if opts.must_advance { opts.start } else { usize::MAX },
        tables: code.1,
        stack: memory.stack.as_mut_ptr(),
        room: 4 * memory.stack.len(),
        fuel: FUEL,
        left: STEP_BASE.saturating_add(STEP_PER_ELEM.saturating_mul(end as u64 + 1)),
        memory: &mut memory.stack,
        slots: [],
    };
    // SAFETY: the memory is as large, and the code as the caller says.
    let found = unsafe {
        call.write(given);
        match lead.filter(|lead| search && !lead.useless.get()) {
            Some(lead) => near(lead, input, end, call, || attempt(code.0, call, slots)),
            None => attempt(code.0, call, slots),
        }
    };
    if memory.stack.len() > STACK_KEPT {
        memory.shrink();
    }
    match found {
        0 => Ok(None),
        STOPPED => Err(BacktrackLimit),
        // SAFETY: they are behind the call.
        _ => Ok(Some(unsafe { core::slice::from_raw_parts((&raw const (*call).slots).cast::<u32>(), slots) })),
    }
}

/// So many slots are set at once, for which there is always room.
const FEW: usize = 4;

/// # Safety
/// `call` has so many slots, or room for [`FEW`], and is one that `code` takes.
#[inline(always)]
unsafe fn attempt(code: Entry, call: *mut Call, slots: usize) -> u64 {
    let all = unsafe { (&raw mut (*call).slots).cast::<u32>() };
    if slots <= FEW {
        unsafe { all.cast::<[u32; FEW]>().write([UNSET; FEW]) };
    } else {
        unsafe { core::slice::from_raw_parts_mut(all, slots) }.fill(UNSET);
    }
    unsafe { code(call) }
}

/// Try to match only near where the text of `lead` is.
///
/// # Safety
/// `call` is a live one.
#[inline(never)]
unsafe fn near<I: ReInput>(lead: &Lead, input: I, end: usize, call: *mut Call, attempt: impl Fn() -> u64) -> u64 {
    let mut from = unsafe { (*call).start };
    loop {
        if lead.useless.get() {
            unsafe { ((*call).start, (*call).last) = (from, end) };
            return attempt();
        }
        let Some(at) = input.find(&lead.text, from + lead.least, end) else { return 0 };
        lead.stop(at - from);
        let last = at - lead.least;
        unsafe { ((*call).start, (*call).last) = (from.max(at.saturating_sub(lead.most)), last) };
        let found = attempt();
        if found != 0 {
            return found;
        }
        from = last + 1;
    }
}

/// A text that every match has near its start. To look for that first pays where it is rare.
pub(super) struct Lead {
    text: Needle,
    /// How many elements of the match there are before it.
    least: usize,
    most: usize,
    /// How often it was found lately, and the elements passed over for that.
    stops: Cell<u32>,
    passed: Cell<usize>,
    useless: Cell<bool>,
}

/// After so many finds there have to be so many elements for each.
const STOPS: u32 = 64;
const WORTH: usize = 16;

impl Lead {
    fn new(needed: Needed) -> Lead {
        Lead {
            text: Needle::new(&needed.text),
            least: needed.least as usize,
            most: needed.most as usize,
            stops: Cell::new(0),
            passed: Cell::new(0),
            useless: Cell::new(false),
        }
    }

    #[inline]
    fn stop(&self, passed: usize) {
        let (stops, passed) = (self.stops.get() + 1, self.passed.get().saturating_add(passed));
        if stops < STOPS {
            self.stops.set(stops);
            self.passed.set(passed);
        } else {
            self.useless.set(passed < WORTH * STOPS as usize);
            self.stops.set(0);
            self.passed.set(0);
        }
    }
}

/// Make more room for the ways left to try. Whether there is.
///
/// # Safety
/// The code of a pattern asks, with what it was called with.
pub unsafe extern "C" fn grow(call: *mut Call) -> u32 {
    let call = unsafe { &mut *call };
    let stack = unsafe { &mut *call.memory };
    let more = 2 * stack.len();
    if more > STACK_MOST || stopped(more) {
        return 0;
    }
    stack.resize(more, 0);
    (call.stack, call.room) = (stack.as_mut_ptr(), 4 * more);
    1
}

/// Whether the host wants the match to end.
fn stopped(words: usize) -> bool {
    let abort = limits::poll(4 * words);
    if abort != Abort::None {
        limits::record_abort(abort);
    }
    abort != Abort::None
}

/// The fuel is used up: whether to go on.
///
/// # Safety
/// As for [`grow`].
pub unsafe extern "C" fn poll(call: *mut Call) -> u32 {
    let call = unsafe { &mut *call };
    let done = (FUEL - call.fuel) as u64;
    call.fuel = FUEL;
    match call.left.checked_sub(done) {
        Some(left) if !stopped(0) => {
            call.left = left;
            1
        }
        _ => 0,
    }
}

/// Whether `set` has `c`.
///
/// # Safety
/// `set` belongs to the form of the code that asks.
pub unsafe extern "C" fn has(set: *const Set, c: u32) -> u32 {
    u32::from(unsafe { &*set }.has(c))
}

macro_rules! same {
    ($name:ident, $ty:ty) => {
        /// Whether so many elements from the one position are like those from the other.
        ///
        /// # Safety
        /// The code of a pattern asks, of elements that the input has.
        pub unsafe extern "C" fn $name(call: *const Call, like: *const Like, a: usize, b: usize, len: usize) -> u32 {
            let (input, like) = unsafe { ((*call).input.cast::<$ty>(), *like) };
            let at = |k: usize| unsafe { u32::from(*input.add(k)) };
            u32::from((0..len).all(|k| like.same(at(a + k), at(b + k))))
        }
    };
}

same!(same_one, u8);
same!(same_two, u16);
same!(same_four, u32);

/// The helper that compares elements of a width.
pub fn same(width: Width) -> usize {
    match width {
        Width::One => same_one as *const () as usize,
        Width::Two => same_two as *const () as usize,
        Width::Four => same_four as *const () as usize,
    }
}
