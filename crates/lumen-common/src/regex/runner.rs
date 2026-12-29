//! Running patterns: where a match leaves its places, and the memory that matches use.

use super::captures::Captures;
use super::limits::BacktrackLimit;
use super::matcher::{ExecOptions, Mode, ReInput, Scratch, NO_POS};
#[cfg(any(feature = "hosted", target_pointer_width = "64"))]
use super::native;
use super::program::{Regex, Required};
use crate::search::Needle;
use alloc::{boxed::Box, vec::Vec};
use core::mem::ManuallyDrop;

/// A start or an end that is not set.
pub const UNSET: u32 = NO_POS;

/// Where each group of a match starts and ends, in elements of the input. Group 0 is the whole match.
#[derive(Clone, Copy)]
pub struct Places<'a> {
    slots: &'a [u32],
    groups: usize,
}

impl<'a> Places<'a> {
    /// The match with these [numbers](Places::numbers).
    #[inline]
    pub fn of(numbers: &'a [u32]) -> Places<'a> {
        Places { slots: numbers, groups: numbers.len() / 2 - 1 }
    }

    /// The start and the end of the match and then of each group, [`UNSET`] for one that is not set, to be kept.
    #[inline]
    pub fn numbers(&self) -> &'a [u32] {
        &self.slots[..2 * (self.groups + 1)]
    }

    #[inline]
    pub fn whole(&self) -> (usize, usize) {
        (self.slots[0] as usize, self.slots[1] as usize)
    }

    /// `None` for a group that is not set.
    #[inline]
    pub fn get(&self, group: usize) -> Option<(usize, usize)> {
        let at = &self.slots[2 * group..2 * group + 2];
        (at[0] != UNSET && at[1] != UNSET).then_some((at[0] as usize, at[1] as usize))
    }

    /// The groups beside the whole match.
    #[inline]
    pub fn groups(&self) -> usize {
        self.groups
    }

    pub(super) fn last_group(&self) -> Option<usize> {
        self.slots.get(2 * (self.groups + 1)).filter(|&&g| g != UNSET).map(|&g| g as usize)
    }
}

#[derive(Default)]
pub(super) struct Memory {
    pub scratch: Scratch,
    /// The places of a match that no machine code found.
    pub places: Vec<u32>,
    #[cfg(any(feature = "hosted", target_pointer_width = "64"))]
    pub code: native::Memory,
}

#[cfg(feature = "hosted")]
std::thread_local! {
    static KEPT: core::cell::Cell<Option<Box<Memory>>> = const { core::cell::Cell::new(None) };
}

/// What a number of matches run with, one after another. One that is kept has its memory at hand; a new one
/// takes what the last one on the thread left.
#[derive(Default)]
pub struct Runner {
    memory: ManuallyDrop<Option<Box<Memory>>>,
}

#[cold]
fn memory() -> Box<Memory> {
    #[cfg(feature = "hosted")]
    let kept = KEPT.try_with(core::cell::Cell::take).ok().flatten();
    #[cfg(not(feature = "hosted"))]
    let kept = None;
    kept.unwrap_or_default()
}

/// Keep `memory` for the next runner on the thread.
#[cold]
fn keep(memory: Box<Memory>) {
    // Without the thread's own store, as when that is gone, the memory goes too.
    #[cfg(feature = "hosted")]
    let _ = KEPT.try_with(|kept| kept.set(Some(memory)));
    #[cfg(not(feature = "hosted"))]
    drop(memory);
}

impl Runner {
    /// Match `input`: the places of the first match that `opts` asks for, or `None` when there is none.
    #[inline(always)]
    pub fn exec<I: ReInput>(&mut self, re: &Regex, input: I, opts: &ExecOptions) -> Result<Option<Places<'_>>, BacktrackLimit> {
        let n = opts.end.map_or(input.len(), |e| e.min(input.len()));
        if opts.start > n || n >= NO_POS as usize {
            return Ok(None);
        }
        let memory = &mut **self.memory.get_or_insert_with(memory);
        let groups = re.ngroups;
        if let Some((needle, Required::Whole)) = re.literal.as_ref().filter(|_| opts.mode != Mode::FullMatch && !opts.must_advance) {
            return Ok(find(re, needle, input, n, opts, &mut memory.places));
        }
        #[cfg(any(feature = "hosted", target_pointer_width = "64"))]
        if let Some((data, width)) = input.data() {
            if let Some(code) = re.natives.code(width, groups, &re.options) {
                // SAFETY: it is the code of this pattern for elements as wide as these.
                let slots = unsafe { native::run(code, input, (data, n), opts, re.natives.lead(), re.nslots, &mut memory.code) }?;
                return Ok(slots.map(|slots| Places { slots, groups }));
            }
        }
        if re.byte_run {
            if let (Some(bytes), Some(lut)) = (input.bytes(), &re.first_lut) {
                let bytes = &bytes[opts.start..n];
                let accepts = |b: &u8| lut[*b as usize];
                let skip = match opts.mode {
                    Mode::Search => match re.starts {
                        Some(starts) => starts.find(bytes),
                        None => bytes.iter().position(accepts),
                    },
                    _ => bytes.first().filter(|b| accepts(b)).map(|_| 0),
                };
                let Some(skip) = skip else { return Ok(None) };
                let end = bytes[skip + 1..].iter().position(|b| !accepts(b)).map_or(bytes.len(), |i| skip + 1 + i);
                // The four instructions of the run count towards the poll too.
                if (end - skip) as u64 + 4 >= super::matcher::CHECK_INTERVAL { poll_run()?; }
                #[cfg(any(feature = "hosted", target_pointer_width = "64"))]
                re.natives.worked(end as u64 + 4);
                if opts.mode == Mode::FullMatch && end != bytes.len() { return Ok(None); }
                return Ok(Some(single(re, &mut memory.places, opts.start + skip, opts.start + end)));
            }
        }
        Ok(re.walk(input, n, opts, memory)?.then_some(Places { slots: &memory.places, groups }))
    }
}

/// The match of a pattern that is the text `needle` alone, in the first `n` elements.
#[inline(never)]
fn find<'m, I: ReInput>(re: &Regex, needle: &Needle, input: I, n: usize, opts: &ExecOptions, places: &'m mut Vec<u32>) -> Option<Places<'m>> {
    let (start, len) = (opts.start, needle.text().len());
    if len > n - start { return None; }
    let is_here = || needle.text().iter().enumerate().all(|(k, &b)| input.at(start + k) == u32::from(b));
    let at = match opts.mode {
        Mode::Search => input.find(needle, start, n)?,
        _ => is_here().then_some(start)?,
    };
    Some(single(re, places, at, at + len))
}

fn single<'m>(re: &Regex, places: &'m mut Vec<u32>, start: usize, end: usize) -> Places<'m> {
    places.clear();
    places.resize(re.nslots, UNSET);
    (places[0], places[1]) = (start as u32, end as u32);
    Places { slots: places, groups: re.ngroups }
}

#[cold]
fn poll_run() -> Result<(), BacktrackLimit> {
    let abort = super::limits::poll(0);
    if abort == crate::abort::Abort::None { return Ok(()); }
    super::limits::record_abort(abort);
    Err(BacktrackLimit)
}

impl Drop for Runner {
    #[inline(always)]
    fn drop(&mut self) {
        if let Some(memory) = self.memory.take() {
            keep(memory);
        }
    }
}

impl Regex {
    /// Match `input` and return the capture spans (element indices), or `None` for no match.
    pub fn exec<I: ReInput>(&self, input: I, opts: ExecOptions) -> Result<Option<Captures>, BacktrackLimit> {
        Ok(Runner::default().exec(self, input, &opts)?.map(|places| Captures::of(&places)))
    }
}
