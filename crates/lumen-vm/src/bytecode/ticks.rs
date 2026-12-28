//! Counting what threads run, and holding them to the budget that the host gave their language
//! ([`Lang::tick_budget`]). A tick is one turn of a loop or one call of a function.
//!
//! A thread counts down to its next poll ([`Thread::poll_in`]). The interpreter takes the turns of a
//! loop off that in one go, whenever the counter of the function is on a tick boundary. Native code
//! counts every turn only when there is a budget as it is compiled, else what it ran when it polls.

use std::time::Duration;

use lumen_common::limits::{Charged, TickBudget, WhenSpent};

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

impl<L: Lang> Thread<L> {
    /// What ran since this was asked last.
    fn take_ticks(&mut self) -> u64 {
        let ticks = (i64::from(self.poll_every) - i64::from(self.poll_in)).max(0);
        self.poll_every = self.poll_in;
        ticks as u64
    }

    fn poll_within(&mut self, ticks: u64) {
        self.poll_every = ticks.clamp(1, MOST) as i32;
        self.poll_in = self.poll_every;
    }

    pub(super) fn polls(&mut self) -> attention::Polls {
        attention::Polls { attention: &mut self.attention, left: &mut self.poll_in, had: &mut self.poll_every }
    }

    /// `turns` turns of a loop were made.
    #[inline]
    pub(super) fn turned(&mut self, turns: u32) {
        self.poll_in = self.poll_in.saturating_sub(turns as i32);
    }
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
    let left = match budget.charge(ticks) {
        // Inside a function that a native called it goes on, for a while.
        Charged::Spent(WhenSpent::Pause) if L::YIELD_AT_POLL && (th.yield_at_poll() || !budget.is_overdrawn()) => OVERDRAWN,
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
                budget.wait(LOOK);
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
    let charged = budget.charge(ticks);
    settle(lang, &budget, charged, look)
}

/// The outermost loop of `th` starts, or goes on where it was suspended: other threads ran since, so there
/// may be less left than `th` counts on.
#[inline(always)]
pub(super) fn began<L: Lang>(lang: &mut L, th: &mut Thread<L>) {
    if !L::SAFEPOINTS || th.nest != 0 {
        return;
    }
    if let Some(budget) = lang.tick_budget() {
        let left = budget.allowance().clamp(1, MOST) as i32;
        if left < th.poll_in {
            th.poll_every += left - th.poll_in;
            th.poll_in = left;
        }
    }
}

/// The outermost loop of `th` ended: charge what it ran since its last poll. A script can be many short
/// runs, so when it has to stop, `th` polls at its next call or loop turn, like the thread that made this
/// run.
#[inline(always)]
pub(super) fn ended<L: Lang>(lang: &mut L, th: &mut Thread<L>) {
    if !L::SAFEPOINTS || th.nest != 0 {
        return;
    }
    if let Some(budget) = lang.tick_budget() {
        let ticks = th.take_ticks();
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
