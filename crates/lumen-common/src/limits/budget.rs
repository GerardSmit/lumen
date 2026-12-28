use std::fmt;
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
    /// It goes on; this many ticks are left.
    Run(u64),
    Spent(WhenSpent),
    /// The host wants it to fail with this message ([`TickBudget::fail`]).
    Error(Arc<str>),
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
}

struct State {
    /// Below zero: the debt.
    left: i64,
    /// Ticks that ran after the turn was over.
    over: u64,
    overdraft: u64,
    used: u64,
    until: Option<Instant>,
    error: Option<Arc<str>>,
}

impl State {
    fn is_spent(&self) -> bool {
        self.left <= 0 || self.until.is_some_and(|until| Instant::now() >= until)
    }

    fn spend(&mut self, ticks: u64) {
        if self.is_spent() {
            self.over = self.over.saturating_add(ticks);
        }
        self.used = self.used.saturating_add(ticks);
        self.left = self.left.saturating_sub(signed(ticks));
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
        let state = State { left: signed(ticks), over: 0, overdraft: OVERDRAFT, used: 0, until: None, error: None };
        TickBudget(Arc::new(Shared { when, state: Mutex::new(state), changed: Condvar::new() }))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn give(&self, ticks: u64, until: Option<Instant>) {
        let mut state = self.state();
        state.left = state.left.min(0).saturating_add(signed(ticks));
        state.over = 0;
        state.until = until;
        drop(state);
        self.0.changed.notify_all();
    }

    /// The next turn: `ticks`, less what the script overdrew before.
    pub fn refill(&self, ticks: u64) {
        self.give(ticks, None);
    }

    /// [`refill`](TickBudget::refill) that also ends once `slice` has passed, whatever ticks are
    /// left: what takes long in a native function costs no ticks. Without a clock
    /// (`wasm32-unknown-unknown`) only the ticks count.
    pub fn refill_for(&self, ticks: u64, slice: Duration) {
        self.give(ticks, if HAS_CLOCK { Instant::now().checked_add(slice) } else { None });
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

    /// Ticks that ran since the budget was made. A running script adds to them at its polls.
    pub fn used(&self) -> u64 {
        self.state().used
    }

    /// Ticks left of this turn, below zero when the script overdrew them.
    pub fn left(&self) -> i64 {
        self.state().left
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
        state.spend(ticks);
        state.error.is_some() || state.is_spent()
    }

    /// For the engine: how many ticks a script that starts or goes on now may run before it is charged. None
    /// when it has to stop first, unless it is to [fail](TickBudget::fail).
    pub fn allowance(&self) -> u64 {
        let state = self.state();
        match state.is_spent() {
            false => state.left.unsigned_abs(),
            true => state.error.is_some().into(),
        }
    }

    /// Have the script fail with `message` at its next poll, once, also when it waits. It can catch
    /// the error, unlike an interrupt.
    pub fn fail(&self, message: &str) {
        self.state().error = Some(Arc::from(message));
        self.0.changed.notify_all();
    }

    /// For the engine: the script ran `ticks` since it was charged last.
    pub fn charge(&self, ticks: u64) -> Charged {
        let mut state = self.state();
        state.spend(ticks);
        if let Some(message) = state.error.take() {
            Charged::Error(message)
        } else if state.is_spent() {
            Charged::Spent(self.0.when)
        } else {
            Charged::Run(state.left.unsigned_abs())
        }
    }

    /// For the engine: sleep until the budget is refilled or fails the script, at most `most`.
    pub fn wait(&self, most: Duration) {
        let state = self.state();
        let waiting = |state: &mut State| state.error.is_none() && state.is_spent();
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
    fn waiting_ends_after_a_while() {
        let budget = TickBudget::new(0, WhenSpent::Wait);
        budget.wait(Duration::from_millis(1));
        assert!(budget.is_spent());
    }
}
