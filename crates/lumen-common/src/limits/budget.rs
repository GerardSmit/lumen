use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// What happens to a script that has spent its [`TickBudget`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WhenSpent {
    /// The script stops where it is and its host gets control back. It goes on from there when the
    /// host resumes it, and cannot tell that it stood still. Where it cannot stop (a function that a
    /// native function called) it goes on, and fails once it is
    /// [overdrawn](TickBudget::set_overdraft). In a language that cannot be paused this is
    /// [`WhenSpent::Fail`].
    #[default]
    Pause,
    /// The script's OS thread sleeps until another thread refills the budget. Without threads
    /// (WebAssembly without atomics) this is [`WhenSpent::Fail`].
    Wait,
    /// The script fails with an error that it can catch. It fails again at every later poll until
    /// the budget is refilled.
    Fail,
}

/// What a script does after it was charged ([`TickBudget::charge`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Charged {
    /// It goes on, and is to be charged again after so many ticks.
    Run(u64),
    Spent(WhenSpent),
    /// The host wants it to fail with this message ([`TickBudget::fail`]).
    Error(Arc<str>),
}

/// What a script did with the turn that [`TickBudget::turn`] gave it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Turn {
    /// It used it up and waits for the next one.
    Waits,
    /// It is done ([`TickBudget::ends`]).
    Ended,
    /// It is still at work, or blocked, in something that takes far longer than its turn.
    Runs,
}

/// A script is at work for its host until this is dropped ([`TickBudget::ends`]).
#[must_use = "the script ends when this is dropped"]
pub struct Ending(TickBudget);

impl Drop for Ending {
    fn drop(&mut self) {
        self.0.state().ended = true;
        self.0 .0.changed.notify_all();
    }
}

/// How much a script may run before its host wants the turn back.
///
/// A tick is one turn of a loop or one call of a function, whatever the language. The host
/// [refills](TickBudget::refill) the budget whenever the script gets a turn, for example once per
/// frame of a game. A script is charged at its polls, so it can overdraw the budget a little; that
/// debt comes off the next refill, while ticks that are left over are not saved.
///
/// Clones share the budget and may be used from any thread.
#[derive(Clone)]
pub struct TickBudget(Arc<Shared>);

struct Shared {
    when: WhenSpent,
    state: Mutex<State>,
    changed: Condvar,
    timed: AtomicBool,
}

struct State {
    /// Below zero: the debt.
    left: i64,
    /// Ticks that ran after the turn was over.
    over: u64,
    overdraft: u64,
    used: u64,
    slice: Option<Slice>,
    error: Option<Arc<str>>,
    /// Whether the script waits for its next turn, and whether it is done.
    asleep: bool,
    ended: bool,
}

/// The time that a turn has.
#[derive(Clone, Copy)]
struct Slice {
    until: Instant,
    /// When the script was charged last.
    charged: Instant,
    /// Nanoseconds per tick, going by the last charge.
    pace: u64,
}

impl Slice {
    /// Ticks until the script is to be charged again, at `now`. In half of the time that is left, it seldom
    /// runs much longer than it has, also when its ticks get slower.
    fn ticks(&self, now: Instant) -> u64 {
        let left = nanos(self.until.saturating_duration_since(now));
        (left / 2 / self.pace.max(1)).clamp(CLOSE, FAR)
    }
}

/// The fewest and the most ticks between two looks at the clock.
const CLOSE: u64 = 1 << 5;
const FAR: u64 = 1 << 12;
/// The pace of a script that was not measured yet.
const PACE: u64 = 100;

fn nanos(time: Duration) -> u64 {
    u64::try_from(time.as_nanos()).unwrap_or(u64::MAX)
}

impl State {
    /// The time, if it matters.
    fn now(&self) -> Option<Instant> {
        self.slice.map(|_| Instant::now())
    }

    fn is_spent(&self) -> bool {
        self.is_spent_at(self.now())
    }

    fn is_spent_at(&self, now: Option<Instant>) -> bool {
        self.left <= 0 || self.slice.zip(now).is_some_and(|(slice, now)| now >= slice.until)
    }

    /// Ticks until the next charge of a script that has some left.
    fn run_from(&self, now: Option<Instant>) -> u64 {
        let left = self.left.unsigned_abs();
        self.slice.zip(now).map_or(left, |(slice, now)| left.min(slice.ticks(now)))
    }

    /// Take off `ticks` that ran until `now`.
    fn spend(&mut self, ticks: u64, now: Option<Instant>) {
        if self.is_spent_at(now) {
            self.over = self.over.saturating_add(ticks);
        }
        self.used = self.used.saturating_add(ticks);
        self.left = self.left.saturating_sub(signed(ticks));
        if let (Some(slice), Some(now), true) = (&mut self.slice, now, ticks > 0) {
            slice.pace = nanos(now.saturating_duration_since(slice.charged)) / ticks;
            slice.charged = now;
        }
    }
}

fn signed(ticks: u64) -> i64 {
    i64::try_from(ticks).unwrap_or(i64::MAX)
}

/// See [`TickBudget::set_overdraft`].
const OVERDRAFT: u64 = 1 << 22;

/// Whether a thread can wait for another one here.
const CAN_WAIT: bool = cfg!(any(not(target_family = "wasm"), target_feature = "atomics"));
/// Whether [`Instant::now`] works here.
const HAS_CLOCK: bool = cfg!(not(all(target_family = "wasm", target_os = "unknown")));

impl TickBudget {
    /// A budget of `ticks` for the first turn. `u64::MAX` only counts.
    pub fn new(ticks: u64, when: WhenSpent) -> TickBudget {
        let when = if when == WhenSpent::Wait && !CAN_WAIT { WhenSpent::Fail } else { when };
        let state = State {
            left: signed(ticks),
            over: 0,
            overdraft: OVERDRAFT,
            used: 0,
            slice: None,
            error: None,
            asleep: false,
            ended: false,
        };
        TickBudget(Arc::new(Shared { when, state: Mutex::new(state), changed: Condvar::new(), timed: AtomicBool::new(true) }))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn give(&self, ticks: u64, slice: Option<Slice>) {
        let mut state = self.state();
        state.left = state.left.min(0).saturating_add(signed(ticks));
        state.over = 0;
        state.slice = slice;
        state.asleep = false;
        drop(state);
        self.0.changed.notify_all();
    }

    /// The next turn: `ticks`, less what the script overdrew before.
    pub fn refill(&self, ticks: u64) {
        self.give(ticks, None);
    }

    /// [`refill`](TickBudget::refill) that also ends once `time` has passed, whatever ticks are
    /// left: how long a tick takes depends on what the script does. Without a clock
    /// (`wasm32-unknown-unknown`) only the ticks count.
    pub fn refill_for(&self, ticks: u64, time: Duration) {
        let now = HAS_CLOCK.then(Instant::now);
        let until = now.and_then(|now| Some((now, now.checked_add(time)?)));
        self.give(ticks, until.map(|(charged, until)| Slice { until, charged, pace: PACE }));
    }

    /// Give the script its next turn, as [`refill_for`](TickBudget::refill_for) does, and wait until it has used
    /// that up: for a script on its own OS thread, whose budget is [`WhenSpent::Wait`]. The two threads then
    /// never run at once, unless the script does something that takes twice as long as `time` in one go.
    pub fn turn(&self, ticks: u64, time: Duration) -> Turn {
        self.refill_for(ticks, time);
        if !CAN_WAIT {
            return Turn::Runs;
        }
        let state = self.state();
        let runs = |state: &mut State| !state.asleep && !state.ended;
        let waited = self.0.changed.wait_timeout_while(state, time.saturating_mul(2), runs);
        let (state, _) = waited.unwrap_or_else(PoisonError::into_inner);
        match (state.ended, state.asleep) {
            (true, _) => Turn::Ended,
            (_, true) => Turn::Waits,
            _ => Turn::Runs,
        }
    }

    /// The script starts. Its thread keeps what this returns until it is done, for [`turn`](TickBudget::turn).
    pub fn ends(&self) -> Ending {
        self.state().ended = false;
        Ending(self.clone())
    }

    /// How many ticks a script may run on after its turn where it cannot pause ([`WhenSpent::Pause`])
    /// before it fails: about four million unless set.
    pub fn set_overdraft(&self, ticks: u64) {
        self.state().overdraft = ticks;
    }

    /// Whether the script ran on for more than that.
    pub fn is_overdrawn(&self) -> bool {
        let state = self.state();
        state.over > state.overdraft
    }

    /// Whether every microsecond that the script's OS thread works costs a tick at least, as unless set. Without
    /// that a script costs the same ticks in every run and on every computer, for tests and recordings, but what
    /// takes long inside of a single native or operator is not paid for.
    pub fn count_time(&self, count: bool) {
        self.0.timed.store(count, Ordering::Relaxed);
    }

    /// See [`count_time`](TickBudget::count_time).
    pub fn counts_time(&self) -> bool {
        self.0.timed.load(Ordering::Relaxed)
    }

    /// Ticks that ran since the budget was made. A running script adds to them at its polls.
    pub fn used(&self) -> u64 {
        self.state().used
    }

    /// Ticks left of this turn, below zero when the script overdrew them.
    pub fn left(&self) -> i64 {
        self.state().left
    }

    /// Tells this budget from others.
    pub fn id(&self) -> usize {
        Arc::as_ptr(&self.0) as usize
    }

    /// Whether this turn is over.
    pub fn is_spent(&self) -> bool {
        self.state().is_spent()
    }

    pub fn when_spent(&self) -> WhenSpent {
        self.0.when
    }

    /// Take `ticks` off for something the script had done for it, and return whether its next poll
    /// stops it: the budget is spent now, or it is to [fail](TickBudget::fail).
    pub fn spend(&self, ticks: u64) -> bool {
        let mut state = self.state();
        let now = state.now();
        state.spend(ticks, now);
        state.error.is_some() || state.is_spent_at(now)
    }

    /// For the engine: how many ticks a script that starts or goes on now may run before it is charged. None
    /// when it has to stop first, unless it is to [fail](TickBudget::fail).
    pub fn allowance(&self) -> u64 {
        self.allowance_and_used().0
    }

    /// [`allowance`](TickBudget::allowance), and [`used`](TickBudget::used).
    pub fn allowance_and_used(&self) -> (u64, u64) {
        let state = self.state();
        let now = state.now();
        let left = match state.is_spent_at(now) {
            false => state.run_from(now),
            true => state.error.is_some().into(),
        };
        (left, state.used)
    }

    /// Have the script fail with `message` at its next poll, once, also when it waits. It can catch
    /// the error, unlike an interrupt.
    pub fn fail(&self, message: &str) {
        let mut state = self.state();
        state.error = Some(Arc::from(message));
        state.asleep = false;
        drop(state);
        self.0.changed.notify_all();
    }

    /// For the engine: the script ran `ticks` since it was charged last.
    pub fn charge(&self, ticks: u64) -> Charged {
        let mut state = self.state();
        let now = state.now();
        state.spend(ticks, now);
        if let Some(message) = state.error.take() {
            Charged::Error(message)
        } else if state.is_spent_at(now) {
            Charged::Spent(self.0.when)
        } else {
            Charged::Run(state.run_from(now))
        }
    }

    /// For a native that is at work for `ticks` more: whether it may go on, or the message that it is to fail
    /// with. It cannot pause, so it goes on until the budget is overdrawn. `stop` tells whether to stop waiting.
    pub fn charge_native(&self, ticks: u64, stop: impl Fn() -> bool) -> Result<(), Arc<str>> {
        let mut charged = self.charge(ticks);
        loop {
            match charged {
                Charged::Run(_) => return Ok(()),
                Charged::Error(message) => return Err(message),
                Charged::Spent(WhenSpent::Wait) if !stop() => {
                    self.wait(Duration::from_millis(10));
                    charged = self.charge(0);
                }
                Charged::Spent(WhenSpent::Pause) if !self.is_overdrawn() => return Ok(()),
                Charged::Spent(_) => return Err("out of ticks".into()),
            }
        }
    }

    /// For the engine: sleep until the budget is refilled or fails the script, at most `most`.
    pub fn wait(&self, most: Duration) {
        let mut state = self.state();
        let waiting = |state: &mut State| state.error.is_none() && state.is_spent();
        if !waiting(&mut state) {
            return;
        }
        state.asleep = true;
        self.0.changed.notify_all();
        drop(self.0.changed.wait_timeout_while(state, most, waiting));
    }
}

impl fmt::Debug for TickBudget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.state();
        f.debug_struct("TickBudget")
            .field("when", &self.0.when)
            .field("left", &state.left)
            .field("used", &state.used)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn who_goes_on_may_run_what_is_left() {
        let budget = TickBudget::new(100, WhenSpent::Pause);
        budget.spend(40);
        assert_eq!(budget.allowance(), 60);
        budget.spend(70);
        assert_eq!(budget.allowance(), 0);
        budget.fail("stop");
        assert_eq!(budget.allowance(), 1);
    }

    #[test]
    fn debt_comes_off_the_next_turn_and_the_rest_is_lost() {
        let budget = TickBudget::new(100, WhenSpent::Pause);
        assert_eq!(budget.charge(60), Charged::Run(40));
        assert_eq!(budget.charge(70), Charged::Spent(WhenSpent::Pause));
        assert_eq!(budget.left(), -30);
        budget.refill(100);
        assert_eq!(budget.left(), 70);
        budget.refill(100);
        assert_eq!(budget.left(), 100);
        assert_eq!(budget.used(), 130);
    }

    #[test]
    fn a_large_debt_takes_several_turns() {
        let budget = TickBudget::new(100, WhenSpent::Fail);
        assert!(budget.spend(350));
        budget.refill(100);
        budget.refill(100);
        assert!(budget.is_spent());
        budget.refill(100);
        assert_eq!(budget.charge(0), Charged::Run(50));
    }

    #[test]
    fn the_overdraft_ends_at_the_next_turn() {
        let budget = TickBudget::new(100, WhenSpent::Pause);
        budget.set_overdraft(50);
        budget.charge(500);
        assert!(!budget.is_overdrawn());
        budget.charge(51);
        assert!(budget.is_overdrawn());
        budget.refill(100);
        assert!(!budget.is_overdrawn());
    }

    #[test]
    fn a_slice_ends_with_ticks_left() {
        let budget = TickBudget::new(0, WhenSpent::Pause);
        budget.refill_for(1000, Duration::from_millis(5));
        assert!(!budget.is_spent());
        std::thread::sleep(Duration::from_millis(10));
        assert_eq!(budget.charge(1), Charged::Spent(WhenSpent::Pause));
        assert_eq!(budget.left(), 999);
        budget.refill(10);
        assert_eq!(budget.charge(1), Charged::Run(9));
    }

    #[test]
    fn a_slice_is_looked_at_more_often_near_its_end() {
        let slice = |pace| Slice { until: Instant::now() + Duration::from_secs(1), charged: Instant::now(), pace };
        let at = |slice: Slice, before_end: u64| slice.ticks(slice.until - Duration::from_nanos(before_end));
        assert_eq!(at(slice(1), 1_000_000), FAR);
        assert_eq!(at(slice(0), 1_000), 500);
        assert_eq!(at(slice(500), 1_000_000), 1_000);
        assert_eq!(at(slice(500), 1_000), CLOSE);
        let budget = TickBudget::new(0, WhenSpent::Pause);
        budget.refill_for(100, Duration::from_secs(100));
        assert_eq!(budget.charge(10), Charged::Run(90));
        budget.refill_for(1 << 30, Duration::from_secs(100));
        assert_eq!(budget.charge(10), Charged::Run(FAR));
        assert_eq!(budget.allowance(), FAR);
    }

    #[test]
    fn an_endless_budget_counts() {
        let budget = TickBudget::new(u64::MAX, WhenSpent::Fail);
        for _ in 0..3 {
            assert!(matches!(budget.charge(1 << 40), Charged::Run(_)));
        }
        assert_eq!(budget.used(), 3 << 40);
    }

    #[test]
    fn the_host_fails_the_script_once() {
        let budget = TickBudget::new(10, WhenSpent::Pause);
        budget.clone().fail("too long");
        assert_eq!(budget.charge(1), Charged::Error("too long".into()));
        assert_eq!(budget.charge(1), Charged::Run(8));
    }

    #[test]
    fn a_waiting_thread_goes_on_when_refilled() {
        let budget = TickBudget::new(0, WhenSpent::Wait);
        let host = budget.clone();
        let refill = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(10));
            host.refill(5);
        });
        while budget.is_spent() {
            budget.wait(Duration::from_secs(5));
        }
        assert_eq!(budget.left(), 5);
        refill.join().unwrap();
    }

    #[test]
    fn a_turn_ends_when_the_script_waits_or_is_done() {
        let budget = TickBudget::new(0, WhenSpent::Wait);
        let script = budget.clone();
        let ending = budget.ends();
        let thread = std::thread::spawn(move || {
            let _ending = ending;
            for _ in 0..30 {
                while script.charge(0) == Charged::Spent(WhenSpent::Wait) {
                    script.wait(Duration::from_secs(5));
                }
                script.charge(10);
            }
        });
        let mut turns = 0;
        let last = loop {
            turns += 1;
            match budget.turn(100, Duration::from_secs(5)) {
                Turn::Waits => assert_eq!(budget.used(), turns * 100),
                turn => break turn,
            }
        };
        assert_eq!((last, turns, budget.used()), (Turn::Ended, 3, 300));
        thread.join().unwrap();
        let _ending = budget.ends();
        assert_eq!(budget.turn(1, Duration::from_millis(1)), Turn::Runs);
    }

    #[test]
    fn waiting_ends_after_a_while() {
        let budget = TickBudget::new(0, WhenSpent::Wait);
        budget.wait(Duration::from_millis(1));
        assert!(budget.is_spent());
    }
}
