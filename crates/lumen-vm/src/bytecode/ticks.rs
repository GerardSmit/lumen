//! Counting what threads run, and holding them to the budget that the host gave their language
//! ([`Lang::tick_budget`]). A tick is one turn of a loop or one call of a function.
//!
//! A thread counts down to its next poll ([`Thread::poll_in`]). The interpreter takes the turns of a
//! loop off that in one go, whenever the counter of the function is on a tick boundary. Native code
//! counts every turn only when there is a budget as it is compiled, else what it ran when it polls.

use std::cell::Cell;

use lumen_common::limits::{Charged, TickBudget, WhenSpent};
use lumen_common::work::Counters;
use web_time::{Duration, Instant};

use super::debug::attn;
use super::lang::{Lang, VmError};
use super::thread::Thread;
use crate::exec::attention;
use crate::exec::tier::ENTRY_BUDGET;

/// Ticks between polls while there is a budget, at most.
#[cfg(feature = "jit")]
pub(super) const PERIOD: i64 = MOST as i64;
const MOST: u64 = 1 << 14;
/// Ticks until a thread that cannot pause where it is tries again.
const OVERDRAWN: u64 = 1 << 10;
/// How long a thread waits for its host before it looks whether the script is to stop.
const LOOK: Duration = Duration::from_millis(10);
/// What compiling a byte of source counts for.
const SOURCE_BYTE: u64 = 10;

impl<L: Lang> Thread<L> {
    /// What ran since this was asked last.
    fn take_ticks(&mut self) -> u64 {
        let ticks = (i64::from(self.poll_every) - i64::from(self.poll_in)).max(0);
        self.poll_every = self.poll_in;
        ticks as u64 + u64::from(std::mem::take(&mut self.worked))
    }

    fn poll_within(&mut self, ticks: u64) {
        self.poll_every = ticks.clamp(1, MOST) as i32;
        self.poll_in = self.poll_every;
    }

    /// With `held` the thread is held to a budget. Else it can wait with the poll for what its natives do.
    pub(super) fn polls(&mut self, held: bool) -> Counters {
        Counters {
            requests: &self.attention,
            left: &mut self.poll_in,
            had: &mut self.poll_every,
            worked: &mut self.worked,
            asks: if held { attn::POLL } else { attn::SOON },
        }
    }

    /// `turns` turns of a loop were made.
    #[inline]
    pub(super) fn turned(&mut self, turns: u32) {
        self.poll_in = self.poll_in.saturating_sub(turns as i32);
    }
}

/// Whether what `lang` runs is held to a budget.
#[inline(always)]
pub(super) fn counts<L: Lang>(lang: &L) -> bool {
    L::SAFEPOINTS && lang.tick_budget().is_some()
}

/// What ran of a script on this OS thread since its ticks were compared with the time last.
#[derive(Clone, Copy)]
struct Stretch {
    budget: usize,
    began: Instant,
    /// Nanoseconds that the thread had worked by then, or a little earlier.
    worked: Option<i128>,
    /// Ticks that the budget had counted by then.
    used: u64,
}

thread_local! {
    static STRETCH: Cell<Option<Stretch>> = const { Cell::new(None) };
    /// The time when this thread asked last how long it had worked, and the answer.
    static WORKED: Cell<Option<(Instant, Option<i128>)>> = const { Cell::new(None) };
}

/// The time between two comparisons in a script that goes on, at least. Asking how long the thread worked takes far
/// longer than to look at the clock.
const SELDOM: Duration = Duration::from_micros(500);
/// In so many nanoseconds a thread hardly sleeps.
const SHORT: i128 = 50_000;
/// Nanoseconds of work that count for a tick, whatever the script did in them.
const TICK: i128 = 1000;

/// Nanoseconds that this OS thread worked until `now`, if the system tells.
fn worked(now: Instant) -> Option<i128> {
    let worked = lumen_os::time::cpu_time_ns(true).ok();
    WORKED.set(Some((now, worked)));
    worked
}

impl Stretch {
    fn begin(budget: &TickBudget, used: u64) -> Stretch {
        let began = Instant::now();
        let worked = match WORKED.get() {
            Some((at, worked)) if began.saturating_duration_since(at) < SELDOM => worked,
            _ => worked(began),
        };
        Stretch { budget: budget.id(), began, worked, used }
    }

    fn of(budget: &TickBudget) -> Option<Stretch> {
        STRETCH.get().filter(|stretch| stretch.budget == budget.id())
    }

    /// The microseconds that the thread worked for the script until `now`.
    fn took(&self, now: Instant) -> u64 {
        let took = now.saturating_duration_since(self.began).as_nanos() as i128;
        let took = match self.worked {
            Some(before) if took > SHORT => worked(now).map_or(took, |worked| took.min(worked - before)),
            _ => took,
        };
        (took / TICK).clamp(0, u64::MAX.into()) as u64
    }

    /// What to charge on top of `ticks`: turns and calls can take long, in natives and operators.
    fn more(&self, budget: &TickBudget, ticks: u64, now: Instant) -> u64 {
        let more = self.took(now).saturating_sub(ticks);
        // Natives have charged some of it themselves.
        if more == 0 { 0 } else { more.saturating_sub(budget.used().saturating_sub(self.used)) }
    }
}

/// What to charge on top of `ticks` for the time that a script took which goes on.
fn slow(budget: &TickBudget, ticks: u64) -> u64 {
    if !budget.counts_time() {
        return 0;
    }
    let Some(stretch) = Stretch::of(budget) else { return 0 };
    let now = Instant::now();
    if now.saturating_duration_since(stretch.began) < SELDOM {
        return 0;
    }
    let more = stretch.more(budget, ticks, now);
    STRETCH.set(Some(Stretch::begin(budget, budget.used().saturating_add(ticks + more))));
    more
}

/// The safepoint of `th`: the language's own, then the budget's.
pub(super) fn poll<L: Lang>(lang: &mut L, th: &mut Thread<L>) -> Result<(), L::Value> {
    let ticks = th.take_ticks();
    th.poll_within(ENTRY_BUDGET as u64);
    let polled = lang.safepoint(th);
    match lang.tick_budget() {
        None => polled,
        Some(budget) if polled.is_err() => {
            budget.spend(ticks);
            polled
        }
        Some(budget) => {
            let budget = budget.clone();
            hold(lang, th, &budget, ticks)
        }
    }
}

fn hold<L: Lang>(lang: &mut L, th: &mut Thread<L>, budget: &TickBudget, ticks: u64) -> Result<(), L::Value> {
    let left = match budget.charge(ticks + slow(budget, ticks)) {
        Charged::Spent(WhenSpent::Pause) if L::YIELD_AT_POLL && th.yield_at_poll() => OVERDRAWN,
        // Inside a function that a native called it goes on, for a while.
        Charged::Spent(WhenSpent::Pause) if L::YIELD_AT_POLL && !budget.is_overdrawn() => {
            th.late = true;
            OVERDRAWN
        }
        charged => settle(lang, budget, charged, |lang| lang.safepoint(th))?,
    };
    th.poll_within(left);
    Ok(())
}

/// The ticks until the next charge, once the script has any; `look` is what one that waits polls.
fn settle<L: Lang>(
    lang: &mut L, budget: &TickBudget, mut charged: Charged, mut look: impl FnMut(&mut L) -> Result<(), L::Value>,
) -> Result<u64, L::Value> {
    loop {
        let message = match charged {
            Charged::Run(left) => return Ok(left),
            Charged::Error(message) => message,
            Charged::Spent(WhenSpent::Wait) => {
                lumen_os::sched::silently(|| budget.wait(LOOK));
                if Stretch::of(budget).is_some() {
                    STRETCH.set(Some(Stretch::begin(budget, budget.used())));
                }
                look(lang)?;
                charged = budget.charge(0);
                continue;
            }
            Charged::Spent(_) => "out of ticks".into(),
        };
        return Err(lang.vm_error(VmError::OutOfTicks(&message)));
    }
}

/// Charge the script `ticks` for what the language ran of it without a [`Thread`], and hold it to its
/// budget: how many more it may run before the next charge. `look` is what a script that waits polls.
pub fn charge_ticks<L: Lang>(lang: &mut L, ticks: u64, look: impl FnMut(&mut L) -> Result<(), L::Value>) -> Result<u64, L::Value> {
    let Some(budget) = lang.tick_budget().cloned() else { return Ok(MOST) };
    let charged = budget.charge(ticks + slow(&budget, ticks));
    settle(lang, &budget, charged, look)
}

/// Hold a native that takes long to the budget where it is: it cannot pause, but it can wait or fail. For its
/// loops, every now and then; `look` is what a script that waits polls.
pub fn poll_native<L: Lang>(lang: &mut L, look: impl FnMut(&mut L) -> Result<(), L::Value>) -> Result<(), L::Value> {
    let Some(budget) = lang.tick_budget() else { return Ok(()) };
    let Some(ticks) = attention::unpolled() else { return Ok(()) };
    let budget = budget.clone();
    // The script is charged for what it ran at its next poll.
    match budget.charge(slow(&budget, ticks)) {
        Charged::Spent(WhenSpent::Pause) if L::YIELD_AT_POLL && !budget.is_overdrawn() => Ok(()),
        charged => settle(lang, &budget, charged, look).map(drop),
    }
}

/// While this is there, what a script takes is measured; with what was measured before, for a script that called it.
#[must_use]
pub struct Began(Option<Stretch>);

impl Drop for Began {
    #[inline]
    fn drop(&mut self) {
        STRETCH.set(self.0);
    }
}

/// What a script takes counts from here on, unless it does already: [`end_time`] is for the start.
#[inline]
pub fn begin_time(budget: &TickBudget, used: u64) -> Option<Began> {
    if !budget.counts_time() || Stretch::of(budget).is_some() {
        return None;
    }
    let stretch = Stretch::begin(budget, used);
    Some(Began(STRETCH.replace(Some(stretch))))
}

/// The script stopped after `ticks` that it was not charged for: what to charge on top of them.
pub fn end_time(budget: &TickBudget, _began: Began, ticks: u64) -> u64 {
    Stretch::of(budget).map_or(0, |stretch| stretch.more(budget, ticks, Instant::now()))
}

/// The outermost loop of `th` starts, or goes on where it was suspended: other threads ran since, so there
/// may be less left than `th` counts on. What this returns is for [`ended`].
#[inline(always)]
pub(super) fn began<L: Lang>(lang: &mut L, th: &mut Thread<L>) -> Option<Began> {
    if !L::SAFEPOINTS || th.nest != 0 {
        return None;
    }
    let budget = lang.tick_budget()?;
    let (left, used) = budget.allowance_and_used();
    let left = left.clamp(1, MOST) as i32;
    if left < th.poll_in {
        th.poll_every += left - th.poll_in;
        th.poll_in = left;
    }
    begin_time(budget, used)
}

/// The outermost loop of `th` ended: charge what it ran since its last poll. A script can be many short
/// runs, so when it has to stop, `th` polls at its next call or loop turn, like the thread that made this
/// run. `began` is what [`began`] returned.
#[inline(always)]
pub(super) fn ended<L: Lang>(lang: &mut L, th: &mut Thread<L>, began: Option<Began>) {
    if !L::SAFEPOINTS || th.nest != 0 {
        return;
    }
    if let Some(budget) = lang.tick_budget() {
        let mut ticks = th.take_ticks();
        if let Some(began) = began {
            ticks += end_time(budget, began, ticks);
        }
        if spend(budget, ticks) {
            th.poll_within(1);
        }
    }
}

/// Charge `ticks` that the innermost thread that runs did not count itself, and return whether the script
/// has to stop.
fn spend(budget: &TickBudget, ticks: u64) -> bool {
    let stop = budget.spend(ticks);
    if stop {
        attention::request_safepoint();
    }
    attention::poll_within(budget.allowance().min(MOST) as i32);
    stop
}

/// Charge the script `ticks` for something that a native did for it. When it has to stop for that,
/// the function that called the native polls at its next call or loop turn.
#[cold]
pub fn spend_ticks<L: Lang>(lang: &L, ticks: u64) {
    if let Some(budget) = lang.tick_budget() {
        spend(budget, ticks);
    }
}

/// [`spend_ticks`] for compiling so many bytes of source, which takes far longer than a call of any other
/// native: a script that loads one file after the other can stop between them.
pub fn spend_compile<L: Lang>(lang: &L, source: usize) {
    spend_ticks(lang, (source as u64).saturating_mul(SOURCE_BYTE));
}
